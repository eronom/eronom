use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eronom::frontend::{check_program, parse_and_resolve_imports};
use eronom::vm::net::{brotli, deflate, natives};
use eronom::vm::{gc_free_all, std_compress, Compiler, VM};

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn send_http_raw_with_retry(port: u16, req: &[u8]) -> Option<Vec<u8>> {
    for _ in 0..40 {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            if stream.write_all(req).is_ok() {
                let mut buf = Vec::new();
                if stream.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                    return Some(buf);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

fn split_http_head_and_body(raw: &[u8]) -> (String, &[u8]) {
    if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        let head = String::from_utf8_lossy(&raw[..pos]).to_string();
        (head, &raw[pos + 4..])
    } else {
        (String::from_utf8_lossy(raw).to_string(), b"")
    }
}

fn extract_http_header_value(head: &str, key: &str) -> Option<String> {
    for line in head.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case(key) {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

#[test]
fn test_net_stdlib_global_resolver_covers_compress_and_crypto() {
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
        "Eronom_nativeCrc32",
        "Eronom_nativeAdler32",
    ] {
        assert!(
            natives::resolve_net_stdlib_global(name).is_some(),
            "expected global resolver entry for {name}"
        );
    }
}

#[test]
fn test_std_compress_vm_and_typecheck_e2e() {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let script_path = std::env::temp_dir().join(format!("eronom_vm_compress_e2e_{unique}.er"));
    let script = r#"
import {
  gzip, gunzip, gunzipText,
  deflate, inflate, inflateText,
  zlibCompress, zlibDecompress, zlibDecompressText,
  brotliCompress, brotliDecompress, brotliDecompressText,
  crc32, adler32, compress
} from "std/compress"

let sample = "Eronom VM compression roundtrip payload across libdeflate and Brotli!"
let gz = gzip(sample, 12)
let gz_bytes = gunzip(gz)
let gz_ok = gunzipText(gz) == sample && gunzipText(gz_bytes) == null
let gz_roundtrip_bytes = compress.gunzipText(compress.gzip(gz_bytes)) != null

let df = deflate(sample, 6)
let df_bytes = inflate(df)
let df_ok = inflateText(df) == sample && df_bytes.length == sample.length

let zl = zlibCompress(sample)
let zl_bytes = zlibDecompress(zl)
let zl_ok = zlibDecompressText(zl) == sample && zl_bytes.length == sample.length

let br = brotliCompress(sample, 4)
let br_bytes = brotliDecompress(br)
let br_ok = brotliDecompressText(br) == sample && br_bytes.length == sample.length

let crc_ok = crc32("123456789") == 3421780262
let adler_ok = adler32("Wikipedia") == 300286872
let bad_ok = gunzipText([31, 139, 8, 0, 255]) == null

let all_passed = gz_ok && gz_roundtrip_bytes && df_ok && zl_ok && br_ok && crc_ok && adler_ok && bad_ok
"#;
    std::fs::write(&script_path, script).unwrap();

    let stmts = parse_and_resolve_imports(&script_path).expect("parse std/compress script");
    check_program(&stmts).expect("typecheck std/compress script");

    let compiler = Compiler::new();
    let func = compiler.compile(&stmts).expect("compile std/compress script");

    let mut vm = VM::new();
    std_compress::register_compress_natives(&mut vm);
    vm.run(func).expect("execute std/compress script");

    let all_passed = vm
        .get_global("all_passed")
        .copied()
        .expect("all_passed global");
    assert!(all_passed.is_boolean() && all_passed.as_boolean());

    let _ = std::fs::remove_file(&script_path);
    gc_free_all();
}

#[test]
fn test_aot_std_compress_and_http_stub_compression_e2e() {
    let root = workspace_root();
    let eronom_bin = root.join("target/debug/eronom");
    let cranelift_bin = root.join("target/debug/eronom-cranelift");
    let plain_stub_bin = root.join("target/debug/eronom-http-plain-stub");
    if !eronom_bin.exists() || !cranelift_bin.exists() || !plain_stub_bin.exists() {
        return;
    }

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let work_dir = std::env::temp_dir().join(format!("eronom_aot_compress_e2e_{unique}"));
    std::fs::create_dir_all(&work_dir).unwrap();

    // 1. Standalone AOT binary using std/compress (routed through eronom-http-plain-stub)
    let cli_script = work_dir.join("compress_cli.er");
    let cli_bin = work_dir.join("compress_cli_bin");
    std::fs::write(
        &cli_script,
        r#"
import { gzip, gunzipText, deflate, inflateText, zlibCompress, zlibDecompressText, brotliCompress, brotliDecompressText, crc32, adler32 } from "std/compress"
let msg = "AOT standalone libdeflate + brotli verification!"
print(gunzipText(gzip(msg, 12)))
print(inflateText(deflate(msg, 6)))
print(zlibDecompressText(zlibCompress(msg)))
print(brotliDecompressText(brotliCompress(msg, 4)))
print(crc32("123456789"))
print(adler32("Wikipedia"))
"#,
    )
    .unwrap();

    let build_cli = Command::new(&eronom_bin)
        .args(["build", cli_script.to_str().unwrap(), "-o", cli_bin.to_str().unwrap()])
        .env("ERONOM_NO_CACHE", "1")
        .env("ERONOM_CRANELIFT_PATH", &cranelift_bin)
        .env("ERONOM_HTTP_PLAIN_STUB_PATH", &plain_stub_bin)
        .output()
        .expect("build AOT std/compress CLI");
    assert!(
        build_cli.status.success(),
        "AOT std/compress build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build_cli.stdout),
        String::from_utf8_lossy(&build_cli.stderr)
    );

    let run_cli = Command::new(&cli_bin)
        .output()
        .expect("run AOT std/compress CLI");
    assert!(run_cli.status.success());
    let cli_stdout = String::from_utf8_lossy(&run_cli.stdout);
    let cli_lines: Vec<&str> = cli_stdout.trim().lines().collect();
    assert_eq!(
        cli_lines,
        vec![
            "AOT standalone libdeflate + brotli verification!",
            "AOT standalone libdeflate + brotli verification!",
            "AOT standalone libdeflate + brotli verification!",
            "AOT standalone libdeflate + brotli verification!",
            "3421780262",
            "300286872",
        ]
    );

    // 2. Standalone AOT HTTP server binary serving br, gzip, deflate, and identity
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let srv_script = work_dir.join("compress_srv.er");
    let srv_bin = work_dir.join("compress_srv_bin");
    let expected_body = "Repeated AOT HTTP server compression body for br, gzip, deflate, and identity verification! "
        .repeat(6);
    std::fs::write(
        &srv_script,
        format!(
            r#"
import {{ serve, Response }} from "std/http"
serve({{
  port: {port},
  fetch: (req) => {{
    return Response.text("{expected_body}")
  }}
}})
"#
        ),
    )
    .unwrap();

    let build_srv = Command::new(&eronom_bin)
        .args(["build", srv_script.to_str().unwrap(), "-o", srv_bin.to_str().unwrap()])
        .env("ERONOM_NO_CACHE", "1")
        .env("ERONOM_CRANELIFT_PATH", &cranelift_bin)
        .env("ERONOM_HTTP_PLAIN_STUB_PATH", &plain_stub_bin)
        .output()
        .expect("build AOT HTTP server");
    assert!(
        build_srv.status.success(),
        "AOT HTTP server build failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&build_srv.stdout),
        String::from_utf8_lossy(&build_srv.stderr)
    );

    let mut srv_proc = Command::new(&srv_bin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn AOT HTTP server");

    let br_raw = send_http_raw_with_retry(
        port,
        b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br\r\nConnection: close\r\n\r\n",
    );
    let gz_raw = send_http_raw_with_retry(
        port,
        b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate\r\nConnection: close\r\n\r\n",
    );
    let df_raw = send_http_raw_with_retry(
        port,
        b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: deflate\r\nConnection: close\r\n\r\n",
    );
    let id_raw = send_http_raw_with_retry(
        port,
        b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );

    let _ = srv_proc.kill();
    let _ = srv_proc.wait_with_output();
    let _ = std::fs::remove_dir_all(&work_dir);

    let (br_head, br_body) = split_http_head_and_body(br_raw.as_ref().expect("AOT br"));
    assert_eq!(extract_http_header_value(&br_head, "content-encoding").as_deref(), Some("br"));
    assert_eq!(
        brotli::decompress(br_body, expected_body.len() + 64).as_deref(),
        Some(expected_body.as_bytes())
    );

    let (gz_head, gz_body) = split_http_head_and_body(gz_raw.as_ref().expect("AOT gzip"));
    assert_eq!(extract_http_header_value(&gz_head, "content-encoding").as_deref(), Some("gzip"));
    assert_eq!(
        deflate::gzip_decompress(gz_body, expected_body.len() + 64).as_deref(),
        Some(expected_body.as_bytes())
    );

    let (df_head, df_body) = split_http_head_and_body(df_raw.as_ref().expect("AOT deflate"));
    assert_eq!(extract_http_header_value(&df_head, "content-encoding").as_deref(), Some("deflate"));
    assert_eq!(
        deflate::zlib_decompress(df_body, expected_body.len() + 64).as_deref(),
        Some(expected_body.as_bytes())
    );

    let (id_head, id_body) = split_http_head_and_body(id_raw.as_ref().expect("AOT identity"));
    assert_eq!(extract_http_header_value(&id_head, "content-encoding"), None);
    assert_eq!(id_body, expected_body.as_bytes());
}
