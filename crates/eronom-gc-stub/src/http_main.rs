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
use eronom_net::http_encoding::{
    ContentEncoding, StreamEncoder, is_compressible_mime, negotiate_content_encoding,
    prepare_streaming_compression,
};
use eronom_net::natives::resolve_net_stdlib_global;
use eronom_net::zlib::FlushMode;
use eronom_net::{
    er_clif_aot_begin_stream, er_clif_aot_end_stream, er_clif_aot_serve, er_clif_aot_write_chunk,
    er_clif_aot_write_response, er_http_create_timer,
};

#[global_allocator]
static GLOBAL: eronom_core::alloc::MiMalloc = eronom_core::alloc::MiMalloc;

#[derive(Default)]
struct AotRequestSnapshot {
    method: String,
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
    precompressed: bool,
    stream_started: bool,
    stream_ended: bool,
    res_token: usize,
    stream_encoder: Option<StreamEncoder>,
}

impl AotResponseState {
    fn reset(&mut self) {
        self.status = None;
        self.headers.clear();
        self.body = None;
        self.finished = false;
        self.precompressed = false;
        self.stream_started = false;
        self.stream_ended = false;
        self.res_token = 0;
        self.stream_encoder = None;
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

fn read_fresh_aot_sidecar(resolved: &std::path::Path, ext: &str) -> Option<Vec<u8>> {
    let src_mtime = std::fs::metadata(resolved)
        .and_then(|m| m.modified())
        .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
    let mut sidecar_os = resolved.as_os_str().to_os_string();
    sidecar_os.push(".");
    sidecar_os.push(ext);
    let sidecar_path = std::path::Path::new(&sidecar_os);
    let meta = std::fs::metadata(sidecar_path).ok()?;
    if !meta.is_file() || meta.modified().unwrap_or(std::time::SystemTime::UNIX_EPOCH) < src_mtime {
        return None;
    }
    let bytes = std::fs::read(sidecar_path).ok()?;
    if bytes.is_empty() { None } else { Some(bytes) }
}

fn active_request_negotiated_encoding() -> ContentEncoding {
    ACTIVE_AOT_REQ.with(|req| {
        let r = req.borrow();
        let ae = r
            .headers
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case("accept-encoding"))
            .map(|(_, v)| v.as_str());
        negotiate_content_encoding(ae)
    })
}

fn apply_aot_body_compression(
    accept_encoding: Option<&str>,
    header_pairs: &mut Vec<(String, String)>,
    body: &mut Vec<u8>,
) {
    let has_vary_ae = header_pairs.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("vary")
            && (v.trim() == "*" || v.to_ascii_lowercase().contains("accept-encoding"))
    });
    if !has_vary_ae {
        header_pairs.push(("vary".to_string(), "Accept-Encoding".to_string()));
    }
    let negotiated = negotiate_content_encoding(accept_encoding);
    if let (Some(compressed), Some(enc_val)) = (negotiated.compress_fast(body), negotiated.header_value()) {
        header_pairs.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        header_pairs.push(("content-encoding".to_string(), enc_val.to_string()));
        *body = compressed;
    }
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
    let mime = mime_type_for_path(resolved.to_string_lossy().as_ref());
    if is_compressible_mime(mime) {
        let negotiated = active_request_negotiated_encoding();
        if let Some(sidecar_ext) = negotiated.sidecar_ext() {
            if let Some(sidecar_bytes) = read_fresh_aot_sidecar(&resolved, sidecar_ext) {
                if let Some(enc_val) = negotiated.header_value() {
                    ACTIVE_AOT_RESP.with(|r| {
                        let mut resp = r.borrow_mut();
                        resp.headers.push(("vary".to_string(), "Accept-Encoding".to_string()));
                        resp.headers.push(("content-encoding".to_string(), enc_val.to_string()));
                        resp.precompressed = true;
                    });
                    finish_aot_response(sidecar_bytes, mime, None);
                    return Value::null();
                }
            }
        }
    }
    match std::fs::read(&resolved) {
        Ok(bytes) => {
            finish_aot_response(bytes, mime, None);
        }
        Err(_) => {
            finish_aot_response(b"{\"error\":\"Not Found\"}".to_vec(), "application/json; charset=utf-8", Some(&Value::number(404.0)));
        }
    }
    Value::null()
}

