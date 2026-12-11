use crate::aot_rt::find_aot_struct_by_name;
use crate::gc::{
    GcData, GcStruct, ShapePtr, StructFields, gc_allocate, get_or_create_string, get_pooled_map,
};
use crate::json::json_parse;
use crate::value::{MapKey, Value};

/// Maps a file path extension to Eronom's standard MIME type string.
pub fn mime_type_for_path(path: &str) -> &'static str {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    match ext.as_str() {
        "json" => "application/json;charset=utf-8",
        "html" | "htm" => "text/html;charset=utf-8",
        "js" | "mjs" => "text/javascript;charset=utf-8",
        "css" => "text/css;charset=utf-8",
        "txt" => "text/plain;charset=utf-8",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        _ => "text/plain;charset=utf-8",
    }
}

pub fn write_file_helper(path: &str, data: &str, is_src_file: bool) -> Result<usize, String> {
    if is_src_file {
        std::fs::copy(data, path)
            .map(|bytes| bytes as usize)
            .map_err(|e| e.to_string())
    } else {
        std::fs::write(path, data)
            .map(|_| data.len())
            .map_err(|e| e.to_string())
    }
}

pub fn native_eronom_is_file(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::boolean(false);
    }
    let val = args[0];
    if val.is_object() {
        let ptr = val.as_gc_ptr();
        unsafe {
            match &(*ptr).data {
                GcData::Struct(s) => {
                    return Value::boolean(s.descriptor.name.as_ref() == "File");
                }
                GcData::Object(map) => {
                    let is_file_key = get_or_create_string("_isFile");
                    if let Some(is_file_val) = map.get(&MapKey(Value::string(is_file_key))) {
                        return Value::boolean(is_file_val.as_boolean());
                    }
                }
                _ => {}
            }
        }
    }
    Value::boolean(false)
}

pub fn native_eronom_get_mime_type(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let Some(path) = args[0].as_str() else {
        return Value::null();
    };
    let mime = mime_type_for_path(path);
    let ptr = get_or_create_string(mime);
    Value::string(ptr)
}

pub fn native_eronom_get_file_size(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::number(0.0);
    }
    let Some(path) = args[0].as_str() else {
        return Value::number(0.0);
    };
    let size = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    Value::number(size as f64)
}

/// Synchronously checks whether a file exists (`Eronom_nativeFileExists`).
pub fn native_eronom_file_exists_sync(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::boolean(false);
    }
    let Some(path_str) = args[0].as_str() else {
        return Value::boolean(false);
    };
    Value::boolean(std::path::Path::new(path_str).exists())
}

/// Synchronously reads a UTF-8 file's text contents (`Eronom_nativeFileText`).
pub fn native_eronom_file_text_sync(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let Some(path_str) = args[0].as_str() else {
        return Value::null();
    };
    let content = std::fs::read_to_string(path_str).unwrap_or_default();
    let ptr = get_or_create_string(&content);
    Value::string(ptr)
}

/// Synchronously reads and parses a JSON file (`Eronom_nativeFileJson`).
pub fn native_eronom_file_json_sync(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let Some(path_str) = args[0].as_str() else {
        return Value::null();
    };
    let content = std::fs::read_to_string(path_str).unwrap_or_default();
    json_parse(&content).unwrap_or(Value::null())
}

/// Synchronously writes a string or copies from a source file path (`Eronom_nativeWriteFile`).
pub fn native_eronom_write_file_sync(args: Vec<Value>) -> Value {
    if args.len() < 3 {
        return Value::number(0.0);
    }
    let Some(path_str) = args[0].as_str() else {
        return Value::number(0.0);
    };
    let Some(data_str) = args[1].as_str() else {
        return Value::number(0.0);
    };
    let is_src_file = args[2].as_boolean();
    let res = write_file_helper(path_str, data_str, is_src_file);
    Value::number(res.unwrap_or(0) as f64)
}

