pub use eronom_net::natives::{
    native_crypto_hash, native_crypto_hmac, native_crypto_random_bytes,
    native_crypto_random_hex, native_crypto_random_int, native_crypto_random_uuid,
    native_crypto_timing_safe_equal,
};

use super::execute::VM;
use super::value::Value;

pub fn register_crypto_natives(vm: &mut VM) {
    vm.register_global("Eronom_nativeCryptoHash", Value::native_function(native_crypto_hash));
    vm.register_global("Eronom_nativeCryptoHmac", Value::native_function(native_crypto_hmac));
    vm.register_global("Eronom_nativeCryptoTimingSafeEqual", Value::native_function(native_crypto_timing_safe_equal));
    vm.register_global("Eronom_nativeCryptoRandomUUID", Value::native_function(native_crypto_random_uuid));
    vm.register_global("Eronom_nativeCryptoRandomBytes", Value::native_function(native_crypto_random_bytes));
    vm.register_global("Eronom_nativeCryptoRandomHex", Value::native_function(native_crypto_random_hex));
    vm.register_global("Eronom_nativeCryptoRandomInt", Value::native_function(native_crypto_random_int));
}
