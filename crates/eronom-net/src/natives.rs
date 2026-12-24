//! Shared BoringSSL HTTP client, cryptographic, and compression stdlib primitives for VM and AOT runtimes.

use std::cell::RefCell;
use std::collections::HashMap;

use eronom_core::gc::{
    GcData, gc_alloc_string, gc_allocate, get_or_create_string, get_pooled_map, get_pooled_vec,
};
use eronom_core::value::{MapKey, Value};

#[cfg(feature = "tls")]
use crate::ffi;
use crate::zlib::{FlushMode, StreamFormat, ZLIB_DEFAULT_LEVEL, ZLIB_MAX_LEVEL, ZlibDecoder, ZlibEncoder};
use crate::zstd::{ZSTD_FAST_LEVEL, ZstdDecoder, ZstdEncoder};

const DEFAULT_MAX_DECOMPRESS_BYTES: usize = 64 * 1024 * 1024;

fn extract_bytes(val: &Value) -> Vec<u8> {
    if let Some(s) = val.as_str() {
        s.as_bytes().to_vec()
    } else if val.is_array() {
        unsafe {
            if let GcData::Array(ref arr) = (*val.as_gc_ptr()).data {
                let mut bytes = Vec::with_capacity(arr.len());
                for item in arr {
                    bytes.push(item.as_number() as u8);
                }
                bytes
            } else {
                Vec::new()
            }
        }
    } else {
        val.to_string().into_bytes()
    }
}

fn bytes_to_value_array(bytes: &[u8]) -> Value {
    let mut arr = get_pooled_vec(bytes.len());
    for &b in bytes {
        arr.push(Value::number(b as f64));
    }
    let ptr = gc_allocate(GcData::Array(arr));
    Value::array(ptr)
}

fn parse_level_arg(args: &[Value], default_level: i32, max_level: i32) -> i32 {
    if let Some(v) = args.get(1).filter(|v| v.is_number()) {
        (v.as_number() as i32).clamp(0, max_level)
    } else {
        default_level
    }
}

fn parse_max_bytes_arg(args: &[Value]) -> usize {
    if let Some(v) = args.get(1).filter(|v| v.is_number()) {
        let n = v.as_number();
        if n.is_finite() && n >= 0.0 {
            return n as usize;
        }
    }
    DEFAULT_MAX_DECOMPRESS_BYTES
}

fn compress_bytes_value(
    args: &[Value],
    default_level: i32,
    max_level: i32,
    compress_fn: fn(&[u8], i32) -> Option<Vec<u8>>,
) -> Value {
    let Some(first) = args.first() else {
        return Value::null();
    };
    let input = extract_bytes(first);
    let level = parse_level_arg(args, default_level, max_level);
    match compress_fn(&input, level) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

fn decompress_bytes_value(
    args: &[Value],
    decompress_fn: fn(&[u8], usize) -> Option<Vec<u8>>,
) -> Value {
    let Some(first) = args.first() else {
        return Value::null();
    };
    let input = extract_bytes(first);
    let max_bytes = parse_max_bytes_arg(args);
    match decompress_fn(&input, max_bytes) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

fn decompress_text_value(
    args: &[Value],
    decompress_fn: fn(&[u8], usize) -> Option<Vec<u8>>,
) -> Value {
    let Some(first) = args.first() else {
        return Value::null();
    };
    let input = extract_bytes(first);
    let max_bytes = parse_max_bytes_arg(args);
    match decompress_fn(&input, max_bytes) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out);
            let ptr = gc_alloc_string(&text);
            Value::string(ptr)
        }
        None => Value::null(),
    }
}

pub fn native_compress_gzip(args: Vec<Value>) -> Value {
    compress_bytes_value(
        &args,
        crate::deflate::DEFLATE_FAST_LEVEL,
        crate::deflate::DEFLATE_MAX_LEVEL,
        crate::deflate::gzip_compress,
    )
}

pub fn native_decompress_gzip(args: Vec<Value>) -> Value {
    decompress_bytes_value(&args, crate::deflate::gzip_decompress)
}

pub fn native_decompress_gzip_text(args: Vec<Value>) -> Value {
    decompress_text_value(&args, crate::deflate::gzip_decompress)
}

pub fn native_compress_deflate(args: Vec<Value>) -> Value {
    compress_bytes_value(
        &args,
        crate::deflate::DEFLATE_FAST_LEVEL,
        crate::deflate::DEFLATE_MAX_LEVEL,
        crate::deflate::deflate_compress,
    )
}

pub fn native_decompress_deflate(args: Vec<Value>) -> Value {
    decompress_bytes_value(&args, crate::deflate::deflate_decompress)
}

pub fn native_decompress_deflate_text(args: Vec<Value>) -> Value {
    decompress_text_value(&args, crate::deflate::deflate_decompress)
}

pub fn native_compress_zlib(args: Vec<Value>) -> Value {
    compress_bytes_value(
        &args,
        crate::deflate::DEFLATE_FAST_LEVEL,
        crate::deflate::DEFLATE_MAX_LEVEL,
        crate::deflate::zlib_compress,
    )
}

pub fn native_decompress_zlib(args: Vec<Value>) -> Value {
    decompress_bytes_value(&args, crate::deflate::zlib_decompress)
}

pub fn native_decompress_zlib_text(args: Vec<Value>) -> Value {
    decompress_text_value(&args, crate::deflate::zlib_decompress)
}

pub fn native_compress_brotli(args: Vec<Value>) -> Value {
    compress_bytes_value(
        &args,
        crate::brotli::BROTLI_FAST_QUALITY,
        crate::brotli::BROTLI_MAX_QUALITY,
        crate::brotli::compress,
    )
}

pub fn native_decompress_brotli(args: Vec<Value>) -> Value {
    decompress_bytes_value(&args, crate::brotli::decompress)
}

pub fn native_decompress_brotli_text(args: Vec<Value>) -> Value {
    decompress_text_value(&args, crate::brotli::decompress)
}

pub fn native_zstd_version(_args: Vec<Value>) -> Value {
    let ptr = gc_alloc_string(crate::zstd::zstd_version());
    Value::string(ptr)
}

