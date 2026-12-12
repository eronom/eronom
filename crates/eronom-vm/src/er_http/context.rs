use std::ffi::{c_char, c_void, CString};
use crate::vm::value::Value;
use crate::vm::gc::{get_or_create_string, GcData};
use super::ffi::*;
use super::types::*;
use super::utils::{format_cookie, status_code_to_status_line};
use super::static_files::serve_static_file;

pub type RenderFn = fn(Vec<Value>) -> Value;
pub static RENDER_HOOK: std::sync::atomic::AtomicPtr<()> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
pub static RENDER_STRING_HOOK: std::sync::atomic::AtomicPtr<()> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub fn set_render_hooks(render_fn: RenderFn, render_string_fn: RenderFn) {
    RENDER_HOOK.store(render_fn as *mut (), std::sync::atomic::Ordering::SeqCst);
    RENDER_STRING_HOOK.store(render_string_fn as *mut (), std::sync::atomic::Ordering::SeqCst);
}

pub fn flush_response(
    res_ptr: *mut c_void,
    body: Option<&[u8]>,
    default_content_type: Option<&str>,
    default_status: u16,
) -> bool {
    if res_ptr.is_null() {
        return false;
    }

    let (status_code, headers, cookies, already_finished) = ACTIVE_RESPONSE_STATE.with(|state| {
        let mut s = state.borrow_mut();
        if s.finished {
            return (0, Vec::new(), Vec::new(), true);
        }
        s.finished = true;
        (
            s.status.unwrap_or(default_status),
            s.headers.clone(),
            s.cookies.clone(),
            false,
        )
    });

    if already_finished {
        return false;
    }

    unsafe {
        // 1. Status
        let status_line = status_code_to_status_line(status_code);
        er_http_response_write_status(res_ptr, status_line.as_ptr() as *const c_char, status_line.len());

        // 2. Content-Type
        let mut has_content_type = false;
        for (k, _) in &headers {
            if k.eq_ignore_ascii_case("content-type") {
                has_content_type = true;
                break;
            }
        }
        if !has_content_type {
            if let Some(ct) = default_content_type {
                let k = "Content-Type";
                er_http_response_write_header(res_ptr, k.as_ptr() as *const c_char, k.len(), ct.as_ptr() as *const c_char, ct.len());
            }
        }

        // 3. Headers
        for (k, v) in &headers {
            er_http_response_write_header(res_ptr, k.as_ptr() as *const c_char, k.len(), v.as_ptr() as *const c_char, v.len());
        }

        // 4. Cookies
        let set_cookie = "Set-Cookie";
        for cookie_str in &cookies {
            er_http_response_write_header(res_ptr, set_cookie.as_ptr() as *const c_char, set_cookie.len(), cookie_str.as_ptr() as *const c_char, cookie_str.len());
        }

        // 5. Body
        let body_bytes = body.unwrap_or(b"");
        er_http_response_end(res_ptr, body_bytes.as_ptr() as *const c_char, body_bytes.len());
    }

    true
}

pub fn native_context_json(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    let data = args[0];
    if args.len() >= 2 && args[1].is_number() {
        ACTIVE_RESPONSE_STATE.with(|s| s.borrow_mut().status = Some(args[1].as_number() as u16));
    }
    let json_str = crate::vm::json_stringify(data, None);
    flush_response(res_ptr, Some(json_str.as_bytes()), Some("application/json"), 200);
    Value::null()
}

pub fn native_context_html(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    let html_val = args[0];
    if args.len() >= 2 && args[1].is_number() {
        ACTIVE_RESPONSE_STATE.with(|s| s.borrow_mut().status = Some(args[1].as_number() as u16));
    }
    let html_str = if html_val.is_string() {
        match html_val.as_str() {
            Some(s) => s.to_string(),
            None => return Value::null(),
        }
    } else {
        html_val.to_string()
    };
    flush_response(res_ptr, Some(html_str.as_bytes()), Some("text/html; charset=utf-8"), 200);
    Value::null()
}

