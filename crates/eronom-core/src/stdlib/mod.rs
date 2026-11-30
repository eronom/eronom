//! Shared core standard library native implementations used by both the VM and AOT runtimes.

pub mod arrays_strings;
pub mod file;
pub mod fs;
pub mod json;
pub mod path;
pub mod system;
pub mod time;

use crate::aot_rt_arrays::er_aot_call_value;
use crate::gc::{GcData, GcPromise, PromiseState, gc_allocate, get_or_create_string};
use crate::value::Value;

pub use arrays_strings::*;
pub use file::*;
pub use fs::*;
pub use json::*;
pub use path::*;
pub use system::*;
pub use time::*;

fn native_aot_get_io_mode(_args: Vec<Value>) -> Value {
    Value::string(get_or_create_string("threaded"))
}

fn native_aot_set_io_mode(_args: Vec<Value>) -> Value {
    Value::null()
}

fn native_aot_create_promise_pair(_args: Vec<Value>) -> Value {
    let prom = GcPromise::pending();
    let promise_ptr = gc_allocate(GcData::Promise(Box::new(prom)));
    let promise_val = Value::promise(promise_ptr);
    let resolver = Value(crate::value::TAG_METHOD_RESOLVE | (promise_ptr as u64 & crate::value::PTR_MASK));

    let mut map = crate::gc::get_pooled_map(2);
    let promise_key = get_or_create_string("promise");
    let resolve_key = get_or_create_string("resolve");
    map.insert(crate::value::MapKey(Value::string(promise_key)), promise_val);
    map.insert(crate::value::MapKey(Value::string(resolve_key)), resolver);
    let ptr = gc_allocate(GcData::Object(map));
    Value::object(ptr)
}

fn native_aot_spawn_task(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let func = args[0];
    let mut call_args: Vec<u64> = Vec::new();
    if let Some(arg_list) = args.get(1) {
        if arg_list.is_array() {
            let ptr = arg_list.as_gc_ptr();
            unsafe {
                if let GcData::Array(ref items) = (*ptr).data {
                    call_args.extend(items.iter().map(|v| v.0));
                }
            }
        }
    }
    let res = Value(er_aot_call_value(
        func.0,
        if call_args.is_empty() {
            std::ptr::null()
        } else {
            call_args.as_ptr()
        },
        call_args.len(),
    ));
    let mut prom = GcPromise::pending();
    prom.state = PromiseState::Fulfilled(res);
    Value::promise(gc_allocate(GcData::Promise(Box::new(prom))))
}

fn native_aot_future_await(args: Vec<Value>) -> Value {
    let Some(&val) = args.first() else {
        return Value::null();
    };
    if val.is_promise() {
        let ptr = val.as_gc_ptr();
        if !ptr.is_null() {
            unsafe {
                if let GcData::Promise(ref prom) = (*ptr).data {
                    if let PromiseState::Fulfilled(res) = prom.state {
                        return res;
                    }
                }
            }
        }
        return Value::null();
    }
    val
}

