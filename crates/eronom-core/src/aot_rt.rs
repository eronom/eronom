//! Standalone C-ABI runtime helpers for ahead-of-time compiled binaries.
//! Exposes `eronom-core` GC, MiMalloc pooling, NaN-boxed `Value` operations,
//! shadow-stack root tracking, and symbol resolution for `eronom-gc-stub`.

use std::cell::UnsafeCell;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicPtr, Ordering};
use fnv::FnvHashMap;

use crate::alloc::{collect_allocator_memory, init_allocator_options};
use crate::gc::{
    ShapePtr, gc_clear_string_cache, gc_collect_aot, gc_free_all, gc_mark_value, gc_trigger_aot,
    intern_string,
};
use crate::json::{json_parse, json_stringify};
use crate::value::{MapKey, Value, ADD_SCRATCH, push_positive_integer};

/// Optional stub-provided resolver for extra stdlib globals (such as networking & crypto).
pub type AotGlobalResolverFn = fn(&str) -> Option<(Value, bool)>;

static AOT_GLOBAL_RESOLVER: AtomicPtr<()> = AtomicPtr::new(std::ptr::null_mut());

/// Installs an external host global resolver consulted by `er_aot_get_global`.
pub fn set_aot_global_resolver(resolver: AotGlobalResolverFn) {
    AOT_GLOBAL_RESOLVER.store(resolver as *mut (), Ordering::SeqCst);
}

struct AotRuntimeState {
    shadow_frames: Vec<(*const u64, usize)>,
    globals: FnvHashMap<MapKey, Value>,
    interned_literals: FnvHashMap<(usize, usize), Value>,
    structs: FnvHashMap<String, ShapePtr>,
    struct_shapes: Vec<ShapePtr>,
    raw_str_pins: FnvHashMap<String, (*const u8, usize)>,
    exc_pending: bool,
    exc_value: Value,
}

impl AotRuntimeState {
    fn new() -> Self {
        Self {
            shadow_frames: Vec::with_capacity(64),
            globals: FnvHashMap::default(),
            interned_literals: FnvHashMap::default(),
            structs: FnvHashMap::default(),
            struct_shapes: Vec::new(),
            raw_str_pins: FnvHashMap::default(),
            exc_pending: false,
            exc_value: Value::null(),
        }
    }
}

thread_local! {
    static AOT_STATE: UnsafeCell<AotRuntimeState> = UnsafeCell::new(AotRuntimeState::new());
}

#[inline(always)]
fn with_aot_state<R>(f: impl FnOnce(&mut AotRuntimeState) -> R) -> R {
    AOT_STATE.with(|cell| unsafe { f(&mut *cell.get()) })
}

/// Per-fiber shadow-stack and exception snapshot swapped across fiber switches.
pub(crate) struct SavedFiberExecState {
    pub shadow_frames: Vec<(*const u64, usize)>,
    pub exc_pending: bool,
    pub exc_value: Value,
}

impl SavedFiberExecState {
    pub(crate) fn new() -> Self {
        Self {
            shadow_frames: Vec::with_capacity(16),
            exc_pending: false,
            exc_value: Value::null(),
        }
    }
}

/// Exchanges the active thread-local shadow-stack and exception registers with `saved`.
#[inline]
pub(crate) fn swap_active_exec_state(saved: &mut SavedFiberExecState) {
    with_aot_state(|state| {
        std::mem::swap(&mut state.shadow_frames, &mut saved.shadow_frames);
        std::mem::swap(&mut state.exc_pending, &mut saved.exc_pending);
        std::mem::swap(&mut state.exc_value, &mut saved.exc_value);
    });
}

pub(crate) fn register_aot_struct_shape(name: &str, descriptor: ShapePtr) {
    with_aot_state(|state| {
        if !state.structs.contains_key(name) {
            state.struct_shapes.push(descriptor);
        }
        state.structs.insert(name.to_string(), descriptor);
    });
}

pub(crate) fn find_aot_struct_by_name(name: &str) -> Option<ShapePtr> {
    with_aot_state(|state| state.structs.get(name).copied())
}

pub(crate) fn find_matching_aot_struct(keys: &[Value]) -> Option<(ShapePtr, Vec<usize>)> {
    with_aot_state(|state| {
        for &desc in state.struct_shapes.iter().rev() {
            if desc.field_indices.len() != keys.len() {
                continue;
            }
            let mut offsets = Vec::with_capacity(keys.len());
            let mut matched = true;
            for &key in keys {
                if let Some(&idx) = desc.field_indices.get(&MapKey(key)) {
                    offsets.push(idx);
                } else {
                    matched = false;
                    break;
                }
            }
            if matched {
                return Some((desc, offsets));
            }
        }
        None
    })
}

