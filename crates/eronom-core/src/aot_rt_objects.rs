//! C-ABI object, struct, bound-method, and closure runtime helpers for standalone AOT executables.

use fnv::FnvHashMap;

use crate::alloc::construct_struct_from_args;
use crate::aot_rt::{
    alloc_aot_string, bytes_to_str, er_aot_set_global, er_aot_throw, find_aot_struct_by_name,
    find_matching_aot_struct, register_aot_struct_shape,
};
use crate::gc::{
    BuiltinMethodId, GcBoundMethod, GcData, GcNativeClosure, GcObject, GcStruct, GcUpvalue,
    ShapePtr, StructDescriptor, StructFields, UpvalueLocation, gc_alloc_array,
    gc_alloc_builtin_method, gc_allocate, gc_write_barrier, get_pooled_map,
};
use crate::shape::{alloc_shape_descriptor, get_or_create_anonymous_shape, transition_shape_add_property};
use crate::value::{MapKey, Value};

pub type AotThunkFn = extern "C" fn(*mut GcObject, *const u64, usize) -> u64;

struct PendingStructDef {
    name: String,
    fields: FnvHashMap<MapKey, usize>,
    methods: FnvHashMap<MapKey, Value>,
}

/// Allocates a GC-managed `GcData::NativeClosure` holding compiled function/thunk pointers and optional upvalues.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_make_closure_raw(
    fn_ptr: *const (),
    thunk_ptr: *const (),
    arity: usize,
    upvals_ptr: *const *mut GcObject,
    upval_count: usize,
) -> u64 {
    let upvalues = if !upvals_ptr.is_null() && upval_count > 0 {
        unsafe { std::slice::from_raw_parts(upvals_ptr, upval_count) }.to_vec()
    } else {
        Vec::new()
    };
    let ptr = gc_allocate(GcData::NativeClosure(GcNativeClosure {
        fn_ptr: fn_ptr.cast(),
        thunk_ptr: thunk_ptr.cast(),
        arity,
        upvalues,
    }));
    Value::function(ptr).0
}

/// Allocates a GC-managed `GcData::Upvalue` cell initialized to a closed `Value`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_alloc_upvalue(initial: u64) -> *mut GcObject {
    gc_allocate(GcData::Upvalue(GcUpvalue {
        location: UpvalueLocation::Closed(Value(initial)),
    }))
}

/// Reads the current closed `Value` from a `GcData::Upvalue` cell.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_get_upvalue_cell(cell: *mut GcObject) -> u64 {
    if cell.is_null() {
        return Value::null().0;
    }
    unsafe {
        if let GcData::Upvalue(ref uv) = (*cell).data {
            if let UpvalueLocation::Closed(v) = uv.location {
                return v.0;
            }
        }
    }
    Value::null().0
}

/// Updates a `GcData::Upvalue` cell with a new closed `Value` and invokes the GC write barrier.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_set_upvalue_cell(cell: *mut GcObject, val: u64) {
    if cell.is_null() {
        return;
    }
    let v = Value(val);
    unsafe {
        if let GcData::Upvalue(ref mut uv) = (*cell).data {
            uv.location = UpvalueLocation::Closed(v);
            gc_write_barrier(cell, &v);
        }
    }
}

/// Fetches upvalue cell `idx` from a `GcData::NativeClosure` object.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_closure_get_upvalue(
    closure_obj: *mut GcObject,
    idx: usize,
) -> *mut GcObject {
    if closure_obj.is_null() {
        return std::ptr::null_mut();
    }
    unsafe {
        if let GcData::NativeClosure(ref nc) = (*closure_obj).data {
            return nc.upvalues.get(idx).copied().unwrap_or(std::ptr::null_mut());
        }
    }
    std::ptr::null_mut()
}

/// Begins incremental registration of a struct definition in the AOT runtime.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_struct_begin(
    name_ptr: *const u8,
    name_len: usize,
    field_count: usize,
    method_count: usize,
) -> *mut () {
    let name = unsafe { bytes_to_str(name_ptr, name_len) }.to_string();
    let mut fields = FnvHashMap::default();
    fields.reserve(field_count);
    let mut methods = FnvHashMap::default();
    methods.reserve(method_count);
    let boxed = Box::new(PendingStructDef {
        name,
        fields,
        methods,
    });
    Box::into_raw(boxed) as *mut ()
}

