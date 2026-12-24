use std::time::Instant;
use crate::vm::execute::VM;
use crate::vm::value::Value;
use crate::vm::gc::{gc_write_barrier, GcData, get_or_create_string};
use crate::vm::value::MapKey;
use crate::jit::profile::{JIT_PROFILING, JIT_PROFILER};
use super::property::construct_struct_from_args_helper;

fn is_pure_inline_leaf(func: &crate::vm::bytecode::Function) -> bool {
    use crate::vm::bytecode::OpCode;
    if !func.is_pure
        || func.can_suspend
        || func.is_async
        || func.has_loop
        || !func.upvalues.is_empty()
        || !func.chunk.handlers.is_empty()
    {
        return false;
    }
    func.chunk.code.iter().all(|inst| {
        matches!(
            inst.op,
            OpCode::LoadConst
                | OpCode::LoadNull
                | OpCode::LoadBool
                | OpCode::Move
                | OpCode::Negate
                | OpCode::Not
                | OpCode::Add
                | OpCode::Sub
                | OpCode::Mul
                | OpCode::Div
                | OpCode::Mod
                | OpCode::BitAnd
                | OpCode::BitOr
                | OpCode::BitXor
                | OpCode::BitNot
                | OpCode::ShiftLeft
                | OpCode::ShiftRight
                | OpCode::Equal
                | OpCode::Greater
                | OpCode::Less
                | OpCode::ArrayLen
                | OpCode::Jump
                | OpCode::JumpIfFalse
                | OpCode::GetIndex
                | OpCode::Return
        )
    })
}