/// Marks all active AOT shadow-stack frames, globals, interned literals, structs, and pending exceptions.
pub fn mark_aot_roots() {
    with_aot_state(|state| {
        for &(ptr, len) in &state.shadow_frames {
            if !ptr.is_null() && len > 0 {
                let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                for &raw in slice {
                    let val = Value(raw);
                    gc_mark_value(&val);
                }
            }
        }
        for (key, val) in &state.globals {
            gc_mark_value(&key.0);
            gc_mark_value(val);
        }
        for val in state.interned_literals.values() {
            gc_mark_value(val);
        }
        for &desc in &state.struct_shapes {
            for key in desc.field_indices.keys() {
                gc_mark_value(&key.0);
            }
            for (key, mval) in &desc.methods {
                gc_mark_value(&key.0);
                gc_mark_value(mval);
            }
        }
        if state.exc_pending {
            gc_mark_value(&state.exc_value);
        }
    });
    crate::aot_rt_async::mark_aot_async_roots();
    crate::aot_rt_fibers::mark_aot_fiber_roots();
}

/// Clears AOT shadow stack, globals, cached literal strings, registered structs, and exception state.
pub fn reset_aot_rt() {
    with_aot_state(|state| {
        state.shadow_frames.clear();
        state.globals.clear();
        state.interned_literals.clear();
        state.structs.clear();
        state.struct_shapes.clear();
        state.exc_pending = false;
        state.exc_value = Value::null();
    });
    crate::aot_rt_async::reset_aot_async();
    crate::aot_rt_fibers::reset_aot_fibers();
}

#[inline(always)]
pub(crate) unsafe fn bytes_to_str<'a>(ptr: *const u8, len: usize) -> &'a str {
    if ptr.is_null() || len == 0 {
        return "";
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(slice).unwrap_or("")
}

#[inline(always)]
fn append_formatted_value(buf: &mut String, val: Value) {
    if val.is_string() {
        if let Some(s) = val.as_str() {
            buf.push_str(s);
        }
    } else if val.is_number() {
        let n = val.as_number();
        if n >= 0.0 && n == n.trunc() && n < 1.8446744073709552e19 {
            push_positive_integer(buf, n as u64);
        } else {
            let _ = write!(buf, "{}", n);
        }
    } else {
        let _ = write!(buf, "{}", val);
    }
}

#[inline(always)]
pub(crate) fn alloc_aot_string(s: &str) -> Value {
    if let Some(inline) = Value::inline_string(s) {
        inline
    } else {
        Value::string(intern_string(s))
    }
}

/// Initializes allocator tuning and resets AOT runtime state.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_init() {
    init_allocator_options();
    gc_clear_string_cache();
    reset_aot_rt();
}

/// Releases all AOT globals, GC objects, and pooled allocator pages.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_cleanup() {
    gc_free_all();
    collect_allocator_memory(true);
}

/// Pushes a caller shadow-stack slice of NaN-boxed `Value` slots onto the GC root stack.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_push_roots(slots_ptr: *const u64, count: usize) {
    with_aot_state(|state| {
        state.shadow_frames.push((slots_ptr, count));
    });
}

/// Pops the topmost AOT shadow-stack frame on function exit.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_pop_roots() {
    with_aot_state(|state| {
        state.shadow_frames.pop();
    });
}

/// Polls `GC_NEEDS_STEP` at safepoints and runs a full GC cycle when threshold is reached.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_gc_safepoint() {
    gc_trigger_aot();
}

/// Forces a complete GC collection cycle using active AOT roots.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_gc_collect() {
    gc_collect_aot();
}

/// Allocates or content-interns a transient UTF-8 slice into a rooted NaN-boxed `Value` string
/// without pointer-address caching (safe for stack/heap temporary buffers).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_alloc_str(ptr: *const u8, len: usize) -> u64 {
    if ptr.is_null() || len == 0 {
        return Value::inline_string("").unwrap().0;
    }
    let s = unsafe { bytes_to_str(ptr, len) };
    alloc_aot_string(s).0
}

/// Interns a constant static UTF-8 slice into a rooted NaN-boxed `Value` string.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_intern_str(ptr: *const u8, len: usize) -> u64 {
    if ptr.is_null() || len == 0 {
        return Value::inline_string("").unwrap().0;
    }
    let key = (ptr as usize, len);
    if let Some(cached) = with_aot_state(|state| state.interned_literals.get(&key).copied()) {
        return cached.0;
    }
    let s = unsafe { bytes_to_str(ptr, len) };
    let val = alloc_aot_string(s);
    with_aot_state(|state| {
        state.interned_literals.insert(key, val);
    });
    val.0
}

