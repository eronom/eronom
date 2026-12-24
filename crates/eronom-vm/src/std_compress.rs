pub use eronom_net::natives::{
    native_checksum_adler32, native_checksum_crc32, native_compress_brotli,
    native_compress_deflate, native_compress_deflate_with_dict, native_compress_gzip,
    native_compress_zlib, native_compress_zlib_with_dict, native_compress_zstd,
    native_compress_zstd_with_dict, native_decompress_brotli, native_decompress_brotli_text,
    native_decompress_deflate, native_decompress_deflate_text,
    native_decompress_deflate_text_with_dict, native_decompress_deflate_with_dict,
    native_decompress_gzip, native_decompress_gzip_text, native_decompress_zlib,
    native_decompress_zlib_text, native_decompress_zlib_text_with_dict,
    native_decompress_zlib_with_dict, native_decompress_zstd, native_decompress_zstd_text,
    native_decompress_zstd_text_with_dict, native_decompress_zstd_with_dict, native_stream_close,
    native_stream_create, native_stream_finish, native_stream_finish_text,
    native_stream_get_header, native_stream_push, native_stream_push_text, native_stream_reset,
    native_stream_set_header, native_zlib_version, native_zstd_train_dict, native_zstd_version,
};

use super::execute::VM;
use super::value::Value;

pub fn register_compress_natives(vm: &mut VM) {
    vm.register_global("Eronom_nativeGzipCompress", Value::native_function(native_compress_gzip));
    vm.register_global("Eronom_nativeGzipDecompress", Value::native_function(native_decompress_gzip));
    vm.register_global("Eronom_nativeGzipDecompressText", Value::native_function(native_decompress_gzip_text));
    vm.register_global("Eronom_nativeDeflateCompress", Value::native_function(native_compress_deflate));
    vm.register_global("Eronom_nativeDeflateDecompress", Value::native_function(native_decompress_deflate));
    vm.register_global("Eronom_nativeDeflateDecompressText", Value::native_function(native_decompress_deflate_text));
    vm.register_global("Eronom_nativeZlibCompress", Value::native_function(native_compress_zlib));
    vm.register_global("Eronom_nativeZlibDecompress", Value::native_function(native_decompress_zlib));
    vm.register_global("Eronom_nativeZlibDecompressText", Value::native_function(native_decompress_zlib_text));
    vm.register_global("Eronom_nativeBrotliCompress", Value::native_function(native_compress_brotli));
    vm.register_global("Eronom_nativeBrotliDecompress", Value::native_function(native_decompress_brotli));
    vm.register_global("Eronom_nativeBrotliDecompressText", Value::native_function(native_decompress_brotli_text));
    vm.register_global("Eronom_nativeZstdVersion", Value::native_function(native_zstd_version));
    vm.register_global("Eronom_nativeZstdCompress", Value::native_function(native_compress_zstd));
    vm.register_global("Eronom_nativeZstdDecompress", Value::native_function(native_decompress_zstd));
    vm.register_global("Eronom_nativeZstdDecompressText", Value::native_function(native_decompress_zstd_text));
    vm.register_global("Eronom_nativeZstdCompressWithDict", Value::native_function(native_compress_zstd_with_dict));
    vm.register_global("Eronom_nativeZstdDecompressWithDict", Value::native_function(native_decompress_zstd_with_dict));
    vm.register_global("Eronom_nativeZstdDecompressTextWithDict", Value::native_function(native_decompress_zstd_text_with_dict));
    vm.register_global("Eronom_nativeZstdTrainDict", Value::native_function(native_zstd_train_dict));
    vm.register_global("Eronom_nativeCrc32", Value::native_function(native_checksum_crc32));
    vm.register_global("Eronom_nativeAdler32", Value::native_function(native_checksum_adler32));
    vm.register_global("Eronom_nativeZlibVersion", Value::native_function(native_zlib_version));
    vm.register_global("Eronom_nativeZlibCompressWithDict", Value::native_function(native_compress_zlib_with_dict));
    vm.register_global("Eronom_nativeZlibDecompressWithDict", Value::native_function(native_decompress_zlib_with_dict));
    vm.register_global("Eronom_nativeZlibDecompressTextWithDict", Value::native_function(native_decompress_zlib_text_with_dict));
    vm.register_global("Eronom_nativeDeflateCompressWithDict", Value::native_function(native_compress_deflate_with_dict));
    vm.register_global("Eronom_nativeDeflateDecompressWithDict", Value::native_function(native_decompress_deflate_with_dict));
    vm.register_global("Eronom_nativeDeflateDecompressTextWithDict", Value::native_function(native_decompress_deflate_text_with_dict));
    vm.register_global("Eronom_nativeStreamCreate", Value::native_function(native_stream_create));
    vm.register_global("Eronom_nativeStreamPush", Value::native_function(native_stream_push));
    vm.register_global("Eronom_nativeStreamPushText", Value::native_function(native_stream_push_text));
    vm.register_global("Eronom_nativeStreamFinish", Value::native_function(native_stream_finish));
    vm.register_global("Eronom_nativeStreamFinishText", Value::native_function(native_stream_finish_text));
    vm.register_global("Eronom_nativeStreamReset", Value::native_function(native_stream_reset));
    vm.register_global("Eronom_nativeStreamClose", Value::native_function(native_stream_close));
    vm.register_global("Eronom_nativeStreamSetHeader", Value::native_function(native_stream_set_header));
    vm.register_global("Eronom_nativeStreamGetHeader", Value::native_function(native_stream_get_header));
}
