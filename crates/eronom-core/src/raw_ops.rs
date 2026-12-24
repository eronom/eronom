use std::ptr;

use crate::alloc::{mi_free, mi_malloc_aligned, mi_realloc_aligned, mi_zalloc_aligned};
use crate::debug_alloc;

pub fn raw_alloc_bytes(total_bytes: usize, zeroed: bool) -> Result<*mut u8, String> {
    let total = total_bytes.max(1);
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
    debug_alloc::record_alloc(ptr as usize, total);
    Ok(ptr)
}

pub fn raw_realloc_bytes(old_ptr: *mut u8, new_total_bytes: usize) -> Result<*mut u8, String> {
    let total = new_total_bytes.max(1);
    if old_ptr.is_null() {
        return raw_alloc_bytes(total, false);
    }
    let old_addr = old_ptr as usize;
    let new_ptr = unsafe { mi_realloc_aligned(old_ptr, total, 16) };
    if new_ptr.is_null() {
        return Err("Out of memory in raw reallocation".into());
    }
    debug_alloc::record_realloc(old_addr, new_ptr as usize, total)?;
    Ok(new_ptr)
}

pub fn raw_free_ptr(ptr: *mut u8) -> Result<(), String> {
    if ptr.is_null() {
        return Ok(());
    }
    debug_alloc::record_free(ptr as usize)?;
    unsafe { mi_free(ptr) };
    Ok(())
}

/// Concatenates two byte slices into `dst_rawstr` (`{ ptr: *u8, len: usize, cap: usize }`).
/// Allocates `len + 1` bytes with a trailing NUL byte so `.ptr` works directly for C-string output.
pub fn raw_str_alloc_concat(dst_rawstr: *mut u8, a: &[u8], b: &[u8]) -> Result<(), String> {
    if dst_rawstr.is_null() {
        return Err("Null destination RawStr pointer".into());
    }
    let total_len = a.len().saturating_add(b.len());
    let cap = total_len.saturating_add(1);
    let buf = raw_alloc_bytes(cap, false)?;
    unsafe {
        if !a.is_empty() {
            ptr::copy_nonoverlapping(a.as_ptr(), buf, a.len());
        }
        if !b.is_empty() {
            ptr::copy_nonoverlapping(b.as_ptr(), buf.add(a.len()), b.len());
        }
        *buf.add(total_len) = 0;
        ptr::write_unaligned(dst_rawstr as *mut u64, buf as u64);
        ptr::write_unaligned(dst_rawstr.add(8) as *mut u64, total_len as u64);
        ptr::write_unaligned(dst_rawstr.add(16) as *mut u64, cap as u64);
    }
    Ok(())
}

/// Copies byte slice `s` into a heap-allocated NUL-terminated `RawStr` at `dst_rawstr`.
pub fn raw_str_alloc_from_bytes(dst_rawstr: *mut u8, bytes: &[u8]) -> Result<(), String> {
    raw_str_alloc_concat(dst_rawstr, bytes, &[])
}

pub fn raw_str_free_struct(rawstr_ptr: *mut u8) -> Result<(), String> {
    if rawstr_ptr.is_null() {
        return Ok(());
    }
    unsafe {
        let p = ptr::read_unaligned(rawstr_ptr as *const u64) as *mut u8;
        let cap = ptr::read_unaligned(rawstr_ptr.add(16) as *const u64);
        if cap > 0 && !p.is_null() {
            raw_free_ptr(p)?;
        }
        ptr::write_unaligned(rawstr_ptr as *mut u64, 0u64);
        ptr::write_unaligned(rawstr_ptr.add(8) as *mut u64, 0u64);
        ptr::write_unaligned(rawstr_ptr.add(16) as *mut u64, 0u64);
    }
    Ok(())
}

#[inline]
fn align_up_usize(val: usize, align: usize) -> usize {
    let a = align.max(1);
    (val + a - 1) & !(a - 1)
}

/// `Arena` layout (32 bytes): `{ slabs_ptr (0), cursor (8), end (16), slab_size (24) }`.
/// Each slab begins with a 16-byte header: `{ prev: *u8 (0), cap: usize (8) }`.
pub fn raw_arena_new_struct(arena_ptr: *mut u8, slab_size: usize) -> Result<(), String> {
    if arena_ptr.is_null() {
        return Err("Null destination Arena pointer".into());
    }
    let cap = slab_size.max(64);
    let slab = raw_alloc_bytes(16 + cap, false)?;
    let base = (slab as usize) + 16;
    let end = base + cap;
    unsafe {
        ptr::write_unaligned(slab as *mut u64, 0u64);
        ptr::write_unaligned(slab.add(8) as *mut u64, cap as u64);
        ptr::write_unaligned(arena_ptr as *mut u64, slab as u64);
        ptr::write_unaligned(arena_ptr.add(8) as *mut u64, base as u64);
        ptr::write_unaligned(arena_ptr.add(16) as *mut u64, end as u64);
        ptr::write_unaligned(arena_ptr.add(24) as *mut u64, cap as u64);
    }
    Ok(())
}

