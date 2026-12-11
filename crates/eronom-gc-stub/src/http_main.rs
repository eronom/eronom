// Unified HTTP server AOT runtime stub combining `eronom-core` GC/MiMalloc with `eronom-net`.

mod loader;
mod platform;

use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};

use eronom_core::aot_rt::{
    er_aot_alloc_str, er_aot_call_value, er_aot_gc_safepoint, er_aot_get_prop,
    er_aot_is_truthy, er_aot_make_object, er_aot_pop_roots, er_aot_push_roots,
    er_aot_tick_event_loop, set_aot_global_resolver,
};
use eronom_core::gc::{GcData, get_or_create_string, get_pooled_map, gc_allocate};
use eronom_core::json::json_stringify;
use eronom_core::stdlib::file::mime_type_for_path;
use eronom_core::value::{MapKey, Value};
use eronom_net::natives::resolve_net_stdlib_global;
use eronom_net::{er_clif_aot_serve, er_clif_aot_write_response, er_http_create_timer};

#[global_allocator]
static GLOBAL: eronom_core::alloc::MiMalloc = eronom_core::alloc::MiMalloc;

#[derive(Default)]
struct AotRequestSnapshot {
    headers: Vec<(String, String)>,
    cookies: Vec<(String, String)>,
    query: Vec<(String, String)>,
}

#[derive(Default)]
struct AotResponseState {
    status: Option<i32>,
    headers: Vec<(String, String)>,
    body: Option<Vec<u8>>,
    finished: bool,
}

impl AotResponseState {
    fn reset(&mut self) {
        self.status = None;
        self.headers.clear();
        self.body = None;
        self.finished = false;
    }
}

thread_local! {
    static ACTIVE_AOT_REQ: RefCell<AotRequestSnapshot> = RefCell::new(AotRequestSnapshot::default());
    static ACTIVE_AOT_RESP: RefCell<AotResponseState> = RefCell::new(AotResponseState::default());
    static ACTIVE_AOT_SERVER_VAL: Cell<u64> = Cell::new(Value::null().0);
}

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

fn percent_decode(input: &str) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let raw = input.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            if let Ok(hex) = std::str::from_utf8(&raw[i + 1..i + 3]) {
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    bytes.push(b);
                    i += 3;
                    continue;
                }
            }
        } else if raw[i] == b'+' {
            bytes.push(b' ');
            i += 1;
            continue;
        }
        bytes.push(raw[i]);
        i += 1;
    }
    String::from_utf8(bytes).unwrap_or_else(|_| input.to_string())
}

fn native_req_header(args: Vec<Value>) -> Value {
    let Some(name) = args.first().and_then(|v| v.as_str()) else {
        return Value::null();
    };
    let needle = name.to_ascii_lowercase();
    ACTIVE_AOT_REQ.with(|req| {
        let r = req.borrow();
        r.headers
            .iter()
            .find(|(k, _)| k == &needle)
            .map(|(_, v)| Value(intern_rust_str(v)))
            .unwrap_or_else(Value::null)
    })
}

fn native_req_cookie(args: Vec<Value>) -> Value {
    let Some(name) = args.first().and_then(|v| v.as_str()) else {
        return Value::null();
    };
    ACTIVE_AOT_REQ.with(|req| {
        let r = req.borrow();
        r.cookies
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| Value(intern_rust_str(v)))
            .unwrap_or_else(Value::null)
    })
}

fn native_req_query_param(args: Vec<Value>) -> Value {
    let Some(name) = args.first().and_then(|v| v.as_str()) else {
        return Value::null();
    };
    ACTIVE_AOT_REQ.with(|req| {
        let r = req.borrow();
        r.query
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| Value(intern_rust_str(v)))
            .unwrap_or_else(Value::null)
    })
}

fn native_res_status(args: Vec<Value>) -> Value {
    if let Some(code) = args.first().filter(|v| v.is_number()) {
        let st = code.as_number() as i32;
        if st > 0 {
            ACTIVE_AOT_RESP.with(|r| r.borrow_mut().status = Some(st));
        }
    }
    Value::null()
}

