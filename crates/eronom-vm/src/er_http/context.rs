use std::ffi::{c_char, c_void, CString};
use crate::vm::value::Value;
use crate::vm::gc::{get_or_create_string, GcData};
use super::ffi::*;
use super::types::*;
use super::utils::{
    ContentEncoding, format_cookie, is_compressible_mime, negotiate_content_encoding,
    status_code_to_status_line,
};
use super::static_files::serve_static_file;

pub type RenderFn = fn(Vec<Value>) -> Value;
pub static RENDER_HOOK: std::sync::atomic::AtomicPtr<()> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
pub static RENDER_STRING_HOOK: std::sync::atomic::AtomicPtr<()> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub fn set_render_hooks(render_fn: RenderFn, render_string_fn: RenderFn) {
    RENDER_HOOK.store(render_fn as *mut (), std::sync::atomic::Ordering::SeqCst);
    RENDER_STRING_HOOK.store(render_string_fn as *mut (), std::sync::atomic::Ordering::SeqCst);
}

unsafe fn write_response_status_and_headers(
    res_ptr: *mut c_void,
    status_code: u16,
    default_content_type: Option<&str>,
    headers: &[(String, String)],
    cookies: &[String],
    skip_content_length: bool,
) {
    let status_line = status_code_to_status_line(status_code);
    unsafe {
        er_http_response_write_status(res_ptr, status_line.as_ptr() as *const c_char, status_line.len());

        let has_content_type = headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"));
        if !has_content_type {
            if let Some(ct) = default_content_type {
                let k = "Content-Type";
                er_http_response_write_header(
                    res_ptr,
                    k.as_ptr() as *const c_char,
                    k.len(),
                    ct.as_ptr() as *const c_char,
                    ct.len(),
                );
            }
        }

        for (k, v) in headers {
            if skip_content_length && k.eq_ignore_ascii_case("content-length") {
                continue;
            }
            er_http_response_write_header(
                res_ptr,
                k.as_ptr() as *const c_char,
                k.len(),
                v.as_ptr() as *const c_char,
                v.len(),
            );
        }

        let set_cookie = "Set-Cookie";
        for cookie_str in cookies {
            er_http_response_write_header(
                res_ptr,
                set_cookie.as_ptr() as *const c_char,
                set_cookie.len(),
                cookie_str.as_ptr() as *const c_char,
                cookie_str.len(),
            );
        }
    }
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

    let (status_code, mut headers, cookies, already_finished) = ACTIVE_RESPONSE_STATE.with(|state| {
        let mut s = state.borrow_mut();
        if s.finished || s.stream_started {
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

    let raw_body = body.unwrap_or(b"");
    let effective_ct = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .or(default_content_type)
        .unwrap_or("");
    let has_encoding_or_range = headers.iter().any(|(k, _)| {
        k.eq_ignore_ascii_case("content-encoding") || k.eq_ignore_ascii_case("content-range")
    });
    let no_transform = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cache-control") && v.to_ascii_lowercase().contains("no-transform")
    });
    let status_allows_body = !matches!(status_code, 100..=199 | 204 | 304);
    let compressible = status_allows_body
        && !has_encoding_or_range
        && !no_transform
        && is_compressible_mime(effective_ct);

    let is_head = ACTIVE_REQUEST_METHOD.with(|m| m.borrow().eq_ignore_ascii_case("HEAD"));
    let negotiated = if compressible && !is_head {
        ACTIVE_REQUEST_HEADERS.with(|h| {
            negotiate_content_encoding(h.borrow().get("accept-encoding").map(String::as_str))
        })
    } else {
        ContentEncoding::Identity
    };

    let (compressed_body, applied_encoding) = match negotiated.compress_fast(raw_body) {
        Some(compressed) => (Some(compressed), negotiated),
        None => (None, ContentEncoding::Identity),
    };

    if compressible {
        let has_vary_ae = headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("vary")
                && (v.trim() == "*" || v.to_ascii_lowercase().contains("accept-encoding"))
        });
        if !has_vary_ae {
            headers.push(("Vary".to_string(), "Accept-Encoding".to_string()));
        }
    }

    let is_compressed = compressed_body.is_some();
    if let Some(enc_val) = applied_encoding.header_value() {
        headers.push(("Content-Encoding".to_string(), enc_val.to_string()));
    }
    let body_bytes: &[u8] = compressed_body.as_deref().unwrap_or(raw_body);

    unsafe {
        write_response_status_and_headers(
            res_ptr,
            status_code,
            default_content_type,
            &headers,
            &cookies,
            is_compressed,
        );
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

fn value_as_bytes(val: Value) -> Vec<u8> {
    if val.is_null() {
        Vec::new()
    } else if let Some(s) = val.as_str() {
        s.as_bytes().to_vec()
    } else {
        val.to_string().into_bytes()
    }
}

pub(crate) fn slice_shell_closing_tags(bytes: &[u8]) -> (&[u8], &[u8]) {
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1].is_ascii_whitespace() {
        end -= 1;
    }
    const HTML_CLOSE: &[u8] = b"</html>";
    const BODY_CLOSE: &[u8] = b"</body>";
    if end >= HTML_CLOSE.len() && bytes[end - HTML_CLOSE.len()..end].eq_ignore_ascii_case(HTML_CLOSE) {
        let mut before_html = end - HTML_CLOSE.len();
        while before_html > 0 && bytes[before_html - 1].is_ascii_whitespace() {
            before_html -= 1;
        }
        if before_html >= BODY_CLOSE.len()
            && bytes[before_html - BODY_CLOSE.len()..before_html].eq_ignore_ascii_case(BODY_CLOSE)
        {
            let split = before_html - BODY_CLOSE.len();
            return (&bytes[..split], &bytes[split..]);
        }
    }
    (bytes, b"")
}