/// Defines or updates an AOT global variable keyed by name bytes.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_set_global(name_ptr: *const u8, name_len: usize, val: u64) {
    let name_val = Value(er_aot_alloc_str(name_ptr, name_len));
    with_aot_state(|state| {
        state.globals.insert(MapKey(name_val), Value(val));
    });
}

/// Reads an AOT global variable by name bytes, falling back to host/core stdlib natives before `TAG_NULL`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_get_global(name_ptr: *const u8, name_len: usize) -> u64 {
    let key = Value(er_aot_alloc_str(name_ptr, name_len));
    if let Some(existing) = with_aot_state(|state| state.globals.get(&MapKey(key)).copied()) {
        return existing.0;
    }

    let name_str = unsafe { bytes_to_str(name_ptr, name_len) };
    let host_ptr = AOT_GLOBAL_RESOLVER.load(Ordering::SeqCst);
    let resolved = if !host_ptr.is_null() {
        let resolver: AotGlobalResolverFn = unsafe { std::mem::transmute(host_ptr) };
        resolver(name_str)
    } else {
        None
    }
    .or_else(|| crate::stdlib::resolve_core_stdlib_global(name_str));

    if let Some((val, should_cache)) = resolved {
        if should_cache {
            with_aot_state(|state| {
                state.globals.insert(MapKey(key), val);
            });
        }
        return val.0;
    }

    Value::null().0
}

/// Awaits a promise (or passes non-promise values through) by suspending only the active fiber.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_unwrap_promise(val: u64) -> u64 {
    crate::aot_rt_fibers::await_value_blocking_fiber(Value(val), true).0
}

/// Prints a NaN-boxed `Value` to stdout without a trailing newline.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_print_val(val: u64) {
    print!("{}", Value(val));
}

/// Prints a NaN-boxed `Value` followed by a newline to stdout.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_println_val(val: u64) {
    println!("{}", Value(val));
}

/// Prints a single space character to stdout.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_print_space() {
    print!(" ");
}

/// Prints a single newline to stdout.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_print_newline() {
    println!();
}

/// Concatenates any two NaN-boxed `Value` operands into a GC-managed string `Value`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_str_concat(a: u64, b: u64) -> u64 {
    let va = Value(a);
    let vb = Value(b);
    let out = ADD_SCRATCH.with(|scratch| {
        let mut s = scratch.borrow_mut();
        s.clear();
        append_formatted_value(&mut s, va);
        append_formatted_value(&mut s, vb);
        alloc_aot_string(s.as_str())
    });
    out.0
}

/// Performs dynamic `Add` (numeric addition or string concatenation).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_add(a: u64, b: u64) -> u64 {
    let va = Value(a);
    let vb = Value(b);
    if va.is_number() && vb.is_number() {
        Value::number(va.as_number() + vb.as_number()).0
    } else if va.is_string() || vb.is_string() {
        er_aot_str_concat(a, b)
    } else {
        Value::null().0
    }
}

/// Performs numeric subtraction on NaN-boxed `Value` operands.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_sub(a: u64, b: u64) -> u64 {
    let (va, vb) = (Value(a), Value(b));
    if va.is_number() && vb.is_number() {
        Value::number(va.as_number() - vb.as_number()).0
    } else {
        Value::null().0
    }
}

/// Performs numeric multiplication on NaN-boxed `Value` operands.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_mul(a: u64, b: u64) -> u64 {
    let (va, vb) = (Value(a), Value(b));
    if va.is_number() && vb.is_number() {
        Value::number(va.as_number() * vb.as_number()).0
    } else {
        Value::null().0
    }
}

/// Performs numeric division on NaN-boxed `Value` operands.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_div(a: u64, b: u64) -> u64 {
    let (va, vb) = (Value(a), Value(b));
    if va.is_number() && vb.is_number() {
        Value::number(va.as_number() / vb.as_number()).0
    } else {
        Value::null().0
    }
}

/// Performs numeric modulo on NaN-boxed `Value` operands.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_mod(a: u64, b: u64) -> u64 {
    let (va, vb) = (Value(a), Value(b));
    if va.is_number() && vb.is_number() {
        Value::number(va.as_number() % vb.as_number()).0
    } else {
        Value::null().0
    }
}

/// Compares two NaN-boxed `Value` instances for equality and returns `TAG_TRUE` or `TAG_FALSE`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_eq(a: u64, b: u64) -> u64 {
    Value::boolean(Value(a) == Value(b)).0
}

/// Compares two NaN-boxed `Value` instances for inequality and returns `TAG_TRUE` or `TAG_FALSE`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_neq(a: u64, b: u64) -> u64 {
    Value::boolean(Value(a) != Value(b)).0
}

/// Negates a numeric NaN-boxed `Value`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_neg(a: u64) -> u64 {
    let va = Value(a);
    if va.is_number() {
        Value::number(-va.as_number()).0
    } else {
        Value::null().0
    }
}

