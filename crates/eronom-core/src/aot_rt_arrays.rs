//! C-ABI array and collection builtin helpers for standalone AOT executables.

use crate::aot_rt::{
    alloc_aot_string, bytes_to_str, er_aot_has_exc, er_aot_is_truthy, er_aot_pop_roots,
    er_aot_push_roots, er_aot_throw,
};
use crate::aot_rt_objects::{
    aot_call_object_or_closure, aot_get_object_prop, aot_set_object_prop, execute_object_builtin,
};
use crate::gc::{
    BuiltinMethodId, GcData, gc_alloc_array, gc_alloc_builtin_method, gc_allocate,
    gc_write_barrier, get_pooled_vec,
};
use crate::value::Value;

struct AotRootGuard;

impl Drop for AotRootGuard {
    #[inline(always)]
    fn drop(&mut self) {
        er_aot_pop_roots();
    }
}

#[inline]
fn with_aot_roots<R>(roots: &[u64], f: impl FnOnce() -> R) -> R {
    er_aot_push_roots(roots.as_ptr(), roots.len());
    let _guard = AotRootGuard;
    f()
}

#[inline]
fn with_value_roots<R>(roots: &[Value], f: impl FnOnce() -> R) -> R {
    const _: () = assert!(std::mem::size_of::<Value>() == std::mem::size_of::<u64>());
    const _: () = assert!(std::mem::align_of::<Value>() == std::mem::align_of::<u64>());
    er_aot_push_roots(roots.as_ptr() as *const u64, roots.len());
    let _guard = AotRootGuard;
    f()
}

/// Allocates a GC-managed array populated from `count` raw NaN-boxed `Value`s.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_make_array(elems_ptr: *const u64, count: usize) -> u64 {
    let mut vec = get_pooled_vec(count);
    if !elems_ptr.is_null() && count > 0 {
        let raw_slice = unsafe { std::slice::from_raw_parts(elems_ptr, count) };
        for &raw in raw_slice {
            vec.push(Value(raw));
        }
    }
    let ptr = gc_allocate(GcData::Array(vec));
    Value::array(ptr).0
}

/// Allocates an empty GC-managed array with `cap` reserved capacity.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_array_alloc(cap: usize) -> u64 {
    let vec = get_pooled_vec(cap);
    let ptr = gc_allocate(GcData::Array(vec));
    Value::array(ptr).0
}

/// Pushes a NaN-boxed `Value` onto an array and returns the new length `Value`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_array_push(arr: u64, val: u64) -> u64 {
    let va = Value(arr);
    if !va.is_array() {
        return Value::null().0;
    }
    let ptr = va.as_gc_ptr();
    unsafe {
        if let GcData::Array(ref mut items) = (*ptr).data {
            let v = Value(val);
            gc_write_barrier(ptr, &v);
            items.push(v);
            return Value::number(items.len() as f64).0;
        }
    }
    Value::null().0
}

/// Pops the last element from an array, returning `TAG_NULL` if empty.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_array_pop(arr: u64) -> u64 {
    let va = Value(arr);
    if !va.is_array() {
        return Value::null().0;
    }
    let ptr = va.as_gc_ptr();
    unsafe {
        if let GcData::Array(ref mut items) = (*ptr).data {
            return items.pop().unwrap_or_else(Value::null).0;
        }
    }
    Value::null().0
}

/// Returns the element or character count of an array or string (`0` otherwise).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_array_len(val: u64) -> i64 {
    let v = Value(val);
    if v.is_array() {
        let ptr = v.as_gc_ptr();
        unsafe {
            if let GcData::Array(ref items) = (*ptr).data {
                return items.len() as i64;
            }
        }
    } else if v.is_string() {
        if let Some(s) = v.as_str() {
            return s.chars().count() as i64;
        }
    }
    0
}

/// Returns the array length as a NaN-boxed `Value::number` (throws if non-array).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_array_len_val(val: u64) -> u64 {
    let v = Value(val);
    if v.is_array() {
        let ptr = v.as_gc_ptr();
        unsafe {
            if let GcData::Array(ref items) = (*ptr).data {
                return Value::number(items.len() as f64).0;
            }
        }
    }
    er_aot_throw(alloc_aot_string("Expected array for length").0);
    Value::null().0
}

