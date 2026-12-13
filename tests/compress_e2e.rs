use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eronom::frontend::{check_program, parse_and_resolve_imports};
use eronom::vm::net::{brotli, deflate, natives, zlib, zstd};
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

fn decode_http_chunked(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < body.len() {
        let Some(rel_crlf) = body[pos..].windows(2).position(|w| w == b"\r\n") else {
            break;
        };
        let size_line = std::str::from_utf8(&body[pos..pos + rel_crlf]).unwrap_or("");
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let Ok(chunk_len) = usize::from_str_radix(hex_part, 16) else {
            break;
        };
        pos += rel_crlf + 2;
        if chunk_len == 0 {
            break;
        }
        let end = (pos + chunk_len).min(body.len());
        out.extend_from_slice(&body[pos..end]);
        pos = end;
        if body[pos..].starts_with(b"\r\n") {
            pos += 2;
        }
    }
    out
}

fn read_http_head_from_stream(stream: &mut TcpStream) -> (String, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 2048];
    loop {
        let n = stream.read(&mut tmp).unwrap_or(0);
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&buf[..pos]).to_string();
            let rest = buf[pos + 4..].to_vec();
            return (head, rest);
        }
    }
    (String::from_utf8_lossy(&buf).to_string(), Vec::new())
}

fn build_masked_ws_frame(opcode: u8, rsv1: bool, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(14 + payload.len());
    let first = 0x80 | (if rsv1 { 0x40 } else { 0 }) | (opcode & 0x0f);
    frame.push(first);
    let len = payload.len();
    if len <= 125 {
        frame.push(0x80 | (len as u8));
    } else if len <= 65535 {
        frame.push(0x80 | 126);
        frame.extend_from_slice(&(len as u16).to_be_bytes());
    } else {
        frame.push(0x80 | 127);
        frame.extend_from_slice(&(len as u64).to_be_bytes());
    }
    let mask = [0x37u8, 0xfa, 0x21, 0x3d];
    frame.extend_from_slice(&mask);
    for (i, &b) in payload.iter().enumerate() {
        frame.push(b ^ mask[i & 3]);
    }
    frame
}