pub fn native_compress_zstd(args: Vec<Value>) -> Value {
    compress_bytes_value(&args, ZSTD_FAST_LEVEL, 22, crate::zstd::compress)
}

pub fn native_decompress_zstd(args: Vec<Value>) -> Value {
    decompress_bytes_value(&args, crate::zstd::decompress)
}

pub fn native_decompress_zstd_text(args: Vec<Value>) -> Value {
    decompress_text_value(&args, crate::zstd::decompress)
}

pub fn native_compress_zstd_with_dict(args: Vec<Value>) -> Value {
    let (Some(data_val), Some(dict_val)) = (args.first(), args.get(1)) else {
        return Value::null();
    };
    let input = extract_bytes(data_val);
    let dict = extract_bytes(dict_val);
    let level = args
        .get(2)
        .filter(|v| v.is_number())
        .map(|v| (v.as_number() as i32).clamp(0, 22))
        .unwrap_or(ZSTD_FAST_LEVEL);
    match crate::zstd::compress_with_dict(&input, &dict, level) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

fn decompress_zstd_dict_bytes(args: &[Value]) -> Option<Vec<u8>> {
    let (Some(data_val), Some(dict_val)) = (args.first(), args.get(1)) else {
        return None;
    };
    let input = extract_bytes(data_val);
    let dict = extract_bytes(dict_val);
    let max_bytes = args
        .get(2)
        .filter(|v| v.is_number())
        .map(|v| v.as_number())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_DECOMPRESS_BYTES);
    crate::zstd::decompress_with_dict(&input, &dict, max_bytes)
}

pub fn native_decompress_zstd_with_dict(args: Vec<Value>) -> Value {
    match decompress_zstd_dict_bytes(&args) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

pub fn native_decompress_zstd_text_with_dict(args: Vec<Value>) -> Value {
    match decompress_zstd_dict_bytes(&args) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out);
            Value::string(gc_alloc_string(&text))
        }
        None => Value::null(),
    }
}

pub fn native_zstd_train_dict(args: Vec<Value>) -> Value {
    let Some(samples_val) = args.first() else {
        return Value::null();
    };
    if !samples_val.is_array() {
        return Value::null();
    }
    let samples_owned: Vec<Vec<u8>> = unsafe {
        if let GcData::Array(ref arr) = (*samples_val.as_gc_ptr()).data {
            arr.iter().map(extract_bytes).collect()
        } else {
            Vec::new()
        }
    };
    let sample_refs: Vec<&[u8]> = samples_owned.iter().map(Vec::as_slice).collect();
    let max_dict_bytes = args
        .get(1)
        .filter(|v| v.is_number())
        .map(|v| v.as_number())
        .filter(|n| n.is_finite() && *n >= 256.0)
        .map(|n| (n as usize).min(1024 * 1024))
        .unwrap_or(16384);
    match crate::zstd::train_dictionary(&sample_refs, max_dict_bytes) {
        Some(dict) => bytes_to_value_array(&dict),
        None => Value::null(),
    }
}

pub fn native_checksum_crc32(args: Vec<Value>) -> Value {
    let Some(first) = args.first() else {
        return Value::number(0.0);
    };
    let data = extract_bytes(first);
    let seed = args
        .get(1)
        .filter(|v| v.is_number())
        .map(|v| v.as_number() as u32)
        .unwrap_or(0);
    Value::number(crate::deflate::crc32(seed, &data) as f64)
}

pub fn native_checksum_adler32(args: Vec<Value>) -> Value {
    let Some(first) = args.first() else {
        return Value::number(1.0);
    };
    let data = extract_bytes(first);
    let seed = args
        .get(1)
        .filter(|v| v.is_number())
        .map(|v| v.as_number() as u32)
        .unwrap_or(1);
    Value::number(crate::deflate::adler32(seed, &data) as f64)
}

enum NativeStream {
    ZlibEncoder(ZlibEncoder),
    ZlibDecoder(ZlibDecoder),
    ZstdEncoder(ZstdEncoder),
    ZstdDecoder(ZstdDecoder),
}

struct StreamRegistry {
    next_id: u64,
    slots: HashMap<u64, NativeStream>,
}

thread_local! {
    static NATIVE_STREAMS: RefCell<StreamRegistry> = RefCell::new(StreamRegistry {
        next_id: 1,
        slots: HashMap::new(),
    });
}

fn parse_stream_id(args: &[Value]) -> Option<u64> {
    let v = args.first().filter(|v| v.is_number())?;
    let n = v.as_number();
    if !n.is_finite() || n < 1.0 {
        return None;
    }
    Some(n as u64)
}

fn parse_flush_mode(val: Option<&Value>) -> FlushMode {
    match val.and_then(|v| v.as_str()) {
        Some("none") => FlushMode::None,
        Some("full") => FlushMode::Full,
        Some("finish") => FlushMode::Finish,
        _ => FlushMode::Sync,
    }
}

fn parse_optional_dict(val: Option<&Value>) -> Option<Vec<u8>> {
    let v = val?;
    if v.is_null() {
        return None;
    }
    let bytes = extract_bytes(v);
    if bytes.is_empty() { None } else { Some(bytes) }
}