/// Converts an array, object/struct, or UTF-8 string into an iterable array `Value` for `for..in`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_to_iter(val: u64) -> u64 {
    let v = Value(val);
    if v.is_array() {
        return val;
    }
    if v.is_object() {
        let obj_ptr = v.as_gc_ptr();
        if obj_ptr.is_null() {
            return Value::array(gc_alloc_array(&[])).0;
        }
        let mut keys = get_pooled_vec(8);
        keys.clear();
        unsafe {
            match &(*obj_ptr).data {
                GcData::Object(map) => {
                    for k in map.keys() {
                        keys.push(k.0);
                    }
                }
                GcData::Struct(s) => {
                    for k in s.descriptor.field_indices.keys() {
                        keys.push(k.0);
                    }
                }
                _ => {}
            }
        }
        return Value::array(gc_allocate(GcData::Array(keys))).0;
    }
    if v.is_string() {
        let s = v.as_str().unwrap_or("");
        let mut chars = get_pooled_vec(s.chars().count());
        chars.clear();
        let mut buf = [0u8; 4];
        for ch in s.chars() {
            let ch_s = ch.encode_utf8(&mut buf);
            chars.push(alloc_aot_string(ch_s));
        }
        return Value::array(gc_allocate(GcData::Array(chars))).0;
    }
    er_aot_throw(alloc_aot_string("Cannot iterate over non-iterable value").0);
    Value::null().0
}

#[inline]
fn parse_array_index(index: Value) -> Option<usize> {
    if index.is_number() {
        let n = index.as_number();
        if !n.is_nan() && n >= 0.0 && n < (usize::MAX as f64) {
            return Some(n as usize);
        }
    } else if index.is_string() {
        if let Some(s) = index.as_str() {
            if let Ok(idx) = s.parse::<usize>() {
                return Some(idx);
            }
        }
    }
    None
}

/// Indexes into an array (by integer/numeric-string) or string (by char position).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_array_get(container: u64, index: u64) -> u64 {
    let vc = Value(container);
    let vi = Value(index);
    if vc.is_array() {
        let Some(idx) = parse_array_index(vi) else {
            return Value::null().0;
        };
        let ptr = vc.as_gc_ptr();
        unsafe {
            if let GcData::Array(ref items) = (*ptr).data {
                return items.get(idx).copied().unwrap_or_else(Value::null).0;
            }
        }
    } else if vc.is_string() {
        let Some(idx) = parse_array_index(vi) else {
            return Value::null().0;
        };
        if let Some(s) = vc.as_str() {
            if let Some(ch) = s.chars().nth(idx) {
                let mut buf = [0u8; 4];
                let ch_str = ch.encode_utf8(&mut buf);
                return alloc_aot_string(ch_str).0;
            }
        }
    } else if vc.is_object() {
        if let Some(key) = vi.as_str() {
            return aot_get_object_prop(vc, key).0;
        }
    }
    Value::null().0
}

/// Sets `container[index] = val` on an array or object, upholding `gc_write_barrier`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_array_set(container: u64, index: u64, val: u64) {
    let vc = Value(container);
    let vi = Value(index);
    let vv = Value(val);
    if vc.is_array() {
        let Some(idx) = parse_array_index(vi) else {
            let msg = alloc_aot_string("Cannot set non-numeric property on array");
            er_aot_throw(msg.0);
            return;
        };
        let ptr = vc.as_gc_ptr();
        unsafe {
            if let GcData::Array(ref mut items) = (*ptr).data {
                if idx < items.len() {
                    items[idx] = vv;
                    gc_write_barrier(ptr, &vv);
                } else if idx == items.len() {
                    gc_write_barrier(ptr, &vv);
                    items.push(vv);
                } else {
                    let msg = alloc_aot_string(&format!(
                        "Index {} out of bounds for array of length {}",
                        idx,
                        items.len()
                    ));
                    er_aot_throw(msg.0);
                }
            }
        }
    } else if vc.is_object() && vi.is_string() {
        aot_set_object_prop(vc, vi, vv);
    }
}

pub(crate) fn array_method_from_name(name: &str) -> Option<BuiltinMethodId> {
    use BuiltinMethodId::*;
    match name {
        "push" => Some(ArrayPush),
        "pop" => Some(ArrayPop),
        "shift" => Some(ArrayShift),
        "unshift" => Some(ArrayUnshift),
        "map" => Some(ArrayMap),
        "filter" => Some(ArrayFilter),
        "reduce" => Some(ArrayReduce),
        "forEach" => Some(ArrayForEach),
        "find" => Some(ArrayFind),
        "findIndex" => Some(ArrayFindIndex),
        "some" => Some(ArraySome),
        "every" => Some(ArrayEvery),
        "includes" => Some(ArrayIncludes),
        "indexOf" => Some(ArrayIndexOf),
        "lastIndexOf" => Some(ArrayLastIndexOf),
        "slice" => Some(ArraySlice),
        "join" => Some(ArrayJoin),
        "concat" => Some(ArrayConcat),
        "reverse" => Some(ArrayReverse),
        "sort" => Some(ArraySort),
        "flat" => Some(ArrayFlat),
        "flatMap" => Some(ArrayFlatMap),
        "fill" => Some(ArrayFill),
        _ => None,
    }
}