/// Appends the next named field to an in-progress struct registration.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_struct_add_field(
    handle: *mut (),
    field_ptr: *const u8,
    field_len: usize,
) {
    if handle.is_null() {
        return;
    }
    let def = unsafe { &mut *(handle as *mut PendingStructDef) };
    let fname = unsafe { bytes_to_str(field_ptr, field_len) };
    let idx = def.fields.len();
    def.fields.insert(MapKey(alloc_aot_string(fname)), idx);
}

/// Registers a compiled struct method closure on an in-progress struct registration.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_struct_add_method(
    handle: *mut (),
    name_ptr: *const u8,
    name_len: usize,
    fn_ptr: *const (),
    thunk_ptr: *const (),
    arity: usize,
) {
    if handle.is_null() {
        return;
    }
    let def = unsafe { &mut *(handle as *mut PendingStructDef) };
    let mname = unsafe { bytes_to_str(name_ptr, name_len) };
    let closure_val = er_aot_make_closure_raw(fn_ptr, thunk_ptr, arity, std::ptr::null(), 0);
    def.methods
        .insert(MapKey(alloc_aot_string(mname)), Value(closure_val));
}

/// Finalizes a struct registration, records its `ShapePtr`, binds its global constructor,
/// and returns the raw `ShapePtr` address for inline AOT shape caching.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_struct_finish(handle: *mut ()) -> u64 {
    if handle.is_null() {
        return 0;
    }
    let def = unsafe { Box::from_raw(handle as *mut PendingStructDef) };
    let descriptor: ShapePtr = alloc_shape_descriptor(StructDescriptor::new(
        &def.name,
        def.fields,
        def.methods,
    ));
    register_aot_struct_shape(&def.name, descriptor);
    let ctor_ptr = gc_allocate(GcData::StructConstructor(descriptor));
    let ctor_val = Value::object(ctor_ptr).0;
    er_aot_set_global(def.name.as_ptr(), def.name.len(), ctor_val);
    descriptor.0 as u64
}

/// Allocates a GC-managed `GcData::Struct` using a cached `ShapePtr` slot or registered struct name.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_alloc_struct(
    shape_cache: *mut u64,
    name_ptr: *const u8,
    name_len: usize,
    field_count: usize,
) -> u64 {
    let cached_raw = if !shape_cache.is_null() {
        unsafe { *shape_cache }
    } else {
        0
    };
    let descriptor = if cached_raw != 0 {
        ShapePtr(cached_raw as *const StructDescriptor)
    } else {
        let name = unsafe { bytes_to_str(name_ptr, name_len) };
        if let Some(found) = find_aot_struct_by_name(name) {
            if !shape_cache.is_null() {
                unsafe {
                    *shape_cache = found.0 as u64;
                }
            }
            found
        } else {
            alloc_shape_descriptor(StructDescriptor::new(
                "Anonymous",
                FnvHashMap::default(),
                FnvHashMap::default(),
            ))
        }
    };
    let count = field_count.max(descriptor.field_indices.len());
    let fields = StructFields::with_len_null(count);
    let ptr = gc_allocate(GcData::Struct(GcStruct { descriptor, fields }));
    Value::object(ptr).0
}

/// Invokes the GC write barrier after directly mutating a field on a GC-managed object.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_gc_write_barrier(parent_raw: u64, child_raw: u64) {
    let parent_val = Value(parent_raw);
    if parent_val.is_object() {
        let ptr = parent_val.as_gc_ptr();
        let child = Value(child_raw);
        gc_write_barrier(ptr, &child);
    }
}

/// Allocates a GC-managed object or shape-backed struct from `pair_count` key-value pairs.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_make_object(kv_ptr: *const u64, pair_count: usize) -> u64 {
    if pair_count == 0 || kv_ptr.is_null() {
        let map = get_pooled_map(0);
        let ptr = gc_allocate(GcData::Object(map));
        return Value::object(ptr).0;
    }

    let raw = unsafe { std::slice::from_raw_parts(kv_ptr, pair_count * 2) };
    let mut keys = Vec::with_capacity(pair_count);
    let mut values = Vec::with_capacity(pair_count);
    for i in 0..pair_count {
        let k = Value(raw[i * 2]);
        let v = Value(raw[i * 2 + 1]);
        if !k.is_string() {
            er_aot_throw(alloc_aot_string("Object key must be string").0);
            return Value::null().0;
        }
        keys.push(k);
        values.push(v);
    }

    let (descriptor, offsets) = if let Some(matched) = find_matching_aot_struct(&keys) {
        matched
    } else {
        get_or_create_anonymous_shape(&keys)
    };

    let mut fields = StructFields::with_len_null(pair_count);
    for i in 0..pair_count {
        fields[offsets[i]] = values[i];
    }
    let ptr = gc_allocate(GcData::Struct(GcStruct { descriptor, fields }));
    Value::object(ptr).0
}