/// Constructs either an instance of `struct File` (if registered) or a compatible `{ name, type, size, _isFile }` object.
pub fn construct_file_object_by_shape(
    file_shape: Option<ShapePtr>,
    name: &str,
    type_str: &str,
    size: usize,
) -> Value {
    let name_val = Value::string(get_or_create_string(name));
    let type_val = Value::string(get_or_create_string(type_str));
    let size_val = Value::number(size as f64);

    if let Some(desc) = file_shape {
        let count = desc.field_indices.len();
        let mut fields = StructFields::with_len_null(count);

        let name_key = get_or_create_string("name");
        let type_key = get_or_create_string("type");
        let size_key = get_or_create_string("size");

        if let Some(&idx) = desc.field_indices.get(&MapKey(Value::string(name_key))) {
            fields[idx] = name_val;
        }
        if let Some(&idx) = desc.field_indices.get(&MapKey(Value::string(type_key))) {
            fields[idx] = type_val;
        }
        if let Some(&idx) = desc.field_indices.get(&MapKey(Value::string(size_key))) {
            fields[idx] = size_val;
        }

        Value::object(gc_allocate(GcData::Struct(GcStruct {
            descriptor: desc,
            fields,
        })))
    } else {
        let mut map = get_pooled_map(4);
        let name_key = get_or_create_string("name");
        let type_key = get_or_create_string("type");
        let size_key = get_or_create_string("size");
        let is_file_key = get_or_create_string("_isFile");

        map.insert(MapKey(Value::string(name_key)), name_val);
        map.insert(MapKey(Value::string(type_key)), type_val);
        map.insert(MapKey(Value::string(size_key)), size_val);
        map.insert(MapKey(Value::string(is_file_key)), Value::boolean(true));

        Value::object(gc_allocate(GcData::Object(map)))
    }
}

/// Extracts the file `name` string from a `File` struct or `_isFile` object.
pub(crate) fn extract_file_name(file_val: Value) -> Option<String> {
    if !file_val.is_object() {
        return None;
    }
    let ptr = file_val.as_gc_ptr();
    if ptr.is_null() {
        return None;
    }
    let name_key = Value::string(get_or_create_string("name"));
    unsafe {
        match &(*ptr).data {
            GcData::Struct(s) => s
                .get_field(name_key)
                .and_then(|v| v.as_str().map(|st| st.to_string())),
            GcData::Object(map) => map
                .get(&MapKey(name_key))
                .and_then(|v| v.as_str().map(|st| st.to_string())),
            _ => None,
        }
    }
}