fn compress_dict_bytes(args: &[Value], format: StreamFormat) -> Value {
    let (Some(data_val), Some(dict_val)) = (args.first(), args.get(1)) else {
        return Value::null();
    };
    let input = extract_bytes(data_val);
    let dict = extract_bytes(dict_val);
    let level = args
        .get(2)
        .filter(|v| v.is_number())
        .map(|v| (v.as_number() as i32).clamp(0, ZLIB_MAX_LEVEL))
        .unwrap_or(ZLIB_DEFAULT_LEVEL);
    match crate::zlib::compress_with_dict(&input, &dict, format, level) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

fn decompress_dict_bytes(args: &[Value], format: StreamFormat) -> Option<Vec<u8>> {
    let (Some(data_val), Some(dict_val)) = (args.first(), args.get(1)) else {
        return None;
    };
    let input = extract_bytes(data_val);
    let dict = extract_bytes(dict_val);
    let max_bytes = args
        .get(2)
        .filter(|v| v.is_number())
        .map(|v| v.as_number())
        .filter(|n| n.is_finite() && *n >= 0.0)
        .map(|n| n as usize)
        .unwrap_or(DEFAULT_MAX_DECOMPRESS_BYTES);
    crate::zlib::decompress_with_dict(&input, &dict, format, max_bytes)
}

pub fn native_zlib_version(_args: Vec<Value>) -> Value {
    let ptr = gc_alloc_string(crate::zlib::zlib_version());
    Value::string(ptr)
}

pub fn native_compress_zlib_with_dict(args: Vec<Value>) -> Value {
    compress_dict_bytes(&args, StreamFormat::Zlib)
}

pub fn native_decompress_zlib_with_dict(args: Vec<Value>) -> Value {
    match decompress_dict_bytes(&args, StreamFormat::Zlib) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

pub fn native_decompress_zlib_text_with_dict(args: Vec<Value>) -> Value {
    match decompress_dict_bytes(&args, StreamFormat::Zlib) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out);
            Value::string(gc_alloc_string(&text))
        }
        None => Value::null(),
    }
}

pub fn native_compress_deflate_with_dict(args: Vec<Value>) -> Value {
    compress_dict_bytes(&args, StreamFormat::Deflate)
}

pub fn native_decompress_deflate_with_dict(args: Vec<Value>) -> Value {
    match decompress_dict_bytes(&args, StreamFormat::Deflate) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

pub fn native_decompress_deflate_text_with_dict(args: Vec<Value>) -> Value {
    match decompress_dict_bytes(&args, StreamFormat::Deflate) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out);
            Value::string(gc_alloc_string(&text))
        }
        None => Value::null(),
    }
}

pub fn native_stream_create(args: Vec<Value>) -> Value {
    let Some(kind) = args.first().and_then(|v| v.as_str()) else {
        return Value::null();
    };
    let dict = parse_optional_dict(args.get(2));
    let stream = match kind {
        "gzip" | "deflate" | "zlib" => {
            let fmt = match kind {
                "gzip" => StreamFormat::Gzip,
                "deflate" => StreamFormat::Deflate,
                _ => StreamFormat::Zlib,
            };
            let level = parse_level_arg(&args, ZLIB_DEFAULT_LEVEL, ZLIB_MAX_LEVEL);
            let Some(mut enc) = ZlibEncoder::new(fmt, level) else {
                return Value::null();
            };
            if let Some(ref d) = dict {
                if !enc.set_dictionary(d) {
                    return Value::null();
                }
            }
            NativeStream::ZlibEncoder(enc)
        }
        "zstd" => {
            let level = parse_level_arg(&args, ZSTD_FAST_LEVEL, 22);
            let Some(mut enc) = ZstdEncoder::new(level) else {
                return Value::null();
            };
            if let Some(ref d) = dict {
                if !enc.set_dictionary(d) {
                    return Value::null();
                }
            }
            NativeStream::ZstdEncoder(enc)
        }
        "gunzip" | "inflate" | "unzlib" | "auto" => {
            let fmt = match kind {
                "gunzip" => StreamFormat::Gzip,
                "inflate" => StreamFormat::Deflate,
                "unzlib" => StreamFormat::Zlib,
                _ => StreamFormat::Auto,
            };
            let max_bytes = parse_max_bytes_arg(&args);
            let Some(mut dec) = ZlibDecoder::new(fmt, max_bytes) else {
                return Value::null();
            };
            if matches!(fmt, StreamFormat::Gzip | StreamFormat::Auto) {
                let _ = dec.enable_gzip_header_capture();
            }
            if let Some(ref d) = dict {
                if !dec.set_dictionary(d) {
                    return Value::null();
                }
            }
            NativeStream::ZlibDecoder(dec)
        }
        "unzstd" => {
            let max_bytes = parse_max_bytes_arg(&args);
            let Some(mut dec) = ZstdDecoder::new(max_bytes) else {
                return Value::null();
            };
            if let Some(ref d) = dict {
                if !dec.set_dictionary(d) {
                    return Value::null();
                }
            }
            NativeStream::ZstdDecoder(dec)
        }
        _ => return Value::null(),
    };

    let id = NATIVE_STREAMS.with(|reg| {
        let mut reg = reg.borrow_mut();
        let id = reg.next_id;
        reg.next_id = reg.next_id.wrapping_add(1).max(1);
        reg.slots.insert(id, stream);
        id
    });
    Value::number(id as f64)
}

fn stream_push_bytes(args: &[Value]) -> Option<Vec<u8>> {
    let id = parse_stream_id(args)?;
    let data = args.get(1).map(extract_bytes).unwrap_or_default();
    let flush = parse_flush_mode(args.get(2));
    NATIVE_STREAMS.with(|reg| {
        let mut reg = reg.borrow_mut();
        match reg.slots.get_mut(&id)? {
            NativeStream::ZlibEncoder(enc) => enc.push(&data, flush),
            NativeStream::ZlibDecoder(dec) => dec.push(&data),
            NativeStream::ZstdEncoder(enc) => enc.push(&data, flush),
            NativeStream::ZstdDecoder(dec) => dec.push(&data),
        }
    })
}

pub fn native_stream_push(args: Vec<Value>) -> Value {
    match stream_push_bytes(&args) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

pub fn native_stream_push_text(args: Vec<Value>) -> Value {
    match stream_push_bytes(&args) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out);
            Value::string(gc_alloc_string(&text))
        }
        None => Value::null(),
    }
}

fn stream_finish_bytes(args: &[Value]) -> Option<Vec<u8>> {
    let id = parse_stream_id(args)?;
    NATIVE_STREAMS.with(|reg| {
        let mut reg = reg.borrow_mut();
        match reg.slots.get_mut(&id)? {
            NativeStream::ZlibEncoder(enc) => enc.finish(),
            NativeStream::ZlibDecoder(dec) => dec.finish(),
            NativeStream::ZstdEncoder(enc) => enc.finish(),
            NativeStream::ZstdDecoder(dec) => dec.finish(),
        }
    })
}