fn native_res_header(args: Vec<Value>) -> Value {
    if args.len() == 1 {
        return native_req_header(args);
    }
    if args.len() >= 2 {
        let Some(k) = args[0].as_str() else {
            return Value::null();
        };
        let v = args[1]
            .as_str()
            .map(|s| s.to_string())
            .unwrap_or_else(|| args[1].to_string());
        ACTIVE_AOT_RESP.with(|r| r.borrow_mut().headers.push((k.to_string(), v)));
    }
    Value::null()
}

fn native_res_get_header(args: Vec<Value>) -> Value {
    let Some(name) = args.first().and_then(|v| v.as_str()) else {
        return Value::null();
    };
    let needle = name.to_ascii_lowercase();
    ACTIVE_AOT_RESP.with(|r| {
        let resp = r.borrow();
        resp.headers
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case(&needle))
            .map(|(_, v)| Value(intern_rust_str(v)))
            .unwrap_or_else(Value::null)
    })
}

fn native_res_set_cookie(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::null();
    }
    let Some(name) = args[0].as_str() else {
        return Value::null();
    };
    let val = args[1]
        .as_str()
        .map(|s| s.to_string())
        .unwrap_or_else(|| args[1].to_string());
    let mut header_val = format!("{}={}", name, val);
    if let Some(opt) = args.get(2).filter(|v| v.is_object()) {
        let path_v = Value(er_aot_get_prop(opt.0, b"path".as_ptr(), 4));
        if let Some(p) = path_v.as_str() {
            header_val.push_str(&format!("; Path={}", p));
        }
        let domain_v = Value(er_aot_get_prop(opt.0, b"domain".as_ptr(), 6));
        if let Some(d) = domain_v.as_str() {
            header_val.push_str(&format!("; Domain={}", d));
        }
        let max_age_v = Value(er_aot_get_prop(opt.0, b"maxAge".as_ptr(), 6));
        if max_age_v.is_number() {
            header_val.push_str(&format!("; Max-Age={}", max_age_v.as_number() as i64));
        }
        if er_aot_is_truthy(er_aot_get_prop(opt.0, b"httpOnly".as_ptr(), 8)) != 0 {
            header_val.push_str("; HttpOnly");
        }
        if er_aot_is_truthy(er_aot_get_prop(opt.0, b"secure".as_ptr(), 6)) != 0 {
            header_val.push_str("; Secure");
        }
        let ss_v = Value(er_aot_get_prop(opt.0, b"sameSite".as_ptr(), 8));
        if let Some(ss) = ss_v.as_str() {
            header_val.push_str(&format!("; SameSite={}", ss));
        }
    }
    ACTIVE_AOT_RESP.with(|r| r.borrow_mut().headers.push(("Set-Cookie".to_string(), header_val)));
    Value::null()
}

fn native_res_clear_cookie(args: Vec<Value>) -> Value {
    let Some(name) = args.first().and_then(|v| v.as_str()) else {
        return Value::null();
    };
    let val = format!("{}=; Max-Age=0; Path=/", name);
    ACTIVE_AOT_RESP.with(|r| r.borrow_mut().headers.push(("Set-Cookie".to_string(), val)));
    Value::null()
}

fn finish_aot_response(body: Vec<u8>, default_ct: &str, status_arg: Option<&Value>) {
    ACTIVE_AOT_RESP.with(|r| {
        let mut resp = r.borrow_mut();
        if resp.finished {
            return;
        }
        if let Some(sv) = status_arg.filter(|v| v.is_number()) {
            let st = sv.as_number() as i32;
            if st > 0 {
                resp.status = Some(st);
            }
        }
        if !resp.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            resp.headers.push(("content-type".to_string(), default_ct.to_string()));
        }
        resp.body = Some(body);
        resp.finished = true;
    });
}

fn native_res_text(args: Vec<Value>) -> Value {
    let text = args
        .first()
        .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
        .unwrap_or_default();
    finish_aot_response(text.into_bytes(), "text/plain; charset=utf-8", args.get(1));
    Value::null()
}