fn read_ws_frame(stream: &mut TcpStream, initial: &[u8]) -> (u8, bool, Vec<u8>) {
    let mut buf = initial.to_vec();
    let mut tmp = [0u8; 4096];
    let mut ensure_bytes = |stream: &mut TcpStream, buf: &mut Vec<u8>, needed: usize| {
        while buf.len() < needed {
            let n = stream.read(&mut tmp).expect("read ws frame bytes");
            assert!(n > 0, "unexpected EOF reading WebSocket frame");
            buf.extend_from_slice(&tmp[..n]);
        }
    };

    ensure_bytes(stream, &mut buf, 2);
    let rsv1 = (buf[0] & 0x40) != 0;
    let opcode = buf[0] & 0x0f;
    let masked = (buf[1] & 0x80) != 0;
    let len7 = (buf[1] & 0x7f) as usize;
    let mut idx = 2usize;
    let payload_len = if len7 == 126 {
        ensure_bytes(stream, &mut buf, idx + 2);
        let l = u16::from_be_bytes([buf[idx], buf[idx + 1]]) as usize;
        idx += 2;
        l
    } else if len7 == 127 {
        ensure_bytes(stream, &mut buf, idx + 8);
        let l = u64::from_be_bytes(buf[idx..idx + 8].try_into().unwrap()) as usize;
        idx += 8;
        l
    } else {
        len7
    };
    let mask_key = if masked {
        ensure_bytes(stream, &mut buf, idx + 4);
        let m = [buf[idx], buf[idx + 1], buf[idx + 2], buf[idx + 3]];
        idx += 4;
        Some(m)
    } else {
        None
    };
    ensure_bytes(stream, &mut buf, idx + payload_len);
    let mut payload = buf[idx..idx + payload_len].to_vec();
    if let Some(m) = mask_key {
        for (i, b) in payload.iter_mut().enumerate() {
            *b ^= m[i & 3];
        }
    }
    (opcode, rsv1, payload)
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
  zstdCompress, zstdDecompress, zstdDecompressText,
  zstdVersion, zstdCompressWithDict, zstdDecompressTextWithDict, zstdTrainDict,
  zlibVersion, zlibCompressWithDict, zlibDecompressTextWithDict,
  deflateWithDict, inflateTextWithDict,
  createGzipStream, createGunzipStream,
  createDeflateStream, createInflateStream,
  createZstdStream, createUnzstdStream,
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

let zst = zstdCompress(sample, 3)
let zst_bytes = zstdDecompress(zst)
let zst_ok = zstdDecompressText(zst) == sample && zst_bytes.length == sample.length
let zst_ver_ok = zstdVersion() == "1.6.0"

let z_samples = []
let zi = 0
while (zi < 64) {
  z_samples.push("service=eronom;codec=zstd;version=1.6.0;payload=shared-header;seq=" + zi)
  zi = zi + 1
}
let trained_zdict = zstdTrainDict(z_samples, 1024)
let zdict_msg = "service=eronom;codec=zstd;version=1.6.0;payload=shared-header;seq=999"
let zdict_wire = zstdCompressWithDict(zdict_msg, trained_zdict, 6)
let zst_dict_ok = trained_zdict != null && zstdDecompressTextWithDict(zdict_wire, trained_zdict) == zdict_msg

let zs_enc = createZstdStream(3)
let zp1 = zs_enc.push("zstd-")
let zp2 = zs_enc.push("stream")
let zp3 = zs_enc.finish()
zs_enc.close()
let zs_dec = createUnzstdStream()
let zout = zs_dec.pushText(zp1) + zs_dec.pushText(zp2) + zs_dec.pushText(zp3) + zs_dec.finishText()
zs_dec.close()

let ver_ok = zlibVersion() == "1.4"
let dict = "service=eronom;component=compress;version="
let dict_msg = "service=eronom;component=compress;version=14;ok=true"
let dict_ok = zlibDecompressTextWithDict(zlibCompressWithDict(dict_msg, dict), dict) == dict_msg
let df_dict_ok = inflateTextWithDict(deflateWithDict(dict_msg, dict), dict) == dict_msg

let genc = createGzipStream(6)
let hdr_set_ok = genc.setHeader({ name: "stream.txt", comment: "vm-e2e", time: 1700000001, text: true })
let gp1 = genc.push("hello ")
let gp2 = genc.push("stream")
let gp3 = genc.finish()
let gclose_ok = genc.close()

let gdec = createGunzipStream()
let gout = gdec.pushText(gp1) + gdec.pushText(gp2) + gdec.pushText(gp3) + gdec.finishText()
let ghdr = gdec.getHeader()
let ghdr_ok = ghdr != null && ghdr.name == "stream.txt" && ghdr.comment == "vm-e2e"
let gdec_close_ok = gdec.close()

let denc = createDeflateStream(6)
let dp1 = denc.push("raw-")
let dp2 = denc.push("stream")
let dp3 = denc.finish()
denc.close()
let ddec = createInflateStream()
let dout = ddec.pushText(dp1) + ddec.pushText(dp2) + ddec.pushText(dp3) + ddec.finishText()
ddec.close()

let crc_ok = crc32("123456789") == 3421780262
let adler_ok = adler32("Wikipedia") == 300286872
let bad_ok = gunzipText([31, 139, 8, 0, 255]) == null && zstdDecompressText([40, 181, 47, 253, 255]) == null

let all_passed = gz_ok && gz_roundtrip_bytes && df_ok && zl_ok && br_ok && zst_ok && zst_ver_ok && zst_dict_ok && zout == "zstd-stream" && ver_ok && dict_ok && df_dict_ok && hdr_set_ok && gclose_ok && gout == "hello stream" && ghdr_ok && gdec_close_ok && dout == "raw-stream" && crc_ok && adler_ok && bad_ok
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
import { gzip, gunzipText, deflate, inflateText, zlibCompress, zlibDecompressText, brotliCompress, brotliDecompressText, zstdCompress, zstdDecompressText, zstdVersion, zstdCompressWithDict, zstdDecompressTextWithDict, zstdTrainDict, createZstdStream, createUnzstdStream, zlibVersion, zlibCompressWithDict, zlibDecompressTextWithDict, createGzipStream, createGunzipStream, crc32, adler32 } from "std/compress"
let msg = "AOT standalone libdeflate + brotli verification!"
print(gunzipText(gzip(msg, 12)))
print(inflateText(deflate(msg, 6)))
print(zlibDecompressText(zlibCompress(msg)))
print(brotliDecompressText(brotliCompress(msg, 4)))
print(zstdDecompressText(zstdCompress(msg, 3)))
print(crc32("123456789"))
print(adler32("Wikipedia"))
print(zlibVersion())
print(zstdVersion())
let dict = "app=eronom;subsystem=compress;"
print(zlibDecompressTextWithDict(zlibCompressWithDict("app=eronom;subsystem=compress;aot=true", dict), dict))
let z_samples = []
let zi = 0
while (zi < 64) {
  arrayPush(z_samples, "app=eronom;codec=zstd;payload=shared-aot-header;seq=" + zi)
  zi = zi + 1
}
let z_dict = zstdTrainDict(z_samples, 1024)
print(zstdDecompressTextWithDict(zstdCompressWithDict("app=eronom;codec=zstd;payload=shared-aot-header;seq=777", z_dict, 6), z_dict))
let zs = createZstdStream(3)
let zc1 = zs.push("AOT ")
let zc2 = zs.push("zstd!")
let zc3 = zs.finish()
zs.close()
let zd = createUnzstdStream()
print(zd.pushText(zc1) + zd.pushText(zc2) + zd.pushText(zc3) + zd.finishText())
zd.close()
let gs = createGzipStream(6)
let gc1 = gs.push("AOT ")
let gc2 = gs.push("stream!")
let gc3 = gs.finish()
gs.close()
let gd = createGunzipStream()
print(gd.pushText(gc1) + gd.pushText(gc2) + gd.pushText(gc3) + gd.finishText())
gd.close()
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
            "AOT standalone libdeflate + brotli verification!",
            "3421780262",
            "300286872",
            "1.4",
            "1.6.0",
            "app=eronom;subsystem=compress;aot=true",
            "app=eronom;codec=zstd;payload=shared-aot-header;seq=777",
            "AOT zstd!",
            "AOT stream!",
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
    if (req.path == "/stream") {{
      req.streamStart(200, "text/html; charset=utf-8")
      req.streamWrite("<div>AOT stream chunk 1 repeated text. </div>")
      req.streamWrite("<div>AOT stream chunk 2 repeated text. </div>")
      req.streamEnd("<div>AOT stream chunk 3 repeated text. </div>")
      return null
    }}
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

    let zst_raw = send_http_raw_with_retry(
        port,
        b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br, zstd\r\nConnection: close\r\n\r\n",
    );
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
    let stream_zst_raw = send_http_raw_with_retry(
        port,
        b"GET /stream HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br, zstd\r\nConnection: close\r\n\r\n",
    );
    let stream_gz_raw = send_http_raw_with_retry(
        port,
        b"GET /stream HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br\r\nConnection: close\r\n\r\n",
    );
    let stream_df_raw = send_http_raw_with_retry(
        port,
        b"GET /stream HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: deflate\r\nConnection: close\r\n\r\n",
    );

    let _ = srv_proc.kill();
    let _ = srv_proc.wait_with_output();
    let _ = std::fs::remove_dir_all(&work_dir);

    let (zst_head, zst_body) = split_http_head_and_body(zst_raw.as_ref().expect("AOT zstd"));
    assert_eq!(extract_http_header_value(&zst_head, "content-encoding").as_deref(), Some("zstd"));
    assert_eq!(
        zstd::decompress(zst_body, expected_body.len() + 64).as_deref(),
        Some(expected_body.as_bytes())
    );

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

    let expected_stream = "<div>AOT stream chunk 1 repeated text. </div><div>AOT stream chunk 2 repeated text. </div><div>AOT stream chunk 3 repeated text. </div>";
    let (szst_head, szst_raw_body) = split_http_head_and_body(stream_zst_raw.as_ref().expect("AOT stream zstd"));
    assert_eq!(extract_http_header_value(&szst_head, "content-encoding").as_deref(), Some("zstd"));
    let szst_wire = decode_http_chunked(szst_raw_body);
    assert_eq!(
        zstd::decompress(&szst_wire, expected_stream.len() + 64).as_deref(),
        Some(expected_stream.as_bytes())
    );
    let (sgz_head, sgz_raw_body) = split_http_head_and_body(stream_gz_raw.as_ref().expect("AOT stream gzip"));
    assert_eq!(extract_http_header_value(&sgz_head, "content-encoding").as_deref(), Some("gzip"));
    let sgz_wire = decode_http_chunked(sgz_raw_body);
    assert_eq!(
        deflate::gzip_decompress(&sgz_wire, expected_stream.len() + 64).as_deref(),
        Some(expected_stream.as_bytes())
    );

    let (sdf_head, sdf_raw_body) = split_http_head_and_body(stream_df_raw.as_ref().expect("AOT stream deflate"));
    assert_eq!(extract_http_header_value(&sdf_head, "content-encoding").as_deref(), Some("deflate"));
    let sdf_wire = decode_http_chunked(sdf_raw_body);
    assert_eq!(
        deflate::zlib_decompress(&sdf_wire, expected_stream.len() + 64).as_deref(),
        Some(expected_stream.as_bytes())
    );
}

