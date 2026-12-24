use std::ptr;

use eronom_core::debug_alloc;
use eronom_core::raw_ops::{
    raw_alloc_bytes, raw_arena_alloc_from_struct, raw_arena_destroy_struct, raw_arena_new_struct,
    raw_arena_reset_struct, raw_fb_alloc_from_struct, raw_fb_init_struct, raw_fb_reset_struct,
    raw_free_ptr, raw_realloc_bytes, raw_str_alloc_concat, raw_str_alloc_from_bytes,
    raw_str_free_struct,
};
use crate::vm::alloc::{mi_free, mi_zalloc_aligned};
use crate::vm::bytecode::{unpack_raw_pool_op, Function, RawOpMeta, RawScalarKind};
use crate::vm::value::Value;

use super::types::VM;

#[inline]
pub(crate) fn ptr_val_to_raw(val: Value) -> Result<*mut u8, String> {
    if val.is_null() {
        Ok(ptr::null_mut())
    } else if val.is_raw_ptr() {
        Ok(val.as_raw_ptr())
    } else if val.is_number() {
        Ok(val.as_number() as usize as *mut u8)
    } else {
        Err(format!("Expected raw pointer or null, found {:?}", val))
    }
}

#[inline]
pub(crate) fn raw_to_ptr_val(ptr: *mut u8) -> Value {
    if ptr.is_null() {
        Value::null()
    } else {
        Value::raw_ptr(ptr)
    }
}

impl VM {
    pub(crate) fn raw_stack_alloc(&mut self, size: usize, align: usize) -> Value {
        let safe_size = size.max(1);
        let safe_align = align.max(8);
        let ptr = unsafe { mi_zalloc_aligned(safe_size, safe_align) };
        let depth = self.frames.len();
        self.raw_stack_allocs.push((depth, ptr));
        raw_to_ptr_val(ptr)
    }

    pub(crate) fn free_raw_stack_for_depth(&mut self, min_depth: usize) {
        while let Some(&(depth, ptr)) = self.raw_stack_allocs.last() {
            if depth < min_depth {
                break;
            }
            self.raw_stack_allocs.pop();
            if !ptr.is_null() {
                unsafe { mi_free(ptr) };
            }
        }
    }

    pub(crate) fn finalize_raw_frame_return(
        &mut self,
        func: &Function,
        result: Value,
        callee_depth: usize,
    ) -> Value {
        let copy_size = func.chunk.return_struct_size;
        if copy_size > 0 && callee_depth > 1 && result.is_raw_ptr() {
            let src = result.as_raw_ptr();
            if !src.is_null() {
                let dst = unsafe { mi_zalloc_aligned(copy_size, 16) };
                unsafe {
                    ptr::copy_nonoverlapping(src, dst, copy_size);
                }
                self.free_raw_stack_for_depth(callee_depth);
                self.raw_stack_allocs.push((callee_depth - 1, dst));
                return Value::raw_ptr(dst);
            }
        }
        self.free_raw_stack_for_depth(callee_depth);
        result
    }

    pub(crate) fn raw_alloc_op(
        count_val: Value,
        elem_size: usize,
        zeroed: bool,
    ) -> Result<Value, String> {
        let count = if count_val.is_number() {
            let n = count_val.as_number();
            if n < 0.0 {
                return Err("Memory allocation size cannot be negative".into());
            }
            n as usize
        } else {
            return Err("Memory allocation count/size must be a number".into());
        };
        let total = count.saturating_mul(elem_size.max(1)).max(1);
        let ptr = raw_alloc_bytes(total, zeroed)?;
        Ok(raw_to_ptr_val(ptr))
    }