fn native_res_html(args: Vec<Value>) -> Value {
    let html = args
        .first()
        .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
        .unwrap_or_default();
    finish_aot_response(html.into_bytes(), "text/html; charset=utf-8", args.get(1));
    Value::null()
}

fn native_res_json(args: Vec<Value>) -> Value {
    let data = args.first().copied().unwrap_or_else(Value::null);
    let json = json_stringify(data, None);
    finish_aot_response(json.into_bytes(), "application/json; charset=utf-8", args.get(1));
    Value::null()
}

fn native_res_end(args: Vec<Value>) -> Value {
    let body = args
        .first()
        .filter(|v| !v.is_null())
        .map(|v| v.as_str().map(|s| s.to_string()).unwrap_or_else(|| v.to_string()))
        .unwrap_or_default();
    finish_aot_response(body.into_bytes(), "text/plain; charset=utf-8", None);
    Value::null()
}

fn native_res_redirect(args: Vec<Value>) -> Value {
    let url = args.first().and_then(|v| v.as_str()).unwrap_or("/");
    let status = args
        .get(1)
        .filter(|v| v.is_number())
        .map(|v| v.as_number() as i32)
        .unwrap_or(302);
    ACTIVE_AOT_RESP.with(|r| {
        let mut resp = r.borrow_mut();
        if resp.finished {
            return;
        }
        resp.status = Some(status);
        resp.headers.push(("Location".to_string(), url.to_string()));
        resp.body = Some(Vec::new());
        resp.finished = true;
    });
    Value::null()
}

fn resolve_candidate_in_base(base: &std::path::Path, rel: &std::path::Path) -> Option<std::path::PathBuf> {
    let candidate = base.join(rel);
    if !candidate.is_file() {
        return None;
    }
    if let (Ok(canon_base), Ok(canon_cand)) = (base.canonicalize(), candidate.canonicalize()) {
        if !canon_cand.starts_with(&canon_base) {
            return None;
        }
        return Some(canon_cand);
    }
    Some(candidate)
}

fn resolve_safe_static_path(raw_path: &str) -> Option<std::path::PathBuf> {
    let normalized = raw_path.replace('\\', "/");
    let clean = normalized.trim_start_matches('/');
    if clean.is_empty() {
        return None;
    }
    let rel = std::path::Path::new(clean);
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(_) | std::path::Component::CurDir => {}
            std::path::Component::ParentDir
            | std::path::Component::RootDir
            | std::path::Component::Prefix(_) => return None,
        }
    }
    if let Some(app_root) = loader::get_aot_app_root() {
        if let Some(found) = resolve_candidate_in_base(app_root, rel) {
            return Some(found);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = resolve_candidate_in_base(&cwd, rel) {
            return Some(found);
        }
    }
    None
}

fn native_context_serve_static(args: Vec<Value>) -> Value {
    let Some(path_str) = args.first().and_then(|v| v.as_str()) else {
        finish_aot_response(b"{\"error\":\"Not Found\"}".to_vec(), "application/json; charset=utf-8", Some(&Value::number(404.0)));
        return Value::null();
    };
    let Some(resolved) = resolve_safe_static_path(path_str) else {
        finish_aot_response(b"{\"error\":\"Not Found\"}".to_vec(), "application/json; charset=utf-8", Some(&Value::number(404.0)));
        return Value::null();
    };
    match std::fs::read(&resolved) {
        Ok(bytes) => {
            let mime = mime_type_for_path(resolved.to_string_lossy().as_ref());
            finish_aot_response(bytes, mime, None);
        }
        Err(_) => {
            finish_aot_response(b"{\"error\":\"Not Found\"}".to_vec(), "application/json; charset=utf-8", Some(&Value::number(404.0)));
        }
    }
    Value::null()
}