pub fn native_context_render(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    for arg in &args[1..] {
        if arg.is_number() {
            ACTIVE_RESPONSE_STATE.with(|s| s.borrow_mut().status = Some(arg.as_number() as u16));
            break;
        }
    }
    let mut render_args = vec![args[0]];
    if args.len() > 1 && (args[1].is_object() || args[1].is_null()) {
        render_args.push(args[1]);
    } else {
        render_args.push(Value::null());
    }
    let html_val = {
        let hook = RENDER_HOOK.load(std::sync::atomic::Ordering::Relaxed);
        if !hook.is_null() {
            let f: RenderFn = unsafe { std::mem::transmute(hook) };
            f(render_args)
        } else {
            super::utils::fallback_render(render_args)
        }
    };
    if html_val.is_null() {
        flush_response(res_ptr, Some(b"404 Not Found"), Some("text/plain"), 404);
        return Value::null();
    }
    let html_str = if let Some(s) = html_val.as_str() {
        s.to_string()
    } else {
        html_val.to_string()
    };
    flush_response(res_ptr, Some(html_str.as_bytes()), Some("text/html; charset=utf-8"), 200);
    Value::null()
}

pub fn native_context_render_string(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    for arg in &args[1..] {
        if arg.is_number() {
            ACTIVE_RESPONSE_STATE.with(|s| s.borrow_mut().status = Some(arg.as_number() as u16));
            break;
        }
    }
    let mut render_args = vec![args[0]];
    if args.len() > 1 && (args[1].is_object() || args[1].is_null()) {
        render_args.push(args[1]);
    } else {
        render_args.push(Value::null());
    }
    let html_val = {
        let hook = RENDER_STRING_HOOK.load(std::sync::atomic::Ordering::Relaxed);
        if !hook.is_null() {
            let f: RenderFn = unsafe { std::mem::transmute(hook) };
            f(render_args)
        } else {
            super::utils::fallback_render_string(render_args)
        }
    };
    if html_val.is_null() {
        flush_response(res_ptr, Some(b"500 Internal Server Error"), Some("text/plain"), 500);
        return Value::null();
    }
    let html_str = if let Some(s) = html_val.as_str() {
        s.to_string()
    } else {
        html_val.to_string()
    };
    flush_response(res_ptr, Some(html_str.as_bytes()), Some("text/html; charset=utf-8"), 200);
    Value::null()
}


pub fn native_context_text(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    let text_val = args[0];
    if args.len() >= 2 && args[1].is_number() {
        ACTIVE_RESPONSE_STATE.with(|s| s.borrow_mut().status = Some(args[1].as_number() as u16));
    }
    let text_str = if text_val.is_string() {
        match text_val.as_str() {
            Some(s) => s.to_string(),
            None => return Value::null(),
        }
    } else {
        text_val.to_string()
    };
    flush_response(res_ptr, Some(text_str.as_bytes()), Some("text/plain; charset=utf-8"), 200);
    Value::null()
}

pub fn native_context_status(args: Vec<Value>) -> Value {
    if !args.is_empty() && args[0].is_number() {
        let code = args[0].as_number() as u16;
        ACTIVE_RESPONSE_STATE.with(|s| s.borrow_mut().status = Some(code));
    }
    Value::null()
}

