use std::collections::HashMap;
use std::ffi::{c_char, c_void, CString};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;
use crate::vm::value::Value;
use super::ffi::*;
use super::types::*;
use super::utils::{
    ContentEncoding, calculate_etag, format_http_date, get_mime_type_for_extension,
    gzip_compress_if_smaller, is_compressible_mime, make_encoded_etag,
    negotiate_content_encoding, percent_decode,
};

fn read_fresh_sidecar(file_path: &Path, source_mtime: SystemTime, ext: &str) -> Option<Vec<u8>> {
    let mut sidecar_os = file_path.as_os_str().to_os_string();
    sidecar_os.push(".");
    sidecar_os.push(ext);
    let sidecar_path = Path::new(&sidecar_os);
    let meta = fs::metadata(sidecar_path).ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.modified().unwrap_or(SystemTime::UNIX_EPOCH) < source_mtime {
        return None;
    }
    let bytes = fs::read(sidecar_path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    Some(bytes)
}

pub(crate) fn resolve_candidate_in_base(base: &Path, rel: &Path) -> Option<PathBuf> {
    let candidate = base.join(rel);
    if !candidate.exists() {
        return None;
    }
    if let (Ok(canon_base), Ok(canon_cand)) = (base.canonicalize(), candidate.canonicalize()) {
        if !canon_cand.starts_with(&canon_base) {
            return None;
        }
        return Some(canon_cand);
    }
    None
}

/// Resolves a relative static/asset path safely within the running script directory or CWD.
pub fn resolve_safe_static_path(raw_path: &str) -> Option<PathBuf> {
    let normalized = raw_path.replace('\\', "/");
    let clean = normalized.trim_start_matches('/');
    if clean.is_empty() {
        return None;
    }
    let rel = Path::new(clean);
    for comp in rel.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    if let Some(script_path) = super::hmr::get_target_script_path() {
        if let Some(script_dir) = Path::new(&script_path).parent() {
            let base = if script_dir.as_os_str().is_empty() {
                Path::new(".")
            } else {
                script_dir
            };
            if let Some(found) = resolve_candidate_in_base(base, rel) {
                return Some(found);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(found) = resolve_candidate_in_base(&cwd, rel) {
            return Some(found);
        }
    }
    None
}

#[derive(Debug, PartialEq, Eq)]
pub enum RangeHeader {
    Satisfiable(u64, u64),
    Unsatisfiable,
    None,
}

pub fn parse_range_header(range_str: &str, file_len: u64) -> RangeHeader {
    let trimmed = range_str.trim();
    if !trimmed.starts_with("bytes=") {
        return RangeHeader::None;
    }
    let range_spec = &trimmed["bytes=".len()..];
    let first_range = range_spec.split(',').next().unwrap_or("").trim();
    if let Some(dash_pos) = first_range.find('-') {
        let start_str = first_range[..dash_pos].trim();
        let end_str = first_range[dash_pos + 1..].trim();

        if start_str.is_empty() {
            if let Ok(suffix_len) = end_str.parse::<u64>() {
                if suffix_len == 0 {
                    return RangeHeader::Unsatisfiable;
                }
                let start = if suffix_len >= file_len { 0 } else { file_len - suffix_len };
                let end = if file_len > 0 { file_len - 1 } else { 0 };
                return RangeHeader::Satisfiable(start, end);
            }
        } else if end_str.is_empty() {
            if let Ok(start) = start_str.parse::<u64>() {
                if start >= file_len {
                    return RangeHeader::Unsatisfiable;
                }
                let end = if file_len > 0 { file_len - 1 } else { 0 };
                return RangeHeader::Satisfiable(start, end);
            }
        } else if let (Ok(start), Ok(end)) = (start_str.parse::<u64>(), end_str.parse::<u64>()) {
            if start > end || start >= file_len {
                return RangeHeader::Unsatisfiable;
            }
            let end = end.min(if file_len > 0 { file_len - 1 } else { 0 });
            return RangeHeader::Satisfiable(start, end);
        }
    }
    RangeHeader::Unsatisfiable
}

pub fn serve_static_file(
    res_ptr: *mut c_void,
    file_path: &Path,
    req_headers: &HashMap<String, String>,
) -> bool {
    if !file_path.exists() || !file_path.is_file() {
        return false;
    }

    let metadata = match fs::metadata(file_path) {
        Ok(m) => m,
        Err(_) => return false,
    };

    let file_len = metadata.len();
    let mtime = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    let etag = calculate_etag(file_len, mtime);
    let last_modified = format_http_date(mtime);

    let ext = file_path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mime = get_mime_type_for_extension(ext);
    let compressible = is_compressible_mime(mime);
    let is_head = ACTIVE_REQUEST_METHOD.with(|m| m.borrow().eq_ignore_ascii_case("HEAD"));
    let negotiated = if compressible && !is_head {
        negotiate_content_encoding(req_headers.get("accept-encoding").map(String::as_str))
    } else {
        ContentEncoding::Identity
    };
    let br_etag = make_encoded_etag(&etag, ContentEncoding::Br);
    let gzip_etag = make_encoded_etag(&etag, ContentEncoding::Gzip);
    let active_request_etag = make_encoded_etag(&etag, negotiated);

    let send_304 = |res_ptr: *mut c_void, etag_str: &str| {
        unsafe {
            let status = c"304 Not Modified";
            er_http_response_write_status(res_ptr, status.as_ptr(), status.to_bytes().len());
            let etag_key = c"ETag";
            if let Ok(etag_val) = CString::new(etag_str) {
                er_http_response_write_header(res_ptr, etag_key.as_ptr(), etag_key.to_bytes().len(), etag_val.as_ptr(), etag_val.as_bytes().len());
            }
            if compressible {
                let vary_k = c"Vary";
                let vary_v = c"Accept-Encoding";
                er_http_response_write_header(res_ptr, vary_k.as_ptr(), vary_k.to_bytes().len(), vary_v.as_ptr(), vary_v.to_bytes().len());
            }
            er_http_response_end(res_ptr, b"".as_ptr() as *const c_char, 0);
        }
    };

    // 1. Conditional GET: If-None-Match
    if let Some(if_none_match) = req_headers.get("if-none-match") {
        let trimmed = if_none_match.trim();
        let matched_etag = if trimmed == "*" {
            Some(active_request_etag.as_str())
        } else if if_none_match.contains(&br_etag) {
            Some(br_etag.as_str())
        } else if if_none_match.contains(&gzip_etag) {
            Some(gzip_etag.as_str())
        } else if if_none_match.contains(&etag) {
            Some(etag.as_str())
        } else {
            None
        };
        if let Some(tag) = matched_etag {
            send_304(res_ptr, tag);
            return true;
        }
    }

    // 2. Conditional GET: If-Modified-Since
    if let Some(if_mod_since) = req_headers.get("if-modified-since") {
        if if_mod_since.trim() == last_modified.as_str() {
            send_304(res_ptr, &active_request_etag);
            return true;
        }
    }

    // 3. Range Requests
    if let Some(range_header) = req_headers.get("range") {
        match parse_range_header(range_header, file_len) {
            RangeHeader::Satisfiable(start, end) => {
                let chunk_len = (end - start + 1) as usize;
                let mut buffer = vec![0u8; chunk_len];
                use std::io::{Read, Seek, SeekFrom};
                if let Ok(mut f) = fs::File::open(file_path) {
                    if f.seek(SeekFrom::Start(start)).is_ok() && f.read_exact(&mut buffer).is_ok() {
                        unsafe {
                            let status = CString::new("206 Partial Content").unwrap();
                            er_http_response_write_status(res_ptr, status.as_ptr(), status.as_bytes().len());
                            
                            let ct_k = CString::new("Content-Type").unwrap();
                            let ct_v = CString::new(mime).unwrap();
                            er_http_response_write_header(res_ptr, ct_k.as_ptr(), ct_k.as_bytes().len(), ct_v.as_ptr(), ct_v.as_bytes().len());
                            
                            let cr_k = CString::new("Content-Range").unwrap();
                            let cr_v = CString::new(format!("bytes {}-{}/{}", start, end, file_len)).unwrap();
                            er_http_response_write_header(res_ptr, cr_k.as_ptr(), cr_k.as_bytes().len(), cr_v.as_ptr(), cr_v.as_bytes().len());
                            
                            let cl_k = CString::new("Content-Length").unwrap();
                            let cl_v = CString::new(format!("{}", chunk_len)).unwrap();
                            er_http_response_write_header(res_ptr, cl_k.as_ptr(), cl_k.as_bytes().len(), cl_v.as_ptr(), cl_v.as_bytes().len());

                            let ar_k = CString::new("Accept-Ranges").unwrap();
                            let ar_v = CString::new("bytes").unwrap();
                            er_http_response_write_header(res_ptr, ar_k.as_ptr(), ar_k.as_bytes().len(), ar_v.as_ptr(), ar_v.as_bytes().len());

                            let etag_k = CString::new("ETag").unwrap();
                            let etag_v = CString::new(etag).unwrap();
                            er_http_response_write_header(res_ptr, etag_k.as_ptr(), etag_k.as_bytes().len(), etag_v.as_ptr(), etag_v.as_bytes().len());

                            er_http_response_end(res_ptr, buffer.as_ptr() as *const c_char, buffer.len());
                        }
                        return true;
                    }
                }
            }
            RangeHeader::Unsatisfiable => {
                unsafe {
                    let status = CString::new("416 Range Not Satisfiable").unwrap();
                    er_http_response_write_status(res_ptr, status.as_ptr(), status.as_bytes().len());
                    let cr_k = CString::new("Content-Range").unwrap();
                    let cr_v = CString::new(format!("bytes */{}", file_len)).unwrap();
                    er_http_response_write_header(res_ptr, cr_k.as_ptr(), cr_k.as_bytes().len(), cr_v.as_ptr(), cr_v.as_bytes().len());
                    er_http_response_end(res_ptr, b"".as_ptr() as *const c_char, 0);
                }
                return true;
            }
            RangeHeader::None => {}
        }
    }

    // 4. Full file response (prefer precompressed .br / .gz sidecar, then fast runtime compression)
    let sidecar_payload = negotiated
        .sidecar_ext()
        .and_then(|side_ext| read_fresh_sidecar(file_path, mtime, side_ext));

    let response_payload: Option<(Vec<u8>, ContentEncoding)> = if let Some(sidecar) = sidecar_payload {
        Some((sidecar, negotiated))
    } else if let Ok(content) = fs::read(file_path) {
        match negotiated {
            ContentEncoding::Br => match eronom_net::brotli::compress_if_smaller(
                &content,
                eronom_net::brotli::BROTLI_FAST_QUALITY,
            ) {
                Some(br) => Some((br, ContentEncoding::Br)),
                None => Some((content, ContentEncoding::Identity)),
            },
            ContentEncoding::Gzip => match gzip_compress_if_smaller(&content) {
                Some(gz) => Some((gz, ContentEncoding::Gzip)),
                None => Some((content, ContentEncoding::Identity)),
            },
            ContentEncoding::Identity => Some((content, ContentEncoding::Identity)),
        }
    } else {
        None
    };

    if let Some((body_vec, applied_encoding)) = response_payload {
        let active_etag = make_encoded_etag(&etag, applied_encoding);
        unsafe {
            let status = c"200 OK";
            er_http_response_write_status(res_ptr, status.as_ptr(), status.to_bytes().len());

            let ct_k = c"Content-Type";
            if let Ok(ct_v) = CString::new(mime) {
                er_http_response_write_header(res_ptr, ct_k.as_ptr(), ct_k.to_bytes().len(), ct_v.as_ptr(), ct_v.as_bytes().len());
            }

            if compressible {
                let vary_k = c"Vary";
                let vary_v = c"Accept-Encoding";
                er_http_response_write_header(res_ptr, vary_k.as_ptr(), vary_k.to_bytes().len(), vary_v.as_ptr(), vary_v.to_bytes().len());
            }

            if let Some(enc_val) = applied_encoding.header_value() {
                let ce_k = c"Content-Encoding";
                if let Ok(ce_v) = CString::new(enc_val) {
                    er_http_response_write_header(res_ptr, ce_k.as_ptr(), ce_k.to_bytes().len(), ce_v.as_ptr(), ce_v.as_bytes().len());
                }
            }

            let ar_k = c"Accept-Ranges";
            let ar_v = c"bytes";
            er_http_response_write_header(res_ptr, ar_k.as_ptr(), ar_k.to_bytes().len(), ar_v.as_ptr(), ar_v.to_bytes().len());

            let etag_k = c"ETag";
            if let Ok(etag_v) = CString::new(active_etag.as_str()) {
                er_http_response_write_header(res_ptr, etag_k.as_ptr(), etag_k.to_bytes().len(), etag_v.as_ptr(), etag_v.as_bytes().len());
            }

            let lm_k = c"Last-Modified";
            if let Ok(lm_v) = CString::new(last_modified.as_str()) {
                er_http_response_write_header(res_ptr, lm_k.as_ptr(), lm_k.to_bytes().len(), lm_v.as_ptr(), lm_v.as_bytes().len());
            }

            let is_immutable_asset = ACTIVE_REQUEST_PATH.with(|p| p.borrow().starts_with("/assets/"));
            if is_immutable_asset {
                let cc_k = c"Cache-Control";
                let cc_v = c"public, max-age=31536000, immutable";
                er_http_response_write_header(res_ptr, cc_k.as_ptr(), cc_k.to_bytes().len(), cc_v.as_ptr(), cc_v.to_bytes().len());
            }

            er_http_response_end(res_ptr, body_vec.as_ptr() as *const c_char, body_vec.len());
        }
        return true;
    }

    false
}

pub fn native_static_route_handler(_args: Vec<Value>) -> Value {
    let already_finished = ACTIVE_RESPONSE_STATE.with(|s| s.borrow().finished);
    if already_finished {
        return Value::null();
    }
    let res_ptr = ACTIVE_HTTP_RESPONSE.with(|resp| resp.get());
    if res_ptr.is_null() {
        return Value::null();
    }
    let active_headers = ACTIVE_REQUEST_HEADERS.with(|h| h.borrow().clone());
    let req_path = ACTIVE_REQUEST_PATH.with(|p| p.borrow().clone());

    let mut served = false;
    STATIC_MOUNTS.with(|mounts| {
        for (prefix, root) in mounts.borrow().iter() {
            if req_path == *prefix || req_path.starts_with(&format!("{}/", prefix)) {
                let rel = if req_path == *prefix {
                    ""
                } else {
                    &req_path[prefix.len() + 1..]
                };
                
                let decoded_rel = percent_decode(rel);
                if decoded_rel.contains("..") {
                    continue;
                }
                
                let base = Path::new(root);
                let mut rel_target = if decoded_rel.is_empty() {
                    base.join("index.html")
                } else {
                    base.join(&decoded_rel)
                };

                if let Some(resolved) = resolve_safe_static_path(&rel_target.to_string_lossy()) {
                    rel_target = resolved;
                    if rel_target.is_dir() {
                        rel_target = rel_target.join("index.html");
                    }
                    if rel_target.exists() && rel_target.is_file() {
                        if serve_static_file(res_ptr, &rel_target, &active_headers) {
                            served = true;
                            break;
                        }
                    }
                }
            }
        }
    });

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn test_resolve_safe_static_path_uses_script_dir_and_blocks_traversal() {
        let unique = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("eronom_static_resolve_{}", unique));
        fs::create_dir_all(dir.join("app/pages")).unwrap();
        let entry = dir.join("server.er");
        let index = dir.join("app/pages/index.html");
        fs::write(&entry, "// entry").unwrap();
        fs::write(&index, "<h1>Hi</h1>").unwrap();

        super::super::hmr::set_target_script_path(&entry.to_string_lossy());
        let resolved = resolve_safe_static_path("app/pages/index.html").expect("should resolve inside script dir");
        assert_eq!(resolved, index.canonicalize().unwrap());
        assert!(resolve_safe_static_path("../secret.txt").is_none());
        assert!(resolve_safe_static_path("app/../../etc/passwd").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