fn ensure_vm_stream_started(status_opt: Option<u16>, content_type_opt: Option<&str>) -> Option<*mut c_void> {
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return None;
    }
    let (already_started, already_ended, status_code, mut headers, cookies) = ACTIVE_RESPONSE_STATE.with(|state| {
        let mut s = state.borrow_mut();
        if s.stream_ended || (s.finished && !s.stream_started) {
            return (s.stream_started, true, 200, Vec::new(), Vec::new());
        }
        if s.stream_started {
            return (true, false, 200, Vec::new(), Vec::new());
        }
        if let Some(st) = status_opt {
            s.status = Some(st);
        }
        if let Some(ct) = content_type_opt {
            if !ct.is_empty() && !s.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                s.headers.push(("Content-Type".to_string(), ct.to_string()));
            }
        }
        s.stream_started = true;
        s.finished = true;
        (
            false,
            false,
            s.status.unwrap_or(200),
            s.headers.clone(),
            s.cookies.clone(),
        )
    });
    if already_ended {
        return None;
    }
    if already_started {
        return Some(res_ptr);
    }
    let default_ct = content_type_opt
        .filter(|s| !s.is_empty())
        .unwrap_or("text/html; charset=utf-8");
    let is_head = ACTIVE_REQUEST_METHOD.with(|m| m.borrow().eq_ignore_ascii_case("HEAD"));
    let accept_encoding = ACTIVE_REQUEST_HEADERS.with(|h| h.borrow().get("accept-encoding").cloned());
    let stream_enc = eronom_net::http_encoding::prepare_streaming_compression(
        status_code,
        is_head,
        default_ct,
        accept_encoding.as_deref(),
        &mut headers,
    );
    ACTIVE_STREAM_ENCODER.with(|enc| {
        *enc.borrow_mut() = stream_enc;
    });
    unsafe {
        write_response_status_and_headers(
            res_ptr,
            status_code,
            Some(default_ct),
            &headers,
            &cookies,
            true,
        );
    }
    Some(res_ptr)
}

fn write_vm_stream_chunk(res_ptr: *mut c_void, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let compressed = ACTIVE_STREAM_ENCODER.with(|enc| {
        enc.borrow_mut()
            .as_mut()
            .and_then(|e| e.push(bytes, eronom_net::zlib::FlushMode::Sync))
    });
    let payload: &[u8] = compressed.as_deref().unwrap_or(bytes);
    if payload.is_empty() {
        return true;
    }
    unsafe { er_http_response_write(res_ptr, payload.as_ptr() as *const c_char, payload.len()) }
}

fn finish_vm_stream(res_ptr: *mut c_void, tail_bytes: &[u8]) -> bool {
    let enc_opt = ACTIVE_STREAM_ENCODER.with(|enc| enc.borrow_mut().take());
    if let Some(mut enc) = enc_opt {
        let final_payload = enc
            .push(tail_bytes, eronom_net::zlib::FlushMode::Finish)
            .unwrap_or_default();
        unsafe {
            er_http_response_end(
                res_ptr,
                final_payload.as_ptr() as *const c_char,
                final_payload.len(),
            )
        }
    } else {
        unsafe {
            er_http_response_end(
                res_ptr,
                tail_bytes.as_ptr() as *const c_char,
                tail_bytes.len(),
            )
        }
    }
}