pub(crate) fn object_method_from_name(name: &str) -> Option<BuiltinMethodId> {
    use BuiltinMethodId::*;
    match name {
        "keys" => Some(ObjectKeys),
        "values" => Some(ObjectValues),
        "entries" => Some(ObjectEntries),
        "hasOwnProperty" | "has" => Some(ObjectHasOwnProperty),
        _ => None,
    }
}

pub(crate) fn aot_get_object_prop(obj_val: Value, key_str: &str) -> Value {
    let ptr = obj_val.as_gc_ptr();
    if ptr.is_null() {
        return Value::null();
    }
    let key_val = alloc_aot_string(key_str);
    unsafe {
        match &(*ptr).data {
            GcData::Object(map) => {
                if let Some(&val) = map.get(&MapKey(key_val)) {
                    val
                } else if matches!(key_str, "exists" | "text" | "json")
                    && map
                        .get(&MapKey(alloc_aot_string("_isFile")))
                        .is_some_and(|v| v.as_boolean())
                {
                    let m = match key_str {
                        "exists" => BuiltinMethodId::FileExists,
                        "text" => BuiltinMethodId::FileText,
                        _ => BuiltinMethodId::FileJson,
                    };
                    Value::function(gc_alloc_builtin_method(obj_val, m))
                } else if matches!(key_str, "text" | "json")
                    && map.contains_key(&MapKey(alloc_aot_string("_body")))
                    && !map.contains_key(&MapKey(alloc_aot_string("req")))
                {
                    let m = if key_str == "json" {
                        BuiltinMethodId::ResponseJson
                    } else {
                        BuiltinMethodId::ResponseText
                    };
                    Value::function(gc_alloc_builtin_method(obj_val, m))
                } else if let Some(m) = object_method_from_name(key_str) {
                    Value::function(gc_alloc_builtin_method(obj_val, m))
                } else {
                    Value::null()
                }
            }
            GcData::Struct(s) => {
                if let Some(val) = s.get_field(key_val) {
                    val
                } else if let Some(&method_val) = s.descriptor.methods.get(&MapKey(key_val)) {
                    let bm_ptr = gc_allocate(GcData::BoundMethod(GcBoundMethod {
                        receiver: obj_val,
                        function: method_val.as_gc_ptr(),
                    }));
                    Value::function(bm_ptr)
                } else if matches!(key_str, "exists" | "text" | "json")
                    && s.descriptor.name.as_ref() == "File"
                {
                    let m = match key_str {
                        "exists" => BuiltinMethodId::FileExists,
                        "text" => BuiltinMethodId::FileText,
                        _ => BuiltinMethodId::FileJson,
                    };
                    Value::function(gc_alloc_builtin_method(obj_val, m))
                } else if matches!(key_str, "text" | "json")
                    && s.get_field_by_name("_body").is_some()
                    && s.get_field_by_name("req").is_none()
                {
                    let m = if key_str == "json" {
                        BuiltinMethodId::ResponseJson
                    } else {
                        BuiltinMethodId::ResponseText
                    };
                    Value::function(gc_alloc_builtin_method(obj_val, m))
                } else if let Some(m) = object_method_from_name(key_str) {
                    Value::function(gc_alloc_builtin_method(obj_val, m))
                } else {
                    Value::null()
                }
            }
            _ => Value::null(),
        }
    }
}

