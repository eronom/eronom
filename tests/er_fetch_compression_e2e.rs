use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;

use eronom::vm::net as eronom_net;

fn spawn_single_response_server(
    raw_response: Vec<u8>,
) -> (u16, Arc<Mutex<String>>, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let port = listener.local_addr().unwrap().port();
    let captured_req = Arc::new(Mutex::new(String::new()));
    let captured_clone = Arc::clone(&captured_req);

    let handle = thread::spawn(move || {
        if let Ok((mut stream, _)) = listener.accept() {
            let mut buf = [0u8; 4096];
            if let Ok(n) = stream.read(&mut buf) {
                let req_str = String::from_utf8_lossy(&buf[..n]).to_string();
                *captured_clone.lock().unwrap() = req_str;
            }
            let _ = stream.write_all(&raw_response);
            let _ = stream.flush();
        }
    });

    (port, captured_req, handle)
}

fn build_http_response(headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
    let mut out = String::from("HTTP/1.1 200 OK\r\n");
    for (k, v) in headers {
        out.push_str(k);
        out.push_str(": ");
        out.push_str(v);
        out.push_str("\r\n");
    }
    out.push_str("Connection: close\r\n\r\n");
    let mut bytes = out.into_bytes();
    bytes.extend_from_slice(body);
    bytes
}

