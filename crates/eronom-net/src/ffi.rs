use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};

pub type HeaderIterCallback = extern "C" fn(user_data: *mut c_void, key: *const c_char, key_len: usize, val: *const c_char, val_len: usize);

pub const ZLIB_VERSION_CSTR: &[u8] = b"1.4\0";

pub const Z_NO_FLUSH: c_int = 0;
pub const Z_PARTIAL_FLUSH: c_int = 1;
pub const Z_SYNC_FLUSH: c_int = 2;
pub const Z_FULL_FLUSH: c_int = 3;
pub const Z_FINISH: c_int = 4;
pub const Z_BLOCK: c_int = 5;

pub const Z_OK: c_int = 0;
pub const Z_STREAM_END: c_int = 1;
pub const Z_NEED_DICT: c_int = 2;
pub const Z_ERRNO: c_int = -1;
pub const Z_STREAM_ERROR: c_int = -2;
pub const Z_DATA_ERROR: c_int = -3;
pub const Z_MEM_ERROR: c_int = -4;
pub const Z_BUF_ERROR: c_int = -5;
pub const Z_VERSION_ERROR: c_int = -6;

pub const Z_NO_COMPRESSION: c_int = 0;
pub const Z_BEST_SPEED: c_int = 1;
pub const Z_BEST_COMPRESSION: c_int = 9;
pub const Z_DEFAULT_COMPRESSION: c_int = -1;

pub const Z_DEFAULT_STRATEGY: c_int = 0;
pub const Z_FILTERED: c_int = 1;
pub const Z_HUFFMAN_ONLY: c_int = 2;
pub const Z_RLE: c_int = 3;
pub const Z_FIXED: c_int = 4;

pub const Z_DEFLATED: c_int = 8;

/// C ABI layout for `z_stream` (`deps/zlib/zlib.h`).
#[repr(C)]
pub struct ZStream {
    pub next_in: *const u8,
    pub avail_in: c_uint,
    pub total_in: c_ulong,
    pub next_out: *mut u8,
    pub avail_out: c_uint,
    pub total_out: c_ulong,
    pub msg: *const c_char,
    pub state: *mut c_void,
    pub zalloc: *const c_void,
    pub zfree: *const c_void,
    pub opaque: *mut c_void,
    pub data_type: c_int,
    pub adler: c_ulong,
    pub reserved: c_ulong,
}

impl Default for ZStream {
    fn default() -> Self {
        Self {
            next_in: std::ptr::null(),
            avail_in: 0,
            total_in: 0,
            next_out: std::ptr::null_mut(),
            avail_out: 0,
            total_out: 0,
            msg: std::ptr::null(),
            state: std::ptr::null_mut(),
            zalloc: std::ptr::null(),
            zfree: std::ptr::null(),
            opaque: std::ptr::null_mut(),
            data_type: 0,
            adler: 0,
            reserved: 0,
        }
    }
}

/// C ABI layout for `gz_header` (`deps/zlib/zlib.h`).
#[repr(C)]
pub struct GzHeader {
    pub text: c_int,
    pub time: c_ulong,
    pub xflags: c_int,
    pub os: c_int,
    pub extra: *mut u8,
    pub extra_len: c_uint,
    pub extra_max: c_uint,
    pub name: *mut u8,
    pub name_max: c_uint,
    pub comment: *mut u8,
    pub comm_max: c_uint,
    pub hcrc: c_int,
    pub done: c_int,
}

impl Default for GzHeader {
    fn default() -> Self {
        Self {
            text: 0,
            time: 0,
            xflags: 0,
            os: 255,
            extra: std::ptr::null_mut(),
            extra_len: 0,
            extra_max: 0,
            name: std::ptr::null_mut(),
            name_max: 0,
            comment: std::ptr::null_mut(),
            comm_max: 0,
            hcrc: 0,
            done: 0,
        }
    }
}

/// Status codes returned by `libdeflate` decompression functions.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibdeflateResult {
    Success = 0,
    BadData = 1,
    ShortOutput = 2,
    InsufficientSpace = 3,
}

pub const ZSTD_CONTENTSIZE_UNKNOWN: u64 = u64::MAX;
pub const ZSTD_CONTENTSIZE_ERROR: u64 = u64::MAX - 1;