#[test]
fn test_vm_http_streaming_and_websocket_permessage_deflate_e2e() {
    let root = workspace_root();
    let eronom_bin = root.join("target/debug/eronom");
    if !eronom_bin.exists() {
        return;
    }

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);

    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let work_dir = std::env::temp_dir().join(format!("eronom_vm_ws_stream_e2e_{unique}"));
    std::fs::create_dir_all(&work_dir).unwrap();
    let srv_script = work_dir.join("vm_srv.er");
    std::fs::write(
        &srv_script,
        format!(
            r#"
import {{ serve, Response }} from "std/http"
serve({{
  port: {port},
  fetch: (c) => {{
    if (c.req.path == "/stream") {{
      c.res.streamStart(200, "text/html; charset=utf-8")
      c.res.streamWrite("<p>VM stream part 1 repeated payload. </p>")
      c.res.streamWrite("<p>VM stream part 2 repeated payload. </p>")
      c.res.streamEnd("<p>VM stream part 3 repeated payload. </p>")
      return null
    }}
    return Response.text("ok")
  }},
  websocket: {{
    message: (ws, msg) => {{
      ws.send("echo:" + msg)
    }}
  }}
}})
"#
        ),
    )
    .unwrap();

    let mut srv_proc = Command::new(&eronom_bin)
        .arg(&srv_script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn VM HTTP+WS server");

    // 1. Verify VM streaming HTTP response compression (zstd & gzip)
    let stream_zst_raw = send_http_raw_with_retry(
        port,
        b"GET /stream HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br, zstd\r\nConnection: close\r\n\r\n",
    );
    let stream_gz_raw = send_http_raw_with_retry(
        port,
        b"GET /stream HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br\r\nConnection: close\r\n\r\n",
    );

    // 2. Verify WebSocket permessage-deflate negotiation and compressed roundtrip
    let mut ws_stream = None;
    for _ in 0..40 {
        if let Ok(s) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = s.set_read_timeout(Some(Duration::from_secs(3)));
            ws_stream = Some(s);
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let mut ws_stream = ws_stream.expect("connect to VM WebSocket server");
    let upgrade_req = concat!(
        "GET /ws HTTP/1.1\r\n",
        "Host: 127.0.0.1\r\n",
        "Upgrade: websocket\r\n",
        "Connection: Upgrade\r\n",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
        "Sec-WebSocket-Version: 13\r\n",
        "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n\r\n"
    );
    ws_stream.write_all(upgrade_req.as_bytes()).unwrap();
    let (ws_head, ws_rest) = read_http_head_from_stream(&mut ws_stream);
    assert!(ws_head.starts_with("HTTP/1.1 101"), "expected 101 upgrade, got: {ws_head}");
    let ext_hdr = extract_http_header_value(&ws_head, "sec-websocket-extensions")
        .expect("expected Sec-WebSocket-Extensions header");
    assert!(
        ext_hdr.to_ascii_lowercase().contains("permessage-deflate"),
        "expected permessage-deflate negotiation, got: {ext_hdr}"
    );

    let ws_plain = "WebSocket permessage-deflate zlib 1.4 roundtrip payload repeated! ".repeat(8);
    let mut ws_enc = zlib::ZlibEncoder::new(zlib::StreamFormat::Deflate, 6).unwrap();
    let mut compressed_frame = ws_enc.push(ws_plain.as_bytes(), zlib::FlushMode::Sync).unwrap();
    assert!(compressed_frame.ends_with(&[0x00, 0x00, 0xff, 0xff]));
    compressed_frame.truncate(compressed_frame.len() - 4);
    let masked_frame = build_masked_ws_frame(0x1, true, &compressed_frame);
    ws_stream.write_all(&masked_frame).unwrap();

    let (reply_opcode, reply_rsv1, mut reply_payload) = read_ws_frame(&mut ws_stream, &ws_rest);
    assert_eq!(reply_opcode, 0x1);
    assert!(reply_rsv1, "expected server reply WebSocket frame to set RSV1 compressed bit");
    reply_payload.extend_from_slice(&[0x00, 0x00, 0xff, 0xff]);
    let mut ws_dec = zlib::ZlibDecoder::new(zlib::StreamFormat::Deflate, 1024 * 1024).unwrap();
    let decompressed_reply = ws_dec.push(&reply_payload).expect("inflate WS reply");
    assert_eq!(
        String::from_utf8(decompressed_reply).unwrap(),
        format!("echo:{ws_plain}")
    );

    let _ = srv_proc.kill();
    let _ = srv_proc.wait_with_output();
    let _ = std::fs::remove_dir_all(&work_dir);

    let expected_stream = "<p>VM stream part 1 repeated payload. </p><p>VM stream part 2 repeated payload. </p><p>VM stream part 3 repeated payload. </p>";
    let (szst_head, szst_raw_body) = split_http_head_and_body(stream_zst_raw.as_ref().expect("VM stream zstd"));
    assert_eq!(extract_http_header_value(&szst_head, "content-encoding").as_deref(), Some("zstd"));
    let szst_wire = decode_http_chunked(szst_raw_body);
    assert_eq!(
        zstd::decompress(&szst_wire, expected_stream.len() + 64).as_deref(),
        Some(expected_stream.as_bytes())
    );
    let (sgz_head, sgz_raw_body) = split_http_head_and_body(stream_gz_raw.as_ref().expect("VM stream gzip"));
    assert_eq!(extract_http_header_value(&sgz_head, "content-encoding").as_deref(), Some("gzip"));
    let sgz_wire = decode_http_chunked(sgz_raw_body);
    assert_eq!(
        deflate::gzip_decompress(&sgz_wire, expected_stream.len() + 64).as_deref(),
        Some(expected_stream.as_bytes())
    );
}