fn resolve_fn_ptr(name: &str) -> Option<fn(Vec<Value>) -> Value> {
    let f: fn(Vec<Value>) -> Value = match name {
        // Time & blocking sleep
        "now" => native_now,
        "localTimeString" => native_local_time_string,
        "sleep" => native_sleep_blocking,

        // Collection & string globals
        "arrayLen" => native_array_len,
        "arrayPush" => native_array_push,
        "stringSplit" => native_string_split,
        "stringIncludes" => native_string_includes,
        "stringStartsWith" => native_string_starts_with,
        "stringEndsWith" => native_string_ends_with,
        "stringSubstring" => native_string_substring,
        "stringReplace" => native_string_replace,
        "stringTrim" => native_string_trim,
        "stringLength" => native_string_length,
        "stringCharAt" => native_string_char_at,
        "stringIndexOf" => native_string_index_of,

        // File API (`std/io`)
        "Eronom_nativeFileExists" => native_eronom_file_exists_sync,
        "Eronom_nativeFileText" => native_eronom_file_text_sync,
        "Eronom_nativeFileJson" => native_eronom_file_json_sync,
        "Eronom_nativeGetMimeType" => native_eronom_get_mime_type,
        "Eronom_nativeGetFileSize" => native_eronom_get_file_size,
        "Eronom_nativeIsFile" => native_eronom_is_file,
        "Eronom_nativeWriteFile" => native_eronom_write_file_sync,
        "file" => native_file_global_aot,
        "write" => native_write_global_aot,

        // Blocking AOT compatibility for `std/io` Io.* helpers
        "getIoMode" => native_aot_get_io_mode,
        "setIoMode" => native_aot_set_io_mode,
        "spawnTask" | "spawn" => native_aot_spawn_task,
        "futureAwait" => native_aot_future_await,
        "createPromisePair" => native_aot_create_promise_pair,

        // Filesystem (`std/fs`)
        "Eronom_nativeReadDir" => native_fs_read_dir,
        "Eronom_nativeMakeDir" => native_fs_make_dir,
        "Eronom_nativeRemoveDir" => native_fs_remove_dir,
        "Eronom_nativeExists" => native_fs_exists,
        "Eronom_nativeStat" => native_fs_stat,
        "Eronom_nativeReadText" => native_fs_read_text,
        "Eronom_nativeWriteText" => native_fs_write_text,
        "Eronom_nativeAppendText" => native_fs_append_text,
        "Eronom_nativeReadBinary" => native_fs_read_binary,
        "Eronom_nativeWriteBinary" => native_fs_write_binary,
        "Eronom_nativeRemoveFile" => native_fs_remove_file,
        "Eronom_nativeCopyFile" => native_fs_copy_file,
        "Eronom_nativeRename" => native_fs_rename,
        "Eronom_nativeOpenReadStream" => native_fs_open_read_stream,
        "Eronom_nativeReadStreamChunk" => native_fs_read_stream_chunk,
        "Eronom_nativeReadStreamBinaryChunk" => native_fs_read_stream_binary_chunk,
        "Eronom_nativeCloseReadStream" => native_fs_close_read_stream,

        // Paths (`std/path`)
        "Eronom_nativePathJoin" => native_path_join,
        "Eronom_nativePathResolve" => native_path_resolve,
        "Eronom_nativePathDirname" => native_path_dirname,
        "Eronom_nativePathBasename" => native_path_basename,
        "Eronom_nativePathExtname" => native_path_extname,
        "Eronom_nativePathNormalize" => native_path_normalize,
        "Eronom_nativePathIsAbsolute" => native_path_is_absolute,

        // JSON (`std/json`)
        "Eronom_nativeJsonParse" => native_json_parse,
        "Eronom_nativeJsonStringify" => native_json_stringify,

        // Env & Process (`std/env`, `std/process`)
        "Eronom_nativeEnvGet" => native_env_get,
        "Eronom_nativeEnvSet" => native_env_set,
        "Eronom_nativeEnvHas" => native_env_has,
        "Eronom_nativeEnvRemove" => native_env_remove,
        "Eronom_nativeEnvAll" => native_env_all,
        "Eronom_nativeProcessArgs" => native_process_args,
        "Eronom_nativeProcessPid" => native_process_pid,
        "Eronom_nativeProcessCwd" => native_process_cwd,
        "Eronom_nativeProcessChdir" => native_process_chdir,
        "Eronom_nativeProcessExit" => native_process_exit,
        "Eronom_nativeProcessExec" => native_process_exec,
        "Eronom_nativeProcessPlatform" => native_process_platform,
        "Eronom_nativeProcessArch" => native_process_arch,
        _ => return None,
    };
    Some(f)
}

/// Returns `true` if `name` is provided by `eronom-core::stdlib` in AOT runtimes.
pub fn is_core_stdlib_global(name: &str) -> bool {
    resolve_fn_ptr(name).is_some() || name == "env" || name == "process"
}

/// Resolves a core standard-library global `Value` for AOT runtimes (`er_aot_get_global`).
/// Also returns whether the value should be cached in `globals` (for heap-allocated singletons like `env`/`process`).
pub fn resolve_core_stdlib_global(name: &str) -> Option<(Value, bool)> {
    if let Some(f) = resolve_fn_ptr(name) {
        return Some((Value::native_function(f), false));
    }
    match name {
        "env" => Some((create_env_object(), true)),
        "process" => Some((create_process_object(), true)),
        _ => None,
    }
}
