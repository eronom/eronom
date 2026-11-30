pub use eronom_core::stdlib::file::{
    mime_type_for_path, native_eronom_file_exists_sync, native_eronom_file_json_sync,
    native_eronom_file_text_sync, native_eronom_get_file_size, native_eronom_get_mime_type,
    native_eronom_is_file,
};
use crate::vm::execute::VM;
use crate::vm::value::Value;
use super::types::*;
pub use super::string_api::*;
pub use super::file_write::*;

pub fn native_eronom_file_exists(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::boolean(false);
    }
    let path_val = args[0];
    let Some(path_str) = path_val.as_str().map(|s| s.to_string()) else {
        return Value::boolean(false);
    };

    let vm_ptr = ACTIVE_VM.with(|active| active.get());
    if vm_ptr.is_null() {
        return native_eronom_file_exists_sync(args);
    }
    let vm = unsafe { &mut *vm_ptr };

    if vm.use_evented_io {
        let prom = crate::vm::gc::GcPromise::pending();
        let promise_ptr = crate::vm::gc::gc_allocate(crate::vm::gc::GcData::Promise(Box::new(prom)));

        let suspended_stack = std::mem::take(&mut vm.stack);
        let suspended_frames = std::mem::take(&mut vm.frames);

        unsafe {
            match &mut (*promise_ptr).data {
                crate::vm::gc::GcData::Promise(p) => {
                    p.suspended_stack = suspended_stack;
                    p.suspended_frames = suspended_frames;
                }
                _ => unreachable!(),
            }
        }

        let el = vm.event_loop.sender();
        el.increment_active_tasks();

        let promise_ptr_usize = promise_ptr as usize;

        std::thread::spawn(move || {
            let promise_ptr = promise_ptr_usize as *mut crate::vm::gc::GcObject;
            let exists = std::path::Path::new(&path_str).exists();
            let res_val = Value::boolean(exists);

            el.post_and_decrement(crate::vm::execute::EventLoopTask {
                callback: Value::null(),
                args: Vec::new(),
                result: crate::vm::execute::AsyncResult::ResolvePromise(promise_ptr, res_val),
            });
        });

        Value::null()
    } else {
        native_eronom_file_exists_sync(args)
    }
}

pub fn native_eronom_file_text(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let path_val = args[0];
    let Some(path_str) = path_val.as_str().map(|s| s.to_string()) else {
        return Value::null();
    };

    let vm_ptr = ACTIVE_VM.with(|active| active.get());
    if vm_ptr.is_null() {
        return native_eronom_file_text_sync(args);
    }
    let vm = unsafe { &mut *vm_ptr };

    if vm.use_evented_io {
        let prom = crate::vm::gc::GcPromise::pending();
        let promise_ptr = crate::vm::gc::gc_allocate(crate::vm::gc::GcData::Promise(Box::new(prom)));

        let suspended_stack = std::mem::take(&mut vm.stack);
        let suspended_frames = std::mem::take(&mut vm.frames);

        unsafe {
            match &mut (*promise_ptr).data {
                crate::vm::gc::GcData::Promise(p) => {
                    p.suspended_stack = suspended_stack;
                    p.suspended_frames = suspended_frames;
                }
                _ => unreachable!(),
            }
        }

        let el = vm.event_loop.sender();
        el.increment_active_tasks();

        let promise_ptr_usize = promise_ptr as usize;

        std::thread::spawn(move || {
            let promise_ptr = promise_ptr_usize as *mut crate::vm::gc::GcObject;
            let content = std::fs::read_to_string(&path_str).map_err(|e| e.to_string());

            el.post_and_decrement(crate::vm::execute::EventLoopTask {
                callback: Value::null(),
                args: Vec::new(),
                result: crate::vm::execute::AsyncResult::ResolveTextPromise(promise_ptr, content),
            });
        });

        Value::null()
    } else {
        native_eronom_file_text_sync(args)
    }
}