#[test]
fn test_er_fetch_advertises_and_decompresses_gzip_deflate_br_and_chunked() {
    let plain = "Eronom outbound fetch compression payload! ".repeat(20);
    let plain_bytes = plain.as_bytes();

    // 1. Content-Encoding: gzip
    let gz_body = eronom_net::deflate::gzip_compress_if_smaller(
        plain_bytes,
        eronom_net::deflate::DEFLATE_FAST_LEVEL,
    )
    .expect("gzip compress");
    let (port_gz, req_gz, h_gz) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "gzip"), ("Content-Type", "text/plain")],
        &gz_body,
    ));
    let fetched_gz = eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/gz", port_gz))
        .expect("fetch gzip");
    h_gz.join().unwrap();
    assert_eq!(fetched_gz, plain);
    assert!(
        req_gz
            .lock()
            .unwrap()
            .to_ascii_lowercase()
            .contains("accept-encoding: gzip, deflate, br, zstd")
    );

    // 2. Content-Encoding: deflate (zlib-wrapped)
    let zl_body = eronom_net::deflate::zlib_compress_if_smaller(
        plain_bytes,
        eronom_net::deflate::DEFLATE_FAST_LEVEL,
    )
    .expect("zlib compress");
    let (port_zl, _, h_zl) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "deflate")],
        &zl_body,
    ));
    let fetched_zl = eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/zl", port_zl))
        .expect("fetch zlib deflate");
    h_zl.join().unwrap();
    assert_eq!(fetched_zl, plain);

    // 3. Content-Encoding: deflate (raw RFC 1951 fallback)
    let raw_df_body = eronom_net::deflate::deflate_compress_if_smaller(
        plain_bytes,
        eronom_net::deflate::DEFLATE_FAST_LEVEL,
    )
    .expect("raw deflate compress");
    let (port_df, _, h_df) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "deflate")],
        &raw_df_body,
    ));
    let fetched_df = eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/df", port_df))
        .expect("fetch raw deflate");
    h_df.join().unwrap();
    assert_eq!(fetched_df, plain);

    // 4. Content-Encoding: br
    let br_body = eronom_net::brotli::compress_if_smaller(
        plain_bytes,
        eronom_net::brotli::BROTLI_FAST_QUALITY,
    )
    .expect("brotli compress");
    let (port_br, _, h_br) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "br")],
        &br_body,
    ));
    let fetched_br = eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/br", port_br))
        .expect("fetch br");
    h_br.join().unwrap();
    assert_eq!(fetched_br, plain);

    // 4b. Content-Encoding: zstd
    let zst_body = eronom_net::zstd::compress_if_smaller(
        plain_bytes,
        eronom_net::zstd::ZSTD_FAST_LEVEL,
    )
    .expect("zstd compress");
    let (port_zst, _, h_zst) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "zstd")],
        &zst_body,
    ));
    let fetched_zst = eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/zst", port_zst))
        .expect("fetch zstd");
    h_zst.join().unwrap();
    assert_eq!(fetched_zst, plain);

    // 5. Transfer-Encoding: chunked + Content-Encoding: gzip
    let mid = gz_body.len() / 2;
    let mut chunked_gz = Vec::new();
    chunked_gz.extend_from_slice(format!("{:x}\r\n", mid).as_bytes());
    chunked_gz.extend_from_slice(&gz_body[..mid]);
    chunked_gz.extend_from_slice(b"\r\n");
    chunked_gz.extend_from_slice(format!("{:x}\r\n", gz_body.len() - mid).as_bytes());
    chunked_gz.extend_from_slice(&gz_body[mid..]);
    chunked_gz.extend_from_slice(b"\r\n0\r\n\r\n");
    let (port_ch, _, h_ch) = spawn_single_response_server(build_http_response(
        &[
            ("Transfer-Encoding", "chunked"),
            ("Content-Encoding", "gzip"),
        ],
        &chunked_gz,
    ));
    let fetched_ch =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/chunked", port_ch))
            .expect("fetch chunked gzip");
    h_ch.join().unwrap();
    assert_eq!(fetched_ch, plain);

    // 6. Concatenated multi-member gzip stream
    let p1 = eronom_net::zlib::compress_stream_oneshot(b"part-one-", eronom_net::zlib::StreamFormat::Gzip, 6)
        .expect("member 1");
    let p2 = eronom_net::zlib::compress_stream_oneshot(b"part-two", eronom_net::zlib::StreamFormat::Gzip, 9)
        .expect("member 2");
    let mut multi_gz = Vec::with_capacity(p1.len() + p2.len());
    multi_gz.extend_from_slice(&p1);
    multi_gz.extend_from_slice(&p2);
    let (port_mgz, _, h_mgz) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "gzip")],
        &multi_gz,
    ));
    let fetched_mgz =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/multi-gz", port_mgz))
            .expect("fetch multi-member gzip");
    h_mgz.join().unwrap();
    assert_eq!(fetched_mgz, "part-one-part-two");

    // 7. Malformed and truncated gzip/deflate/zstd payloads must return Err instead of corrupt bytes
    let (port_bad, _, h_bad) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "gzip")],
        &[0x1f, 0x8b, 0x08, 0x00, 0xff, 0xff],
    ));
    let fetched_bad =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/bad", port_bad));
    h_bad.join().unwrap();
    assert!(fetched_bad.is_err(), "expected malformed gzip payload to fail");

    let (port_trunc, _, h_trunc) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "gzip")],
        &gz_body[..gz_body.len().saturating_sub(4)],
    ));
    let fetched_trunc =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/trunc", port_trunc));
    h_trunc.join().unwrap();
    assert!(fetched_trunc.is_err(), "expected truncated gzip payload to fail");

    // 8. Transfer-Encoding: chunked + Content-Encoding: zstd & multi-frame zstd & truncated zstd
    let z_mid = zst_body.len() / 2;
    let mut chunked_zst = Vec::new();
    chunked_zst.extend_from_slice(format!("{:x}\r\n", z_mid).as_bytes());
    chunked_zst.extend_from_slice(&zst_body[..z_mid]);
    chunked_zst.extend_from_slice(b"\r\n");
    chunked_zst.extend_from_slice(format!("{:x}\r\n", zst_body.len() - z_mid).as_bytes());
    chunked_zst.extend_from_slice(&zst_body[z_mid..]);
    chunked_zst.extend_from_slice(b"\r\n0\r\n\r\n");
    let (port_czst, _, h_czst) = spawn_single_response_server(build_http_response(
        &[
            ("Transfer-Encoding", "chunked"),
            ("Content-Encoding", "zstd"),
        ],
        &chunked_zst,
    ));
    let fetched_czst =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/chunked-zst", port_czst))
            .expect("fetch chunked zstd");
    h_czst.join().unwrap();
    assert_eq!(fetched_czst, plain);

    let zf1 = eronom_net::zstd::compress(b"zstd-part-one-", 3).expect("zstd frame 1");
    let zf2 = eronom_net::zstd::compress(b"zstd-part-two", 6).expect("zstd frame 2");
    let mut multi_zst = Vec::with_capacity(zf1.len() + zf2.len());
    multi_zst.extend_from_slice(&zf1);
    multi_zst.extend_from_slice(&zf2);
    let (port_mzst, _, h_mzst) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "zstd")],
        &multi_zst,
    ));
    let fetched_mzst =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/multi-zst", port_mzst))
            .expect("fetch multi-frame zstd");
    h_mzst.join().unwrap();
    assert_eq!(fetched_mzst, "zstd-part-one-zstd-part-two");

    let (port_zbad, _, h_zbad) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "zstd")],
        &[0x28, 0xb5, 0x2f, 0xfd, 0xff, 0xff],
    ));
    let fetched_zbad =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/bad-zst", port_zbad));
    h_zbad.join().unwrap();
    assert!(fetched_zbad.is_err(), "expected malformed zstd payload to fail");

    let (port_ztrunc, _, h_ztrunc) = spawn_single_response_server(build_http_response(
        &[("Content-Encoding", "zstd")],
        &zst_body[..zst_body.len().saturating_sub(4)],
    ));
    let fetched_ztrunc =
        eronom_net::natives::perform_native_fetch(&format!("http://127.0.0.1:{}/trunc-zst", port_ztrunc));
    h_ztrunc.join().unwrap();
    assert!(fetched_ztrunc.is_err(), "expected truncated zstd payload to fail");
}
