pub use eronom_core::stdlib::file::{
    native_eronom_write_file_sync, native_write_global_with, write_file_helper,
};

use crate::vm::value::Value;
use super::types::*;

pub fn native_eronom_write_file(args: Vec<Value>) -> Value {
    let vm_ptr = ACTIVE_VM.with(|active| active.get());
    if vm_ptr.is_null() {
        return native_eronom_write_file_sync(args);
    }
    let vm = unsafe { &mut *vm_ptr };

    if !vm.use_evented_io {
        return native_eronom_write_file_sync(args);
    }

    if args.len() < 3 {
        return Value::number(0.0);
    }
    let Some(path_str) = args[0].as_str().map(|s| s.to_string()) else {
        return Value::number(0.0);
    };
    let Some(data_str) = args[1].as_str().map(|s| s.to_string()) else {
        return Value::number(0.0);
    };
    let is_src_file = args[2].as_boolean();

    let prom = crate::vm::gc::GcPromise::pending();
    let promise_ptr = crate::vm::gc::gc_allocate(crate::vm::gc::GcData::Promise(Box::new(prom)));

    let suspended_stack = std::mem::take(&mut vm.stack);
    let suspended_frames = std::mem::take(&mut vm.frames);

    unsafe {
        if let crate::vm::gc::GcData::Promise(p) = &mut (*promise_ptr).data {
            p.suspended_stack = suspended_stack;
            p.suspended_frames = suspended_frames;
        }
    }

    let el = vm.event_loop.sender();
    el.increment_active_tasks();

    let promise_ptr_usize = promise_ptr as usize;

    std::thread::spawn(move || {
        let promise_ptr = promise_ptr_usize as *mut crate::vm::gc::GcObject;
        let res = write_file_helper(&path_str, &data_str, is_src_file);

        el.post_and_decrement(crate::vm::execute::EventLoopTask {
            callback: Value::null(),
            args: Vec::new(),
            result: crate::vm::execute::AsyncResult::ResolveWritePromise(promise_ptr, res),
        });
    });

    Value::null()
}

pub fn native_write_global(args: Vec<Value>) -> Value {
    native_write_global_with(args, native_eronom_write_file)
}
