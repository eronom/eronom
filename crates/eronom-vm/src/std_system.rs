pub use eronom_core::stdlib::system::*;

use super::execute::VM;
use super::value::Value;

pub fn register_system_natives(vm: &mut VM) {
    vm.register_global("Eronom_nativeEnvGet", Value::native_function(native_env_get));
    vm.register_global("Eronom_nativeEnvSet", Value::native_function(native_env_set));
    vm.register_global("Eronom_nativeEnvHas", Value::native_function(native_env_has));
    vm.register_global("Eronom_nativeEnvRemove", Value::native_function(native_env_remove));
    vm.register_global("Eronom_nativeEnvAll", Value::native_function(native_env_all));

    vm.register_global("Eronom_nativeProcessArgs", Value::native_function(native_process_args));
    vm.register_global("Eronom_nativeProcessPid", Value::native_function(native_process_pid));
    vm.register_global("Eronom_nativeProcessCwd", Value::native_function(native_process_cwd));
    vm.register_global("Eronom_nativeProcessChdir", Value::native_function(native_process_chdir));
    vm.register_global("Eronom_nativeProcessExit", Value::native_function(native_process_exit));
    vm.register_global("Eronom_nativeProcessExec", Value::native_function(native_process_exec));
    vm.register_global("Eronom_nativeProcessPlatform", Value::native_function(native_process_platform));
    vm.register_global("Eronom_nativeProcessArch", Value::native_function(native_process_arch));

    vm.register_global("env", create_env_object());
    vm.register_global("process", create_process_object());
}