pub fn native_stream_finish(args: Vec<Value>) -> Value {
    match stream_finish_bytes(&args) {
        Some(out) => bytes_to_value_array(&out),
        None => Value::null(),
    }
}

pub fn native_stream_finish_text(args: Vec<Value>) -> Value {
    match stream_finish_bytes(&args) {
        Some(out) => {
            let text = String::from_utf8_lossy(&out);
            Value::string(gc_alloc_string(&text))
        }
        None => Value::null(),
    }
}

pub fn native_stream_reset(args: Vec<Value>) -> Value {
    let Some(id) = parse_stream_id(&args) else {
        return Value::boolean(false);
    };
    let dict = parse_optional_dict(args.get(1));
    let ok = NATIVE_STREAMS.with(|reg| {
        let mut reg = reg.borrow_mut();
        match reg.slots.get_mut(&id) {
            Some(NativeStream::ZlibEncoder(enc)) => {
                if !enc.reset() {
                    return false;
                }
                if let Some(ref d) = dict {
                    enc.set_dictionary(d)
                } else {
                    true
                }
            }
            Some(NativeStream::ZlibDecoder(dec)) => dec.reset(dict.as_deref()),
            Some(NativeStream::ZstdEncoder(enc)) => {
                if let Some(ref d) = dict {
                    enc.reset_with_dictionary(Some(d))
                } else {
                    enc.reset()
                }
            }
            Some(NativeStream::ZstdDecoder(dec)) => dec.reset(dict.as_deref()),
            None => false,
        }
    });
    Value::boolean(ok)
}

pub fn native_stream_close(args: Vec<Value>) -> Value {
    let Some(id) = parse_stream_id(&args) else {
        return Value::boolean(false);
    };
    let removed = NATIVE_STREAMS.with(|reg| reg.borrow_mut().slots.remove(&id).is_some());
    Value::boolean(removed)
}

pub fn native_stream_set_header(args: Vec<Value>) -> Value {
    let Some(id) = parse_stream_id(&args) else {
        return Value::boolean(false);
    };
    let name = args.get(1).and_then(|v| v.as_str()).map(str::to_string);
    let comment = args.get(2).and_then(|v| v.as_str()).map(str::to_string);
    let time = args
        .get(3)
        .filter(|v| v.is_number())
        .map(|v| v.as_number().max(0.0) as u32)
        .unwrap_or(0);
    let text = args
        .get(4)
        .map(|v| v.is_boolean() && v.as_boolean())
        .unwrap_or(false);
    let ok = NATIVE_STREAMS.with(|reg| {
        let mut reg = reg.borrow_mut();
        match reg.slots.get_mut(&id) {
            Some(NativeStream::ZlibEncoder(enc)) => {
                enc.set_gzip_header(name.as_deref(), comment.as_deref(), time, text)
            }
            _ => false,
        }
    });
    Value::boolean(ok)
}

pub fn native_stream_get_header(args: Vec<Value>) -> Value {
    let Some(id) = parse_stream_id(&args) else {
        return Value::null();
    };
    let hdr_opt = NATIVE_STREAMS.with(|reg| {
        let reg = reg.borrow();
        match reg.slots.get(&id) {
            Some(NativeStream::ZlibDecoder(dec)) => dec.gzip_header(),
            _ => None,
        }
    });
    let Some(hdr) = hdr_opt else {
        return Value::null();
    };
    let mut map = get_pooled_map(8);
    let name_val = hdr
        .name
        .as_deref()
        .map(|s| Value::string(get_or_create_string(s)))
        .unwrap_or_else(Value::null);
    let comment_val = hdr
        .comment
        .as_deref()
        .map(|s| Value::string(get_or_create_string(s)))
        .unwrap_or_else(Value::null);
    map.insert(MapKey(Value::string(get_or_create_string("name"))), name_val);
    map.insert(MapKey(Value::string(get_or_create_string("comment"))), comment_val);
    map.insert(
        MapKey(Value::string(get_or_create_string("time"))),
        Value::number(hdr.time as f64),
    );
    map.insert(
        MapKey(Value::string(get_or_create_string("text"))),
        Value::boolean(hdr.text),
    );
    map.insert(
        MapKey(Value::string(get_or_create_string("os"))),
        Value::number(hdr.os as f64),
    );
    map.insert(
        MapKey(Value::string(get_or_create_string("xflags"))),
        Value::number(hdr.xflags as f64),
    );
    map.insert(
        MapKey(Value::string(get_or_create_string("hcrc"))),
        Value::boolean(hdr.hcrc),
    );
    Value::object(gc_allocate(GcData::Object(map)))
}

#[cfg(feature = "tls")]
fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

/// Performs a synchronous outbound HTTP/HTTPS request via native BoringSSL `er_fetch`.
#[cfg(feature = "tls")]
pub fn perform_native_fetch(url: &str) -> Result<String, String> {
    let url_c = std::ffi::CString::new(url).map_err(|e| e.to_string())?;
    let mut out_body: *mut std::ffi::c_char = std::ptr::null_mut();
    let mut out_body_len: usize = 0;
    let mut out_err: *mut std::ffi::c_char = std::ptr::null_mut();

    let rc = unsafe {
        ffi::er_fetch(
            url_c.as_ptr(),
            &mut out_body,
            &mut out_body_len,
            &mut out_err,
        )
    };

    if rc == 0 && !out_body.is_null() {
        let slice = unsafe { std::slice::from_raw_parts(out_body as *const u8, out_body_len) };
        let s = String::from_utf8_lossy(slice).to_string();
        unsafe { ffi::er_fetch_free(out_body) };
        Ok(s)
    } else {
        let err_msg = if !out_err.is_null() {
            let c_str = unsafe { std::ffi::CStr::from_ptr(out_err) };
            let msg = c_str.to_string_lossy().to_string();
            unsafe { ffi::er_fetch_free(out_err) };
            msg
        } else {
            "fetch failed".to_string()
        };
        Err(err_msg)
    }
}

