//! Unified HTTP server AOT runtime stub combining `eronom-core` GC/MiMalloc with `eronom-net`.

mod loader;
mod platform;

use std::ffi::{c_char, c_void};

use eronom_core::aot_rt::{
    er_aot_alloc_str, er_aot_call_value, er_aot_gc_safepoint, er_aot_get_prop,
    er_aot_is_truthy, er_aot_make_object, er_aot_pop_roots, er_aot_push_roots, er_aot_set_prop,
};
use eronom_core::gc::GcData;
use eronom_core::json::json_stringify;
use eronom_core::value::Value;
use eronom_net::{er_clif_aot_serve, er_clif_aot_write_response};

#[global_allocator]
static GLOBAL: eronom_core::alloc::MiMalloc = eronom_core::alloc::MiMalloc;

unsafe fn raw_str<'a>(ptr: *const c_char, len: usize) -> &'a str {
    if ptr.is_null() || len == 0 {
        return "";
    }
    let slice = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
    std::str::from_utf8(slice).unwrap_or("")
}

fn intern_rust_str(s: &str) -> u64 {
    er_aot_alloc_str(s.as_ptr(), s.len())
}

fn build_request_object(
    method: &str,
    path: &str,
    url: &str,
    query: &str,
    headers_raw: &str,
    body: &str,
) -> u64 {
    let headers_obj = er_aot_make_object(std::ptr::null(), 0);
    let header_roots = [headers_obj];
    er_aot_push_roots(header_roots.as_ptr(), header_roots.len());

    for line in headers_raw.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key_lower = k.trim().to_ascii_lowercase();
            let val_s = intern_rust_str(v.trim());
            er_aot_set_prop(headers_obj, key_lower.as_ptr(), key_lower.len(), val_s);
        }
    }

    let kv: [u64; 12] = [
        intern_rust_str("method"),
        intern_rust_str(method),
        intern_rust_str("path"),
        intern_rust_str(path),
        intern_rust_str("url"),
        intern_rust_str(url),
        intern_rust_str("query"),
        intern_rust_str(query),
        intern_rust_str("body"),
        intern_rust_str(body),
        intern_rust_str("headers"),
        headers_obj,
    ];
    let req_val = er_aot_make_object(kv.as_ptr(), 6);
    er_aot_pop_roots();
    req_val
}

fn extract_response_headers(headers_val: u64) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let v = Value(headers_val);
    if !v.is_object() {
        return out;
    }
    let ptr = v.as_gc_ptr();
    if ptr.is_null() {
        return out;
    }
    unsafe {
        match &(*ptr).data {
            GcData::Object(map) => {
                for (k, &val) in map {
                    if let Some(ks) = k.0.as_str() {
                        let vs = val.as_str().map(|s| s.to_string()).unwrap_or_else(|| val.to_string());
                        out.push((ks.to_string(), vs));
                    }
                }
            }
            GcData::Struct(s) => {
                for (k, &idx) in &s.descriptor.field_indices {
                    if let Some(ks) = k.0.as_str() {
                        let val = s.fields.get(idx).copied().unwrap_or_else(Value::null);
                        let vs = val.as_str().map(|st| st.to_string()).unwrap_or_else(|| val.to_string());
                        out.push((ks.to_string(), vs));
                    }
                }
            }
            _ => {}
        }
    }
    out
}