fn ensure_aot_stream_started(status_opt: Option<i32>, content_type_opt: Option<&str>) -> Option<*mut c_void> {
    let (is_head, accept_encoding) = ACTIVE_AOT_REQ.with(|req| {
        let r = req.borrow();
        let ae = r
            .headers
            .iter()
            .rev()
            .find(|(k, _)| k.eq_ignore_ascii_case("accept-encoding"))
            .map(|(_, v)| v.clone());
        (r.method.eq_ignore_ascii_case("HEAD"), ae)
    });
    let (already_started, already_ended, token_ptr, status, header_pairs) = ACTIVE_AOT_RESP.with(|r| {
        let mut resp = r.borrow_mut();
        if resp.stream_ended || (resp.finished && !resp.stream_started) {
            return (resp.stream_started, true, std::ptr::null_mut(), 200, Vec::new());
        }
        if resp.stream_started {
            return (true, false, resp.res_token as *mut c_void, 200, Vec::new());
        }
        if let Some(st) = status_opt {
            resp.status = Some(st);
        }
        let default_ct = content_type_opt
            .filter(|s| !s.is_empty())
            .unwrap_or("text/html; charset=utf-8");
        if !resp.headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-type")) {
            resp.headers.push(("content-type".to_string(), default_ct.to_string()));
        }
        let st = resp.status.unwrap_or(200);
        resp.stream_encoder = prepare_streaming_compression(
            st as u16,
            is_head,
            default_ct,
            accept_encoding.as_deref(),
            &mut resp.headers,
        );
        let hdrs = resp.headers.clone();
        let tok = resp.res_token as *mut c_void;
        resp.stream_started = true;
        resp.finished = true;
        (false, false, tok, st, hdrs)
    });
    if already_ended || token_ptr.is_null() {
        return None;
    }
    if already_started {
        return Some(token_ptr);
    }
    let key_ptrs: Vec<*const c_char> = header_pairs.iter().map(|(k, _)| k.as_ptr() as *const c_char).collect();
    let key_lens: Vec<usize> = header_pairs.iter().map(|(k, _)| k.len()).collect();
    let val_ptrs: Vec<*const c_char> = header_pairs.iter().map(|(_, v)| v.as_ptr() as *const c_char).collect();
    let val_lens: Vec<usize> = header_pairs.iter().map(|(_, v)| v.len()).collect();
    let ok = unsafe {
        er_clif_aot_begin_stream(
            token_ptr,
            status,
            key_ptrs.as_ptr(),
            key_lens.as_ptr(),
            val_ptrs.as_ptr(),
            val_lens.as_ptr(),
            header_pairs.len(),
        )
    };
    if ok { Some(token_ptr) } else { None }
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