fn build_res_object() -> u64 {
    let kv: [u64; 30] = [
        intern_rust_str("status"),
        Value::native_function(native_res_status).0,
        intern_rust_str("setStatus"),
        Value::native_function(native_res_status).0,
        intern_rust_str("header"),
        Value::native_function(native_res_header).0,
        intern_rust_str("setHeader"),
        Value::native_function(native_res_header).0,
        intern_rust_str("getHeader"),
        Value::native_function(native_res_get_header).0,
        intern_rust_str("setCookie"),
        Value::native_function(native_res_set_cookie).0,
        intern_rust_str("clearCookie"),
        Value::native_function(native_res_clear_cookie).0,
        intern_rust_str("send"),
        Value::native_function(native_res_text).0,
        intern_rust_str("text"),
        Value::native_function(native_res_text).0,
        intern_rust_str("json"),
        Value::native_function(native_res_json).0,
        intern_rust_str("html"),
        Value::native_function(native_res_html).0,
        intern_rust_str("end"),
        Value::native_function(native_res_end).0,
        intern_rust_str("redirect"),
        Value::native_function(native_res_redirect).0,
        intern_rust_str("file"),
        Value::native_function(native_context_serve_static).0,
        intern_rust_str("serveStatic"),
        Value::native_function(native_context_serve_static).0,
    ];
    er_aot_make_object(kv.as_ptr(), 15)
}