/// Fast inline-cache call bridge: executes compiled callees (including nested calls and closures)
/// without yielding back to `loop_jit.rs`, and records eligible targets into `slot_ptr`.
/// Returns: 0 = ok, -1 = fallback to `YieldCall`, -2 = exception/error, -3 = suspend.
#[unsafe(no_mangle)]
pub extern "C" fn er_jit_call_fast_ic(
    vm: *mut VM,
    callee: Value,
    func_reg: i64,
    arg_count: i64,
    caller_slots_io: *mut *mut Value,
    dest: *mut Value,
    inst_idx: i64,
    dest_reg: i64,
    slot_ptr: *mut crate::jit::feedback::CallIcSlot,
) -> i64 {
    unsafe {
        if !callee.is_function() {
            return -1;
        }
        let callee_obj = callee.as_gc_ptr();
        let (is_closure, raw_fn_ptr, func) = match &(*callee_obj).data {
            GcData::Function(f) => (false, callee_obj, f),
            GcData::Closure(c) => match &(*c.function).data {
                GcData::Function(f) => (true, c.function, f),
                _ => return -1,
            },
            _ => return -1,
        };

        if func.is_async || !func.chunk.handlers.is_empty() {
            return -1;
        }
        if arg_count as usize != func.arity {
            return -1;
        }

        let caller_slots = *caller_slots_io;
        let caller_slots_offset = caller_slots.offset_from((*vm).stack.as_ptr()) as usize;
        let callee_slots_offset = caller_slots_offset + (func_reg as usize) + 1;

        let count = func.invocation_count.get() + 1;
        func.invocation_count.set(count);

        let native_ptr = if let Some(ptr) = func.jit_ptr.get() {
            ptr
        } else if (*vm).jit_threshold == 0 || func.has_loop || count >= (*vm).jit_threshold {
            crate::jit::compile_function(&mut *vm, raw_fn_ptr)
        } else {
            return -1;
        };

        let constants_ptr = func.chunk.constants.as_ptr();
        if !slot_ptr.is_null() {
            let mut flags = if is_closure { 1u32 } else { 0u32 };
            if !is_closure && is_pure_inline_leaf(func) {
                flags |= 2;
            }
            (*slot_ptr).record(crate::jit::feedback::CallIcEntry {
                callee_ptr: raw_fn_ptr as usize,
                jit_ptr: native_ptr as usize,
                constants_ptr: constants_ptr as usize,
                arity: func.arity as u32,
                flags,
            });
        }

        if let Some(frame) = (*vm).frames.last_mut() {
            frame.ip = inst_idx as usize;
        }

        let needed = callee_slots_offset + 256;
        if (*vm).stack.len() < needed {
            (*vm).stack.resize(needed, Value::null());
        }
        let callee_frame_slots = (*vm).stack.as_mut_ptr().add(callee_slots_offset);

        type JitFn = unsafe extern "C" fn(
            vm: *mut VM,
            frame_slots: *mut Value,
            constants_ptr: *const Value,
            start_ip: usize,
            ip_out: *mut usize,
            dest_reg_out: *mut usize,
            func_reg_out: *mut usize,
            arg_count_out: *mut usize,
            ret_val_out: *mut Value,
        ) -> i64;

        let jit_fn: JitFn = std::mem::transmute(native_ptr);
        let mut ip_out: usize = 0;
        let mut dest_reg_out: usize = 0;
        let mut func_reg_out: usize = 0;
        let mut arg_count_out: usize = 0;
        let mut ret_val_out: Value = Value::null();

        (*vm).frames.push(crate::vm::execute::CallFrame {
            function: callee_obj,
            ip: 0,
            slots_offset: callee_slots_offset,
            dest_reg: dest_reg as usize,
        });

        let res = jit_fn(
            vm,
            callee_frame_slots,
            constants_ptr,
            0,
            &mut ip_out,
            &mut dest_reg_out,
            &mut func_reg_out,
            &mut arg_count_out,
            &mut ret_val_out,
        );

        let refresh_caller_slots = |vm_ptr: *mut VM| {
            if !(*vm_ptr).stack.is_empty() && caller_slots_offset < (*vm_ptr).stack.len() {
                *caller_slots_io = (*vm_ptr).stack.as_mut_ptr().add(caller_slots_offset);
            }
        };

        if res == 1 {
            if (*vm).has_error_flag != 0 {
                refresh_caller_slots(vm);
                return -2;
            }
            if (*vm).stack.is_empty() {
                return -3;
            }
            let callee_depth = (*vm).frames.len();
            let ret_val = (*vm).finalize_raw_frame_return(func, ret_val_out, callee_depth);
            if !(*vm).stack.is_empty() {
                if !(*vm).open_upvalues.is_empty() {
                    (*vm).close_upvalues(callee_slots_offset);
                }
                (*vm).frames.pop();
            }
            refresh_caller_slots(vm);
            *dest = ret_val;
            0
        } else if res == 0 || res == 2 {
            // Nested call or GC safepoint inside callee: hand callee execution to `execute_loop`.
            if let Some(frame) = (*vm).frames.last_mut() {
                frame.ip = ip_out;
            }
            let initial_depth = (*vm).frames.len() - 1;
            match (*vm).execute_loop(initial_depth) {
                Ok(val) => {
                    if (*vm).stack.is_empty() {
                        return -3;
                    }
                    refresh_caller_slots(vm);
                    *dest = val;
                    0
                }
                Err(e) => {
                    if (*vm).thrown_value.is_null() {
                        (*vm).error = Some(e);
                    }
                    while (*vm).frames.len() > initial_depth {
                        let popped_depth = (*vm).frames.len();
                        (*vm).free_raw_stack_for_depth(popped_depth);
                        (*vm).frames.pop();
                    }
                    refresh_caller_slots(vm);
                    -2
                }
            }
        } else if res == 3 {
            refresh_caller_slots(vm);
            -3
        } else if res == 4 {
            let initial_depth = (*vm).frames.len() - 1;
            if let Some(frame) = (*vm).frames.last_mut() {
                frame.ip = ip_out;
            }
            match (*vm).execute_loop_interpreter(initial_depth) {
                Ok(val) => {
                    refresh_caller_slots(vm);
                    *dest = val;
                    0
                }
                Err(e) => {
                    if (*vm).thrown_value.is_null() {
                        (*vm).error = Some(e);
                    }
                    while (*vm).frames.len() > initial_depth {
                        let popped_depth = (*vm).frames.len();
                        (*vm).free_raw_stack_for_depth(popped_depth);
                        (*vm).frames.pop();
                    }
                    refresh_caller_slots(vm);
                    -2
                }
            }
        } else {
            if !ret_val_out.is_null() {
                (*vm).thrown_value = ret_val_out;
            }
            let popped_depth = (*vm).frames.len();
            (*vm).free_raw_stack_for_depth(popped_depth);
            (*vm).frames.pop();
            refresh_caller_slots(vm);
            -2
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_call_fast(
    vm: *mut VM,
    callee: Value,
    callee_frame_slots: *mut Value,
    dest: *mut Value,
    inst_idx: i64,
    dest_reg: i64,
) -> i64 {
    unsafe {
        if let Some(frame) = (*vm).frames.last_mut() {
            frame.ip = inst_idx as usize;
        }
        if !callee.is_function() {
            return -1;
        }
        let func_ptr = (callee.0 & crate::vm::value::PTR_MASK) as *mut crate::vm::gc::GcObject;
        let (raw_fn_ptr, func) = match &(*func_ptr).data {
            GcData::Function(f) => (func_ptr, f),
            GcData::Closure(c) => match &(*c.function).data {
                GcData::Function(f) => (c.function, f),
                _ => return -1,
            },
            _ => return -1,
        };

        if func.is_async || !func.chunk.handlers.is_empty() {
            return -1;
        }

        let count = func.invocation_count.get() + 1;
        func.invocation_count.set(count);

        let native_ptr = if let Some(ptr) = func.jit_ptr.get() {
            ptr
        } else if (*vm).jit_threshold == 0 || func.has_loop || count >= (*vm).jit_threshold {
            crate::jit::compile_function(&mut *vm, raw_fn_ptr)
        } else {
            return -1;
        };

        type JitFn = unsafe extern "C" fn(
            vm: *mut VM,
            frame_slots: *mut Value,
            constants_ptr: *const Value,
            start_ip: usize,
            ip_out: *mut usize,
            dest_reg_out: *mut usize,
            func_reg_out: *mut usize,
            arg_count_out: *mut usize,
            ret_val_out: *mut Value,
        ) -> i64;

        let jit_fn: JitFn = std::mem::transmute(native_ptr);
        let constants_ptr = func.chunk.constants.as_ptr();

        let mut ip_out: usize = 0;
        let mut dest_reg_out: usize = 0;
        let mut func_reg_out: usize = 0;
        let mut arg_count_out: usize = 0;
        let mut ret_val_out: Value = Value::null();

        let slots_offset = callee_frame_slots.offset_from((*vm).stack.as_ptr()) as usize;
        (*vm).frames.push(crate::vm::execute::CallFrame {
            function: func_ptr,
            ip: 0,
            slots_offset,
            dest_reg: dest_reg as usize,
        });

        let res = jit_fn(
            vm,
            callee_frame_slots,
            constants_ptr,
            0,
            &mut ip_out,
            &mut dest_reg_out,
            &mut func_reg_out,
            &mut arg_count_out,
            &mut ret_val_out,
        );

        if res == 1 {
            let callee_depth = (*vm).frames.len();
            let ret_val_out = (*vm).finalize_raw_frame_return(func, ret_val_out, callee_depth);
            if !(*vm).stack.is_empty() {
                if !(*vm).open_upvalues.is_empty() {
                    (*vm).close_upvalues(slots_offset);
                }
                (*vm).frames.pop();
            }
            *dest = ret_val_out;
            0
        } else if res == 3 {
            -3
        } else if res == 4 {
            let initial_depth = (*vm).frames.len() - 1;
            match (*vm).execute_loop_interpreter(initial_depth) {
                Ok(val) => {
                    *dest = val;
                    0
                }
                Err(e) => {
                    (*vm).error = Some(e);
                    -2
                }
            }
        } else {
            if !ret_val_out.is_null() {
                (*vm).thrown_value = ret_val_out;
            }
            -2
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_call_non_vm(
    _vm: *mut VM,
    dest: *mut Value,
    callee: Value,
    func_reg: i64,
    arg_count: i64,
    frame_slots: *mut Value,
    inst_idx: i64,
    dest_reg: i64,
) -> i64 {
    let start_time = if JIT_PROFILING { Some(Instant::now()) } else { None };
    unsafe {
        if let Some(frame) = (*_vm).frames.last_mut() {
            frame.ip = inst_idx as usize;
        }
        let status = if callee.is_function() {
            let mut func_ptr = callee.as_gc_ptr();
            if let GcData::BuiltinMethod(builtin) = &(*func_ptr).data {
                let receiver = builtin.receiver;
                let method = builtin.method;
                let args = std::slice::from_raw_parts(frame_slots.offset((func_reg + 1) as isize), arg_count as usize);
                match (*_vm).execute_builtin_method(receiver, method, args) {
                    Ok(res) => {
                        *dest = res;
                        0
                    }
                    Err(err) => {
                        (*_vm).error = Some(err);
                        (*_vm).has_error_flag = 1;
                        -2
                    }
                }
            } else {
                let mut actual_arg_count = arg_count as usize;
                let mut callee_frame_slots = frame_slots.offset((func_reg + 1) as isize);

                if let GcData::BoundMethod(bound_method) = &(*func_ptr).data {
                    for i in (0..actual_arg_count).rev() {
                        *frame_slots.offset((func_reg + 2 + i as i64) as isize) = *frame_slots.offset((func_reg + 1 + i as i64) as isize);
                    }
                    *frame_slots.offset((func_reg + 1) as isize) = bound_method.receiver;
                    func_ptr = bound_method.function;
                    actual_arg_count += 1;
                }

                let raw_fn_ptr = match &(*func_ptr).data {
                    GcData::Function(_) => func_ptr,
                    GcData::Closure(c) => c.function,
                    _ => return -1,
                };

                let func_val = match &(*raw_fn_ptr).data {
                    GcData::Function(func) => func,
                    _ => return -1,
                };

                if actual_arg_count < func_val.arity {
                    for i in actual_arg_count..func_val.arity {
                        *callee_frame_slots.add(i) = Value::null();
                    }
                } else if actual_arg_count > func_val.arity {
                    (*_vm).error = Some(format!(
                        "Expected {} args but got {}",
                        func_val.arity, actual_arg_count
                    ));
                    (*_vm).has_error_flag = 1;
                    return -2;
                }

                if func_val.is_async || !func_val.chunk.handlers.is_empty() {
                    return -1; // Fallback to host VM loop for async or exception handlers
                } else {
                    let offset_from_base = callee_frame_slots.offset_from((*_vm).stack.as_ptr()) as usize;
                    if offset_from_base + 512 >= (*_vm).stack.len() {
                        let new_len = (*_vm).stack.len() * 2;
                        (*_vm).stack.resize(new_len, Value::null());
                        callee_frame_slots = (*_vm).stack.as_mut_ptr().add(offset_from_base);
                    }

                    let count = func_val.invocation_count.get() + 1;
                    func_val.invocation_count.set(count);

                    let native_ptr = if let Some(ptr) = func_val.jit_ptr.get() {
                        ptr
                    } else if (*_vm).jit_threshold == 0 || func_val.has_loop || count >= (*_vm).jit_threshold {
                        crate::jit::compile_function(&mut *_vm, raw_fn_ptr)
                    } else {
                        return -1;
                    };

                    type JitFn = unsafe extern "C" fn(
                        vm: *mut VM,
                        frame_slots: *mut Value,
                        constants_ptr: *const Value,
                        start_ip: usize,
                        ip_out: *mut usize,
                        dest_reg_out: *mut usize,
                        func_reg_out: *mut usize,
                        arg_count_out: *mut usize,
                        ret_val_out: *mut Value,
                    ) -> i64;

                    let jit_fn: JitFn = std::mem::transmute(native_ptr);
                    let constants_ptr = func_val.chunk.constants.as_ptr();

                    let mut ip_out: usize = 0;
                    let mut dest_reg_out: usize = 0;
                    let mut func_reg_out: usize = 0;
                    let mut arg_count_out: usize = 0;
                    let mut ret_val_out: Value = Value::null();

                    let slots_offset = callee_frame_slots.offset_from((*_vm).stack.as_ptr()) as usize;
                    (*_vm).frames.push(crate::vm::execute::CallFrame {
                        function: func_ptr,
                        ip: 0,
                        slots_offset,
                        dest_reg: dest_reg as usize,
                    });

                    let jit_res = jit_fn(
                        _vm,
                        callee_frame_slots,
                        constants_ptr,
                        0,
                        &mut ip_out,
                        &mut dest_reg_out,
                        &mut func_reg_out,
                        &mut arg_count_out,
                        &mut ret_val_out,
                    );

                    if jit_res == 1 {
                        if !(*_vm).stack.is_empty() {
                            (*_vm).close_upvalues(slots_offset);
                            (*_vm).frames.pop();
                        }
                        *dest = ret_val_out;
                        0
                    } else if jit_res == 3 {
                        -3
                    } else if jit_res == 4 {
                        let initial_depth = (*_vm).frames.len() - 1;
                        match (*_vm).execute_loop_interpreter(initial_depth) {
                            Ok(val) => {
                                *dest = val;
                                0
                            }
                            Err(e) => {
                                (*_vm).error = Some(e);
                                -2
                            }
                        }
                    } else {
                        if !ret_val_out.is_null() {
                            (*_vm).thrown_value = ret_val_out;
                        }
                        -2
                    }
                }
            }
        } else if callee.is_native_function() {
            let native = callee.as_native_fn();
            let mut args = Vec::with_capacity(arg_count as usize);
            for i in 0..arg_count {
                args.push(*frame_slots.offset((func_reg + 1 + i) as isize));
            }
            let result = native(args);
            if (*_vm).stack.is_empty() {
                -3
            } else {
                *dest = result;
                0
            }
        } else if callee.is_object() && matches!(&(*callee.as_gc_ptr()).data, GcData::StructConstructor(_)) {
            let ptr = callee.as_gc_ptr();
            let descriptor = match &(*ptr).data {
                GcData::StructConstructor(desc) => *desc,
                _ => return -1,
            };
            let mut args = Vec::with_capacity(arg_count as usize);
            for i in 0..arg_count {
                args.push(*frame_slots.offset((func_reg + 1 + i) as isize));
            }
            match construct_struct_from_args_helper(descriptor, args) {
                Ok(result) => {
                    *dest = result;
                    0
                }
                Err(err) => {
                    (*_vm).error = Some(err);
                    -2
                }
            }
        } else if callee.is_method_json() || callee.is_method_text() {
            let ptr = callee.as_gc_ptr();
            let result = match &(*ptr).data {
                GcData::Object(map) => {
                    let body_key = get_or_create_string("_body");
                    let body_val = map.get(&MapKey(Value::string(body_key))).cloned().unwrap_or(Value::null());
                    if callee.is_method_json() {
                        if body_val.is_string() {
                            let s = body_val.as_str().unwrap_or("");
                            crate::vm::json_parse(s).unwrap_or(Value::null())
                        } else {
                            Value::null()
                        }
                    } else {
                        body_val
                    }
                }
                _ => Value::null(),
            };
            *dest = result;
            0
        } else if callee.is_method_send_json() {
            let res_ptr = (callee.0 & crate::vm::value::PTR_MASK) as *mut std::ffi::c_void;
            if !res_ptr.is_null() {
                let arg = if arg_count > 0 {
                    *frame_slots.offset((func_reg + 1) as isize)
                } else {
                    Value::null()
                };
                let json_str = crate::vm::json_stringify(arg, None);
                crate::vm::er_http::end_http_response_json(res_ptr, &json_str);
            }
            *dest = Value::null();
            0
        } else if callee.is_method_resolve() {
            let promise_ptr = callee.as_gc_ptr();
            let arg = if arg_count > 0 {
                *frame_slots.offset((func_reg + 1) as isize)
            } else {
                Value::null()
            };
            (*_vm).event_loop.enqueue_task(crate::vm::execute::EventLoopTask {
                callback: Value::null(),
                args: Vec::new(),
                result: crate::vm::execute::AsyncResult::ResolvePromise(promise_ptr, arg),
            });
            *dest = Value::null();
            0
        } else if callee.is_array_method_push() || callee.is_array_method_pop() {
            let ptr = callee.as_gc_ptr();
            let result = match &mut (*ptr).data {
                GcData::Array(arr) => {
                    if callee.is_array_method_push() {
                        for i in 0..arg_count {
                            let arg = *frame_slots.offset((func_reg + 1 + i) as isize);
                            gc_write_barrier(ptr, &arg);
                            arr.push(arg);
                        }
                        Value::number(arr.len() as f64)
                    } else {
                        arr.pop().unwrap_or(Value::null())
                    }
                }
                _ => Value::null(),
            };
            *dest = result;
            0
        } else {
            -1 // Not a native function or method, needs fallback
        };
        if JIT_PROFILING {
            JIT_PROFILER.with(|p| {
                let mut s = p.borrow_mut();
                s.call_non_vm_count += 1;
                s.call_non_vm_time += start_time.unwrap().elapsed();
            });
        }
        status
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_array_push(arr_val: Value, arg: Value) -> Value {
    let start_time = if JIT_PROFILING { Some(Instant::now()) } else { None };
    unsafe {
        let ptr = arr_val.as_gc_ptr();
        let res = match &mut (*ptr).data {
            GcData::Array(arr) => {
                gc_write_barrier(ptr, &arg);
                arr.push(arg);
                Value::number(arr.len() as f64)
            }
            _ => Value::null(),
        };
        if JIT_PROFILING {
            JIT_PROFILER.with(|p| {
                let mut s = p.borrow_mut();
                s.call_non_vm_count += 1;
                s.call_non_vm_time += start_time.unwrap().elapsed();
            });
        }
        res
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_array_pop(arr_val: Value) -> Value {
    let start_time = if JIT_PROFILING { Some(Instant::now()) } else { None };
    unsafe {
        let ptr = arr_val.as_gc_ptr();
        let res = match &mut (*ptr).data {
            GcData::Array(arr) => {
                arr.pop().unwrap_or(Value::null())
            }
            _ => Value::null(),
        };
        if JIT_PROFILING {
            JIT_PROFILER.with(|p| {
                let mut s = p.borrow_mut();
                s.call_non_vm_count += 1;
                s.call_non_vm_time += start_time.unwrap().elapsed();
            });
        }
        res
    }
}
