use std::ffi::{c_char, c_void};

pub type HeaderIterCallback = extern "C" fn(user_data: *mut c_void, key: *const c_char, key_len: usize, val: *const c_char, val_len: usize);

/// Status codes returned by `libdeflate` decompression functions.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibdeflateResult {
    Success = 0,
    BadData = 1,
    ShortOutput = 2,
    InsufficientSpace = 3,
}

#[allow(dead_code)]
unsafe extern "C" {
    // Legacy server lifecycle
    pub fn er_http_init();
    pub fn er_http_init_with_callbacks(
        http_req_cb: extern "C" fn(
            *mut c_void,
            *const c_char,
            usize,
            *const c_char,
            usize,
            *const c_char,
            usize,
            *const c_char,
            usize,
        ),
        ws_open_cb: extern "C" fn(*mut c_void, *const c_char, usize),
        ws_message_cb: extern "C" fn(*mut c_void, *const c_char, usize, *const c_char, usize, i32),
        ws_close_cb: extern "C" fn(*mut c_void, *const c_char, usize, i32, *const c_char, usize),
    );
    pub fn er_http_register_route(method: *const c_char, path: *const c_char);
    pub fn er_http_listen_and_run(port: i32);

    // Multi-instance server lifecycle
    pub fn er_server_create(ssl: i32, rust_server: *mut c_void) -> *mut c_void;
    pub fn er_server_create_ssl(cert_path: *const c_char, key_path: *const c_char, passphrase: *const c_char, rust_server: *mut c_void) -> *mut c_void;
    pub fn er_server_destroy(server: *mut c_void);
    pub fn er_server_register_route(server: *mut c_void, method: *const c_char, path: *const c_char, route_id: u32);
    pub fn er_server_register_ws_route(server: *mut c_void, path: *const c_char, route_id: u32);
    pub fn er_server_listen(server: *mut c_void, port: i32) -> bool;
    pub fn er_server_run(server: *mut c_void);
    pub fn er_server_stop(server: *mut c_void);

    // Zero-copy request inspection APIs
    pub fn er_http_req_get_header(req: *mut c_void, key: *const c_char, key_len: usize, out_val: *mut *const c_char, out_len: *mut usize) -> bool;
    pub fn er_http_req_for_each_header(req: *mut c_void, cb: HeaderIterCallback, user_data: *mut c_void);
    pub fn er_http_req_get_url(req: *mut c_void, out_url: *mut *const c_char, out_len: *mut usize);
    pub fn er_http_req_get_query(req: *mut c_void, out_query: *mut *const c_char, out_len: *mut usize);
    pub fn er_http_req_get_method(req: *mut c_void, out_method: *mut *const c_char, out_len: *mut usize);
    pub fn er_http_req_get_parameter(req: *mut c_void, index: u16, out_param: *mut *const c_char, out_len: *mut usize) -> bool;

    // Response APIs
    pub fn er_http_response_end_json(res: *mut c_void, json_str: *const c_char, json_len: usize) -> bool;
    pub fn er_http_response_end_html(res: *mut c_void, html_str: *const c_char, html_len: usize) -> bool;
    pub fn er_http_response_write_status(res: *mut c_void, status_str: *const c_char, status_len: usize) -> bool;
    pub fn er_http_response_write_header(res: *mut c_void, key_str: *const c_char, key_len: usize, val_str: *const c_char, val_len: usize) -> bool;
    pub fn er_http_response_write(res: *mut c_void, data_str: *const c_char, data_len: usize) -> bool;
    pub fn er_http_response_get_buffered_amount(res: *mut c_void) -> usize;
    pub fn er_http_response_end(res: *mut c_void, data_str: *const c_char, data_len: usize) -> bool;
    pub fn er_http_response_is_alive(res: *mut c_void) -> bool;
    pub fn er_http_response_release(res: *mut c_void);
    pub fn er_ws_get_buffered_amount(ws: *mut c_void) -> usize;

    // WebSocket APIs
    pub fn er_ws_register_route(path: *const c_char);
    pub fn er_ws_send(ws: *mut c_void, message: *const c_char, message_len: usize, is_binary: i32);
    pub fn er_ws_close(ws: *mut c_void);
    pub fn er_ws_close_with_code(ws: *mut c_void, code: i32, message: *const c_char, message_len: usize);
    pub fn er_ws_subscribe(ws: *mut c_void, topic: *const c_char, topic_len: usize) -> bool;
    pub fn er_ws_unsubscribe(ws: *mut c_void, topic: *const c_char, topic_len: usize) -> bool;
    pub fn er_ws_is_subscribed(ws: *mut c_void, topic: *const c_char, topic_len: usize) -> bool;
    pub fn er_ws_publish(ws: *mut c_void, topic: *const c_char, topic_len: usize, message: *const c_char, message_len: usize, is_binary: i32) -> bool;
    pub fn er_app_publish(topic: *const c_char, topic_len: usize, message: *const c_char, message_len: usize, is_binary: i32) -> bool;
    pub fn er_app_num_subscribers(topic: *const c_char, topic_len: usize) -> u32;

    pub fn er_http_create_timer(ms: i32, cb: extern "C" fn(*mut c_void));

    // Unified AOT HTTP server helpers
    pub fn er_clif_aot_write_response(
        token_ptr: *mut c_void,
        status: i32,
        header_keys: *const *const c_char,
        header_key_lens: *const usize,
        header_vals: *const *const c_char,
        header_val_lens: *const usize,
        header_count: usize,
        body: *const c_char,
        body_len: usize,
    );

    pub fn er_clif_aot_begin_stream(
        token_ptr: *mut c_void,
        status: i32,
        header_keys: *const *const c_char,
        header_key_lens: *const usize,
        header_vals: *const *const c_char,
        header_val_lens: *const usize,
        header_count: usize,
    ) -> bool;

    pub fn er_clif_aot_write_chunk(
        token_ptr: *mut c_void,
        data: *const c_char,
        data_len: usize,
    ) -> bool;

    pub fn er_clif_aot_end_stream(
        token_ptr: *mut c_void,
        data: *const c_char,
        data_len: usize,
    ) -> bool;

    pub fn er_clif_aot_serve(
        port: i32,
        handler: extern "C" fn(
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
        ),
        user_data: *mut c_void,
    );

    // C Brotli 1.2.1 encoder + decoder API (deps/brotli)
    pub fn BrotliEncoderVersion() -> u32;
    pub fn BrotliDecoderVersion() -> u32;
    pub fn BrotliEncoderMaxCompressedSize(input_size: usize) -> usize;
    pub fn BrotliEncoderCompress(
        quality: i32,
        lgwin: i32,
        mode: i32,
        input_size: usize,
        input_buffer: *const u8,
        encoded_size: *mut usize,
        encoded_buffer: *mut u8,
    ) -> i32;
    pub fn BrotliDecoderCreateInstance(
        alloc_func: *const c_void,
        free_func: *const c_void,
        opaque: *mut c_void,
    ) -> *mut c_void;
    pub fn BrotliDecoderDestroyInstance(state: *mut c_void);
    pub fn BrotliDecoderDecompressStream(
        state: *mut c_void,
        available_in: *mut usize,
        next_in: *mut *const u8,
        available_out: *mut usize,
        next_out: *mut *mut u8,
        total_out: *mut usize,
    ) -> i32;

    // C libdeflate 1.27 DEFLATE / zlib / gzip API (deps/libdeflate)
    pub fn libdeflate_alloc_compressor(compression_level: i32) -> *mut c_void;
    pub fn libdeflate_free_compressor(compressor: *mut c_void);
    pub fn libdeflate_deflate_compress(
        compressor: *mut c_void,
        in_buf: *const c_void,
        in_nbytes: usize,
        out_buf: *mut c_void,
        out_nbytes_avail: usize,
    ) -> usize;
    pub fn libdeflate_deflate_compress_bound(
        compressor: *mut c_void,
        in_nbytes: usize,
    ) -> usize;
    pub fn libdeflate_zlib_compress(
        compressor: *mut c_void,
        in_buf: *const c_void,
        in_nbytes: usize,
        out_buf: *mut c_void,
        out_nbytes_avail: usize,
    ) -> usize;
    pub fn libdeflate_zlib_compress_bound(
        compressor: *mut c_void,
        in_nbytes: usize,
    ) -> usize;
    pub fn libdeflate_gzip_compress(
        compressor: *mut c_void,
        in_buf: *const c_void,
        in_nbytes: usize,
        out_buf: *mut c_void,
        out_nbytes_avail: usize,
    ) -> usize;
    pub fn libdeflate_gzip_compress_bound(
        compressor: *mut c_void,
        in_nbytes: usize,
    ) -> usize;

    pub fn libdeflate_alloc_decompressor() -> *mut c_void;
    pub fn libdeflate_free_decompressor(decompressor: *mut c_void);
    pub fn libdeflate_deflate_decompress(
        decompressor: *mut c_void,
        in_buf: *const c_void,
        in_nbytes: usize,
        out_buf: *mut c_void,
        out_nbytes_avail: usize,
        actual_out_nbytes_ret: *mut usize,
    ) -> LibdeflateResult;
    pub fn libdeflate_zlib_decompress(
        decompressor: *mut c_void,
        in_buf: *const c_void,
        in_nbytes: usize,
        out_buf: *mut c_void,
        out_nbytes_avail: usize,
        actual_out_nbytes_ret: *mut usize,
    ) -> LibdeflateResult;
    pub fn libdeflate_gzip_decompress(
        decompressor: *mut c_void,
        in_buf: *const c_void,
        in_nbytes: usize,
        out_buf: *mut c_void,
        out_nbytes_avail: usize,
        actual_out_nbytes_ret: *mut usize,
    ) -> LibdeflateResult;
    pub fn libdeflate_gzip_decompress_ex(
        decompressor: *mut c_void,
        in_buf: *const c_void,
        in_nbytes: usize,
        out_buf: *mut c_void,
        out_nbytes_avail: usize,
        actual_in_nbytes_ret: *mut usize,
        actual_out_nbytes_ret: *mut usize,
    ) -> LibdeflateResult;

    pub fn libdeflate_adler32(adler: u32, buffer: *const c_void, len: usize) -> u32;
    pub fn libdeflate_crc32(crc: u32, buffer: *const c_void, len: usize) -> u32;
}

#[cfg(feature = "tls")]
unsafe extern "C" {
    pub fn er_fetch(
        url: *const c_char,
        out_body: *mut *mut c_char,
        out_body_len: *mut usize,
        out_err: *mut *mut c_char,
    ) -> i32;
    pub fn er_fetch_free(ptr: *mut c_char);

    pub fn SHA256(data: *const u8, len: usize, out: *mut u8) -> *mut u8;
    pub fn SHA512(data: *const u8, len: usize, out: *mut u8) -> *mut u8;
    pub fn MD5(data: *const u8, len: usize, out: *mut u8) -> *mut u8;

    pub fn EVP_sha256() -> *const c_void;
    pub fn EVP_sha512() -> *const c_void;
    pub fn EVP_md5() -> *const c_void;

    pub fn HMAC(
        evp_md: *const c_void,
        key: *const c_void,
        key_len: usize,
        data: *const u8,
        data_len: usize,
        out: *mut u8,
        out_len: *mut u32,
    ) -> *mut u8;

    pub fn RAND_bytes(buf: *mut u8, len: usize) -> i32;

    pub fn CRYPTO_memcmp(a: *const c_void, b: *const c_void, len: usize) -> i32;
}