fn build_request_context(
    method: &str,
    path: &str,
    url: &str,
    query_raw: &str,
    headers_raw: &str,
    body: &str,
) -> u64 {
    let mut snap = AotRequestSnapshot::default();

    let mut ctx_roots = [Value::null().0; 6];
    er_aot_push_roots(ctx_roots.as_ptr(), ctx_roots.len());

    let mut headers_map = get_pooled_map(8);
    let mut cookie_header = String::new();
    for line in headers_raw.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key_lower = k.trim().to_ascii_lowercase();
            let val_trimmed = v.trim();
            if key_lower == "cookie" {
                cookie_header = val_trimmed.to_string();
            }
            snap.headers.push((key_lower.clone(), val_trimmed.to_string()));
            headers_map.insert(
                MapKey(Value::string(get_or_create_string(&key_lower))),
                Value::string(get_or_create_string(val_trimmed)),
            );
        }
    }
    let headers_obj = Value::object(gc_allocate(GcData::Object(headers_map))).0;
    unsafe { std::ptr::write_volatile(&mut ctx_roots[0], headers_obj) };

    let mut query_map = get_pooled_map(4);
    for pair in query_raw.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = if let Some(pos) = pair.find('=') {
            (&pair[..pos], &pair[pos + 1..])
        } else {
            (pair, "")
        };
        let dk = percent_decode(k);
        let dv = percent_decode(v);
        snap.query.push((dk.clone(), dv.clone()));
        query_map.insert(
            MapKey(Value::string(get_or_create_string(&dk))),
            Value::string(get_or_create_string(&dv)),
        );
    }
    let query_obj = Value::object(gc_allocate(GcData::Object(query_map))).0;
    unsafe { std::ptr::write_volatile(&mut ctx_roots[1], query_obj) };

    let mut cookies_map = get_pooled_map(4);
    for item in cookie_header.split(';') {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (k, v) = if let Some(pos) = trimmed.find('=') {
            (trimmed[..pos].trim(), trimmed[pos + 1..].trim())
        } else {
            (trimmed, "")
        };
        if !k.is_empty() {
            snap.cookies.push((k.to_string(), v.to_string()));
            cookies_map.insert(
                MapKey(Value::string(get_or_create_string(k))),
                Value::string(get_or_create_string(v)),
            );
        }
    }
    let cookies_obj = Value::object(gc_allocate(GcData::Object(cookies_map))).0;
    unsafe { std::ptr::write_volatile(&mut ctx_roots[2], cookies_obj) };

    ACTIVE_AOT_REQ.with(|req| *req.borrow_mut() = snap);

    let params_obj = er_aot_make_object(std::ptr::null(), 0);
    unsafe { std::ptr::write_volatile(&mut ctx_roots[3], params_obj) };

    let method_v = intern_rust_str(method);
    let path_v = intern_rust_str(path);
    let url_v = intern_rust_str(url);
    let raw_query_v = intern_rust_str(query_raw);
    let body_v = intern_rust_str(body);
    let header_fn = Value::native_function(native_req_header).0;
    let cookie_fn = Value::native_function(native_req_cookie).0;
    let query_fn = Value::native_function(native_req_query_param).0;

    let req_kv: [u64; 26] = [
        intern_rust_str("method"),
        method_v,
        intern_rust_str("path"),
        path_v,
        intern_rust_str("url"),
        url_v,
        intern_rust_str("query"),
        query_obj,
        intern_rust_str("queryParam"),
        query_fn,
        intern_rust_str("rawQuery"),
        raw_query_v,
        intern_rust_str("params"),
        params_obj,
        intern_rust_str("body"),
        body_v,
        intern_rust_str("_body"),
        body_v,
        intern_rust_str("headers"),
        headers_obj,
        intern_rust_str("header"),
        header_fn,
        intern_rust_str("cookies"),
        cookies_obj,
        intern_rust_str("cookie"),
        cookie_fn,
    ];
    let req_obj = er_aot_make_object(req_kv.as_ptr(), 13);
    unsafe { std::ptr::write_volatile(&mut ctx_roots[4], req_obj) };

    let res_obj = build_res_object();
    unsafe { std::ptr::write_volatile(&mut ctx_roots[5], res_obj) };

    let ctx_kv: [u64; 34] = [
        intern_rust_str("req"),
        req_obj,
        intern_rust_str("res"),
        res_obj,
        intern_rust_str("method"),
        method_v,
        intern_rust_str("path"),
        path_v,
        intern_rust_str("url"),
        url_v,
        intern_rust_str("query"),
        query_obj,
        intern_rust_str("rawQuery"),
        raw_query_v,
        intern_rust_str("params"),
        params_obj,
        intern_rust_str("body"),
        body_v,
        intern_rust_str("headers"),
        headers_obj,
        intern_rust_str("cookies"),
        cookies_obj,
        intern_rust_str("header"),
        Value::native_function(native_res_header).0,
        intern_rust_str("cookie"),
        cookie_fn,
        intern_rust_str("queryParam"),
        query_fn,
        intern_rust_str("status"),
        Value::native_function(native_res_status).0,
        intern_rust_str("file"),
        Value::native_function(native_context_serve_static).0,
        intern_rust_str("serveStatic"),
        Value::native_function(native_context_serve_static).0,
    ];
    let ctx_val = er_aot_make_object(ctx_kv.as_ptr(), 17);
    er_aot_pop_roots();
    ctx_val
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
    let srv_val = ACTIVE_AOT_SERVER_VAL.with(|c| c.get());
    let method = unsafe { raw_str(method_ptr, method_len) };
    let path = unsafe { raw_str(path_ptr, path_len) };
    let url = unsafe { raw_str(url_ptr, url_len) };
    let query = unsafe { raw_str(query_ptr, query_len) };
    let headers_raw = unsafe { raw_str(headers_ptr, headers_len) };
    let body = unsafe { raw_str(body_ptr, body_len) };

    ACTIVE_AOT_RESP.with(|r| r.borrow_mut().reset());

    let mut frame_roots = [Value::null().0; 5];
    frame_roots[0] = fetch_val;
    frame_roots[4] = srv_val;
    er_aot_push_roots(frame_roots.as_ptr(), frame_roots.len());

    let ctx_val = build_request_context(method, path, url, query, headers_raw, body);
    unsafe { std::ptr::write_volatile(&mut frame_roots[1], ctx_val) };

    let call_args = [ctx_val, srv_val];
    let ret_val = er_aot_call_value(fetch_val, call_args.as_ptr(), 2);
    unsafe { std::ptr::write_volatile(&mut frame_roots[2], ret_val) };

    let mut status: i32 = 200;
    let mut header_pairs: Vec<(String, String)> = Vec::new();
    let resp_body_bytes: Vec<u8>;

    let prefinished = ACTIVE_AOT_RESP.with(|r| {
        let resp = r.borrow();
        if resp.finished {
            Some((
                resp.status.unwrap_or(200),
                resp.headers.clone(),
                resp.body.clone().unwrap_or_default(),
            ))
        } else {
            None
        }
    });

    if let Some((st, hdrs, bytes)) = prefinished {
        status = st;
        header_pairs = hdrs;
        resp_body_bytes = bytes;
    } else {
        ACTIVE_AOT_RESP.with(|r| {
            let resp = r.borrow();
            if let Some(st) = resp.status {
                status = st;
            }
            header_pairs.extend(resp.headers.iter().cloned());
        });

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
            header_pairs.extend(extract_response_headers(headers_v));
            if !header_pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                header_pairs.push(("content-type".to_string(), "text/plain; charset=utf-8".to_string()));
            }
            let body_v = Value(er_aot_get_prop(ret_val, b"body".as_ptr(), 4));
            let s = if body_v.is_null() {
                String::new()
            } else if let Some(s) = body_v.as_str() {
                s.to_string()
            } else {
                body_v.to_string()
            };
            resp_body_bytes = s.into_bytes();
        } else if let Some(s) = Value(ret_val).as_str() {
            if !header_pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                header_pairs.push(("content-type".to_string(), "text/html; charset=utf-8".to_string()));
            }
            resp_body_bytes = s.as_bytes().to_vec();
        } else if Value(ret_val).is_number() || Value(ret_val).is_boolean() {
            if !header_pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                header_pairs.push(("content-type".to_string(), "text/plain; charset=utf-8".to_string()));
            }
            resp_body_bytes = Value(ret_val).to_string().into_bytes();
        } else if Value(ret_val).is_null() {
            if !header_pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                header_pairs.push(("content-type".to_string(), "text/plain; charset=utf-8".to_string()));
            }
            resp_body_bytes = b"OK".to_vec();
        } else {
            if !header_pairs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
                header_pairs.push(("content-type".to_string(), "application/json; charset=utf-8".to_string()));
            }
            resp_body_bytes = eronom_core::json::json_stringify(Value(ret_val), None).into_bytes();
        }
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
            resp_body_bytes.as_ptr() as *const c_char,
            resp_body_bytes.len(),
        );
    }

    er_aot_pop_roots();
    er_aot_tick_event_loop();
    er_aot_gc_safepoint();
}