pub(crate) fn string_method_from_name(name: &str) -> Option<BuiltinMethodId> {
    use BuiltinMethodId::*;
    match name {
        "toUpperCase" => Some(StringToUpperCase),
        "toLowerCase" => Some(StringToLowerCase),
        "trim" => Some(StringTrim),
        "trimStart" | "trimLeft" => Some(StringTrimStart),
        "trimEnd" | "trimRight" => Some(StringTrimEnd),
        "split" => Some(StringSplit),
        "slice" => Some(StringSlice),
        "substring" => Some(StringSubstring),
        "indexOf" => Some(StringIndexOf),
        "lastIndexOf" => Some(StringLastIndexOf),
        "includes" => Some(StringIncludes),
        "startsWith" => Some(StringStartsWith),
        "endsWith" => Some(StringEndsWith),
        "replace" => Some(StringReplace),
        "replaceAll" => Some(StringReplaceAll),
        "charAt" => Some(StringCharAt),
        "charCodeAt" => Some(StringCharCodeAt),
        "repeat" => Some(StringRepeat),
        "padStart" => Some(StringPadStart),
        "padEnd" => Some(StringPadEnd),
        "concat" => Some(StringConcat),
        _ => None,
    }
}

fn is_string_builtin(method: BuiltinMethodId) -> bool {
    use BuiltinMethodId::*;
    matches!(
        method,
        StringToUpperCase
            | StringToLowerCase
            | StringTrim
            | StringTrimStart
            | StringTrimEnd
            | StringSplit
            | StringSlice
            | StringSubstring
            | StringIndexOf
            | StringLastIndexOf
            | StringIncludes
            | StringStartsWith
            | StringEndsWith
            | StringReplace
            | StringReplaceAll
            | StringCharAt
            | StringCharCodeAt
            | StringRepeat
            | StringPadStart
            | StringPadEnd
            | StringConcat
    )
}

/// Looks up a property or builtin method on arrays, strings, objects, and structs.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_get_prop(obj: u64, key_ptr: *const u8, key_len: usize) -> u64 {
    let vo = Value(obj);
    let key = unsafe { bytes_to_str(key_ptr, key_len) };

    if vo.is_array() {
        let ptr = vo.as_gc_ptr();
        unsafe {
            if let GcData::Array(ref items) = (*ptr).data {
                if key == "push" {
                    return Value::array_method_push(ptr).0;
                } else if key == "pop" {
                    return Value::array_method_pop(ptr).0;
                } else if key == "length" || key == "len" {
                    return Value::number(items.len() as f64).0;
                } else if let Some(m) = array_method_from_name(key) {
                    return Value::function(gc_alloc_builtin_method(vo, m)).0;
                } else if let Ok(idx) = key.parse::<usize>() {
                    return items.get(idx).copied().unwrap_or_else(Value::null).0;
                }
            }
        }
        return Value::null().0;
    }

    if vo.is_string() {
        if key == "length" || key == "len" {
            let s = vo.as_str().unwrap_or("");
            return Value::number(s.chars().count() as f64).0;
        } else if let Some(m) = string_method_from_name(key) {
            return Value::function(gc_alloc_builtin_method(vo, m)).0;
        }
        return Value::null().0;
    }

    if vo.is_object() {
        return aot_get_object_prop(vo, key).0;
    }

    Value::null().0
}

/// Mutates a property on an array, object, or struct.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_set_prop(obj: u64, key_ptr: *const u8, key_len: usize, val: u64) {
    let vo = Value(obj);
    let key = unsafe { bytes_to_str(key_ptr, key_len) };
    if vo.is_array() {
        if let Ok(idx) = key.parse::<usize>() {
            er_aot_array_set(obj, Value::number(idx as f64).0, val);
        }
    } else if vo.is_object() {
        let key_val = alloc_aot_string(key);
        aot_set_object_prop(vo, key_val, Value(val));
    }
}

fn slice_bound(arg: Option<Value>, len: isize, default: isize) -> usize {
    let raw = arg
        .map(|v| {
            if v.is_number() {
                v.as_number() as isize
            } else {
                default
            }
        })
        .unwrap_or(default);
    if raw < 0 {
        (len + raw).max(0) as usize
    } else {
        (raw as usize).min(len.max(0) as usize)
    }
}

