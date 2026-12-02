//! Shared BoringSSL HTTP client and cryptographic stdlib primitives for VM and AOT runtimes.

#[cfg(feature = "tls")]
use eronom_core::gc::{
    GcData, gc_alloc_string, gc_allocate, get_or_create_string, get_pooled_map, get_pooled_vec,
};
#[cfg(feature = "tls")]
use eronom_core::value::MapKey;
use eronom_core::value::Value;

#[cfg(feature = "tls")]
use crate::ffi;

#[cfg(feature = "tls")]
fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{:02x}", b));
    }
    s
}

#[cfg(feature = "tls")]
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

    let mut arr = get_pooled_vec(len);
    for b in buf {
        arr.push(Value::number(b as f64));
    }

    let ptr = gc_allocate(GcData::Array(arr));
    Value::array(ptr)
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

/// Returns `true` if `name` is provided by `eronom-net` (`fetch` / `std/crypto`).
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

/// Resolves a networking/crypto stdlib global `Value` for AOT HTTP stubs.
#[cfg(feature = "tls")]
pub fn resolve_net_stdlib_global(name: &str) -> Option<(Value, bool)> {
    resolve_net_fn(name).map(|f| (Value::native_function(f), false))
}

#[cfg(not(feature = "tls"))]
pub fn resolve_net_stdlib_global(_name: &str) -> Option<(Value, bool)> {
    None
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

