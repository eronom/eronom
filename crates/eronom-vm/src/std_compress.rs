pub use eronom_net::natives::{
    native_checksum_adler32, native_checksum_crc32, native_compress_brotli,
    native_compress_deflate, native_compress_gzip, native_compress_zlib,
    native_decompress_brotli, native_decompress_brotli_text, native_decompress_deflate,
    native_decompress_deflate_text, native_decompress_gzip, native_decompress_gzip_text,
    native_decompress_zlib, native_decompress_zlib_text,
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
    vm.register_global("Eronom_nativeCrc32", Value::native_function(native_checksum_crc32));
    vm.register_global("Eronom_nativeAdler32", Value::native_function(native_checksum_adler32));
}