/// Computes logical NOT of any NaN-boxed `Value`, returning `TAG_TRUE` or `TAG_FALSE`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_not(a: u64) -> u64 {
    Value::boolean(er_aot_is_truthy(a) == 0).0
}

/// Compares two numeric NaN-boxed values (`0: <`, `1: <=`, `2: >`, `3: >=`) returning `TAG_TRUE`/`TAG_FALSE`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_cmp(a: u64, b: u64, op: i32) -> u64 {
    let (va, vb) = (Value(a), Value(b));
    if !va.is_number() || !vb.is_number() {
        return Value::boolean(false).0;
    }
    let (na, nb) = (va.as_number(), vb.as_number());
    let res = match op {
        0 => na < nb,
        1 => na <= nb,
        2 => na > nb,
        3 => na >= nb,
        _ => false,
    };
    Value::boolean(res).0
}

/// Executes integer bitwise operators (`0: &`, `1: |`, `2: ^`, `3: <<`, `4: >>`, `5: ~`) on `Value`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_val_bitop(a: u64, b: u64, op: i32) -> u64 {
    let va = Value(a);
    let vb = Value(b);
    if !va.is_number() || (op != 5 && !vb.is_number()) {
        return Value::null().0;
    }
    let ia = va.as_number() as i64;
    let ib = if op == 5 { 0 } else { vb.as_number() as i64 };
    let res = match op {
        0 => ia & ib,
        1 => ia | ib,
        2 => ia ^ ib,
        3 => ia.wrapping_shl((ib as u32) & 63),
        4 => ia.wrapping_shr((ib as u32) & 63),
        5 => !ia,
        _ => 0,
    };
    Value::number(res as f64).0
}

/// Returns `1` if `val` is truthy (`val != TAG_FALSE && val != TAG_NULL` and non-zero for numbers), else `0`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_is_truthy(val: u64) -> i64 {
    let v = Value(val);
    if !v.is_truthy() {
        return 0;
    }
    if v.is_number() {
        let n = v.as_number();
        return if n != 0.0 && !n.is_nan() { 1 } else { 0 };
    }
    1
}

/// Serializes any NaN-boxed `Value` to a JSON string `Value` using `eronom-core::json`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_json_stringify(val: u64) -> u64 {
    let s = json_stringify(Value(val), None);
    alloc_aot_string(&s).0
}

/// Parses a JSON string `Value` into an `eronom-core` `Value` (`TAG_NULL` on parse failure).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_json_parse(val: u64) -> u64 {
    let v = Value(val);
    let Some(s) = v.as_str() else {
        return Value::null().0;
    };
    json_parse(s).unwrap_or_else(Value::null).0
}

/// Marks a thrown exception pending for AOT stack unwinding.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_throw(val: u64) {
    with_aot_state(|state| {
        state.exc_pending = true;
        state.exc_value = Value(val);
    });
}

/// Returns `1` when an AOT exception is currently pending, else `0`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_has_exc() -> i64 {
    with_aot_state(|state| i64::from(state.exc_pending))
}

/// Clears and returns the pending AOT exception `Value` (or `TAG_NULL` if none).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_take_exc() -> u64 {
    with_aot_state(|state| {
        if state.exc_pending {
            state.exc_pending = false;
            let val = state.exc_value;
            state.exc_value = Value::null();
            val.0
        } else {
            Value::null().0
        }
    })
}

/// Prints a pending uncaught AOT exception to stderr and clears exception state.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_report_uncaught() {
    let raw = er_aot_take_exc();
    eprintln!("Uncaught exception: {}", Value(raw));
}

/// Returns the Eronom type name string `Value` (`"number"`, `"string"`, `"boolean"`, `"null"`, `"array"`, `"object"`, `"function"`).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_typeof(val: u64) -> u64 {
    let v = Value(val);
    let type_str = if v.is_number() {
        "number"
    } else if v.is_string() {
        "string"
    } else if v.is_boolean() {
        "boolean"
    } else if v.is_null() {
        "null"
    } else if v.is_array() {
        "array"
    } else if v.is_object() {
        "object"
    } else if v.is_function()
        || v.is_native_function()
        || v.is_array_method_push()
        || v.is_array_method_pop()
    {
        "function"
    } else {
        "object"
    };
    alloc_aot_string(type_str).0
}