extern "C" fn aot_http_request_handler(
    user_data: *mut c_void,
    res_token: *mut c_void,
    method_ptr: *const c_char,
    method_len: usize,
    path_ptr: *const c_char,
    path_len: usize,
    url_ptr: *const c_char,
    url_len: usize,
    query_ptr: *const c_char,
    query_len: usize,
    headers_ptr: *const c_char,
    headers_len: usize,
    body_ptr: *const c_char,
    body_len: usize,
) {
    let fetch_val = user_data as usize as u64;
    let method = unsafe { raw_str(method_ptr, method_len) };
    let path = unsafe { raw_str(path_ptr, path_len) };
    let url = unsafe { raw_str(url_ptr, url_len) };
    let query = unsafe { raw_str(query_ptr, query_len) };
    let headers_raw = unsafe { raw_str(headers_ptr, headers_len) };
    let body = unsafe { raw_str(body_ptr, body_len) };

    let mut frame_roots = [Value::null().0; 4];
    frame_roots[0] = fetch_val;
    er_aot_push_roots(frame_roots.as_ptr(), frame_roots.len());

    let req_val = build_request_object(method, path, url, query, headers_raw, body);
    unsafe { std::ptr::write_volatile(&mut frame_roots[1], req_val) };

    let ret_val = er_aot_call_value(fetch_val, &req_val as *const u64, 1);
    unsafe { std::ptr::write_volatile(&mut frame_roots[2], ret_val) };

    let mut status: i32 = 200;
    let mut header_pairs: Vec<(String, String)> = Vec::new();
    let resp_body: String;

    let is_resp = er_aot_get_prop(ret_val, b"_isResponse".as_ptr(), 11);
    if er_aot_is_truthy(is_resp) != 0 {
        let st_v = Value(er_aot_get_prop(ret_val, b"status".as_ptr(), 6));
        if st_v.is_number() {
            let n = st_v.as_number() as i32;
            if n > 0 {
                status = n;
            }
        }
        let headers_v = er_aot_get_prop(ret_val, b"headers".as_ptr(), 7);
        unsafe { std::ptr::write_volatile(&mut frame_roots[3], headers_v) };
        header_pairs = extract_response_headers(headers_v);
        if !header_pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            header_pairs.push(("content-type".to_string(), "text/plain; charset=utf-8".to_string()));
        }
        let body_v = Value(er_aot_get_prop(ret_val, b"body".as_ptr(), 4));
        resp_body = if body_v.is_null() {
            String::new()
        } else if let Some(s) = body_v.as_str() {
            s.to_string()
        } else {
            body_v.to_string()
        };
    } else if Value(ret_val).is_null() {
        header_pairs.push(("content-type".to_string(), "text/plain; charset=utf-8".to_string()));
        resp_body = "OK".to_string();
    } else {
        header_pairs.push(("content-type".to_string(), "application/json; charset=utf-8".to_string()));
        resp_body = json_stringify(Value(ret_val), None);
    }

    let key_ptrs: Vec<*const c_char> = header_pairs.iter().map(|(k, _)| k.as_ptr() as *const c_char).collect();
    let key_lens: Vec<usize> = header_pairs.iter().map(|(k, _)| k.len()).collect();
    let val_ptrs: Vec<*const c_char> = header_pairs.iter().map(|(_, v)| v.as_ptr() as *const c_char).collect();
    let val_lens: Vec<usize> = header_pairs.iter().map(|(_, v)| v.len()).collect();

    unsafe {
        er_clif_aot_write_response(
            res_token,
            status,
            key_ptrs.as_ptr(),
            key_lens.as_ptr(),
            val_ptrs.as_ptr(),
            val_lens.as_ptr(),
            header_pairs.len(),
            resp_body.as_ptr() as *const c_char,
            resp_body.len(),
        );
    }

    er_aot_pop_roots();
    er_aot_gc_safepoint();
}

/// Starts the single-threaded `uWebSockets` server for a GC-managed Eronom server config object `{ port, fetch }`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_serve(config_val: u64) {
    let mut cfg_roots = [config_val, Value::null().0];
    er_aot_push_roots(cfg_roots.as_ptr(), cfg_roots.len());

    let port_v = Value(er_aot_get_prop(config_val, b"port".as_ptr(), 4));
    let port = if port_v.is_number() {
        let p = port_v.as_number() as i32;
        if (1..=65535).contains(&p) { p } else { 3000 }
    } else {
        3000
    };

    let fetch_val = er_aot_get_prop(config_val, b"fetch".as_ptr(), 5);
    unsafe { std::ptr::write_volatile(&mut cfg_roots[1], fetch_val) };

    unsafe {
        er_clif_aot_serve(port, aot_http_request_handler, fetch_val as usize as *mut c_void);
    }

    er_aot_pop_roots();
}

fn resolve_http_aot_symbol(name: &str) -> Option<*const ()> {
    match name {
        "er_aot_serve" => Some(er_aot_serve as *const ()),
        _ => None,
    }
}

fn main() {
    loader::run_stub_cli("eronom-http-gc-stub", Some(resolve_http_aot_symbol));
}

