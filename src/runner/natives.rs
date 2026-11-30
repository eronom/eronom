use crate::vm as backend;
use backend::Value;

pub use eronom_core::stdlib::time::{native_local_time_string, native_now};

pub fn native_print(args: Vec<Value>) -> Value {
    let mut outputs = Vec::new();
    for arg in args {
        outputs.push(arg.to_string());
    }
    println!("{}", outputs.join(" "));
    Value::null()
}

pub fn value_to_json(val: Value) -> String {
    if val.is_null() {
        "null".to_string()
    } else if val.is_boolean() {
        val.as_boolean().to_string()
    } else if val.is_number() {
        val.as_number().to_string()
    } else if val.is_string() {
        format!("\"{}\"", val.as_str().unwrap_or("").replace("\"", "\\\""))
    } else if val.is_array() {
        unsafe {
            match &(*val.as_gc_ptr()).data {
                backend::GcData::Array(arr) => {
                    let items: Vec<String> = arr.iter().map(|&v| value_to_json(v)).collect();
                    format!("[{}]", items.join(","))
                }
                _ => "[]".to_string(),
            }
        }
    } else if val.is_object() {
        unsafe {
            match &(*val.as_gc_ptr()).data {
                backend::GcData::Object(obj) => {
                    let mut items = Vec::new();
                    for (k, &v) in obj {
                        let s = k.0.as_str().unwrap_or("");
                        items.push(format!("\"{}\":{}", s, value_to_json(v)));
                    }
                    format!("{{{}}}", items.join(","))
                }
                backend::GcData::Struct(s) => {
                    let mut items = Vec::new();
                    for (map_key, &idx) in &s.descriptor.field_indices {
                        let name = map_key.0.as_str().unwrap_or("");
                        items.push(format!("\"{}\":{}", name, value_to_json(s.fields[idx])));
                    }
                    format!("{{{}}}", items.join(","))
                }
                _ => "{}".to_string(),
            }
        }
    } else {
        "null".to_string()
    }
}

pub fn extract_params_map(params_val: Value) -> std::collections::HashMap<String, String> {
    let mut params_map = std::collections::HashMap::new();
    if params_val.is_object() {
        unsafe {
            match &(*params_val.as_gc_ptr()).data {
                backend::GcData::Object(map) => {
                    for (k, v) in map {
                        if let Some(key_str) = k.0.as_str() {
                            let val_str = if v.is_string() {
                                v.as_str().unwrap_or("").to_string()
                            } else if v.is_array() || v.is_object() {
                                value_to_json(*v)
                            } else {
                                v.to_string()
                            };
                            params_map.insert(key_str.to_string(), val_str);
                        }
                    }
                }
                backend::GcData::Struct(s) => {
                    for (map_key, &idx) in &s.descriptor.field_indices {
                        let name = map_key.0.as_str().unwrap_or("");
                        let v = s.fields[idx];
                        let val_str = if v.is_string() {
                            v.as_str().unwrap_or("").to_string()
                        } else if v.is_array() || v.is_object() {
                            value_to_json(v)
                        } else {
                            v.to_string()
                        };
                        params_map.insert(name.to_string(), val_str);
                    }
                }
                _ => {}
            }
        }
    }
    params_map
}

pub fn native_render(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let file_path_val = args[0];
    let file_path = match file_path_val.as_str() {
        Some(s) => s,
        None => return Value::null(),
    };
    let params_val = if args.len() > 1 { args[1] } else { Value::null() };
    let is_prod = if args.len() > 2 { args[2].as_boolean() } else { true };
    let params_map = extract_params_map(params_val);
    
    let path = std::path::Path::new(file_path);
    let mut resolved_path = if path.exists() {
        path.to_path_buf()
    } else if path.is_relative() {
        if let Some(script_path) = backend::er_http::get_target_script_path() {
            if let Some(parent) = std::path::Path::new(&script_path).parent() {
                let candidate = parent.join(path);
                if candidate.exists() {
                    candidate
                } else {
                    path.to_path_buf()
                }
            } else {
                path.to_path_buf()
            }
        } else {
            path.to_path_buf()
        }
    } else {
        path.to_path_buf()
    };
    
    if !resolved_path.exists() {
        if let Some(first_part) = path.iter().next().and_then(|p| p.to_str()) {
            if let Ok(stripped) = path.strip_prefix(first_part) {
                let fallback = if stripped.is_relative() {
                    if let Some(script_path) = backend::er_http::get_target_script_path() {
                        if let Some(parent) = std::path::Path::new(&script_path).parent() {
                            parent.join(stripped)
                        } else {
                            stripped.to_path_buf()
                        }
                    } else {
                        stripped.to_path_buf()
                    }
                } else {
                    stripped.to_path_buf()
                };
                if fallback.exists() {
                    resolved_path = fallback;
                }
            }
        }
    }
    
    let base_dir = match resolved_path.parent() {
        Some(p) => p.to_string_lossy().to_string(),
        None => "".to_string(),
    };

    let (content, is_html, comp_path) = if resolved_path.exists() {
        let c = match std::fs::read_to_string(&resolved_path) {
            Ok(c) => c,
            Err(_) => return Value::null(),
        };
        let is_h = resolved_path.extension().map_or(false, |ext| ext == "html");
        let cp = resolved_path.to_str().unwrap_or(&base_dir).to_string();
        (c, is_h, cp)
    } else {
        return Value::null();
    };

    if is_html {
        let mut final_content = content;
        if !params_map.is_empty() {
            let mut params_obj = String::from("{");
            for (i, (k, v)) in params_map.iter().enumerate() {
                if i > 0 {
                    params_obj.push_str(", ");
                }
                params_obj.push_str(&format!("{}: \"{}\"", k, v.replace("\"", "\\\"")));
            }
            params_obj.push('}');
            let params_js = format!("setParams({});", params_obj);
            final_content = final_content.replace("setParams({});", &params_js);
        }
        let ptr = backend::gc::gc_alloc_string(&final_content);
        return Value::string(ptr);
    }
    
    match crate::compiler::process_erm_component(&comp_path, &content, is_prod, &params_map) {
        Ok(html) => {
            let ptr = backend::gc::gc_alloc_string(&html);
            Value::string(ptr)
        }
        Err(e) => {
            eprintln!("[render] Compiler error: {:?}", e);
            Value::null()
        }
    }
}

pub fn native_render_string(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let content_val = args[0];
    let content = match content_val.as_str() {
        Some(s) => s,
        None => return Value::null(),
    };
    let params_val = if args.len() > 1 { args[1] } else { Value::null() };
    let is_prod = if args.len() > 2 { args[2].as_boolean() } else { true };
    let params_map = extract_params_map(params_val);

    match crate::compiler::process_erm_component("<inline.erm>", content, is_prod, &params_map) {
        Ok(html) => {
            let ptr = backend::gc::gc_alloc_string(&html);
            Value::string(ptr)
        }
        Err(e) => {
            eprintln!("[renderString] Compiler error: {:?}", e);
            Value::null()
        }
    }
}