fn execute_array_builtin(receiver: Value, method: BuiltinMethodId, args: &[Value]) -> Value {
    use BuiltinMethodId::*;
    let ptr = receiver.as_gc_ptr();

    match method {
        ArrayPush => unsafe {
            if let GcData::Array(ref mut arr) = (*ptr).data {
                for &arg in args {
                    gc_write_barrier(ptr, &arg);
                    arr.push(arg);
                }
                return Value::number(arr.len() as f64);
            }
            Value::null()
        },
        ArrayPop => er_aot_array_pop(receiver.0).into_value(),
        ArrayShift => unsafe {
            if let GcData::Array(ref mut arr) = (*ptr).data {
                if arr.is_empty() {
                    return Value::null();
                }
                return arr.remove(0);
            }
            Value::null()
        },
        ArrayUnshift => unsafe {
            if let GcData::Array(ref mut arr) = (*ptr).data {
                let old_len = arr.len();
                let add_len = args.len();
                if add_len > 0 {
                    arr.resize(old_len + add_len, Value::null());
                    arr.copy_within(0..old_len, add_len);
                    arr[..add_len].copy_from_slice(args);
                    for arg in args {
                        gc_write_barrier(ptr, arg);
                    }
                }
                return Value::number(arr.len() as f64);
            }
            Value::null()
        },
        ArrayIncludes => {
            let search = args.first().copied().unwrap_or_else(Value::null);
            let from_idx = args
                .get(1)
                .map(|v| if v.is_number() { (v.as_number() as isize).max(0) as usize } else { 0 })
                .unwrap_or(0);
            let found = unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    from_idx < arr.len() && arr[from_idx..].iter().any(|item| *item == search)
                } else {
                    false
                }
            };
            Value::boolean(found)
        }
        ArrayIndexOf => {
            let search = args.first().copied().unwrap_or_else(Value::null);
            let from_idx = args
                .get(1)
                .map(|v| if v.is_number() { (v.as_number() as isize).max(0) as usize } else { 0 })
                .unwrap_or(0);
            let found_idx = unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    if from_idx < arr.len() {
                        arr.iter()
                            .enumerate()
                            .skip(from_idx)
                            .find(|(_, item)| **item == search)
                            .map(|(i, _)| i as f64)
                            .unwrap_or(-1.0)
                    } else {
                        -1.0
                    }
                } else {
                    -1.0
                }
            };
            Value::number(found_idx)
        }
        ArrayLastIndexOf => {
            let search = args.first().copied().unwrap_or_else(Value::null);
            let found_idx = unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    if arr.is_empty() {
                        -1.0
                    } else {
                        let last = arr.len() - 1;
                        let from = args
                            .get(1)
                            .map(|v| if v.is_number() { (v.as_number() as usize).min(last) } else { last })
                            .unwrap_or(last);
                        arr[..=from]
                            .iter()
                            .enumerate()
                            .rev()
                            .find(|(_, item)| **item == search)
                            .map(|(i, _)| i as f64)
                            .unwrap_or(-1.0)
                    }
                } else {
                    -1.0
                }
            };
            Value::number(found_idx)
        }
        ArraySlice => {
            let sliced = unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    let len = arr.len() as isize;
                    let start = slice_bound(args.first().copied(), len, 0);
                    let end = slice_bound(args.get(1).copied(), len, len);
                    if start < end {
                        gc_alloc_array(&arr[start..end])
                    } else {
                        gc_alloc_array(&[])
                    }
                } else {
                    gc_alloc_array(&[])
                }
            };
            Value::array(sliced)
        }
        ArrayJoin => {
            let sep = args.first().and_then(|v| v.as_str()).unwrap_or(",");
            let mut out = String::new();
            unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    for (i, item) in arr.iter().enumerate() {
                        if i > 0 {
                            out.push_str(sep);
                        }
                        if let Some(s) = item.as_str() {
                            out.push_str(s);
                        } else {
                            out.push_str(&item.to_string());
                        }
                    }
                }
            }
            alloc_aot_string(&out)
        }
        ArrayConcat => {
            let mut combined = get_pooled_vec(0);
            unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    combined.extend_from_slice(arr);
                }
                for &arg in args {
                    if arg.is_array() {
                        if let GcData::Array(ref sub) = (*arg.as_gc_ptr()).data {
                            combined.extend_from_slice(sub);
                        }
                    } else {
                        combined.push(arg);
                    }
                }
            }
            Value::array(gc_allocate(GcData::Array(combined)))
        }
        ArrayReverse => unsafe {
            if let GcData::Array(ref mut arr) = (*ptr).data {
                arr.reverse();
            }
            receiver
        },
        ArraySort => {
            let cb_opt = args.first().copied();
            if let Some(cb) = cb_opt.filter(|c| c.is_function() || c.is_native_function()) {
                let mut items: Vec<Value> = unsafe {
                    if let GcData::Array(ref arr) = (*ptr).data {
                        arr.clone()
                    } else {
                        Vec::new()
                    }
                };
                let len = items.len();
                for i in 0..len {
                    for j in 0..len.saturating_sub(1 + i) {
                        let cmp_args = [items[j].0, items[j + 1].0];
                        let cmp_res = with_value_roots(&items, || {
                            Value(er_aot_call_value(cb.0, cmp_args.as_ptr(), 2))
                        });
                        if er_aot_has_exc() != 0 {
                            return Value::null();
                        }
                        if cmp_res.is_number() && cmp_res.as_number() > 0.0 {
                            items.swap(j, j + 1);
                        }
                    }
                }
                unsafe {
                    if let GcData::Array(ref mut arr) = (*ptr).data {
                        *arr = items;
                    }
                }
            } else {
                unsafe {
                    if let GcData::Array(ref mut arr) = (*ptr).data {
                        arr.sort_by(|a, b| {
                            if a.is_number() && b.is_number() {
                                a.as_number()
                                    .partial_cmp(&b.as_number())
                                    .unwrap_or(std::cmp::Ordering::Equal)
                            } else {
                                a.to_string().cmp(&b.to_string())
                            }
                        });
                    }
                }
            }
            receiver
        }
        ArrayFlat => {
            let depth = args
                .first()
                .map(|v| if v.is_number() { (v.as_number() as usize).max(0) } else { 1 })
                .unwrap_or(1);
            fn flatten_into(val: Value, depth: usize, out: &mut Vec<Value>) {
                if depth > 0 && val.is_array() {
                    unsafe {
                        if let GcData::Array(ref sub) = (*val.as_gc_ptr()).data {
                            for &item in sub {
                                flatten_into(item, depth - 1, out);
                            }
                            return;
                        }
                    }
                }
                out.push(val);
            }
            let items: Vec<Value> = unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    arr.clone()
                } else {
                    Vec::new()
                }
            };
            let mut out = get_pooled_vec(items.len());
            for item in items {
                flatten_into(item, depth, &mut out);
            }
            Value::array(gc_allocate(GcData::Array(out)))
        }
        ArrayFill => {
            let fill_val = args.first().copied().unwrap_or_else(Value::null);
            unsafe {
                if let GcData::Array(ref mut arr) = (*ptr).data {
                    let len = arr.len() as isize;
                    let start = slice_bound(args.get(1).copied(), len, 0);
                    let end = slice_bound(args.get(2).copied(), len, len);
                    for slot in arr.iter_mut().take(end).skip(start) {
                        *slot = fill_val;
                    }
                    gc_write_barrier(ptr, &fill_val);
                }
            }
            receiver
        }
        ArrayMap | ArrayFilter | ArrayReduce | ArrayForEach | ArrayFind | ArrayFindIndex
        | ArraySome | ArrayEvery | ArrayFlatMap => {
            let cb = args.first().copied().unwrap_or_else(Value::null);
            if !cb.is_function() && !cb.is_native_function() {
                er_aot_throw(alloc_aot_string("Array callback must be a function").0);
                return Value::null();
            }
            let items: Vec<Value> = unsafe {
                if let GcData::Array(ref arr) = (*ptr).data {
                    arr.clone()
                } else {
                    Vec::new()
                }
            };
            with_value_roots(&items, || match method {
                ArrayMap => {
                    let mut out = Vec::with_capacity(items.len());
                    for (i, &item) in items.iter().enumerate() {
                        let cb_args = [item.0, Value::number(i as f64).0, receiver.0];
                        let mapped = with_value_roots(&out, || {
                            Value(er_aot_call_value(cb.0, cb_args.as_ptr(), cb_args.len()))
                        });
                        if er_aot_has_exc() != 0 {
                            return Value::null();
                        }
                        out.push(mapped);
                    }
                    Value::array(gc_alloc_array(&out))
                }
                ArrayFilter => {
                    let mut out = Vec::new();
                    for (i, &item) in items.iter().enumerate() {
                        let cb_args = [item.0, Value::number(i as f64).0, receiver.0];
                        let keep = with_value_roots(&out, || {
                            er_aot_call_value(cb.0, cb_args.as_ptr(), cb_args.len())
                        });
                        if er_aot_has_exc() != 0 {
                            return Value::null();
                        }
                        if er_aot_is_truthy(keep) != 0 {
                            out.push(item);
                        }
                    }
                    Value::array(gc_alloc_array(&out))
                }
                ArrayReduce => {
                    if items.is_empty() && args.len() < 2 {
                        er_aot_throw(
                            alloc_aot_string("Reduce of empty array with no initial value").0,
                        );
                        return Value::null();
                    }
                    let mut acc = if args.len() >= 2 { args[1] } else { items[0] };
                    let start = if args.len() >= 2 { 0 } else { 1 };
                    for (i, &item) in items.iter().enumerate().skip(start) {
                        let cb_args = [acc.0, item.0, Value::number(i as f64).0, receiver.0];
                        acc = with_aot_roots(&[acc.0], || {
                            Value(er_aot_call_value(cb.0, cb_args.as_ptr(), cb_args.len()))
                        });
                        if er_aot_has_exc() != 0 {
                            return Value::null();
                        }
                    }
                    acc
                }
                ArrayForEach => {
                    for (i, &item) in items.iter().enumerate() {
                        let cb_args = [item.0, Value::number(i as f64).0, receiver.0];
                        er_aot_call_value(cb.0, cb_args.as_ptr(), cb_args.len());
                        if er_aot_has_exc() != 0 {
                            return Value::null();
                        }
                    }
                    Value::null()
                }
                ArrayFind | ArrayFindIndex | ArraySome | ArrayEvery => {
                    for (i, &item) in items.iter().enumerate() {
                        let cb_args = [item.0, Value::number(i as f64).0, receiver.0];
                        let res = er_aot_call_value(cb.0, cb_args.as_ptr(), cb_args.len());
                        if er_aot_has_exc() != 0 {
                            return Value::null();
                        }
                        let matched = er_aot_is_truthy(res) != 0;
                        match method {
                            ArrayFind if matched => return item,
                            ArrayFindIndex if matched => return Value::number(i as f64),
                            ArraySome if matched => return Value::boolean(true),
                            ArrayEvery if !matched => return Value::boolean(false),
                            _ => {}
                        }
                    }
                    match method {
                        ArrayFind => Value::null(),
                        ArrayFindIndex => Value::number(-1.0),
                        ArraySome => Value::boolean(false),
                        ArrayEvery => Value::boolean(true),
                        _ => Value::null(),
                    }
                }
                ArrayFlatMap => {
                    let mut mapped = Vec::with_capacity(items.len());
                    for (i, &item) in items.iter().enumerate() {
                        let cb_args = [item.0, Value::number(i as f64).0, receiver.0];
                        let res = with_value_roots(&mapped, || {
                            Value(er_aot_call_value(cb.0, cb_args.as_ptr(), cb_args.len()))
                        });
                        if er_aot_has_exc() != 0 {
                            return Value::null();
                        }
                        mapped.push(res);
                    }
                    let mut out = get_pooled_vec(mapped.len());
                    out.clear();
                    for val in mapped {
                        if val.is_array() {
                            unsafe {
                                if let GcData::Array(ref sub) = (*val.as_gc_ptr()).data {
                                    out.extend_from_slice(sub);
                                    continue;
                                }
                            }
                        }
                        out.push(val);
                    }
                    Value::array(gc_allocate(GcData::Array(out)))
                }
                _ => Value::null(),
            })
        }
        _ => Value::null(),
    }
}