/// Executes a synchronous HTTP/HTTPS GET returning an Eronom response object `{ _body }`.
#[cfg(feature = "tls")]
pub fn native_fetch_sync(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let url_val = args[0];
    if !url_val.is_string() {
        eprintln!("[FetchSync] Error: URL must be a string");
        return Value::null();
    }
    let Some(url_str) = url_val.as_str() else {
        return Value::null();
    };

    match perform_native_fetch(url_str) {
        Ok(body_str) => {
            let mut map = get_pooled_map(2);
            let body_key = get_or_create_string("_body");
            let body_val = get_or_create_string(&body_str);
            map.insert(MapKey(Value::string(body_key)), Value::string(body_val));
            let ptr = gc_allocate(GcData::Object(map));
            Value::object(ptr)
        }
        Err(e) => {
            eprintln!("[FetchSync] Error: {}", e);
            Value::null()
        }
    }
}

/// Executes a non-blocking HTTP/HTTPS GET on a worker thread, suspending only the active AOT fiber.
#[cfg(feature = "tls")]
pub fn native_fetch_evented(args: Vec<Value>) -> Value {
    let Some(url_str) = args.first().and_then(|v| v.as_str()).map(|s| s.to_string()) else {
        eprintln!("[FetchEvented] Error: URL must be a string");
        return Value::null();
    };
    drop(args);
    eronom_core::aot_rt_async::run_evented_on_worker(move |ptr| {
        let res = perform_native_fetch(&url_str);
        eronom_core::event_loop::AsyncResult::ResolveFetchPromise(ptr, res)
    })
}

/// Mode-aware outbound `fetch` dispatcher for AOT runtimes (`evented` vs `threaded`).
#[cfg(feature = "tls")]
pub fn native_fetch_aot(args: Vec<Value>) -> Value {
    if eronom_core::aot_rt_async::is_evented_io() {
        native_fetch_evented(args)
    } else {
        native_fetch_sync(args)
    }
}

#[cfg(feature = "tls")]
pub fn native_crypto_hash(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let (algo, data_val) = if args.len() >= 2 {
        let a = args[0].as_str().unwrap_or("sha256").to_lowercase();
        (a, &args[1])
    } else {
        ("sha256".to_string(), &args[0])
    };

    let bytes = extract_bytes(data_val);

    let hex_res = match algo.as_str() {
        "sha512" => {
            let mut out = [0u8; 64];
            unsafe {
                ffi::SHA512(bytes.as_ptr(), bytes.len(), out.as_mut_ptr());
            }
            hex_encode(&out)
        }
        "md5" => {
            let mut out = [0u8; 16];
            unsafe {
                ffi::MD5(bytes.as_ptr(), bytes.len(), out.as_mut_ptr());
            }
            hex_encode(&out)
        }
        _ => {
            let mut out = [0u8; 32];
            unsafe {
                ffi::SHA256(bytes.as_ptr(), bytes.len(), out.as_mut_ptr());
            }
            hex_encode(&out)
        }
    };

    let ptr = gc_alloc_string(&hex_res);
    Value::string(ptr)
}

#[cfg(feature = "tls")]
pub fn native_crypto_hmac(args: Vec<Value>) -> Value {
    if args.len() < 3 {
        return Value::null();
    }
    let algo = args[0].as_str().unwrap_or("sha256").to_lowercase();
    let key_bytes = extract_bytes(&args[1]);
    let data_bytes = extract_bytes(&args[2]);

    let evp_md = match algo.as_str() {
        "sha512" => unsafe { ffi::EVP_sha512() },
        "md5" => unsafe { ffi::EVP_md5() },
        _ => unsafe { ffi::EVP_sha256() },
    };

    let mut out = [0u8; 64];
    let mut out_len: u32 = 0;
    let res_ptr = unsafe {
        ffi::HMAC(
            evp_md,
            key_bytes.as_ptr() as *const std::ffi::c_void,
            key_bytes.len(),
            data_bytes.as_ptr(),
            data_bytes.len(),
            out.as_mut_ptr(),
            &mut out_len,
        )
    };

    let hex_res = if !res_ptr.is_null() && (out_len as usize) <= out.len() {
        hex_encode(&out[..out_len as usize])
    } else {
        String::new()
    };

    let ptr = gc_alloc_string(&hex_res);
    Value::string(ptr)
}

#[cfg(feature = "tls")]
pub fn native_crypto_timing_safe_equal(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        return Value::boolean(false);
    }
    let a = extract_bytes(&args[0]);
    let b = extract_bytes(&args[1]);

    if a.len() != b.len() {
        return Value::boolean(false);
    }

    let rc = unsafe {
        ffi::CRYPTO_memcmp(
            a.as_ptr() as *const std::ffi::c_void,
            b.as_ptr() as *const std::ffi::c_void,
            a.len(),
        )
    };
    Value::boolean(rc == 0)
}

#[cfg(feature = "tls")]
pub fn native_crypto_random_uuid(_args: Vec<Value>) -> Value {
    let mut bytes = [0u8; 16];
    let rc = unsafe { ffi::RAND_bytes(bytes.as_mut_ptr(), bytes.len()) };
    if rc != 1 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let now_bytes = now.to_le_bytes();
        bytes[..16].copy_from_slice(&now_bytes[..16]);
    }

    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    let uuid_str = format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    );

    let ptr = gc_alloc_string(&uuid_str);
    Value::string(ptr)
}

#[cfg(feature = "tls")]
pub fn native_crypto_random_bytes(args: Vec<Value>) -> Value {
    let len = if !args.is_empty() && args[0].is_number() {
        args[0].as_number() as usize
    } else {
        32
    };

    let mut buf = vec![0u8; len];
    if len > 0 {
        unsafe {
            ffi::RAND_bytes(buf.as_mut_ptr(), len);
        }
    }

    bytes_to_value_array(&buf)
}

#[cfg(feature = "tls")]
pub fn native_crypto_random_hex(args: Vec<Value>) -> Value {
    let len = if !args.is_empty() && args[0].is_number() {
        args[0].as_number() as usize
    } else {
        16
    };

    let mut buf = vec![0u8; len];
    if len > 0 {
        unsafe {
            ffi::RAND_bytes(buf.as_mut_ptr(), len);
        }
    }

    let hex_str = hex_encode(&buf);
    let ptr = gc_alloc_string(&hex_str);
    Value::string(ptr)
}

