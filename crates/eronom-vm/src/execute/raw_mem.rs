use std::ptr;

use crate::vm::alloc::{mi_free, mi_malloc_aligned, mi_zalloc_aligned};
use crate::vm::bytecode::{Function, RawOpMeta, RawScalarKind};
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
        let ptr = unsafe {
            if zeroed {
                mi_zalloc_aligned(total, 16)
            } else {
                mi_malloc_aligned(total, 16)
            }
        };
        if ptr.is_null() {
            return Err("Out of memory in raw allocation".into());
        }
        Ok(raw_to_ptr_val(ptr))
    }

    pub(crate) fn raw_free_op(ptr_val: Value) -> Result<(), String> {
        let ptr = ptr_val_to_raw(ptr_val)?;
        if !ptr.is_null() {
            unsafe { mi_free(ptr) };
        }
        Ok(())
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
        is_memset: bool,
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
        if is_memset {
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
                unsafe {
                    ptr::copy_nonoverlapping(src, dst, bytes);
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