pub fn native_context_header(args: Vec<Value>) -> Value {
    if args.len() == 1 {
        let name = match args[0].as_str() {
            Some(s) => s.to_ascii_lowercase(),
            None => return Value::null(),
        };

        // 1. Fast zero-copy lookup directly from active uWS request handle
        let req_ptr = ACTIVE_REQ_HANDLE.get();
        if !req_ptr.is_null() {
            let mut out_val: *const c_char = std::ptr::null();
            let mut out_len: usize = 0;
            let found = unsafe {
                er_http_req_get_header(req_ptr, name.as_ptr() as *const c_char, name.len(), &mut out_val, &mut out_len)
            };
            if found && !out_val.is_null() {
                let slice = unsafe { std::slice::from_raw_parts(out_val as *const u8, out_len) };
                if let Ok(val) = std::str::from_utf8(slice) {
                    let ptr = get_or_create_string(val);
                    return Value::string(ptr);
                }
            }
        }

        // 2. Fallback to active headers map
        let val_opt = ACTIVE_REQUEST_HEADERS.with(|h| h.borrow().get(&name).cloned());
        if let Some(val) = val_opt {
            let ptr = get_or_create_string(&val);
            Value::string(ptr)
        } else {
            Value::null()
        }
    } else if args.len() >= 2 {
        let name = match args[0].as_str() {
            Some(s) => s.to_string(),
            None => return Value::null(),
        };
        let val = match args[1].as_str() {
            Some(s) => s.to_string(),
            None => args[1].to_string(),
        };
        ACTIVE_RESPONSE_STATE.with(|s| {
            s.borrow_mut().headers.push((name, val));
        });
        Value::null()
    } else {
        Value::null()
    }
}

pub fn native_req_header(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let name = match args[0].as_str() {
        Some(s) => s.to_ascii_lowercase(),
        None => return Value::null(),
    };

    // 1. Fast zero-copy lookup directly from active uWS request handle
    let req_ptr = ACTIVE_REQ_HANDLE.get();
    if !req_ptr.is_null() {
        let mut out_val: *const c_char = std::ptr::null();
        let mut out_len: usize = 0;
        let found = unsafe {
            er_http_req_get_header(req_ptr, name.as_ptr() as *const c_char, name.len(), &mut out_val, &mut out_len)
        };
        if found && !out_val.is_null() {
            let slice = unsafe { std::slice::from_raw_parts(out_val as *const u8, out_len) };
            if let Ok(val) = std::str::from_utf8(slice) {
                let ptr = get_or_create_string(val);
                return Value::string(ptr);
            }
        }
    }

    // 2. Fallback to active headers map
    let val_opt = ACTIVE_REQUEST_HEADERS.with(|h| h.borrow().get(&name).cloned());
    if let Some(val) = val_opt {
        let ptr = get_or_create_string(&val);
        Value::string(ptr)
    } else {
        Value::null()
    }
}

pub fn native_req_cookie(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let name = match args[0].as_str() {
        Some(s) => s,
        None => return Value::null(),
    };

    // 1. Fast zero-copy lookup directly from active Cookie header
    let req_ptr = ACTIVE_REQ_HANDLE.get();
    if !req_ptr.is_null() {
        let mut out_val: *const c_char = std::ptr::null();
        let mut out_len: usize = 0;
        let found = unsafe {
            er_http_req_get_header(req_ptr, "cookie".as_ptr() as *const c_char, 6, &mut out_val, &mut out_len)
        };
        if found && !out_val.is_null() && out_len > 0 {
            let slice = unsafe { std::slice::from_raw_parts(out_val as *const u8, out_len) };
            if let Ok(cookie_str) = std::str::from_utf8(slice) {
                for item in cookie_str.split(';') {
                    let item = item.trim();
                    if let Some(pos) = item.find('=') {
                        if item[..pos].trim() == name {
                            let val = item[pos + 1..].trim();
                            let ptr = get_or_create_string(val);
                            return Value::string(ptr);
                        }
                    }
                }
            }
        }
    }

    // 2. Fallback to active cookies map
    let val_opt = ACTIVE_REQUEST_COOKIES.with(|c| c.borrow().get(name).cloned());
    if let Some(val) = val_opt {
        let ptr = get_or_create_string(&val);
        Value::string(ptr)
    } else {
        Value::null()
    }
}