pub fn native_context_stream_start(args: Vec<Value>) -> Value {
    let mut status_opt = None;
    let mut ct_storage: Option<String> = None;
    if let Some(&first) = args.first() {
        if first.is_number() {
            let n = first.as_number();
            if n > 0.0 && n <= u16::MAX as f64 {
                status_opt = Some(n as u16);
            }
            if let Some(ct) = args.get(1).and_then(|v| v.as_str()) {
                ct_storage = Some(ct.to_string());
            }
        } else if let Some(ct) = first.as_str() {
            ct_storage = Some(ct.to_string());
        }
    }
    let ok = ensure_vm_stream_started(status_opt, ct_storage.as_deref()).is_some();
    Value::boolean(ok)
}

pub fn native_context_stream_write(args: Vec<Value>) -> Value {
    let Some(res_ptr) = ensure_vm_stream_started(None, None) else {
        return Value::boolean(false);
    };
    let Some(&chunk_val) = args.first() else {
        return Value::boolean(true);
    };
    let bytes = value_as_bytes(chunk_val);
    Value::boolean(write_vm_stream_chunk(res_ptr, &bytes))
}

pub fn native_context_stream_shell(args: Vec<Value>) -> Value {
    let Some(path_str) = args.first().and_then(|v| v.as_str()) else {
        let empty = get_or_create_string("");
        return Value::string(empty);
    };
    let Some(resolved) = super::static_files::resolve_safe_static_path(path_str) else {
        let empty = get_or_create_string("");
        return Value::string(empty);
    };
    let Ok(bytes) = std::fs::read(&resolved) else {
        let empty = get_or_create_string("");
        return Value::string(empty);
    };
    let (prefix, tail) = slice_shell_closing_tags(&bytes);
    if let Some(res_ptr) = ensure_vm_stream_started(None, Some("text/html; charset=utf-8")) {
        let _ = write_vm_stream_chunk(res_ptr, prefix);
    }
    let tail_str = std::str::from_utf8(tail).unwrap_or("</body></html>");
    Value::string(get_or_create_string(tail_str))
}

pub fn native_context_stream_end(args: Vec<Value>) -> Value {
    let Some(res_ptr) = ensure_vm_stream_started(None, None) else {
        return Value::boolean(false);
    };
    let bytes = args.first().copied().map(value_as_bytes).unwrap_or_default();
    let ok = finish_vm_stream(res_ptr, &bytes);
    ACTIVE_RESPONSE_STATE.with(|state| {
        let mut s = state.borrow_mut();
        s.stream_ended = true;
        s.finished = true;
    });
    Value::boolean(ok)
}

pub fn finalize_vm_stream_if_needed(res_ptr: *mut c_void) {
    if res_ptr.is_null() {
        return;
    }
    let should_end = ACTIVE_RESPONSE_STATE.with(|state| {
        let mut s = state.borrow_mut();
        if s.stream_started && !s.stream_ended {
            s.stream_ended = true;
            s.finished = true;
            true
        } else {
            false
        }
    });
    if should_end {
        let _ = finish_vm_stream(res_ptr, b"");
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_slice_shell_closing_tags_splits_tail_and_preserves_prefix() {
        let html = b"<!DOCTYPE html><html><body><h1>Shell</h1><div data-erm-hole=\"0\"></div></body></html>\n";
        let (prefix, tail) = slice_shell_closing_tags(html);
        assert_eq!(
            std::str::from_utf8(prefix).unwrap(),
            "<!DOCTYPE html><html><body><h1>Shell</h1><div data-erm-hole=\"0\"></div>"
        );
        assert_eq!(std::str::from_utf8(tail).unwrap(), "</body></html>\n");
    }

    #[test]
    fn test_stream_methods_safely_no_op_without_active_response() {
        ACTIVE_HTTP_RESPONSE.with(|r| r.set(std::ptr::null_mut()));
        ACTIVE_RESPONSE_STATE.with(|s| s.borrow_mut().reset());
        assert!(!native_context_stream_start(vec![Value::number(200.0)]).as_boolean());
        assert!(!native_context_stream_write(vec![Value::string(get_or_create_string("chunk"))]).as_boolean());
        let shell_tail = native_context_stream_shell(vec![Value::string(get_or_create_string("missing.html"))]);
        assert_eq!(shell_tail.as_str(), Some(""));
        assert!(!native_context_stream_end(vec![]).as_boolean());
    }
}