#[inline]
fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn build_pad_prefix(pad_str: &str, needed_chars: usize) -> String {
    let mut pad = String::new();
    while pad.chars().count() < needed_chars {
        pad.push_str(pad_str);
    }
    pad.chars().take(needed_chars).collect()
}

fn execute_string_builtin(receiver: Value, method: BuiltinMethodId, args: &[Value]) -> Value {
    use BuiltinMethodId::*;
    let s = receiver.as_str().unwrap_or("");
    let arg_str = |idx: usize| args.get(idx).and_then(|v| v.as_str()).unwrap_or("");
    let arg_usize = |idx: usize, default: usize| -> usize {
        args.get(idx)
            .map(|v| {
                if v.is_number() {
                    (v.as_number() as isize).max(0) as usize
                } else {
                    default
                }
            })
            .unwrap_or(default)
    };

    match method {
        StringToUpperCase => alloc_aot_string(&s.to_uppercase()),
        StringToLowerCase => alloc_aot_string(&s.to_lowercase()),
        StringTrim => alloc_aot_string(s.trim()),
        StringTrimStart => alloc_aot_string(s.trim_start()),
        StringTrimEnd => alloc_aot_string(s.trim_end()),
        StringSplit => {
            if args.is_empty() {
                return Value::array(gc_alloc_array(&[receiver]));
            }
            let sep = arg_str(0);
            let limit = args.get(1).and_then(|v| {
                if v.is_number() {
                    Some((v.as_number() as isize).max(0) as usize)
                } else {
                    None
                }
            });
            let mut parts = Vec::new();
            if sep.is_empty() {
                let mut buf = [0u8; 4];
                for ch in s.chars() {
                    if limit.is_some_and(|l| parts.len() >= l) {
                        break;
                    }
                    let ch_s = ch.encode_utf8(&mut buf);
                    parts.push(alloc_aot_string(ch_s));
                }
            } else {
                for part in s.split(sep) {
                    if limit.is_some_and(|l| parts.len() >= l) {
                        break;
                    }
                    parts.push(alloc_aot_string(part));
                }
            }
            Value::array(gc_alloc_array(&parts))
        }
        StringSlice => {
            let chars: Vec<char> = s.chars().collect();
            let len = chars.len() as isize;
            let start = slice_bound(args.first().copied(), len, 0);
            let end = slice_bound(args.get(1).copied(), len, len);
            if start >= end {
                alloc_aot_string("")
            } else {
                let sub: String = chars[start..end].iter().collect();
                alloc_aot_string(&sub)
            }
        }
        StringSubstring => {
            let chars: Vec<char> = s.chars().collect();
            let mut start = arg_usize(0, 0).min(chars.len());
            let mut end = arg_usize(1, chars.len()).min(chars.len());
            if start > end {
                std::mem::swap(&mut start, &mut end);
            }
            let sub: String = chars[start..end].iter().collect();
            alloc_aot_string(&sub)
        }
        StringIndexOf => {
            let search = arg_str(0);
            let from_idx = clamp_char_boundary(s, arg_usize(1, 0));
            let pos = s[from_idx..]
                .find(search)
                .map(|p| (from_idx + p) as f64)
                .unwrap_or(-1.0);
            Value::number(pos)
        }
        StringLastIndexOf => {
            let search = arg_str(0);
            let from_idx = args
                .get(1)
                .map(|v| if v.is_number() { (v.as_number() as isize).max(0) as usize } else { s.len() })
                .unwrap_or(s.len());
            let slice = if from_idx < s.len() {
                let mut end = from_idx + 1;
                while end < s.len() && !s.is_char_boundary(end) {
                    end += 1;
                }
                &s[..end]
            } else {
                s
            };
            let pos = slice.rfind(search).map(|p| p as f64).unwrap_or(-1.0);
            Value::number(pos)
        }
        StringIncludes => {
            let from_idx = clamp_char_boundary(s, arg_usize(1, 0));
            Value::boolean(s[from_idx..].contains(arg_str(0)))
        }
        StringStartsWith => {
            let from_idx = clamp_char_boundary(s, arg_usize(1, 0));
            Value::boolean(s[from_idx..].starts_with(arg_str(0)))
        }
        StringEndsWith => {
            let end_idx = clamp_char_boundary(s, arg_usize(1, s.len()));
            Value::boolean(s[..end_idx].ends_with(arg_str(0)))
        }
        StringReplace => alloc_aot_string(&s.replacen(arg_str(0), arg_str(1), 1)),
        StringReplaceAll => alloc_aot_string(&s.replace(arg_str(0), arg_str(1))),
        StringCharAt => {
            let idx = arg_usize(0, 0);
            let mut buf = [0u8; 4];
            if let Some(ch) = s.chars().nth(idx) {
                alloc_aot_string(ch.encode_utf8(&mut buf))
            } else {
                alloc_aot_string("")
            }
        }
        StringCharCodeAt => {
            let idx = arg_usize(0, 0);
            match s.chars().nth(idx) {
                Some(ch) => Value::number(ch as u32 as f64),
                None => Value::null(),
            }
        }
        StringRepeat => {
            let count = arg_usize(0, 0);
            alloc_aot_string(&s.repeat(count))
        }
        StringPadStart | StringPadEnd => {
            let target_len = arg_usize(0, 0);
            let pad_str = args.get(1).and_then(|v| v.as_str()).unwrap_or(" ");
            let curr_len = s.chars().count();
            if curr_len >= target_len || pad_str.is_empty() {
                return receiver;
            }
            let pad = build_pad_prefix(pad_str, target_len - curr_len);
            let res = if matches!(method, StringPadStart) {
                format!("{}{}", pad, s)
            } else {
                format!("{}{}", s, pad)
            };
            alloc_aot_string(&res)
        }
        StringConcat => {
            let mut out = String::from(s);
            for arg in args {
                if let Some(part) = arg.as_str() {
                    out.push_str(part);
                } else {
                    out.push_str(&arg.to_string());
                }
            }
            alloc_aot_string(&out)
        }
        _ => Value::null(),
    }
}