#[cfg(feature = "tls")]
pub fn native_crypto_random_int(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::number(0.0);
    }
    let (min, max) = if args.len() >= 2 {
        (args[0].as_number() as i64, args[1].as_number() as i64)
    } else {
        (0i64, args[0].as_number() as i64)
    };

    if min >= max {
        return Value::number(min as f64);
    }

    let range = (max - min) as u64;
    let mut bytes = [0u8; 8];
    unsafe {
        ffi::RAND_bytes(bytes.as_mut_ptr(), 8);
    }
    let r = u64::from_le_bytes(bytes);
    let val = min + ((r % range) as i64);

    Value::number(val as f64)
}

fn resolve_compress_fn(name: &str) -> Option<fn(Vec<Value>) -> Value> {
    let f: fn(Vec<Value>) -> Value = match name {
        "Eronom_nativeGzipCompress" => native_compress_gzip,
        "Eronom_nativeGzipDecompress" => native_decompress_gzip,
        "Eronom_nativeGzipDecompressText" => native_decompress_gzip_text,
        "Eronom_nativeDeflateCompress" => native_compress_deflate,
        "Eronom_nativeDeflateDecompress" => native_decompress_deflate,
        "Eronom_nativeDeflateDecompressText" => native_decompress_deflate_text,
        "Eronom_nativeZlibCompress" => native_compress_zlib,
        "Eronom_nativeZlibDecompress" => native_decompress_zlib,
        "Eronom_nativeZlibDecompressText" => native_decompress_zlib_text,
        "Eronom_nativeBrotliCompress" => native_compress_brotli,
        "Eronom_nativeBrotliDecompress" => native_decompress_brotli,
        "Eronom_nativeBrotliDecompressText" => native_decompress_brotli_text,
        "Eronom_nativeZstdVersion" => native_zstd_version,
        "Eronom_nativeZstdCompress" => native_compress_zstd,
        "Eronom_nativeZstdDecompress" => native_decompress_zstd,
        "Eronom_nativeZstdDecompressText" => native_decompress_zstd_text,
        "Eronom_nativeZstdCompressWithDict" => native_compress_zstd_with_dict,
        "Eronom_nativeZstdDecompressWithDict" => native_decompress_zstd_with_dict,
        "Eronom_nativeZstdDecompressTextWithDict" => native_decompress_zstd_text_with_dict,
        "Eronom_nativeZstdTrainDict" => native_zstd_train_dict,
        "Eronom_nativeCrc32" => native_checksum_crc32,
        "Eronom_nativeAdler32" => native_checksum_adler32,
        "Eronom_nativeZlibVersion" => native_zlib_version,
        "Eronom_nativeZlibCompressWithDict" => native_compress_zlib_with_dict,
        "Eronom_nativeZlibDecompressWithDict" => native_decompress_zlib_with_dict,
        "Eronom_nativeZlibDecompressTextWithDict" => native_decompress_zlib_text_with_dict,
        "Eronom_nativeDeflateCompressWithDict" => native_compress_deflate_with_dict,
        "Eronom_nativeDeflateDecompressWithDict" => native_decompress_deflate_with_dict,
        "Eronom_nativeDeflateDecompressTextWithDict" => native_decompress_deflate_text_with_dict,
        "Eronom_nativeStreamCreate" => native_stream_create,
        "Eronom_nativeStreamPush" => native_stream_push,
        "Eronom_nativeStreamPushText" => native_stream_push_text,
        "Eronom_nativeStreamFinish" => native_stream_finish,
        "Eronom_nativeStreamFinishText" => native_stream_finish_text,
        "Eronom_nativeStreamReset" => native_stream_reset,
        "Eronom_nativeStreamClose" => native_stream_close,
        "Eronom_nativeStreamSetHeader" => native_stream_set_header,
        "Eronom_nativeStreamGetHeader" => native_stream_get_header,
        _ => return None,
    };
    Some(f)
}

#[cfg(feature = "tls")]
fn resolve_net_fn(name: &str) -> Option<fn(Vec<Value>) -> Value> {
    let f: fn(Vec<Value>) -> Value = match name {
        "fetch" => native_fetch_aot,
        "fetchSync" => native_fetch_sync,
        "fetchEvented" => native_fetch_evented,
        "Eronom_nativeCryptoHash" => native_crypto_hash,
        "Eronom_nativeCryptoHmac" => native_crypto_hmac,
        "Eronom_nativeCryptoTimingSafeEqual" => native_crypto_timing_safe_equal,
        "Eronom_nativeCryptoRandomUUID" => native_crypto_random_uuid,
        "Eronom_nativeCryptoRandomBytes" => native_crypto_random_bytes,
        "Eronom_nativeCryptoRandomHex" => native_crypto_random_hex,
        "Eronom_nativeCryptoRandomInt" => native_crypto_random_int,
        _ => return None,
    };
    Some(f)
}

/// Returns `true` if `name` is provided by `eronom-net` TLS/crypto (`fetch` / `std/crypto`).
pub fn is_net_stdlib_global(name: &str) -> bool {
    matches!(
        name,
        "fetch"
            | "fetchSync"
            | "fetchEvented"
            | "Eronom_nativeCryptoHash"
            | "Eronom_nativeCryptoHmac"
            | "Eronom_nativeCryptoTimingSafeEqual"
            | "Eronom_nativeCryptoRandomUUID"
            | "Eronom_nativeCryptoRandomBytes"
            | "Eronom_nativeCryptoRandomHex"
            | "Eronom_nativeCryptoRandomInt"
    )
}

/// Returns `true` if `name` is provided by `std/compress` (`eronom-net` without TLS required).
pub fn is_compress_stdlib_global(name: &str) -> bool {
    resolve_compress_fn(name).is_some()
}

/// Resolves a networking, crypto, or compression stdlib global `Value` for AOT HTTP stubs.
#[cfg(feature = "tls")]
pub fn resolve_net_stdlib_global(name: &str) -> Option<(Value, bool)> {
    resolve_net_fn(name)
        .or_else(|| resolve_compress_fn(name))
        .map(|f| (Value::native_function(f), false))
}