pub fn native_eronom_file_json(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let path_val = args[0];
    let Some(path_str) = path_val.as_str().map(|s| s.to_string()) else {
        return Value::null();
    };

    let vm_ptr = ACTIVE_VM.with(|active| active.get());
    if vm_ptr.is_null() {
        return native_eronom_file_json_sync(args);
    }
    let vm = unsafe { &mut *vm_ptr };

    if vm.use_evented_io {
        let prom = crate::vm::gc::GcPromise::pending();
        let promise_ptr = crate::vm::gc::gc_allocate(crate::vm::gc::GcData::Promise(Box::new(prom)));

        let suspended_stack = std::mem::take(&mut vm.stack);
        let suspended_frames = std::mem::take(&mut vm.frames);

        unsafe {
            match &mut (*promise_ptr).data {
                crate::vm::gc::GcData::Promise(p) => {
                    p.suspended_stack = suspended_stack;
                    p.suspended_frames = suspended_frames;
                }
                _ => unreachable!(),
            }
        }

        let el = vm.event_loop.sender();
        el.increment_active_tasks();

        let promise_ptr_usize = promise_ptr as usize;

        std::thread::spawn(move || {
            let promise_ptr = promise_ptr_usize as *mut crate::vm::gc::GcObject;
            let content = std::fs::read_to_string(&path_str).map_err(|e| e.to_string());

            el.post_and_decrement(crate::vm::execute::EventLoopTask {
                callback: Value::null(),
                args: Vec::new(),
                result: crate::vm::execute::AsyncResult::ResolveJsonPromise(promise_ptr, content),
            });
        });

        Value::null()
    } else {
        native_eronom_file_json_sync(args)
    }
}

pub fn native_file_global(args: Vec<Value>) -> Value {
    if args.is_empty() {
        return Value::null();
    }
    let path_val = args[0];
    let path_str = match path_val.as_str() {
        Some(s) => s.to_string(),
        None => return Value::null(),
    };

    let vm_ptr = ACTIVE_VM.with(|active| active.get());
    if vm_ptr.is_null() {
        return Value::null();
    }
    let vm = unsafe { &mut *vm_ptr };

    let mime = mime_type_for_path(&path_str);
    let size = std::fs::metadata(&path_str).map(|m| m.len()).unwrap_or(0);

    super::multipart::construct_file_object(vm, &path_str, mime, size as usize)
}

pub fn register_eronom_file_api(vm: &mut VM) -> Result<(), String> {
    // 1. Register native functions for Eronom File API
    vm.register_global("Eronom_nativeFileExists", Value::native_function(native_eronom_file_exists));
    vm.register_global("Eronom_nativeFileText", Value::native_function(native_eronom_file_text));
    vm.register_global("Eronom_nativeFileJson", Value::native_function(native_eronom_file_json));
    vm.register_global("Eronom_nativeGetMimeType", Value::native_function(native_eronom_get_mime_type));
    vm.register_global("Eronom_nativeGetFileSize", Value::native_function(native_eronom_get_file_size));
    vm.register_global("Eronom_nativeIsFile", Value::native_function(native_eronom_is_file));
    vm.register_global("Eronom_nativeWriteFile", Value::native_function(native_eronom_write_file));

    // 2. Register global built-ins so they are available without imports
    vm.register_global("file", Value::native_function(native_file_global));
    vm.register_global("write", Value::native_function(native_write_global));

    // 3. Register native string helpers
    vm.register_global("stringSplit", Value::native_function(native_string_split));
    vm.register_global("stringIncludes", Value::native_function(native_string_includes));
    vm.register_global("stringStartsWith", Value::native_function(native_string_starts_with));
    vm.register_global("stringEndsWith", Value::native_function(native_string_ends_with));
    vm.register_global("stringSubstring", Value::native_function(native_string_substring));
    vm.register_global("stringReplace", Value::native_function(native_string_replace));
    vm.register_global("stringTrim", Value::native_function(native_string_trim));
    vm.register_global("stringLength", Value::native_function(native_string_length));
    vm.register_global("stringCharAt", Value::native_function(native_string_char_at));
    vm.register_global("stringIndexOf", Value::native_function(native_string_index_of));

    // 4. Register core structured concurrency runtime
    let preamble = r#"
        const callWithArity = (func, args) => {
            const length = arrayLen(args)
            if (length == 0) { return func() }
            if (length == 1) { return func(args[0]) }
            if (length == 2) { return func(args[0], args[1]) }
            if (length == 3) { return func(args[0], args[1], args[2]) }
            if (length == 4) { return func(args[0], args[1], args[2], args[3]) }
            if (length == 5) { return func(args[0], args[1], args[2], args[3], args[4]) }
            return func()
        }

        const spawnTask = (func, args) => {
            const pair = createPromisePair()
            setTimeout((f, a, resolve) => {
                const res = callWithArity(f, a)
                resolve(res)
            }, 0, func, args, pair.resolve)
            return pair.promise
        }

        const spawn = spawnTask
    "#;

    let tokens = crate::frontend::lex(preamble);
    let mut parser = crate::frontend::Parser::new(tokens);
    if let Ok(stmts) = parser.parse() {
        let compiler = crate::vm::compiler::Compiler::new();
        if let Ok(func) = compiler.compile(&stmts) {
            if let Err(e) = vm.run(func) {
                eprintln!("[register_eronom_file_api] Error running preamble: {}", e);
            }
        }
    }

    Ok(())
}