pub use crate::aot_rt_arrays::{
    er_aot_array_alloc, er_aot_array_get, er_aot_array_len, er_aot_array_len_val,
    er_aot_array_pop, er_aot_array_push, er_aot_array_set, er_aot_call_value, er_aot_get_prop,
    er_aot_make_array, er_aot_set_prop, er_aot_to_iter,
};
pub use crate::aot_rt_async::{er_aot_drain_event_loop, er_aot_tick_event_loop};
pub use crate::aot_rt_objects::{
    er_aot_alloc_struct, er_aot_alloc_upvalue, er_aot_closure_get_upvalue,
    er_aot_gc_write_barrier, er_aot_get_upvalue_cell, er_aot_make_closure_raw,
    er_aot_make_object, er_aot_set_upvalue_cell, er_aot_struct_add_field,
    er_aot_struct_add_method, er_aot_struct_begin, er_aot_struct_finish,
};

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_alloc(bytes: i64, zeroed: i64) -> *mut u8 {
    let sz = if bytes <= 0 { 1usize } else { bytes as usize };
    crate::raw_ops::raw_alloc_bytes(sz, zeroed != 0).unwrap_or(std::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_realloc(old_ptr: *mut u8, bytes: i64) -> *mut u8 {
    let sz = if bytes <= 0 { 1usize } else { bytes as usize };
    crate::raw_ops::raw_realloc_bytes(old_ptr, sz).unwrap_or(std::ptr::null_mut())
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_free(ptr: *mut u8) {
    let _ = crate::raw_ops::raw_free_ptr(ptr);
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_memcpy(dst: *mut u8, src: *const u8, bytes: i64) {
    if !dst.is_null() && !src.is_null() && bytes > 0 {
        unsafe {
            std::ptr::copy_nonoverlapping(src, dst, bytes as usize);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_memmove(dst: *mut u8, src: *const u8, bytes: i64) {
    if !dst.is_null() && !src.is_null() && bytes > 0 {
        unsafe {
            std::ptr::copy(src, dst, bytes as usize);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_memset(dst: *mut u8, val: i64, bytes: i64) {
    if !dst.is_null() && bytes > 0 {
        unsafe {
            std::ptr::write_bytes(dst, (val & 0xff) as u8, bytes as usize);
        }
    }
}

unsafe fn extract_aot_raw_str_bytes(val: u64) -> Vec<u8> {
    let v = Value(val);
    if let Some(s) = v.as_str() {
        return s.as_bytes().to_vec();
    }
    if v.is_raw_ptr() {
        let p = v.as_raw_ptr() as *const u8;
        if !p.is_null() {
            let mut n = 0usize;
            unsafe {
                while *p.add(n) != 0 {
                    n += 1;
                }
                return std::slice::from_raw_parts(p, n).to_vec();
            }
        }
    } else if val != 0 && (val & 0xffff_0000_0000_0000) == 0 {
        // Untyped/RawStr struct pointer passed in GC-AOT mode: read { ptr, len }.
        let p_struct = val as *const u8;
        unsafe {
            let p = std::ptr::read_unaligned(p_struct as *const u64) as *const u8;
            let len = std::ptr::read_unaligned(p_struct.add(8) as *const u64) as usize;
            if !p.is_null() && len > 0 {
                return std::slice::from_raw_parts(p, len).to_vec();
            }
        }
    }
    Vec::new()
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_str_op(subop: i64, dst_or_src: *mut u8, arg0: u64, arg1: u64) -> u64 {
    match subop {
        0 => {
            let a = unsafe { extract_aot_raw_str_bytes(arg0) };
            let b = unsafe { extract_aot_raw_str_bytes(arg1) };
            let _ = crate::raw_ops::raw_str_alloc_concat(dst_or_src, &a, &b);
            dst_or_src as u64
        }
        1 => {
            let a = unsafe { extract_aot_raw_str_bytes(arg0) };
            let _ = crate::raw_ops::raw_str_alloc_from_bytes(dst_or_src, &a);
            dst_or_src as u64
        }
        2 => er_aot_raw_load_str(arg0 as *const u8),
        3 => {
            let _ = crate::raw_ops::raw_str_free_struct(arg0 as *mut u8);
            Value::null().0
        }
        4 => {
            let slice_ptr = (arg0 & crate::value::PTR_MASK) as *const u8;
            let bytes = if slice_ptr.is_null() {
                &[] as &[u8]
            } else {
                unsafe {
                    let p = std::ptr::read_unaligned(slice_ptr as *const u64) as *const u8;
                    let len = std::ptr::read_unaligned(slice_ptr.add(8) as *const u64) as usize;
                    if p.is_null() || len == 0 {
                        &[]
                    } else {
                        std::slice::from_raw_parts(p, len)
                    }
                }
            };
            let _ = crate::raw_ops::raw_str_alloc_from_bytes(dst_or_src, bytes);
            dst_or_src as u64
        }
        _ => Value::null().0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_arena_op(
    subop: i64,
    arena_ptr: *mut u8,
    count_or_sz: i64,
    align: i64,
    elem_size: i64,
) -> i64 {
    match subop {
        0 => {
            let sz = count_or_sz.max(64) as usize;
            let _ = crate::raw_ops::raw_arena_new_struct(arena_ptr, sz);
            arena_ptr as i64
        }
        1 => {
            let bytes = (count_or_sz.max(0) as usize).saturating_mul(elem_size.max(1) as usize);
            crate::raw_ops::raw_arena_alloc_from_struct(
                arena_ptr,
                bytes,
                align.max(1) as usize,
            )
            .unwrap_or(std::ptr::null_mut()) as i64
        }
        2 => {
            let _ = crate::raw_ops::raw_arena_reset_struct(arena_ptr);
            0
        }
        3 => {
            let _ = crate::raw_ops::raw_arena_destroy_struct(arena_ptr);
            0
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_fb_op(
    subop: i64,
    fb_ptr: *mut u8,
    arg0: u64,
    arg1: i64,
    align: i64,
    elem_size: i64,
) -> i64 {
    match subop {
        0 => {
            let slice_ptr = (arg0 & crate::value::PTR_MASK) as *const u8;
            if !slice_ptr.is_null() {
                unsafe {
                    let p = std::ptr::read_unaligned(slice_ptr as *const u64) as *mut u8;
                    let len = std::ptr::read_unaligned(slice_ptr.add(8) as *const u64) as usize;
                    let _ = crate::raw_ops::raw_fb_init_struct(fb_ptr, p, len);
                }
            }
            fb_ptr as i64
        }
        1 => {
            let buf_ptr = (arg0 & crate::value::PTR_MASK) as *mut u8;
            let _ = crate::raw_ops::raw_fb_init_struct(fb_ptr, buf_ptr, arg1.max(0) as usize);
            fb_ptr as i64
        }
        2 => {
            let bytes = (arg0 as i64).max(0) as usize;
            let total = bytes.saturating_mul(elem_size.max(1) as usize);
            let p = crate::raw_ops::raw_fb_alloc_from_struct(
                fb_ptr,
                total,
                align.max(1) as usize,
            );
            if p.is_null() {
                Value::null().0 as i64
            } else {
                p as i64
            }
        }
        3 => {
            crate::raw_ops::raw_fb_reset_struct(fb_ptr);
            0
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_debug_op(subop: i64) -> i64 {
    match subop {
        0 => crate::debug_alloc::live_count() as i64,
        1 => crate::debug_alloc::live_bytes() as i64,
        2 => {
            crate::debug_alloc::set_enabled(true);
            crate::debug_alloc::reset();
            0
        }
        _ => 0,
    }
}

/// Writes `{ ptr: u64, len: u64 }` of string `val` into `dst`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_store_str(dst: *mut u8, val: u64) {
    if dst.is_null() {
        return;
    }
    let v = Value(val);
    let (ptr, len) = if let Some(s) = v.as_str() {
        with_aot_state(|state| {
            if let Some(&(p, l)) = state.raw_str_pins.get(s) {
                (p, l)
            } else {
                let mut bytes = Vec::with_capacity(s.len() + 1);
                bytes.extend_from_slice(s.as_bytes());
                bytes.push(0);
                let boxed = bytes.into_boxed_slice();
                let raw_p = Box::into_raw(boxed) as *const u8;
                state.raw_str_pins.insert(s.to_string(), (raw_p, s.len()));
                (raw_p, s.len())
            }
        })
    } else if v.is_raw_ptr() {
        let p = v.as_raw_ptr();
        let len = if p.is_null() {
            0usize
        } else {
            unsafe {
                let mut n = 0usize;
                while *p.add(n) != 0 {
                    n += 1;
                }
                n
            }
        };
        (p as *const u8, len)
    } else {
        (std::ptr::null(), 0usize)
    };
    unsafe {
        std::ptr::write_unaligned(dst as *mut u64, ptr as u64);
        std::ptr::write_unaligned(dst.add(8) as *mut u64, len as u64);
    }
}

/// Reads `{ ptr: u64, len: u64 }` from `src` and returns a NaN-boxed string `Value`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_raw_load_str(src: *const u8) -> u64 {
    if src.is_null() {
        return alloc_aot_string("").0;
    }
    unsafe {
        let ptr = std::ptr::read_unaligned(src as *const u64) as *const u8;
        let len = std::ptr::read_unaligned(src.add(8) as *const u64) as usize;
        if ptr.is_null() || len == 0 {
            return alloc_aot_string("").0;
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let s = std::str::from_utf8(slice).unwrap_or("");
        alloc_aot_string(s).0
    }
}

/// Resolves an AOT runtime symbol name to its C-ABI function pointer inside `eronom-core`.
pub fn resolve_aot_symbol(name: &str) -> Option<*const ()> {
    let addr = match name {
        "er_aot_init" => er_aot_init as *const (),
        "er_aot_cleanup" => er_aot_cleanup as *const (),
        "er_aot_drain_event_loop" => er_aot_drain_event_loop as *const (),
        "er_aot_tick_event_loop" => er_aot_tick_event_loop as *const (),
        "er_aot_push_roots" => er_aot_push_roots as *const (),
        "er_aot_pop_roots" => er_aot_pop_roots as *const (),
        "er_aot_gc_safepoint" => er_aot_gc_safepoint as *const (),
        "er_aot_gc_collect" => er_aot_gc_collect as *const (),
        "er_aot_alloc_str" => er_aot_alloc_str as *const (),
        "er_aot_intern_str" => er_aot_intern_str as *const (),
        "er_aot_set_global" => er_aot_set_global as *const (),
        "er_aot_get_global" => er_aot_get_global as *const (),
        "er_aot_unwrap_promise" => er_aot_unwrap_promise as *const (),
        "er_aot_print_val" => er_aot_print_val as *const (),
        "er_aot_println_val" => er_aot_println_val as *const (),
        "er_aot_print_space" => er_aot_print_space as *const (),
        "er_aot_print_newline" => er_aot_print_newline as *const (),
        "er_aot_str_concat" => er_aot_str_concat as *const (),
        "er_aot_val_add" => er_aot_val_add as *const (),
        "er_aot_val_sub" => er_aot_val_sub as *const (),
        "er_aot_val_mul" => er_aot_val_mul as *const (),
        "er_aot_val_div" => er_aot_val_div as *const (),
        "er_aot_val_mod" => er_aot_val_mod as *const (),
        "er_aot_val_eq" => er_aot_val_eq as *const (),
        "er_aot_val_neq" => er_aot_val_neq as *const (),
        "er_aot_val_neg" => er_aot_val_neg as *const (),
        "er_aot_val_not" => er_aot_val_not as *const (),
        "er_aot_val_cmp" => er_aot_val_cmp as *const (),
        "er_aot_val_bitop" => er_aot_val_bitop as *const (),
        "er_aot_is_truthy" => er_aot_is_truthy as *const (),
        "er_aot_json_stringify" => er_aot_json_stringify as *const (),
        "er_aot_json_parse" => er_aot_json_parse as *const (),
        "er_aot_throw" => er_aot_throw as *const (),
        "er_aot_has_exc" => er_aot_has_exc as *const (),
        "er_aot_take_exc" => er_aot_take_exc as *const (),
        "er_aot_report_uncaught" => er_aot_report_uncaught as *const (),
        "er_aot_typeof" => er_aot_typeof as *const (),
        "er_aot_to_iter" => er_aot_to_iter as *const (),
        "er_aot_make_array" => er_aot_make_array as *const (),
        "er_aot_array_alloc" => er_aot_array_alloc as *const (),
        "er_aot_array_push" => er_aot_array_push as *const (),
        "er_aot_array_pop" => er_aot_array_pop as *const (),
        "er_aot_array_len" => er_aot_array_len as *const (),
        "er_aot_array_len_val" => er_aot_array_len_val as *const (),
        "er_aot_array_get" => er_aot_array_get as *const (),
        "er_aot_array_set" => er_aot_array_set as *const (),
        "er_aot_get_prop" => er_aot_get_prop as *const (),
        "er_aot_set_prop" => er_aot_set_prop as *const (),
        "er_aot_call_value" => er_aot_call_value as *const (),
        "er_aot_make_object" => er_aot_make_object as *const (),
        "er_aot_make_closure_raw" => er_aot_make_closure_raw as *const (),
        "er_aot_alloc_upvalue" => er_aot_alloc_upvalue as *const (),
        "er_aot_get_upvalue_cell" => er_aot_get_upvalue_cell as *const (),
        "er_aot_set_upvalue_cell" => er_aot_set_upvalue_cell as *const (),
        "er_aot_closure_get_upvalue" => er_aot_closure_get_upvalue as *const (),
        "er_aot_struct_begin" => er_aot_struct_begin as *const (),
        "er_aot_struct_add_field" => er_aot_struct_add_field as *const (),
        "er_aot_struct_add_method" => er_aot_struct_add_method as *const (),
        "er_aot_struct_finish" => er_aot_struct_finish as *const (),
        "er_aot_alloc_struct" => er_aot_alloc_struct as *const (),
        "er_aot_gc_write_barrier" => er_aot_gc_write_barrier as *const (),
        "er_aot_raw_alloc" => er_aot_raw_alloc as *const (),
        "er_aot_raw_realloc" => er_aot_raw_realloc as *const (),
        "er_aot_raw_free" => er_aot_raw_free as *const (),
        "er_aot_raw_memcpy" => er_aot_raw_memcpy as *const (),
        "er_aot_raw_memmove" => er_aot_raw_memmove as *const (),
        "er_aot_raw_memset" => er_aot_raw_memset as *const (),
        "er_aot_raw_store_str" => er_aot_raw_store_str as *const (),
        "er_aot_raw_load_str" => er_aot_raw_load_str as *const (),
        "er_aot_raw_str_op" => er_aot_raw_str_op as *const (),
        "er_aot_raw_arena_op" => er_aot_raw_arena_op as *const (),
        "er_aot_raw_fb_op" => er_aot_raw_fb_op as *const (),
        "er_aot_raw_debug_op" => er_aot_raw_debug_op as *const (),
        _ => return None,
    };
    Some(addr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gc::{GcData, gc_allocate, gc_with_state};

    #[test]
    fn test_aot_shadow_stack_preserves_live_objects_on_collect() {
        er_aot_init();
        let kept_str = alloc_aot_string("kept_aot_long_string_value");
        let _dead_str = Value::string(crate::gc::gc_alloc_string("dead_aot_long_string_value"));
        let frame = [kept_str.0];
        er_aot_push_roots(frame.as_ptr(), frame.len());
        er_aot_gc_collect();

        let live_after = gc_with_state(|s| s.live_count);
        assert_eq!(live_after, 1, "only shadow-rooted string should survive GC");
        assert_eq!(Value(frame[0]).as_str(), Some("kept_aot_long_string_value"));

        er_aot_pop_roots();
        er_aot_cleanup();
    }

    #[test]
    fn test_aot_native_closure_gc_tracing() {
        er_aot_init();
        let captured = alloc_aot_string("captured_long_upvalue_string_value");
        let upval_cell = gc_allocate(GcData::Upvalue(crate::gc::GcUpvalue {
            location: crate::gc::UpvalueLocation::Closed(captured),
        }));
        let closure_ptr = gc_allocate(GcData::NativeClosure(crate::gc::GcNativeClosure {
            fn_ptr: std::ptr::null(),
            thunk_ptr: std::ptr::null(),
            arity: 1,
            upvalues: vec![upval_cell],
        }));
        let _garbage = gc_allocate(GcData::Array(vec![Value::number(1.0)]));

        let frame = [Value::function(closure_ptr).0];
        er_aot_push_roots(frame.as_ptr(), frame.len());
        er_aot_gc_collect();

        // Only closure_ptr, upval_cell, and captured string should survive collection.
        let live_after = gc_with_state(|s| s.live_count);
        assert_eq!(live_after, 3);
        unsafe {
            match &(*upval_cell).data {
                GcData::Upvalue(u) => match u.location {
                    crate::gc::UpvalueLocation::Closed(v) => assert_eq!(v.0, captured.0),
                    _ => panic!("expected closed upvalue"),
                },
                _ => panic!("expected GcData::Upvalue"),
            }
        }

        er_aot_pop_roots();
        er_aot_cleanup();
    }

    #[test]
    fn test_aot_core_stdlib_global_lookup_and_invocation() {
        use crate::aot_rt_arrays::{er_aot_call_value, er_aot_get_prop, er_aot_make_array};
        er_aot_init();

        let now_fn = er_aot_get_global(b"now".as_ptr(), 3);
        let now_val = Value(er_aot_call_value(now_fn, std::ptr::null(), 0));
        assert!(now_val.is_number() && now_val.as_number() > 0.0);

        let arr = er_aot_make_array(std::ptr::null(), 0);
        let push_fn = er_aot_get_global(b"arrayPush".as_ptr(), 9);
        let len_fn = er_aot_get_global(b"arrayLen".as_ptr(), 8);
        let elem = Value::number(42.0).0;
        let push_args = [arr, elem];
        er_aot_call_value(push_fn, push_args.as_ptr(), 2);
        let len_res = Value(er_aot_call_value(len_fn, &arr as *const u64, 1));
        assert_eq!(len_res.as_number(), 1.0);

        let env_obj_1 = er_aot_get_global(b"env".as_ptr(), 3);
        let env_obj_2 = er_aot_get_global(b"env".as_ptr(), 3);
        assert_eq!(env_obj_1, env_obj_2, "env singleton must stay GC-rooted and cached");

        er_aot_gc_collect();
        let set_fn = er_aot_get_prop(env_obj_1, b"set".as_ptr(), 3);
        let get_fn = er_aot_get_prop(env_obj_1, b"get".as_ptr(), 3);
        let k = alloc_aot_string("ERONOM_AOT_CORE_TEST_KEY").0;
        let v = alloc_aot_string("shared_value").0;
        er_aot_call_value(set_fn, [k, v].as_ptr(), 2);
        let read_back = Value(er_aot_call_value(get_fn, &k as *const u64, 1));
        assert_eq!(read_back.as_str(), Some("shared_value"));

        er_aot_cleanup();
    }
}