/// Resolves compression stdlib globals for plain-HTTP AOT stubs (`--features http-plain`).
#[cfg(not(feature = "tls"))]
pub fn resolve_net_stdlib_global(name: &str) -> Option<(Value, bool)> {
    resolve_compress_fn(name).map(|f| (Value::native_function(f), false))
}

#[cfg(test)]
mod common_tests {
    use super::*;

    #[test]
    fn test_is_net_stdlib_global_recognizes_all_symbols() {
        for name in [
            "fetch",
            "fetchSync",
            "fetchEvented",
            "Eronom_nativeCryptoHash",
            "Eronom_nativeCryptoHmac",
            "Eronom_nativeCryptoTimingSafeEqual",
            "Eronom_nativeCryptoRandomUUID",
            "Eronom_nativeCryptoRandomBytes",
            "Eronom_nativeCryptoRandomHex",
            "Eronom_nativeCryptoRandomInt",
        ] {
            assert!(is_net_stdlib_global(name), "expected net global: {name}");
        }
        assert!(!is_net_stdlib_global("serve"));
        assert!(!is_net_stdlib_global("print"));
        assert!(!is_net_stdlib_global("Eronom_nativeGzipCompress"));
    }

    #[test]
    fn test_compress_stdlib_natives_roundtrip_and_resolve() {
        for name in [
            "Eronom_nativeGzipCompress",
            "Eronom_nativeGzipDecompress",
            "Eronom_nativeGzipDecompressText",
            "Eronom_nativeDeflateCompress",
            "Eronom_nativeDeflateDecompress",
            "Eronom_nativeDeflateDecompressText",
            "Eronom_nativeZlibCompress",
            "Eronom_nativeZlibDecompress",
            "Eronom_nativeZlibDecompressText",
            "Eronom_nativeBrotliCompress",
            "Eronom_nativeBrotliDecompress",
            "Eronom_nativeBrotliDecompressText",
            "Eronom_nativeZstdVersion",
            "Eronom_nativeZstdCompress",
            "Eronom_nativeZstdDecompress",
            "Eronom_nativeZstdDecompressText",
            "Eronom_nativeZstdCompressWithDict",
            "Eronom_nativeZstdDecompressWithDict",
            "Eronom_nativeZstdDecompressTextWithDict",
            "Eronom_nativeZstdTrainDict",
            "Eronom_nativeCrc32",
            "Eronom_nativeAdler32",
            "Eronom_nativeZlibVersion",
            "Eronom_nativeZlibCompressWithDict",
            "Eronom_nativeZlibDecompressWithDict",
            "Eronom_nativeZlibDecompressTextWithDict",
            "Eronom_nativeDeflateCompressWithDict",
            "Eronom_nativeDeflateDecompressWithDict",
            "Eronom_nativeDeflateDecompressTextWithDict",
            "Eronom_nativeStreamCreate",
            "Eronom_nativeStreamPush",
            "Eronom_nativeStreamPushText",
            "Eronom_nativeStreamFinish",
            "Eronom_nativeStreamFinishText",
            "Eronom_nativeStreamReset",
            "Eronom_nativeStreamClose",
            "Eronom_nativeStreamSetHeader",
            "Eronom_nativeStreamGetHeader",
        ] {
            assert!(is_compress_stdlib_global(name), "expected compress global: {name}");
            assert!(
                resolve_compress_fn(name).is_some(),
                "expected resolved compress global: {name}"
            );
        }

        assert_eq!(native_zlib_version(vec![]).as_str(), Some("1.4"));
        assert_eq!(native_zstd_version(vec![]).as_str(), Some("1.6.0"));

        let input = Value::string(gc_alloc_string("hello eronom std/compress!"));
        let gz = native_compress_gzip(vec![input]);
        let gz_text = native_decompress_gzip_text(vec![gz]);
        assert_eq!(gz_text.as_str(), Some("hello eronom std/compress!"));

        let df = native_compress_deflate(vec![input, Value::number(9.0)]);
        let df_text = native_decompress_deflate_text(vec![df]);
        assert_eq!(df_text.as_str(), Some("hello eronom std/compress!"));

        let zl = native_compress_zlib(vec![input]);
        let zl_text = native_decompress_zlib_text(vec![zl]);
        assert_eq!(zl_text.as_str(), Some("hello eronom std/compress!"));

        let br = native_compress_brotli(vec![input, Value::number(4.0)]);
        let br_text = native_decompress_brotli_text(vec![br]);
        assert_eq!(br_text.as_str(), Some("hello eronom std/compress!"));

        let zst = native_compress_zstd(vec![input, Value::number(3.0)]);
        let zst_text = native_decompress_zstd_text(vec![zst]);
        assert_eq!(zst_text.as_str(), Some("hello eronom std/compress!"));

        let crc_input = Value::string(gc_alloc_string("123456789"));
        assert_eq!(native_checksum_crc32(vec![crc_input]).as_number() as u32, 0xCBF4_3926);
        let adler_input = Value::string(gc_alloc_string("Wikipedia"));
        assert_eq!(native_checksum_adler32(vec![adler_input]).as_number() as u32, 0x11E6_0398);

        // Stateful streaming + gzip header + dictionary native roundtrips
        let dict = Value::string(gc_alloc_string("{\"service\":\"eronom\","));
        let dict_payload = Value::string(gc_alloc_string("{\"service\":\"eronom\",\"zlib\":\"1.4\"}"));
        let z_dict = native_compress_zlib_with_dict(vec![dict_payload, dict]);
        assert_eq!(
            native_decompress_zlib_text_with_dict(vec![z_dict, dict]).as_str(),
            Some("{\"service\":\"eronom\",\"zlib\":\"1.4\"}")
        );
        let d_dict = native_compress_deflate_with_dict(vec![dict_payload, dict]);
        assert_eq!(
            native_decompress_deflate_text_with_dict(vec![d_dict, dict]).as_str(),
            Some("{\"service\":\"eronom\",\"zlib\":\"1.4\"}")
        );

        let gz_enc = native_stream_create(vec![Value::string(gc_alloc_string("gzip")), Value::number(6.0)]);
        assert!(native_stream_set_header(vec![
            gz_enc,
            Value::string(gc_alloc_string("notes.txt")),
            Value::string(gc_alloc_string("stream-meta")),
            Value::number(1700000100.0),
            Value::boolean(true),
        ])
        .as_boolean());
        let p1 = native_stream_push(vec![gz_enc, Value::string(gc_alloc_string("chunk one "))]);
        let p2 = native_stream_push(vec![gz_enc, Value::string(gc_alloc_string("chunk two"))]);
        let p3 = native_stream_finish(vec![gz_enc]);
        assert!(native_stream_close(vec![gz_enc]).as_boolean());

        let gz_dec = native_stream_create(vec![Value::string(gc_alloc_string("gunzip"))]);
        let d1 = native_stream_push_text(vec![gz_dec, p1]).as_str().unwrap().to_string();
        let d2 = native_stream_push_text(vec![gz_dec, p2]).as_str().unwrap().to_string();
        let d3 = native_stream_push_text(vec![gz_dec, p3]).as_str().unwrap().to_string();
        let d4 = native_stream_finish_text(vec![gz_dec]).as_str().unwrap().to_string();
        assert_eq!(format!("{d1}{d2}{d3}{d4}"), "chunk one chunk two");
        let hdr_obj = native_stream_get_header(vec![gz_dec]);
        assert!(hdr_obj.is_object());
        assert!(native_stream_reset(vec![gz_dec]).as_boolean());
        assert!(native_stream_close(vec![gz_dec]).as_boolean());

        // Zstd trained dictionary + streaming roundtrip
        let mut sample_arr = get_pooled_vec(64);
        for i in 0..64 {
            let s = format!(
                "{{\"service\":\"eronom\",\"codec\":\"zstd\",\"version\":\"1.6.0\",\"seq\":{i}}}"
            );
            sample_arr.push(Value::string(gc_alloc_string(&s)));
        }
        let samples_val = Value::array(gc_allocate(GcData::Array(sample_arr)));
        let trained_dict = native_zstd_train_dict(vec![samples_val, Value::number(1024.0)]);
        assert!(trained_dict.is_array());
        let zst_dict_msg = Value::string(gc_alloc_string(
            "{\"service\":\"eronom\",\"codec\":\"zstd\",\"version\":\"1.6.0\",\"seq\":999}",
        ));
        let zst_dict_wire =
            native_compress_zstd_with_dict(vec![zst_dict_msg, trained_dict, Value::number(6.0)]);
        assert_eq!(
            native_decompress_zstd_text_with_dict(vec![zst_dict_wire, trained_dict]).as_str(),
            Some("{\"service\":\"eronom\",\"codec\":\"zstd\",\"version\":\"1.6.0\",\"seq\":999}")
        );

        let zst_enc = native_stream_create(vec![
            Value::string(gc_alloc_string("zstd")),
            Value::number(3.0),
            trained_dict,
        ]);
        let zp1 = native_stream_push(vec![
            zst_enc,
            Value::string(gc_alloc_string("{\"service\":\"eronom\",")),
        ]);
        let zp2 = native_stream_push(vec![
            zst_enc,
            Value::string(gc_alloc_string("\"codec\":\"zstd\",\"version\":\"1.6.0\"}")),
        ]);
        let zp3 = native_stream_finish(vec![zst_enc]);
        assert!(native_stream_close(vec![zst_enc]).as_boolean());

        let zst_dec = native_stream_create(vec![
            Value::string(gc_alloc_string("unzstd")),
            Value::number((1024 * 1024) as f64),
            trained_dict,
        ]);
        let zd1 = native_stream_push_text(vec![zst_dec, zp1]).as_str().unwrap().to_string();
        let zd2 = native_stream_push_text(vec![zst_dec, zp2]).as_str().unwrap().to_string();
        let zd3 = native_stream_push_text(vec![zst_dec, zp3]).as_str().unwrap().to_string();
        let zd4 = native_stream_finish_text(vec![zst_dec]).as_str().unwrap().to_string();
        assert_eq!(
            format!("{zd1}{zd2}{zd3}{zd4}"),
            "{\"service\":\"eronom\",\"codec\":\"zstd\",\"version\":\"1.6.0\"}"
        );
        assert!(native_stream_reset(vec![zst_dec]).as_boolean());
        assert!(native_stream_close(vec![zst_dec]).as_boolean());
    }
}