pub fn native_req_query(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let name = match args[0].as_str() {
        Some(s) => s,
        None => return Value::null(),
    };

    // 1. Direct slice scan from raw query string (zero allocation)
    let raw_query = ACTIVE_REQUEST_RAW_QUERY.with(|q| q.borrow().clone());
    if !raw_query.is_empty() {
        for part in raw_query.split('&') {
            if let Some(pos) = part.find('=') {
                if &part[..pos] == name {
                    let val = &part[pos + 1..];
                    let decoded = super::utils::percent_decode(val);
                    let ptr = get_or_create_string(&decoded);
                    return Value::string(ptr);
                }
            } else if part == name {
                let ptr = get_or_create_string("");
                return Value::string(ptr);
            }
        }
    }

    // 2. Fallback to active query map
    let val_opt = ACTIVE_REQUEST_QUERY.with(|q| q.borrow().get(name).cloned());
    if let Some(val) = val_opt {
        let ptr = get_or_create_string(&val);
        Value::string(ptr)
    } else {
        Value::null()
    }
}

pub fn native_res_get_header(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let name = match args[0].as_str() {
        Some(s) => s.to_ascii_lowercase(),
        None => return Value::null(),
    };
    let val_opt = ACTIVE_RESPONSE_STATE.with(|s| {
        for (k, v) in &s.borrow().headers {
            if k.eq_ignore_ascii_case(&name) {
                return Some(v.clone());
            }
        }
        None
    });
    if let Some(val) = val_opt {
        let ptr = get_or_create_string(&val);
        Value::string(ptr)
    } else {
        Value::null()
    }
}

pub fn native_context_set_cookie(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::null();
    }
    let name = match args[0].as_str() {
        Some(s) => s,
        None => return Value::null(),
    };
    let val = match args[1].as_str() {
        Some(s) => s.to_string(),
        None => args[1].to_string(),
    };
    let options = if args.len() >= 3 { Some(args[2]) } else { None };
    let cookie_str = format_cookie(name, &val, options);
    ACTIVE_RESPONSE_STATE.with(|s| {
        s.borrow_mut().cookies.push(cookie_str);
    });
    Value::null()
}

pub fn native_context_clear_cookie(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let name = match args[0].as_str() {
        Some(s) => s,
        None => return Value::null(),
    };
    let path = if args.len() >= 2 && args[1].is_object() {
        let ptr = args[1].as_gc_ptr();
        unsafe {
            if let GcData::Object(map) = &(*ptr).data {
                map.get(&crate::vm::value::MapKey(Value::string(get_or_create_string("path"))))
                    .and_then(|v| v.as_str())
                    .unwrap_or("/")
            } else {
                "/"
            }
        }
    } else {
        "/"
    };
    let cookie_str = format!("{}=; Path={}; Max-Age=0; Expires=Thu, 01 Jan 1970 00:00:00 GMT", name, path);
    ACTIVE_RESPONSE_STATE.with(|s| {
        s.borrow_mut().cookies.push(cookie_str);
    });
    Value::null()
}

pub fn native_context_redirect(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    let url_str = match args[0].as_str() {
        Some(s) => s.to_string(),
        None => return Value::null(),
    };
    let status_code = if args.len() >= 2 && args[1].is_number() {
        args[1].as_number() as u16
    } else {
        302
    };
    ACTIVE_RESPONSE_STATE.with(|s| {
        s.borrow_mut().headers.push(("Location".to_string(), url_str));
    });
    flush_response(res_ptr, Some(b""), None, status_code);
    Value::null()
}