pub(crate) fn aot_set_object_prop(obj_val: Value, key_val: Value, val: Value) {
    let ptr = obj_val.as_gc_ptr();
    if ptr.is_null() {
        return;
    }
    unsafe {
        match &mut (*ptr).data {
            GcData::Object(map) => {
                map.insert(MapKey(key_val), val);
                gc_write_barrier(ptr, &val);
            }
            GcData::Struct(s) => {
                if s.set_field(key_val, val) {
                    gc_write_barrier(ptr, &val);
                } else if s.descriptor.name.as_ref() == "Anonymous" {
                    let new_desc = transition_shape_add_property(s.descriptor, key_val);
                    s.descriptor = new_desc;
                    s.fields.push(val);
                    gc_write_barrier(ptr, &val);
                } else {
                    let name = key_val.as_str().unwrap_or("");
                    er_aot_throw(alloc_aot_string(&format!("Struct has no field '{}'", name)).0);
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn execute_object_builtin(
    receiver: Value,
    method: BuiltinMethodId,
    args: &[Value],
) -> Value {
    use BuiltinMethodId::*;
    let ptr = receiver.as_gc_ptr();
    match method {
        ObjectKeys => {
            let mut keys = Vec::new();
            if receiver.is_object() && !ptr.is_null() {
                unsafe {
                    match &(*ptr).data {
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
            }
            Value::array(gc_alloc_array(&keys))
        }
        ObjectValues => {
            let mut vals = Vec::new();
            if receiver.is_object() && !ptr.is_null() {
                unsafe {
                    match &(*ptr).data {
                        GcData::Object(map) => {
                            for &v in map.values() {
                                vals.push(v);
                            }
                        }
                        GcData::Struct(s) => {
                            vals.extend_from_slice(&s.fields);
                        }
                        _ => {}
                    }
                }
            }
            Value::array(gc_alloc_array(&vals))
        }
        ObjectEntries => {
            let mut entries = Vec::new();
            if receiver.is_object() && !ptr.is_null() {
                unsafe {
                    match &(*ptr).data {
                        GcData::Object(map) => {
                            for (k, &v) in map {
                                let pair = gc_alloc_array(&[k.0, v]);
                                entries.push(Value::array(pair));
                            }
                        }
                        GcData::Struct(s) => {
                            for (k, &idx) in &s.descriptor.field_indices {
                                let v = s.fields.get(idx).copied().unwrap_or_else(Value::null);
                                let pair = gc_alloc_array(&[k.0, v]);
                                entries.push(Value::array(pair));
                            }
                        }
                        _ => {}
                    }
                }
            }
            Value::array(gc_alloc_array(&entries))
        }
        ObjectHasOwnProperty => {
            let key = args.first().copied().unwrap_or_else(Value::null);
            let has = if receiver.is_object() && !ptr.is_null() {
                unsafe {
                    match &(*ptr).data {
                        GcData::Object(map) => map.contains_key(&MapKey(key)),
                        GcData::Struct(s) => s.descriptor.field_indices.contains_key(&MapKey(key)),
                        _ => false,
                    }
                }
            } else {
                false
            };
            Value::boolean(has)
        }
        _ => Value::null(),
    }
}

pub(crate) fn call_native_closure_ptr(
    fn_obj: *mut GcObject,
    raw_args: &[u64],
) -> Option<u64> {
    if fn_obj.is_null() {
        return None;
    }
    unsafe {
        if let GcData::NativeClosure(ref nc) = (*fn_obj).data {
            if !nc.thunk_ptr.is_null() {
                let thunk: AotThunkFn = std::mem::transmute(nc.thunk_ptr);
                return Some(thunk(fn_obj, raw_args.as_ptr(), raw_args.len()));
            }
        }
    }
    None
}

pub(crate) fn aot_call_object_or_closure(
    callee: Value,
    raw_args: &[u64],
    args: &[Value],
) -> Option<u64> {
    let ptr = callee.as_gc_ptr();
    if ptr.is_null() {
        return None;
    }
    if callee.is_object() {
        unsafe {
            if let GcData::StructConstructor(desc) = &(*ptr).data {
                match construct_struct_from_args(*desc, args.to_vec()) {
                    Ok(res) => return Some(res.0),
                    Err(msg) => {
                        er_aot_throw(alloc_aot_string(&msg).0);
                        return Some(Value::null().0);
                    }
                }
            }
        }
    }
    if callee.is_function() {
        unsafe {
            match &(*ptr).data {
                GcData::NativeClosure(_) => {
                    return call_native_closure_ptr(ptr, raw_args);
                }
                GcData::BoundMethod(bm) => {
                    let mut full_args = Vec::with_capacity(1 + raw_args.len());
                    full_args.push(bm.receiver.0);
                    full_args.extend_from_slice(raw_args);
                    return call_native_closure_ptr(bm.function, &full_args);
                }
                _ => {}
            }
        }
    }
    None
}