#[cfg(all(test, feature = "tls"))]
mod tests {
    use super::*;

    #[test]
    fn test_crypto_sha256_and_md5_hash() {
        let str_ptr = gc_alloc_string("hello");
        let val = Value::string(str_ptr);

        let algo_ptr = gc_alloc_string("sha256");
        let algo_val = Value::string(algo_ptr);
        let res = native_crypto_hash(vec![algo_val, val]);
        assert_eq!(
            res.as_str().unwrap(),
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );

        let md5_ptr = gc_alloc_string("md5");
        let md5_algo = Value::string(md5_ptr);
        let res_md5 = native_crypto_hash(vec![md5_algo, val]);
        assert_eq!(res_md5.as_str().unwrap(), "5d41402abc4b2a76b9719d911017c592");
    }

    #[test]
    fn test_crypto_hmac_sha256() {
        let algo = Value::string(gc_alloc_string("sha256"));
        let key = Value::string(gc_alloc_string("key"));
        let data = Value::string(gc_alloc_string("The quick brown fox jumps over the lazy dog"));
        let hmac_res = native_crypto_hmac(vec![algo, key, data]);
        assert_eq!(
            hmac_res.as_str().unwrap(),
            "f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8"
        );
    }

    #[test]
    fn test_crypto_random_uuid_format() {
        let uuid_val = native_crypto_random_uuid(vec![]);
        let uuid_str = uuid_val.as_str().unwrap();
        assert_eq!(uuid_str.len(), 36);
        assert_eq!(&uuid_str[14..15], "4");
        let c = uuid_str.chars().nth(19).unwrap();
        assert!(c == '8' || c == '9' || c == 'a' || c == 'b');
    }
}