trait IntoValue {
    fn into_value(self) -> Value;
}

impl IntoValue for u64 {
    #[inline(always)]
    fn into_value(self) -> Value {
        Value(self)
    }
}

/// Calls a boxed AOT callee (`TAG_METHOD_PUSH`, `TAG_METHOD_POP`, `GcData::BuiltinMethod`,
/// `GcData::NativeClosure`, `GcData::BoundMethod`, `GcData::StructConstructor`).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_call_value(callee: u64, args_ptr: *const u64, arg_count: usize) -> u64 {
    let vc = Value(callee);
    let raw_args: &[u64] = if !args_ptr.is_null() && arg_count > 0 {
        unsafe { std::slice::from_raw_parts(args_ptr, arg_count) }
    } else {
        &[]
    };

    let mut stack_roots = [callee; 8];
    let mut heap_roots = Vec::new();
    let root_slice: &[u64] = if raw_args.len() < stack_roots.len() {
        stack_roots[1..1 + raw_args.len()].copy_from_slice(raw_args);
        &stack_roots[..1 + raw_args.len()]
    } else {
        heap_roots.reserve(1 + raw_args.len());
        heap_roots.push(callee);
        heap_roots.extend_from_slice(raw_args);
        &heap_roots
    };
    with_aot_roots(root_slice, || {
        let mut args = Vec::with_capacity(raw_args.len());
        for &raw in raw_args {
            args.push(Value(raw));
        }

        if vc.is_array_method_push() {
            let ptr = vc.as_gc_ptr();
            let arr_val = Value::array(ptr);
            return execute_array_builtin(arr_val, BuiltinMethodId::ArrayPush, &args).0;
        }

        if vc.is_array_method_pop() {
            let ptr = vc.as_gc_ptr();
            return er_aot_array_pop(Value::array(ptr).0);
        }

        if vc.is_native_function() {
            let func = vc.as_native_fn();
            return func(args).0;
        }

        if vc.is_method_resolve() {
            let promise_ptr = vc.as_gc_ptr();
            let resolved_val = args.first().copied().unwrap_or_else(Value::null);
            if !promise_ptr.is_null() {
                unsafe {
                    if let GcData::Promise(ref mut prom) = (*promise_ptr).data {
                        prom.state = crate::gc::PromiseState::Fulfilled(resolved_val);
                        crate::gc::gc_write_barrier(promise_ptr, &resolved_val);
                    }
                }
            }
            return Value::null().0;
        }

        if let Some(res) = aot_call_object_or_closure(vc, raw_args, &args) {
            return res;
        }

        if vc.is_function() {
            let ptr = vc.as_gc_ptr();
            if !ptr.is_null() {
                unsafe {
                    if let GcData::BuiltinMethod(ref bm) = (*ptr).data {
                        if is_string_builtin(bm.method) {
                            return execute_string_builtin(bm.receiver, bm.method, &args).0;
                        }
                        if matches!(
                            bm.method,
                            BuiltinMethodId::ObjectKeys
                                | BuiltinMethodId::ObjectValues
                                | BuiltinMethodId::ObjectEntries
                                | BuiltinMethodId::ObjectHasOwnProperty
                        ) {
                            return execute_object_builtin(bm.receiver, bm.method, &args).0;
                        }
                        if matches!(
                            bm.method,
                            BuiltinMethodId::FileExists
                                | BuiltinMethodId::FileText
                                | BuiltinMethodId::FileJson
                        ) {
                            let Some(fname) = crate::stdlib::file::extract_file_name(bm.receiver) else {
                                return Value::null().0;
                            };
                            let arg = [alloc_aot_string(&fname)];
                            let res = match bm.method {
                                BuiltinMethodId::FileExists => crate::stdlib::file::native_eronom_file_exists_sync(arg.to_vec()),
                                BuiltinMethodId::FileText => crate::stdlib::file::native_eronom_file_text_sync(arg.to_vec()),
                                _ => crate::stdlib::file::native_eronom_file_json_sync(arg.to_vec()),
                            };
                            return res.0;
                        }
                        if matches!(
                            bm.method,
                            BuiltinMethodId::ResponseText | BuiltinMethodId::ResponseJson
                        ) {
                            let body_val = aot_get_object_prop(bm.receiver, "_body");
                            if bm.method == BuiltinMethodId::ResponseText {
                                return body_val.0;
                            }
                            let parsed = body_val
                                .as_str()
                                .and_then(|s| crate::json::json_parse(s))
                                .unwrap_or_else(Value::null);
                            return parsed.0;
                        }
                        return execute_array_builtin(bm.receiver, bm.method, &args).0;
                    }
                }
            }
        }

        Value::null().0
    })
}