    pub(crate) fn raw_realloc_op(
        old_ptr_val: Value,
        count_val: Value,
        elem_size: usize,
    ) -> Result<Value, String> {
        let old_ptr = ptr_val_to_raw(old_ptr_val)?;
        let count = if count_val.is_number() {
            let n = count_val.as_number();
            if n < 0.0 {
                return Err("Memory reallocation size cannot be negative".into());
            }
            n as usize
        } else {
            return Err("Memory reallocation count/size must be a number".into());
        };
        let total = count.saturating_mul(elem_size.max(1)).max(1);
        let new_ptr = raw_realloc_bytes(old_ptr, total)?;
        Ok(raw_to_ptr_val(new_ptr))
    }

    pub(crate) fn raw_free_op(ptr_val: Value) -> Result<(), String> {
        let ptr = ptr_val_to_raw(ptr_val)?;
        raw_free_ptr(ptr)
    }

    pub(crate) fn raw_str_op(
        subop: u32,
        dst_val: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, String> {
        match subop {
            0 => {
                let dst = ptr_val_to_raw(dst_val)?;
                let a = Self::extract_str_bytes(arg0)?;
                let b = Self::extract_str_bytes(arg1)?;
                raw_str_alloc_concat(dst, &a, &b)?;
                Ok(dst_val)
            }
            1 => {
                let dst = ptr_val_to_raw(dst_val)?;
                let a = Self::extract_str_bytes(arg0)?;
                raw_str_alloc_from_bytes(dst, &a)?;
                Ok(dst_val)
            }
            2 => {
                let src = ptr_val_to_raw(arg0)?;
                if src.is_null() {
                    return Ok(Value::string_from_str(""));
                }
                unsafe {
                    let s_ptr = ptr::read_unaligned(src as *const u64) as *const u8;
                    let s_len = ptr::read_unaligned(src.add(8) as *const u64) as usize;
                    if s_ptr.is_null() || s_len == 0 {
                        return Ok(Value::string_from_str(""));
                    }
                    debug_alloc::check_access(s_ptr as usize)?;
                    let bytes = std::slice::from_raw_parts(s_ptr, s_len);
                    let s = std::str::from_utf8(bytes).unwrap_or("");
                    Ok(Value::string_from_str(s))
                }
            }
            3 => {
                let src = ptr_val_to_raw(arg0)?;
                raw_str_free_struct(src)?;
                Ok(Value::null())
            }
            4 => {
                let dst = ptr_val_to_raw(dst_val)?;
                let slice_ptr = ptr_val_to_raw(arg0)?;
                if slice_ptr.is_null() {
                    raw_str_alloc_from_bytes(dst, &[])?;
                } else {
                    unsafe {
                        let s_ptr = ptr::read_unaligned(slice_ptr as *const u64) as *const u8;
                        let s_len = ptr::read_unaligned(slice_ptr.add(8) as *const u64) as usize;
                        let bytes = if s_ptr.is_null() || s_len == 0 {
                            &[]
                        } else {
                            std::slice::from_raw_parts(s_ptr, s_len)
                        };
                        raw_str_alloc_from_bytes(dst, bytes)?;
                    }
                }
                Ok(dst_val)
            }
            _ => Ok(Value::null()),
        }
    }

    fn extract_str_bytes(val: Value) -> Result<Vec<u8>, String> {
        if let Some(s) = val.as_str() {
            return Ok(s.as_bytes().to_vec());
        }
        if val.is_raw_ptr() {
            let p = val.as_raw_ptr() as *const u8;
            if p.is_null() {
                return Ok(Vec::new());
            }
            debug_alloc::check_access(p as usize)?;
            unsafe {
                let mut n = 0usize;
                while *p.add(n) != 0 {
                    n += 1;
                }
                return Ok(std::slice::from_raw_parts(p, n).to_vec());
            }
        }
        Ok(Vec::new())
    }

    pub(crate) fn raw_arena_op(
        operand: u32,
        dst_val: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, String> {
        let (subop, align, elem_size) = unpack_raw_pool_op(operand);
        match subop {
            0 => {
                let arena_ptr = ptr_val_to_raw(dst_val)?;
                let slab_size = if arg0.is_number() {
                    arg0.as_number().max(64.0) as usize
                } else {
                    4096
                };
                raw_arena_new_struct(arena_ptr, slab_size)?;
                Ok(dst_val)
            }
            1 => {
                let arena_ptr = ptr_val_to_raw(arg0)?;
                let count = if arg1.is_number() {
                    let n = arg1.as_number();
                    if n < 0.0 {
                        return Err("Arena allocation size cannot be negative".into());
                    }
                    n as usize
                } else {
                    return Err("Arena allocation count must be a number".into());
                };
                let bytes = count.saturating_mul(elem_size.max(1));
                let ptr = raw_arena_alloc_from_struct(arena_ptr, bytes, align.max(1))?;
                Ok(raw_to_ptr_val(ptr))
            }
            2 => {
                let arena_ptr = ptr_val_to_raw(arg0)?;
                raw_arena_reset_struct(arena_ptr)?;
                Ok(Value::null())
            }
            3 => {
                let arena_ptr = ptr_val_to_raw(arg0)?;
                raw_arena_destroy_struct(arena_ptr)?;
                Ok(Value::null())
            }
            _ => Ok(Value::null()),
        }
    }

    pub(crate) fn raw_fb_op(
        operand: u32,
        dst_val: Value,
        arg0: Value,
        arg1: Value,
    ) -> Result<Value, String> {
        let (subop, align, elem_size) = unpack_raw_pool_op(operand);
        match subop {
            0 => {
                let fb_ptr = ptr_val_to_raw(dst_val)?;
                let slice_ptr = ptr_val_to_raw(arg0)?;
                if slice_ptr.is_null() {
                    raw_fb_init_struct(fb_ptr, ptr::null_mut(), 0)?;
                } else {
                    unsafe {
                        let p = ptr::read_unaligned(slice_ptr as *const u64) as *mut u8;
                        let len = ptr::read_unaligned(slice_ptr.add(8) as *const u64) as usize;
                        raw_fb_init_struct(fb_ptr, p, len)?;
                    }
                }
                Ok(dst_val)
            }
            1 => {
                let fb_ptr = ptr_val_to_raw(dst_val)?;
                let buf_ptr = ptr_val_to_raw(arg0)?;
                let len = if arg1.is_number() {
                    arg1.as_number().max(0.0) as usize
                } else {
                    0
                };
                raw_fb_init_struct(fb_ptr, buf_ptr, len)?;
                Ok(dst_val)
            }
            2 => {
                let fb_ptr = ptr_val_to_raw(arg0)?;
                let count = if arg1.is_number() {
                    let n = arg1.as_number();
                    if n < 0.0 {
                        return Err("FixedBuffer allocation size cannot be negative".into());
                    }
                    n as usize
                } else {
                    return Err("FixedBuffer allocation size must be a number".into());
                };
                let bytes = count.saturating_mul(elem_size.max(1));
                let p = raw_fb_alloc_from_struct(fb_ptr, bytes, align);
                Ok(raw_to_ptr_val(p))
            }
            3 => {
                let fb_ptr = ptr_val_to_raw(arg0)?;
                raw_fb_reset_struct(fb_ptr);
                Ok(Value::null())
            }
            _ => Ok(Value::null()),
        }
    }

    pub(crate) fn raw_debug_op(subop: u32) -> Value {
        match subop {
            0 => Value::number(debug_alloc::live_count() as f64),
            1 => Value::number(debug_alloc::live_bytes() as f64),
            2 => {
                debug_alloc::set_enabled(true);
                debug_alloc::reset();
                Value::null()
            }
            _ => Value::null(),
        }
    }

    pub(crate) fn raw_ptr_add_op(
        base_val: Value,
        idx_val: Value,
        elem_size: usize,
    ) -> Result<Value, String> {
        let base = ptr_val_to_raw(base_val)?;
        if base.is_null() {
            return Err("Pointer arithmetic on null pointer".into());
        }
        let offset = if idx_val.is_number() {
            idx_val.as_number() as isize
        } else {
            return Err("Pointer offset must be a number".into());
        };
        let byte_delta = offset.saturating_mul(elem_size.max(1) as isize);
        let new_ptr = unsafe { base.offset(byte_delta) };
        Ok(raw_to_ptr_val(new_ptr))
    }

    pub(crate) fn raw_memcpy_op(
        dst_val: Value,
        src_or_val: Value,
        bytes_val: Value,
        mode: u32,
    ) -> Result<(), String> {
        let dst = ptr_val_to_raw(dst_val)?;
        let bytes = if bytes_val.is_number() {
            (bytes_val.as_number().max(0.0)) as usize
        } else {
            return Err("Memory copy/set byte count must be a number".into());
        };
        if bytes == 0 || dst.is_null() {
            return Ok(());
        }
        debug_alloc::check_access(dst as usize)?;
        if mode == 1 {
            let fill = if src_or_val.is_number() {
                (src_or_val.as_number() as i64 & 0xff) as u8
            } else {
                0
            };
            unsafe {
                ptr::write_bytes(dst, fill, bytes);
            }
        } else {
            let src = ptr_val_to_raw(src_or_val)?;
            if !src.is_null() {
                debug_alloc::check_access(src as usize)?;
                unsafe {
                    if mode == 2 {
                        ptr::copy(src, dst, bytes);
                    } else {
                        ptr::copy_nonoverlapping(src, dst, bytes);
                    }
                }
            }
        }
        Ok(())
    }

    fn compute_effective_addr(
        meta: RawOpMeta,
        base_val: Value,
        idx_val: Value,
    ) -> Result<*mut u8, String> {
        let base = ptr_val_to_raw(base_val)?;
        if base.is_null() {
            return Err("Null pointer dereference".into());
        }
        let byte_idx = if meta.has_index {
            let idx = if idx_val.is_number() {
                idx_val.as_number() as isize
            } else {
                return Err("Pointer index must be a number".into());
            };
            idx.saturating_mul(meta.elem_size.max(1) as isize)
        } else {
            0
        };
        let total_off = byte_idx.saturating_add(meta.field_offset as isize);
        Ok(unsafe { base.offset(total_off) })
    }

    pub(crate) fn raw_load_op(
        &self,
        meta: RawOpMeta,
        base_val: Value,
        idx_val: Value,
    ) -> Result<Value, String> {
        let addr = Self::compute_effective_addr(meta, base_val, idx_val)?;
        debug_alloc::check_access(addr as usize)?;
        unsafe {
            Ok(match meta.kind {
                RawScalarKind::I8 => Value::number_unchecked((ptr::read_unaligned(addr as *const i8)) as f64),
                RawScalarKind::U8 => Value::number_unchecked((ptr::read_unaligned(addr as *const u8)) as f64),
                RawScalarKind::I16 => Value::number_unchecked((ptr::read_unaligned(addr as *const i16)) as f64),
                RawScalarKind::U16 => Value::number_unchecked((ptr::read_unaligned(addr as *const u16)) as f64),
                RawScalarKind::I32 => Value::number_unchecked((ptr::read_unaligned(addr as *const i32)) as f64),
                RawScalarKind::U32 => Value::number_unchecked((ptr::read_unaligned(addr as *const u32)) as f64),
                RawScalarKind::I64 => Value::number_unchecked((ptr::read_unaligned(addr as *const i64)) as f64),
                RawScalarKind::U64 => Value::number_unchecked((ptr::read_unaligned(addr as *const u64)) as f64),
                RawScalarKind::F32 => Value::number_unchecked((ptr::read_unaligned(addr as *const f32)) as f64),
                RawScalarKind::F64 => Value::number_unchecked(ptr::read_unaligned(addr as *const f64)),
                RawScalarKind::Bool => Value::boolean(ptr::read_unaligned(addr) != 0),
                RawScalarKind::Ptr => {
                    let raw = ptr::read_unaligned(addr as *const u64) as *mut u8;
                    raw_to_ptr_val(raw)
                }
                RawScalarKind::StrSlice => {
                    let s_ptr = ptr::read_unaligned(addr as *const u64) as *const u8;
                    let s_len = ptr::read_unaligned(addr.add(8) as *const u64) as usize;
                    if s_ptr.is_null() || s_len == 0 {
                        Value::string_from_str("")
                    } else {
                        let bytes = std::slice::from_raw_parts(s_ptr, s_len);
                        let s = std::str::from_utf8(bytes).unwrap_or("");
                        Value::string_from_str(s)
                    }
                }
            })
        }
    }

    pub(crate) fn raw_store_op(
        &mut self,
        meta: RawOpMeta,
        base_val: Value,
        val: Value,
        idx_val: Value,
    ) -> Result<(), String> {
        let addr = Self::compute_effective_addr(meta, base_val, idx_val)?;
        debug_alloc::check_access(addr as usize)?;
        unsafe {
            match meta.kind {
                RawScalarKind::I8 => ptr::write_unaligned(addr as *mut i8, val.as_number() as i64 as i8),
                RawScalarKind::U8 => ptr::write_unaligned(addr, val.as_number() as i64 as u8),
                RawScalarKind::I16 => ptr::write_unaligned(addr as *mut i16, val.as_number() as i64 as i16),
                RawScalarKind::U16 => ptr::write_unaligned(addr as *mut u16, val.as_number() as i64 as u16),
                RawScalarKind::I32 => ptr::write_unaligned(addr as *mut i32, val.as_number() as i64 as i32),
                RawScalarKind::U32 => ptr::write_unaligned(addr as *mut u32, val.as_number() as i64 as u32),
                RawScalarKind::I64 => ptr::write_unaligned(addr as *mut i64, val.as_number() as i64),
                RawScalarKind::U64 => ptr::write_unaligned(addr as *mut u64, val.as_number() as i64 as u64),
                RawScalarKind::F32 => ptr::write_unaligned(addr as *mut f32, val.as_number() as f32),
                RawScalarKind::F64 => ptr::write_unaligned(addr as *mut f64, val.as_number()),
                RawScalarKind::Bool => ptr::write_unaligned(addr, u8::from(val.is_truthy())),
                RawScalarKind::Ptr => {
                    let p = ptr_val_to_raw(val)?;
                    ptr::write_unaligned(addr as *mut u64, p as u64);
                }
                RawScalarKind::StrSlice => {
                    let (s_ptr, s_len) = if let Some(s) = val.as_str() {
                        if let Some(pinned) = self.raw_str_pins.get(s) {
                            (pinned.as_ptr(), s.len())
                        } else {
                            let mut bytes = Vec::with_capacity(s.len() + 1);
                            bytes.extend_from_slice(s.as_bytes());
                            bytes.push(0);
                            let boxed = bytes.into_boxed_slice();
                            let ptr_out = boxed.as_ptr();
                            self.raw_str_pins.insert(s.to_string(), boxed);
                            (ptr_out, s.len())
                        }
                    } else if val.is_raw_ptr() {
                        let p = val.as_raw_ptr() as *const u8;
                        let mut n = 0usize;
                        if !p.is_null() {
                            while *p.add(n) != 0 {
                                n += 1;
                            }
                        }
                        (p, n)
                    } else {
                        (ptr::null(), 0usize)
                    };
                    ptr::write_unaligned(addr as *mut u64, s_ptr as u64);
                    ptr::write_unaligned(addr.add(8) as *mut u64, s_len as u64);
                }
            }
        }
        Ok(())
    }
}
