pub use eronom_core::stdlib::path::*;

use super::execute::VM;
use super::value::Value;

pub fn register_path_natives(vm: &mut VM) {
    vm.register_global("Eronom_nativePathJoin", Value::native_function(native_path_join));
    vm.register_global("Eronom_nativePathResolve", Value::native_function(native_path_resolve));
    vm.register_global("Eronom_nativePathDirname", Value::native_function(native_path_dirname));
    vm.register_global("Eronom_nativePathBasename", Value::native_function(native_path_basename));
    vm.register_global("Eronom_nativePathExtname", Value::native_function(native_path_extname));
    vm.register_global("Eronom_nativePathNormalize", Value::native_function(native_path_normalize));
    vm.register_global("Eronom_nativePathIsAbsolute", Value::native_function(native_path_is_absolute));
}