pub const ZSTD_E_CONTINUE: c_int = 0;
pub const ZSTD_E_FLUSH: c_int = 1;
pub const ZSTD_E_END: c_int = 2;

pub const ZSTD_C_COMPRESSION_LEVEL: c_int = 100;
pub const ZSTD_C_WINDOW_LOG: c_int = 101;
pub const ZSTD_C_CHECKSUM_FLAG: c_int = 201;
pub const ZSTD_D_WINDOW_LOG_MAX: c_int = 100;

pub const ZSTD_RESET_SESSION_ONLY: c_int = 1;
pub const ZSTD_RESET_PARAMETERS: c_int = 2;
pub const ZSTD_RESET_SESSION_AND_PARAMETERS: c_int = 3;

/// C ABI layout for `ZSTD_inBuffer` (`deps/zstd/lib/zstd.h`).
#[repr(C)]
pub struct ZstdInBuffer {
    pub src: *const c_void,
    pub size: usize,
    pub pos: usize,
}

/// C ABI layout for `ZSTD_outBuffer` (`deps/zstd/lib/zstd.h`).
#[repr(C)]
pub struct ZstdOutBuffer {
    pub dst: *mut c_void,
    pub size: usize,
    pub pos: usize,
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
    pub fn er_ws_send_with_compress(ws: *mut c_void, message: *const c_char, message_len: usize, is_binary: i32, compress: i32);
    pub fn er_ws_close(ws: *mut c_void);
    pub fn er_ws_close_with_code(ws: *mut c_void, code: i32, message: *const c_char, message_len: usize);
    pub fn er_ws_subscribe(ws: *mut c_void, topic: *const c_char, topic_len: usize) -> bool;
    pub fn er_ws_unsubscribe(ws: *mut c_void, topic: *const c_char, topic_len: usize) -> bool;
    pub fn er_ws_is_subscribed(ws: *mut c_void, topic: *const c_char, topic_len: usize) -> bool;
    pub fn er_ws_publish(ws: *mut c_void, topic: *const c_char, topic_len: usize, message: *const c_char, message_len: usize, is_binary: i32) -> bool;
    pub fn er_ws_publish_with_compress(ws: *mut c_void, topic: *const c_char, topic_len: usize, message: *const c_char, message_len: usize, is_binary: i32, compress: i32) -> bool;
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