pub fn native_context_serve_static(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let already_finished = ACTIVE_RESPONSE_STATE.with(|s| s.borrow().finished);
    if already_finished {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    let path_str = match args[0].as_str() {
        Some(s) => s.to_string(),
        None => return Value::null(),
    };
    let headers = ACTIVE_REQUEST_HEADERS.with(|h| h.borrow().clone());
    let resolved_opt = super::static_files::resolve_safe_static_path(&path_str);
    let served = if let Some(ref resolved) = resolved_opt {
        serve_static_file(res_ptr, resolved, &headers)
    } else {
        false
    };
    if !served {
        unsafe {
            let status = CString::new("404 Not Found").unwrap();
            er_http_response_write_status(res_ptr, status.as_ptr(), status.as_bytes().len());
            let not_found = "404 Not Found";
            er_http_response_end(res_ptr, not_found.as_ptr() as *const c_char, not_found.len());
        }
    }
    ACTIVE_RESPONSE_STATE.with(|s| {
        s.borrow_mut().finished = true;
    });
    Value::null()
}

pub fn native_res_end(args: Vec<Value>) -> Value {
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    let body_bytes = if !args.is_empty() {
        if let Some(s) = args[0].as_str() {
            s.as_bytes().to_vec()
        } else {
            args[0].to_string().into_bytes()
        }
    } else {
        Vec::new()
    };
    flush_response(res_ptr, Some(&body_bytes), None, 200);
    Value::null()
}

pub fn handle_fetch_return_value(res_ptr: *mut c_void, val: Value) {
    if res_ptr.is_null() {
        return;
    }
    let already_finished = ACTIVE_RESPONSE_STATE.with(|s| s.borrow().finished);
    if already_finished {
        return;
    }

    if val.is_string() {
        let s = val.as_str().unwrap_or("");
        flush_response(res_ptr, Some(s.as_bytes()), Some("text/html; charset=utf-8"), 200);
    } else if val.is_object() {
        let ptr = val.as_gc_ptr();
        let mut has_is_response_flag = false;
        let mut has_body = false;
        let mut has_status = false;
        let mut status = 200;
        let mut headers = Vec::new();
        let mut body_bytes: Option<Vec<u8>> = None;

        let mut process_kv = |key_str: &str, v: Value| {
            match key_str {
                "_isResponse" => {
                    if v.as_boolean() {
                        has_is_response_flag = true;
                    }
                }
                "status" => {
                    if v.is_number() {
                        status = v.as_number() as u16;
                        has_status = true;
                    }
                }
                "body" => {
                    if let Some(s) = v.as_str() {
                        body_bytes = Some(s.as_bytes().to_vec());
                        has_body = true;
                    }
                }
                "headers" => {
                    if v.is_object() {
                        let h_ptr = v.as_gc_ptr();
                        unsafe {
                            match &(*h_ptr).data {
                                GcData::Object(h_map) => {
                                    for (hk, hv) in h_map.iter() {
                                        if let (Some(k), Some(val)) = (hk.0.as_str(), hv.as_str()) {
                                            headers.push((k.to_string(), val.to_string()));
                                        }
                                    }
                                }
                                GcData::Struct(hs) => {
                                    for (map_key, &idx) in &hs.descriptor.field_indices {
                                        if let (Some(k), Some(val)) = (map_key.0.as_str(), hs.fields[idx].as_str()) {
                                            headers.push((k.to_string(), val.to_string()));
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                    }
                }
                _ => {}
            }
        };

        unsafe {
            match &(*ptr).data {
                GcData::Object(map) => {
                    for (k, v) in map.iter() {
                        if let Some(key_str) = k.0.as_str() {
                            process_kv(key_str, *v);
                        }
                    }
                }
                GcData::Struct(s) => {
                    for (map_key, &idx) in &s.descriptor.field_indices {
                        if let Some(key_str) = map_key.0.as_str() {
                            process_kv(key_str, s.fields[idx]);
                        }
                    }
                }
                _ => {}
            }
        }

        if has_is_response_flag || (has_body && has_status) {
            ACTIVE_RESPONSE_STATE.with(|s| {
                let mut state = s.borrow_mut();
                state.status = Some(status);
                for (k, v) in headers {
                    state.headers.push((k, v));
                }
            });
            let b = body_bytes.as_deref().unwrap_or(b"");
            flush_response(res_ptr, Some(b), None, status);
        } else {
            let json_str = crate::vm::json_stringify(val, None);
            flush_response(res_ptr, Some(json_str.as_bytes()), Some("application/json"), 200);
        }
    } else if val.is_array() {
        let json_str = crate::vm::json_stringify(val, None);
        flush_response(res_ptr, Some(json_str.as_bytes()), Some("application/json"), 200);
    } else if val.is_number() || val.is_boolean() {
        let s = val.to_string();
        flush_response(res_ptr, Some(s.as_bytes()), Some("text/plain"), 200);
    } else {
        flush_response(res_ptr, Some(b""), Some("text/plain"), 200);
    }
}

