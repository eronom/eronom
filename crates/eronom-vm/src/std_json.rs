// Standard JSON module builtins for Eronom VM runtime.

pub use eronom_core::stdlib::json::*;

use super::value::Value;

pub fn register_json_natives(vm: &mut super::execute::VM) {
    vm.register_global("Eronom_nativeJsonParse", Value::native_function(native_json_parse));
    vm.register_global("Eronom_nativeJsonStringify", Value::native_function(native_json_stringify));
    vm.register_global("JSON", create_json_object());
}