extern "C" fn aot_http_event_loop_timer(_timer: *mut c_void) {
    er_aot_tick_event_loop();
    er_aot_gc_safepoint();
}

/// Starts the single-threaded `uWebSockets` server for a GC-managed Eronom server config object `{ port, fetch }`.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_serve(config_val: u64) -> u64 {
    let mut cfg_roots = [config_val, Value::null().0, Value::null().0];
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

    let srv_kv: [u64; 6] = [
        intern_rust_str("port"),
        Value::number(port as f64).0,
        intern_rust_str("hostname"),
        intern_rust_str("0.0.0.0"),
        intern_rust_str("fetch"),
        fetch_val,
    ];
    let srv_val = er_aot_make_object(srv_kv.as_ptr(), 3);
    unsafe { std::ptr::write_volatile(&mut cfg_roots[2], srv_val) };

    let prev_srv = ACTIVE_AOT_SERVER_VAL.with(|c| c.replace(srv_val));
    unsafe {
        er_http_create_timer(10, aot_http_event_loop_timer);
        er_clif_aot_serve(port, aot_http_request_handler, fetch_val as usize as *mut c_void);
    }
    ACTIVE_AOT_SERVER_VAL.with(|c| c.set(prev_srv));

    er_aot_pop_roots();
    srv_val
}

fn resolve_http_aot_symbol(name: &str) -> Option<*const ()> {
    match name {
        "er_aot_serve" => Some(er_aot_serve as *const ()),
        _ => None,
    }
}

pub fn run_http_stub() {
    set_aot_global_resolver(resolve_net_stdlib_global);
    let stub_name = if cfg!(feature = "http") {
        "eronom-http-gc-stub"
    } else {
        "eronom-http-plain-stub"
    };
    loader::run_stub_cli(stub_name, Some(resolve_http_aot_symbol));
}

#[allow(dead_code)]
fn main() {
    run_http_stub();
}
