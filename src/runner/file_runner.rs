use crate::vm as backend;
use crate::frontend;
use crate::jit;
use backend::{Compiler, VM, Value};
use super::natives::*;
use super::http_detect::{find_listen_port, has_http_import};

pub struct GcGuard;
impl Drop for GcGuard {
    fn drop(&mut self) {
        backend::er_http::set_override_listen_port(None);
        backend::er_http::set_production_mode(false);
        backend::gc_free_all();
        jit::reset_jit_state();
    }
}

pub fn run_file(path: &str) -> anyhow::Result<()> {
    jit::init_jit_hooks();
    eronom_core::debug_alloc::init_from_env();
    if eronom_core::debug_alloc::is_enabled() {
        eronom_core::debug_alloc::reset();
    }
    let _guard = GcGuard;
    let path_buf = std::path::PathBuf::from(path);
    if !path_buf.exists() {
        anyhow::bail!("File not found: {}", path);
    }

    let stmts = match frontend::parse_and_resolve_imports(&path_buf) {
        Ok(s) => s,
        Err(e) => anyhow::bail!("Compile/Import error: {}", e),
    };

    let fe = frontend::infer_effects(&stmts);
    if let Err(effect_errors) = frontend::check_sync_constraints(&stmts, &fe) {
        let mut err_msg = String::from("Compile error: synchronous constraint violation:\n");
        for err in effect_errors {
            err_msg.push_str(&format!("  - {}\n", err));
        }
        anyhow::bail!("{}", err_msg);
    }

    let parsed_toml = std::path::Path::new(path)
        .parent()
        .and_then(backend::er_http::load_toml_for_dir);

    if has_http_import(&stmts) {
        let mut port = find_listen_port(&stmts);
        if port.is_none() {
            port = parsed_toml
                .as_ref()
                .and_then(|v| v.get("server")?.get("port")?.as_integer())
                .map(|p| p as i32);
        }
        let final_port = port.unwrap_or(3000);
        backend::er_http::LISTEN_PORT.with(|p| p.set(Some(final_port)));
    }

    let mut vm = VM::new();
    vm.register_global("print", Value::native_function(native_print));
    vm.register_global("router", Value::native_function(backend::er_http::native_route));
    vm.register_global("Eronom_nativeRoute", Value::native_function(backend::er_http::native_route));
    vm.register_global("serve", Value::native_function(backend::er_http::native_serve));
    vm.register_global("render", Value::native_function(native_render));
    vm.register_global("renderString", Value::native_function(native_render_string));
    vm.register_global("Eronom_nativeRender", Value::native_function(native_render));
    vm.register_global("Eronom_nativeRenderString", Value::native_function(native_render_string));
    vm.register_global("fetch", Value::native_function(backend::er_http::native_fetch));
    vm.register_global("setTimeout", Value::native_function(backend::er_http::native_set_timeout));
    vm.register_global("clearTimeout", Value::native_function(backend::er_http::native_clear_timeout));
    vm.register_global("fetchSync", Value::native_function(backend::er_http::native_fetch_sync));
    vm.register_global("fetchEvented", Value::native_function(backend::er_http::native_fetch_evented));
    vm.register_global("futureAwait", Value::native_function(backend::er_http::native_future_await));
    vm.register_global("arrayLen", Value::native_function(backend::er_http::native_array_len));
    vm.register_global("arrayPush", Value::native_function(backend::er_http::native_array_push));
    vm.register_global("sleep", Value::native_function(backend::er_http::native_sleep));
    vm.register_global("createPromisePair", Value::native_function(backend::er_http::native_create_promise_pair));
    vm.register_global("setIoMode", Value::native_function(backend::er_http::native_set_io_mode));
    vm.register_global("getIoMode", Value::native_function(backend::er_http::native_get_io_mode));
    vm.register_global("now", Value::native_function(native_now));
    vm.register_global("localTimeString", Value::native_function(native_local_time_string));
    backend::execute::fiber::register_fiber_natives(&mut vm);
    backend::er_http::register_eronom_file_api(&mut vm).unwrap();
    backend::std_fs::register_fs_natives(&mut vm);
    backend::std_path::register_path_natives(&mut vm);
    backend::std_compress::register_compress_natives(&mut vm);
    backend::std_crypto::register_crypto_natives(&mut vm);
    backend::std_json::register_json_natives(&mut vm);
    backend::std_system::register_system_natives(&mut vm);
    backend::er_http::set_target_script_path(path);
    if let Some(ref toml_val) = parsed_toml {
        let config_val = backend::er_http::toml_to_value(toml_val);
        vm.register_global("config", config_val);
    }

    let compiler = Compiler::new();
    let function = match compiler.compile(&stmts) {
        Ok(f) => f,
        Err(e) => {
            eprintln!("{}", e);
            std::process::exit(1);
        }
    };

    let func_ptr = backend::gc::gc_allocate(backend::gc::GcData::Function(Box::new(function)));
    let func_val = Value::function(func_ptr);
    backend::gc::gc_push_temp_slice(&func_val, 1);
    let run_res = vm.run_function_ptr(func_ptr);
    backend::gc::gc_pop_temp_slice();

    if let Err(e) = run_res {
        anyhow::bail!("VM Runtime error: {}", e);
    }

    if let Err(e) = vm.run_event_loop() {
        anyhow::bail!("VM Event loop error: {}", e);
    }

    if eronom_core::debug_alloc::is_enabled() {
        if let Some(leak_report) = eronom_core::debug_alloc::format_leak_report() {
            anyhow::bail!("{}", leak_report.trim_end());
        }
    }

    backend::er_http::start_http_server_if_needed(&mut vm);

    Ok(())
}