fn slice_shell_closing_tags(bytes: &[u8]) -> (&[u8], &[u8]) {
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

fn native_context_stream_start(args: Vec<Value>) -> Value {
    let mut status_opt = None;
    let mut ct_storage: Option<String> = None;
    if let Some(&first) = args.first() {
        if first.is_number() {
            let n = first.as_number() as i32;
            if n > 0 {
                status_opt = Some(n);
            }
            if let Some(ct) = args.get(1).and_then(|v| v.as_str()) {
                ct_storage = Some(ct.to_string());
            }
        } else if let Some(ct) = first.as_str() {
            ct_storage = Some(ct.to_string());
        }
    }
    let ok = ensure_aot_stream_started(status_opt, ct_storage.as_deref()).is_some();
    Value::boolean(ok)
}

fn write_aot_stream_chunk(tok: *mut c_void, bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    let compressed = ACTIVE_AOT_RESP.with(|r| {
        r.borrow_mut()
            .stream_encoder
            .as_mut()
            .and_then(|enc| enc.push(bytes, FlushMode::Sync))
    });
    let payload: &[u8] = compressed.as_deref().unwrap_or(bytes);
    if payload.is_empty() {
        return true;
    }
    unsafe { er_clif_aot_write_chunk(tok, payload.as_ptr() as *const c_char, payload.len()) }
}

fn finish_aot_stream(tok: *mut c_void, tail_bytes: &[u8]) -> bool {
    let enc_opt = ACTIVE_AOT_RESP.with(|r| r.borrow_mut().stream_encoder.take());
    if let Some(mut enc) = enc_opt {
        let final_payload = enc.push(tail_bytes, FlushMode::Finish).unwrap_or_default();
        unsafe {
            er_clif_aot_end_stream(
                tok,
                final_payload.as_ptr() as *const c_char,
                final_payload.len(),
            )
        }
    } else {
        unsafe { er_clif_aot_end_stream(tok, tail_bytes.as_ptr() as *const c_char, tail_bytes.len()) }
    }
}

fn native_context_stream_write(args: Vec<Value>) -> Value {
    let Some(tok) = ensure_aot_stream_started(None, None) else {
        return Value::boolean(false);
    };
    let Some(&chunk_val) = args.first() else {
        return Value::boolean(true);
    };
    let bytes = value_as_bytes(chunk_val);
    Value::boolean(write_aot_stream_chunk(tok, &bytes))
}

fn native_context_stream_shell(args: Vec<Value>) -> Value {
    let Some(path_str) = args.first().and_then(|v| v.as_str()) else {
        return Value(intern_rust_str(""));
    };
    let Some(resolved) = resolve_safe_static_path(path_str) else {
        return Value(intern_rust_str(""));
    };
    let Ok(bytes) = std::fs::read(&resolved) else {
        return Value(intern_rust_str(""));
    };
    let (prefix, tail) = slice_shell_closing_tags(&bytes);
    if let Some(tok) = ensure_aot_stream_started(None, Some("text/html; charset=utf-8")) {
        let _ = write_aot_stream_chunk(tok, prefix);
    }
    let tail_str = std::str::from_utf8(tail).unwrap_or("</body></html>");
    Value::string(get_or_create_string(tail_str))
}

fn native_context_stream_end(args: Vec<Value>) -> Value {
    let Some(tok) = ensure_aot_stream_started(None, None) else {
        return Value::boolean(false);
    };
    let bytes = args.first().copied().map(value_as_bytes).unwrap_or_default();
    let ok = finish_aot_stream(tok, &bytes);
    ACTIVE_AOT_RESP.with(|r| {
        let mut resp = r.borrow_mut();
        resp.stream_ended = true;
        resp.finished = true;
    });
    Value::boolean(ok)
}

fn build_res_object() -> u64 {
    let kv: [u64; 38] = [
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
        intern_rust_str("streamStart"),
        Value::native_function(native_context_stream_start).0,
        intern_rust_str("streamWrite"),
        Value::native_function(native_context_stream_write).0,
        intern_rust_str("streamShell"),
        Value::native_function(native_context_stream_shell).0,
        intern_rust_str("streamEnd"),
        Value::native_function(native_context_stream_end).0,
    ];
    er_aot_make_object(kv.as_ptr(), 19)
}

fn build_request_context(
    method: &str,
    path: &str,
    url: &str,
    query_raw: &str,
    headers_raw: &str,
    body: &str,
) -> u64 {
    let mut snap = AotRequestSnapshot {
        method: method.to_string(),
        ..Default::default()
    };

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

    let ctx_kv: [u64; 42] = [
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
        intern_rust_str("streamStart"),
        Value::native_function(native_context_stream_start).0,
        intern_rust_str("streamWrite"),
        Value::native_function(native_context_stream_write).0,
        intern_rust_str("streamShell"),
        Value::native_function(native_context_stream_shell).0,
        intern_rust_str("streamEnd"),
        Value::native_function(native_context_stream_end).0,
    ];
    let ctx_val = er_aot_make_object(ctx_kv.as_ptr(), 21);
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

    ACTIVE_AOT_RESP.with(|r| {
        let mut resp = r.borrow_mut();
        resp.reset();
        resp.res_token = res_token as usize;
    });

    let mut frame_roots = [Value::null().0; 5];
    frame_roots[0] = fetch_val;
    frame_roots[4] = srv_val;
    er_aot_push_roots(frame_roots.as_ptr(), frame_roots.len());

    let ctx_val = build_request_context(method, path, url, query, headers_raw, body);
    unsafe { std::ptr::write_volatile(&mut frame_roots[1], ctx_val) };

    let call_args = [ctx_val, srv_val];
    let ret_val = er_aot_call_value(fetch_val, call_args.as_ptr(), 2);
    unsafe { std::ptr::write_volatile(&mut frame_roots[2], ret_val) };

    let (stream_started, stream_ended, stream_tok) = ACTIVE_AOT_RESP.with(|r| {
        let resp = r.borrow();
        (resp.stream_started, resp.stream_ended, resp.res_token)
    });
    if stream_started {
        if !stream_ended && stream_tok != 0 {
            let _ = finish_aot_stream(stream_tok as *mut c_void, b"");
        }
        ACTIVE_AOT_RESP.with(|r| r.borrow_mut().reset());
        er_aot_pop_roots();
        er_aot_tick_event_loop();
        er_aot_gc_safepoint();
        return;
    }

    let mut status: i32 = 200;
    let mut header_pairs: Vec<(String, String)> = Vec::new();
    let mut resp_body_bytes: Vec<u8>;
    let mut precompressed = false;

    let prefinished = ACTIVE_AOT_RESP.with(|r| {
        let resp = r.borrow();
        if resp.finished {
            Some((
                resp.status.unwrap_or(200),
                resp.headers.clone(),
                resp.body.clone().unwrap_or_default(),
                resp.precompressed,
            ))
        } else {
            None
        }
    });

    if let Some((st, hdrs, bytes, was_precompressed)) = prefinished {
        status = st;
        header_pairs = hdrs;
        resp_body_bytes = bytes;
        precompressed = was_precompressed;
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

    let effective_ct = header_pairs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("");
    let has_encoding_or_range = header_pairs.iter().any(|(k, _)| {
        k.eq_ignore_ascii_case("content-encoding") || k.eq_ignore_ascii_case("content-range")
    });
    let no_transform = header_pairs.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cache-control") && v.to_ascii_lowercase().contains("no-transform")
    });
    let compressible = !precompressed
        && !method.eq_ignore_ascii_case("HEAD")
        && !matches!(status, 100..=199 | 204 | 304)
        && !has_encoding_or_range
        && !no_transform
        && is_compressible_mime(effective_ct);

    if compressible {
        let accept_encoding = ACTIVE_AOT_REQ.with(|req| {
            req.borrow()
                .headers
                .iter()
                .rev()
                .find(|(k, _)| k.eq_ignore_ascii_case("accept-encoding"))
                .map(|(_, v)| v.clone())
        });
        apply_aot_body_compression(
            accept_encoding.as_deref(),
            &mut header_pairs,
            &mut resp_body_bytes,
        );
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

    ACTIVE_AOT_RESP.with(|r| r.borrow_mut().reset());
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

#[cfg(test)]
mod tests {
    use super::{apply_aot_body_compression, prepare_streaming_compression, slice_shell_closing_tags};
    use eronom_net::zlib::FlushMode;

    #[test]
    fn test_slice_shell_closing_tags_splits_case_insensitive_end() {
        let html = b"<!DOCTYPE html><html><body><h1>Shell</h1></BODY>\n</html>\n";
        let (prefix, tail) = slice_shell_closing_tags(html);
        assert_eq!(prefix, b"<!DOCTYPE html><html><body><h1>Shell</h1>");
        assert_eq!(tail, b"</BODY>\n</html>\n");

        let no_tail = b"<div>Fragment Only</div>";
        let (p2, t2) = slice_shell_closing_tags(no_tail);
        assert_eq!(p2, no_tail);
        assert!(t2.is_empty());
    }

    #[test]
    fn test_apply_aot_body_compression_supports_br_gzip_and_deflate() {
        let payload = "<p>AOT HTTP compression payload repeated cleanly across entries.</p>"
            .repeat(12)
            .into_bytes();

        let mut hdrs_zst = vec![("content-length".to_string(), payload.len().to_string())];
        let mut body_zst = payload.clone();
        apply_aot_body_compression(Some("gzip, deflate, br, zstd"), &mut hdrs_zst, &mut body_zst);
        assert!(hdrs_zst.iter().any(|(k, v)| k == "content-encoding" && v == "zstd"));
        assert!(!hdrs_zst.iter().any(|(k, _)| k == "content-length"));
        assert_eq!(
            eronom_net::zstd::decompress(&body_zst, payload.len() + 64).as_deref(),
            Some(payload.as_slice())
        );

        let mut hdrs_br = vec![("content-length".to_string(), payload.len().to_string())];
        let mut body_br = payload.clone();
        apply_aot_body_compression(Some("gzip, deflate, br"), &mut hdrs_br, &mut body_br);
        assert!(hdrs_br.iter().any(|(k, v)| k == "content-encoding" && v == "br"));
        assert!(!hdrs_br.iter().any(|(k, _)| k == "content-length"));
        assert_eq!(
            eronom_net::brotli::decompress(&body_br, payload.len() + 64).as_deref(),
            Some(payload.as_slice())
        );

        let mut hdrs_gz = vec![("content-length".to_string(), payload.len().to_string())];
        let mut body_gz = payload.clone();
        apply_aot_body_compression(Some("gzip, deflate"), &mut hdrs_gz, &mut body_gz);
        assert!(hdrs_gz.iter().any(|(k, v)| k == "content-encoding" && v == "gzip"));
        assert_eq!(
            eronom_net::deflate::gzip_decompress(&body_gz, payload.len() + 64).as_deref(),
            Some(payload.as_slice())
        );

        let mut hdrs_df = vec![("Vary".to_string(), "Accept-Encoding".to_string())];
        let mut body_df = payload.clone();
        apply_aot_body_compression(Some("deflate"), &mut hdrs_df, &mut body_df);
        assert!(hdrs_df.iter().any(|(k, v)| k == "content-encoding" && v == "deflate"));
        assert_eq!(hdrs_df.iter().filter(|(k, _)| k.eq_ignore_ascii_case("vary")).count(), 1);
        assert_eq!(
            eronom_net::deflate::zlib_decompress(&body_df, payload.len() + 64).as_deref(),
            Some(payload.as_slice())
        );

        let mut hdrs_id = Vec::new();
        let mut body_id = payload.clone();
        apply_aot_body_compression(None, &mut hdrs_id, &mut body_id);
        assert!(!hdrs_id.iter().any(|(k, _)| k == "content-encoding"));
        assert_eq!(body_id, payload);
    }

    #[test]
    fn test_prepare_streaming_compression_roundtrip_gzip_and_deflate() {
        let chunks = [
            b"<section>Streaming chunk 1 repeated text. </section>".as_slice(),
            b"<section>Streaming chunk 2 repeated text. </section>".as_slice(),
            b"<section>Streaming chunk 3 repeated text. </section>".as_slice(),
        ];
        let full: Vec<u8> = chunks.iter().flat_map(|c| c.iter().copied()).collect();

        let mut hdrs_gz = vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())];
        let mut enc_gz = prepare_streaming_compression(
            200,
            false,
            "text/html; charset=utf-8",
            Some("gzip, deflate, br"),
            &mut hdrs_gz,
        )
        .expect("gzip stream encoder");
        assert!(hdrs_gz.iter().any(|(k, v)| k == "content-encoding" && v == "gzip"));
        let mut wire_gz = Vec::new();
        for c in chunks {
            wire_gz.extend_from_slice(&enc_gz.push(c, FlushMode::Sync).unwrap());
        }
        wire_gz.extend_from_slice(&enc_gz.finish().unwrap());
        assert_eq!(
            eronom_net::deflate::gzip_decompress(&wire_gz, full.len() + 64).as_deref(),
            Some(full.as_slice())
        );

        let mut hdrs_df = vec![("content-type".to_string(), "text/plain".to_string())];
        let mut enc_df = prepare_streaming_compression(
            200,
            false,
            "text/plain",
            Some("deflate"),
            &mut hdrs_df,
        )
        .expect("deflate stream encoder");
        assert!(hdrs_df.iter().any(|(k, v)| k == "content-encoding" && v == "deflate"));
        let mut wire_df = Vec::new();
        for c in chunks {
            wire_df.extend_from_slice(&enc_df.push(c, FlushMode::Sync).unwrap());
        }
        wire_df.extend_from_slice(&enc_df.finish().unwrap());
        assert_eq!(
            eronom_net::deflate::zlib_decompress(&wire_df, full.len() + 64).as_deref(),
            Some(full.as_slice())
        );

        let mut hdrs_zst = vec![("content-type".to_string(), "text/html; charset=utf-8".to_string())];
        let mut enc_zst = prepare_streaming_compression(
            200,
            false,
            "text/html; charset=utf-8",
            Some("gzip, deflate, br, zstd"),
            &mut hdrs_zst,
        )
        .expect("zstd stream encoder");
        assert!(hdrs_zst.iter().any(|(k, v)| k == "content-encoding" && v == "zstd"));
        let mut wire_zst = Vec::new();
        for c in chunks {
            wire_zst.extend_from_slice(&enc_zst.push(c, FlushMode::Sync).unwrap());
        }
        wire_zst.extend_from_slice(&enc_zst.finish().unwrap());
        assert_eq!(
            eronom_net::zstd::decompress(&wire_zst, full.len() + 64).as_deref(),
            Some(full.as_slice())
        );
    }
}