pub fn raw_arena_alloc_from_struct(
    arena_ptr: *mut u8,
    bytes: usize,
    align: usize,
) -> Result<*mut u8, String> {
    if arena_ptr.is_null() {
        return Err("Arena handle pointer is null".into());
    }
    let sz = bytes.max(1);
    let eff_align = align.clamp(1, 16);
    unsafe {
        let slabs_ptr = ptr::read_unaligned(arena_ptr as *const u64) as *mut u8;
        let cursor = ptr::read_unaligned(arena_ptr.add(8) as *const u64) as usize;
        let end = ptr::read_unaligned(arena_ptr.add(16) as *const u64) as usize;
        let slab_size = (ptr::read_unaligned(arena_ptr.add(24) as *const u64) as usize).max(64);

        let aligned = align_up_usize(cursor, eff_align);
        let next_cursor = aligned.saturating_add(sz);
        if !slabs_ptr.is_null() && next_cursor <= end {
            ptr::write_unaligned(arena_ptr.add(8) as *mut u64, next_cursor as u64);
            return Ok(aligned as *mut u8);
        }

        let new_cap = slab_size.max(sz.saturating_add(eff_align));
        let new_slab = raw_alloc_bytes(16 + new_cap, false)?;
        ptr::write_unaligned(new_slab as *mut u64, slabs_ptr as u64);
        ptr::write_unaligned(new_slab.add(8) as *mut u64, new_cap as u64);

        let slab_start = (new_slab as usize) + 16;
        let aligned_new = align_up_usize(slab_start, eff_align);
        let next_new = aligned_new.saturating_add(sz);
        let new_end = slab_start + new_cap;

        ptr::write_unaligned(arena_ptr as *mut u64, new_slab as u64);
        ptr::write_unaligned(arena_ptr.add(8) as *mut u64, next_new as u64);
        ptr::write_unaligned(arena_ptr.add(16) as *mut u64, new_end as u64);
        ptr::write_unaligned(arena_ptr.add(24) as *mut u64, slab_size as u64);
        Ok(aligned_new as *mut u8)
    }
}

pub fn raw_arena_reset_struct(arena_ptr: *mut u8) -> Result<(), String> {
    if arena_ptr.is_null() {
        return Ok(());
    }
    unsafe {
        let mut cur = ptr::read_unaligned(arena_ptr as *const u64) as *mut u8;
        while !cur.is_null() {
            let prev = ptr::read_unaligned(cur as *const u64) as *mut u8;
            if !prev.is_null() {
                raw_free_ptr(cur)?;
                cur = prev;
            } else {
                let cap = ptr::read_unaligned(cur.add(8) as *const u64) as usize;
                let base = (cur as usize) + 16;
                ptr::write_unaligned(arena_ptr as *mut u64, cur as u64);
                ptr::write_unaligned(arena_ptr.add(8) as *mut u64, base as u64);
                ptr::write_unaligned(arena_ptr.add(16) as *mut u64, (base + cap) as u64);
                return Ok(());
            }
        }
        ptr::write_unaligned(arena_ptr.add(8) as *mut u64, 0u64);
        ptr::write_unaligned(arena_ptr.add(16) as *mut u64, 0u64);
    }
    Ok(())
}

pub fn raw_arena_destroy_struct(arena_ptr: *mut u8) -> Result<(), String> {
    if arena_ptr.is_null() {
        return Ok(());
    }
    unsafe {
        let mut cur = ptr::read_unaligned(arena_ptr as *const u64) as *mut u8;
        while !cur.is_null() {
            let prev = ptr::read_unaligned(cur as *const u64) as *mut u8;
            raw_free_ptr(cur)?;
            cur = prev;
        }
        ptr::write_unaligned(arena_ptr as *mut u64, 0u64);
        ptr::write_unaligned(arena_ptr.add(8) as *mut u64, 0u64);
        ptr::write_unaligned(arena_ptr.add(16) as *mut u64, 0u64);
    }
    Ok(())
}

/// `FixedBuffer` layout (24 bytes): `{ buf_ptr (0), len (8), offset (16) }`.
pub fn raw_fb_init_struct(fb_ptr: *mut u8, buf_ptr: *mut u8, len: usize) -> Result<(), String> {
    if fb_ptr.is_null() {
        return Err("Null destination FixedBuffer pointer".into());
    }
    unsafe {
        ptr::write_unaligned(fb_ptr as *mut u64, buf_ptr as u64);
        ptr::write_unaligned(fb_ptr.add(8) as *mut u64, len as u64);
        ptr::write_unaligned(fb_ptr.add(16) as *mut u64, 0u64);
    }
    Ok(())
}

pub fn raw_fb_alloc_from_struct(fb_ptr: *mut u8, bytes: usize, align: usize) -> *mut u8 {
    if fb_ptr.is_null() {
        return ptr::null_mut();
    }
    unsafe {
        let buf_ptr = ptr::read_unaligned(fb_ptr as *const u64) as usize;
        let len = ptr::read_unaligned(fb_ptr.add(8) as *const u64) as usize;
        let offset = ptr::read_unaligned(fb_ptr.add(16) as *const u64) as usize;
        if buf_ptr == 0 {
            return ptr::null_mut();
        }
        let eff_align = if align > 1 {
            align.clamp(1, 16)
        } else if bytes >= 8 {
            8
        } else if bytes >= 4 {
            4
        } else if bytes >= 2 {
            2
        } else {
            1
        };
        let aligned_off = align_up_usize(offset, eff_align);
        let sz = bytes.max(1);
        let end_off = aligned_off.saturating_add(sz);
        if end_off > len {
            return ptr::null_mut();
        }
        ptr::write_unaligned(fb_ptr.add(16) as *mut u64, end_off as u64);
        (buf_ptr + aligned_off) as *mut u8
    }
}

pub fn raw_fb_reset_struct(fb_ptr: *mut u8) {
    if !fb_ptr.is_null() {
        unsafe {
            ptr::write_unaligned(fb_ptr.add(16) as *mut u64, 0u64);
        }
    }
}