    // C zlib 1.4 streaming DEFLATE / zlib / gzip API (deps/zlib)
    pub fn zlibVersion() -> *const c_char;
    pub fn deflateInit2_(
        strm: *mut ZStream,
        level: c_int,
        method: c_int,
        window_bits: c_int,
        mem_level: c_int,
        strategy: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    pub fn deflate(strm: *mut ZStream, flush: c_int) -> c_int;
    pub fn deflateEnd(strm: *mut ZStream) -> c_int;
    pub fn deflateReset(strm: *mut ZStream) -> c_int;
    pub fn deflateBound(strm: *mut ZStream, source_len: c_ulong) -> c_ulong;
    pub fn deflateBound_z(strm: *mut ZStream, source_len: usize) -> usize;
    pub fn deflateParams(strm: *mut ZStream, level: c_int, strategy: c_int) -> c_int;
    pub fn deflateSetDictionary(
        strm: *mut ZStream,
        dictionary: *const u8,
        dict_length: c_uint,
    ) -> c_int;
    pub fn deflateSetHeader(strm: *mut ZStream, head: *mut GzHeader) -> c_int;
    pub fn inflateInit2_(
        strm: *mut ZStream,
        window_bits: c_int,
        version: *const c_char,
        stream_size: c_int,
    ) -> c_int;
    pub fn inflate(strm: *mut ZStream, flush: c_int) -> c_int;
    pub fn inflateEnd(strm: *mut ZStream) -> c_int;
    pub fn inflateReset(strm: *mut ZStream) -> c_int;
    pub fn inflateReset2(strm: *mut ZStream, window_bits: c_int) -> c_int;
    pub fn inflateSetDictionary(
        strm: *mut ZStream,
        dictionary: *const u8,
        dict_length: c_uint,
    ) -> c_int;
    pub fn inflateGetHeader(strm: *mut ZStream, head: *mut GzHeader) -> c_int;
    pub fn adler32_z(adler: c_ulong, buf: *const u8, len: usize) -> c_ulong;
    pub fn crc32_z(crc: c_ulong, buf: *const u8, len: usize) -> c_ulong;

    // C zstd v1.6.0 compression, streaming, and dictionary API (deps/zstd)
    pub fn ZSTD_versionNumber() -> c_uint;
    pub fn ZSTD_versionString() -> *const c_char;
    pub fn ZSTD_isError(code: usize) -> c_uint;
    pub fn ZSTD_getErrorName(code: usize) -> *const c_char;
    pub fn ZSTD_minCLevel() -> c_int;
    pub fn ZSTD_maxCLevel() -> c_int;
    pub fn ZSTD_defaultCLevel() -> c_int;
    pub fn ZSTD_compressBound(src_size: usize) -> usize;
    pub fn ZSTD_getFrameContentSize(src: *const c_void, src_size: usize) -> u64;
    pub fn ZSTD_createCCtx() -> *mut c_void;
    pub fn ZSTD_freeCCtx(cctx: *mut c_void) -> usize;
    pub fn ZSTD_CCtx_reset(cctx: *mut c_void, reset: c_int) -> usize;
    pub fn ZSTD_CCtx_setParameter(cctx: *mut c_void, param: c_int, value: c_int) -> usize;
    pub fn ZSTD_CCtx_loadDictionary(
        cctx: *mut c_void,
        dict: *const c_void,
        dict_size: usize,
    ) -> usize;
    pub fn ZSTD_compressCCtx(
        cctx: *mut c_void,
        dst: *mut c_void,
        dst_capacity: usize,
        src: *const c_void,
        src_size: usize,
        compression_level: c_int,
    ) -> usize;
    pub fn ZSTD_compress2(
        cctx: *mut c_void,
        dst: *mut c_void,
        dst_capacity: usize,
        src: *const c_void,
        src_size: usize,
    ) -> usize;
    pub fn ZSTD_compressStream2(
        cctx: *mut c_void,
        output: *mut ZstdOutBuffer,
        input: *mut ZstdInBuffer,
        end_op: c_int,
    ) -> usize;
    pub fn ZSTD_CStreamOutSize() -> usize;
    pub fn ZSTD_createDCtx() -> *mut c_void;
    pub fn ZSTD_freeDCtx(dctx: *mut c_void) -> usize;
    pub fn ZSTD_DCtx_reset(dctx: *mut c_void, reset: c_int) -> usize;
    pub fn ZSTD_DCtx_setParameter(dctx: *mut c_void, param: c_int, value: c_int) -> usize;
    pub fn ZSTD_DCtx_loadDictionary(
        dctx: *mut c_void,
        dict: *const c_void,
        dict_size: usize,
    ) -> usize;
    pub fn ZSTD_decompressDCtx(
        dctx: *mut c_void,
        dst: *mut c_void,
        dst_capacity: usize,
        src: *const c_void,
        src_size: usize,
    ) -> usize;
    pub fn ZSTD_decompressStream(
        zds: *mut c_void,
        output: *mut ZstdOutBuffer,
        input: *mut ZstdInBuffer,
    ) -> usize;
    pub fn ZSTD_DStreamOutSize() -> usize;
    pub fn ZSTD_compress_usingDict(
        ctx: *mut c_void,
        dst: *mut c_void,
        dst_capacity: usize,
        src: *const c_void,
        src_size: usize,
        dict: *const c_void,
        dict_size: usize,
        compression_level: c_int,
    ) -> usize;
    pub fn ZSTD_decompress_usingDict(
        dctx: *mut c_void,
        dst: *mut c_void,
        dst_capacity: usize,
        src: *const c_void,
        src_size: usize,
        dict: *const c_void,
        dict_size: usize,
    ) -> usize;
    pub fn ZDICT_trainFromBuffer(
        dict_buffer: *mut c_void,
        dict_buffer_capacity: usize,
        samples_buffer: *const c_void,
        samples_sizes: *const usize,
        nb_samples: c_uint,
    ) -> usize;
    pub fn ZDICT_isError(error_code: usize) -> c_uint;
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