/// Shared implementation for `write(dest, dataOrFile)` parameterized by the write backend.
pub fn native_write_global_with(
    args: Vec<Value>,
    write_fn: fn(Vec<Value>) -> Value,
) -> Value {
    if args.len() < 2 {
        return Value::number(0.0);
    }
    let path_val = args[0];
    let data_val = args[1];

    if path_val.as_str().is_none() {
        return Value::number(0.0);
    }

    let mut is_src_file = false;
    let mut data_str = String::new();

    if data_val.is_object() {
        let ptr = data_val.as_gc_ptr();
        unsafe {
            match &(*ptr).data {
                GcData::Struct(s) if s.descriptor.name.as_ref() == "File" => {
                    is_src_file = true;
                    let name_key = get_or_create_string("name");
                    if let Some(name_val) = s.get_field(Value::string(name_key)) {
                        if let Some(st) = name_val.as_str() {
                            data_str = st.to_string();
                        }
                    }
                }
                GcData::Object(map) => {
                    let is_file_key = get_or_create_string("_isFile");
                    let is_file_val = map
                        .get(&MapKey(Value::string(is_file_key)))
                        .is_some_and(|v| v.as_boolean());
                    if is_file_val {
                        is_src_file = true;
                        let name_key = get_or_create_string("name");
                        if let Some(name_val) = map.get(&MapKey(Value::string(name_key))) {
                            if let Some(st) = name_val.as_str() {
                                data_str = st.to_string();
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if !is_src_file {
        data_str = match data_val.as_str() {
            Some(s) => s.to_string(),
            None => return Value::number(0.0),
        };
    }

    write_fn(vec![
        path_val,
        Value::string(get_or_create_string(&data_str)),
        Value::boolean(is_src_file),
    ])
}

/// Global `file(path)` implementation for AOT runtimes.
pub fn native_file_global_aot(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let Some(path_str) = args[0].as_str() else {
        return Value::null();
    };
    let mime = mime_type_for_path(path_str);
    let size = std::fs::metadata(path_str).map(|m| m.len()).unwrap_or(0);
    construct_file_object_by_shape(find_aot_struct_by_name("File"), path_str, mime, size as usize)
}

/// Mode-aware file existence check (`Eronom_nativeFileExists`): suspends current fiber when `evented` mode is active.
pub fn native_eronom_file_exists_aot(args: Vec<Value>) -> Value {
    if !crate::aot_rt_async::is_evented_io() {
        return native_eronom_file_exists_sync(args);
    }
    let Some(path_str) = args.first().and_then(|v| v.as_str()).map(|s| s.to_string()) else {
        return Value::boolean(false);
    };
    drop(args);
    crate::aot_rt_async::run_evented_on_worker(move |ptr| {
        let exists = std::path::Path::new(&path_str).exists();
        crate::event_loop::AsyncResult::ResolvePromise(ptr, Value::boolean(exists))
    })
}

/// Mode-aware UTF-8 file read (`Eronom_nativeFileText`): suspends current fiber when `evented` mode is active.
pub fn native_eronom_file_text_aot(args: Vec<Value>) -> Value {
    if !crate::aot_rt_async::is_evented_io() {
        return native_eronom_file_text_sync(args);
    }
    let Some(path_str) = args.first().and_then(|v| v.as_str()).map(|s| s.to_string()) else {
        return Value::null();
    };
    drop(args);
    crate::aot_rt_async::run_evented_on_worker(move |ptr| {
        let content = std::fs::read_to_string(&path_str).map_err(|e| e.to_string());
        crate::event_loop::AsyncResult::ResolveTextPromise(ptr, content)
    })
}

/// Mode-aware JSON file read (`Eronom_nativeFileJson`): suspends current fiber when `evented` mode is active.
pub fn native_eronom_file_json_aot(args: Vec<Value>) -> Value {
    if !crate::aot_rt_async::is_evented_io() {
        return native_eronom_file_json_sync(args);
    }
    let Some(path_str) = args.first().and_then(|v| v.as_str()).map(|s| s.to_string()) else {
        return Value::null();
    };
    drop(args);
    crate::aot_rt_async::run_evented_on_worker(move |ptr| {
        let content = std::fs::read_to_string(&path_str).map_err(|e| e.to_string());
        crate::event_loop::AsyncResult::ResolveJsonPromise(ptr, content)
    })
}

/// Mode-aware file write or copy (`Eronom_nativeWriteFile`): suspends current fiber when `evented` mode is active.
pub fn native_eronom_write_file_aot(args: Vec<Value>) -> Value {
    if !crate::aot_rt_async::is_evented_io() {
        return native_eronom_write_file_sync(args);
    }
    if args.len() < 3 {
        return Value::number(0.0);
    }
    let Some(path_str) = args[0].as_str().map(|s| s.to_string()) else {
        return Value::number(0.0);
    };
    let Some(data_str) = args[1].as_str().map(|s| s.to_string()) else {
        return Value::number(0.0);
    };
    let is_src_file = args[2].as_boolean();
    drop(args);
    crate::aot_rt_async::run_evented_on_worker(move |ptr| {
        let res = write_file_helper(&path_str, &data_str, is_src_file);
        crate::event_loop::AsyncResult::ResolveWritePromise(ptr, res)
    })
}

/// Global `write(path, data)` implementation for AOT runtimes.
pub fn native_write_global_aot(args: Vec<Value>) -> Value {
    native_write_global_with(args, native_eronom_write_file_aot)
}

