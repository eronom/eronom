use crate::vm::bytecode::{RawOpMeta, RawScalarKind};
use crate::vm::execute::VM;
use crate::vm::value::Value;

#[inline]
fn unpack_raw_meta(packed: i64, field_offset: i64) -> RawOpMeta {
    let u = packed as u64;
    RawOpMeta {
        kind: RawScalarKind::from_u8((u & 0xff) as u8).unwrap_or(RawScalarKind::I64),
        has_index: ((u >> 8) & 1) != 0,
        elem_size: (u >> 16) as usize,
        field_offset: field_offset as usize,
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_stack_alloc(vm: *mut VM, size: i64, align: i64) -> Value {
    unsafe { (*vm).raw_stack_alloc(size.max(1) as usize, align.max(1) as usize) }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_alloc(
    vm: *mut VM,
    count_val: Value,
    elem_size: i64,
    zeroed: i64,
) -> Value {
    match VM::raw_alloc_op(count_val, elem_size.max(1) as usize, zeroed != 0) {
        Ok(v) => v,
        Err(e) => unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
            Value::null()
        },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_free(vm: *mut VM, ptr_val: Value) -> i64 {
    if let Err(e) = VM::raw_free_op(ptr_val) {
        unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
        }
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_ptr_add(
    vm: *mut VM,
    base_val: Value,
    idx_val: Value,
    elem_size: i64,
) -> Value {
    match VM::raw_ptr_add_op(base_val, idx_val, elem_size.max(1) as usize) {
        Ok(v) => v,
        Err(e) => unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
            Value::null()
        },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_memcpy(
    vm: *mut VM,
    dst_val: Value,
    src_or_val: Value,
    bytes_val: Value,
    mode: i64,
) -> i64 {
    if let Err(e) = VM::raw_memcpy_op(dst_val, src_or_val, bytes_val, mode as u32) {
        unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
        }
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_realloc(
    vm: *mut VM,
    old_ptr_val: Value,
    count_val: Value,
    elem_size: i64,
) -> Value {
    match VM::raw_realloc_op(old_ptr_val, count_val, elem_size.max(1) as usize) {
        Ok(v) => v,
        Err(e) => unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
            Value::null()
        },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_str_op(
    vm: *mut VM,
    dst_val: Value,
    arg0: Value,
    arg1: Value,
    subop: i64,
) -> Value {
    match VM::raw_str_op(subop as u32, dst_val, arg0, arg1) {
        Ok(v) => v,
        Err(e) => unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
            Value::null()
        },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_arena_op(
    vm: *mut VM,
    dst_val: Value,
    arg0: Value,
    arg1: Value,
    operand: i64,
) -> Value {
    match VM::raw_arena_op(operand as u32, dst_val, arg0, arg1) {
        Ok(v) => v,
        Err(e) => unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
            Value::null()
        },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_fb_op(
    vm: *mut VM,
    dst_val: Value,
    arg0: Value,
    arg1: Value,
    operand: i64,
) -> Value {
    match VM::raw_fb_op(operand as u32, dst_val, arg0, arg1) {
        Ok(v) => v,
        Err(e) => unsafe {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
            Value::null()
        },
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_debug_op(_vm: *mut VM, subop: i64) -> Value {
    VM::raw_debug_op(subop as u32)
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_load(
    vm: *mut VM,
    packed_meta: i64,
    field_offset: i64,
    base_val: Value,
    idx_val: Value,
) -> Value {
    let meta = unpack_raw_meta(packed_meta, field_offset);
    unsafe {
        match (*vm).raw_load_op(meta, base_val, idx_val) {
            Ok(v) => v,
            Err(e) => {
                (*vm).has_error_flag = 1;
                (*vm).error = Some(e);
                Value::null()
            }
        }
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn er_jit_raw_store(
    vm: *mut VM,
    packed_meta: i64,
    field_offset: i64,
    base_val: Value,
    val: Value,
    idx_val: Value,
) -> i64 {
    let meta = unpack_raw_meta(packed_meta, field_offset);
    unsafe {
        if let Err(e) = (*vm).raw_store_op(meta, base_val, val, idx_val) {
            (*vm).has_error_flag = 1;
            (*vm).error = Some(e);
            return -1;
        }
        0
    }
}
