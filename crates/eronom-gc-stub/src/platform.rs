//! Platform memory mapping, W^X protection transitions, and cache invalidation for AOT payloads.

use std::ffi::c_void;

pub struct ExecutableRegion {
    exec_ptr: *mut u8,
    exec_len: usize,
    rw_ptr: *mut u8,
    rw_len: usize,
    single_alloc: bool,
}

impl ExecutableRegion {
    /// Allocates memory regions for executable code/rodata and writable data sections.
    /// Keeping code and data inside one contiguous region on Linux/Windows avoids 32-bit PC-relative overflow.
    pub fn allocate(exec_len: usize, rw_len: usize) -> Result<Self, String> {
        let page = page_size();
        let exec_aligned = align_up(exec_len.max(1), page);
        let rw_aligned = if rw_len == 0 { 0 } else { align_up(rw_len, page) };

        #[cfg(target_os = "windows")]
        {
            const MEM_COMMIT: u32 = 0x1000;
            const MEM_RESERVE: u32 = 0x2000;
            const PAGE_READWRITE: u32 = 0x04;
            let total = exec_aligned + rw_aligned;
            let ptr = unsafe {
                VirtualAlloc(std::ptr::null_mut(), total, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE)
            } as *mut u8;
            if ptr.is_null() {
                return Err("VirtualAlloc failed for AOT payload".into());
            }
            let rw_ptr = if rw_aligned > 0 {
                unsafe { ptr.add(exec_aligned) }
            } else {
                std::ptr::null_mut()
            };
            Ok(Self {
                exec_ptr: ptr,
                exec_len: exec_aligned,
                rw_ptr,
                rw_len: rw_aligned,
                single_alloc: true,
            })
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            const PROT_READ: i32 = 1;
            const PROT_WRITE: i32 = 2;
            const MAP_PRIVATE: i32 = 0x02;
            const MAP_ANONYMOUS: i32 = 0x20;
            let total = exec_aligned + rw_aligned;
            let ptr = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    total,
                    PROT_READ | PROT_WRITE,
                    MAP_PRIVATE | MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if ptr == usize::MAX as *mut c_void {
                return Err("mmap failed for AOT payload".into());
            }
            let base = ptr as *mut u8;
            let rw_ptr = if rw_aligned > 0 {
                unsafe { base.add(exec_aligned) }
            } else {
                std::ptr::null_mut()
            };
            Ok(Self {
                exec_ptr: base,
                exec_len: exec_aligned,
                rw_ptr,
                rw_len: rw_aligned,
                single_alloc: true,
            })
        }

        #[cfg(target_os = "macos")]
        {
            const PROT_READ: i32 = 1;
            const PROT_WRITE: i32 = 2;
            const PROT_EXEC: i32 = 4;
            const MAP_PRIVATE: i32 = 0x0002;
            const MAP_ANON: i32 = 0x1000;
            const MAP_JIT: i32 = 0x0800;

            let exec_raw = unsafe {
                mmap(
                    std::ptr::null_mut(),
                    exec_aligned,
                    PROT_READ | PROT_WRITE | PROT_EXEC,
                    MAP_PRIVATE | MAP_ANON | MAP_JIT,
                    -1,
                    0,
                )
            };
            if exec_raw == usize::MAX as *mut c_void {
                return Err("mmap(MAP_JIT) failed for AOT payload".into());
            }
            let exec_ptr = exec_raw as *mut u8;

            let rw_ptr = if rw_aligned > 0 {
                // Allocate writable data close to MAP_JIT code so ADRP 4GB relative addressing succeeds.
                let hint = unsafe { exec_ptr.add(exec_aligned) } as *mut c_void;
                let rw_raw = unsafe {
                    mmap(
                        hint,
                        rw_aligned,
                        PROT_READ | PROT_WRITE,
                        MAP_PRIVATE | MAP_ANON,
                        -1,
                        0,
                    )
                };
                if rw_raw == usize::MAX as *mut c_void {
                    unsafe { munmap(exec_raw, exec_aligned) };
                    return Err("mmap failed for AOT writable data region".into());
                }
                rw_raw as *mut u8
            } else {
                std::ptr::null_mut()
            };

            unsafe { pthread_jit_write_protect_np(0) };

            Ok(Self {
                exec_ptr,
                exec_len: exec_aligned,
                rw_ptr,
                rw_len: rw_aligned,
                single_alloc: false,
            })
        }
    }

    pub fn exec_base(&self) -> *mut u8 {
        self.exec_ptr
    }

    pub fn data_base(&self) -> *mut u8 {
        if self.rw_ptr.is_null() {
            self.exec_ptr
        } else {
            self.rw_ptr
        }
    }

    pub fn exec_slice_mut(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.exec_ptr, self.exec_len) }
    }

    pub fn data_slice_mut(&mut self) -> &mut [u8] {
        if self.rw_ptr.is_null() || self.rw_len == 0 {
            &mut []
        } else {
            unsafe { std::slice::from_raw_parts_mut(self.rw_ptr, self.rw_len) }
        }
    }

    /// Finalizes W^X permissions and invalidates instruction caches before jumping into AOT code.
    pub fn make_executable(&mut self, code_len: usize) -> Result<(), String> {
        let protect_len = align_up(code_len.max(1), page_size()).min(self.exec_len);

        #[cfg(target_os = "windows")]
        {
            const PAGE_EXECUTE_READ: u32 = 0x20;
            let mut old_protect: u32 = 0;
            let ok = unsafe {
                VirtualProtect(
                    self.exec_ptr as *mut c_void,
                    protect_len,
                    PAGE_EXECUTE_READ,
                    &mut old_protect,
                )
            };
            if ok == 0 {
                return Err("VirtualProtect(PAGE_EXECUTE_READ) failed".into());
            }
            unsafe {
                let proc = GetCurrentProcess();
                FlushInstructionCache(proc, self.exec_ptr as *const c_void, protect_len);
            }
        }

        #[cfg(all(unix, not(target_os = "macos")))]
        {
            const PROT_READ: i32 = 1;
            const PROT_EXEC: i32 = 4;
            let rc = unsafe { mprotect(self.exec_ptr as *mut c_void, protect_len, PROT_READ | PROT_EXEC) };
            if rc != 0 {
                return Err("mprotect(PROT_READ | PROT_EXEC) failed".into());
            }
            if protect_len < self.exec_len {
                let ro_ptr = unsafe { self.exec_ptr.add(protect_len) };
                let ro_len = self.exec_len - protect_len;
                let _ = unsafe { mprotect(ro_ptr as *mut c_void, ro_len, PROT_READ) };
            }
            #[cfg(target_arch = "aarch64")]
            invalidate_arm64_icache(self.exec_ptr, protect_len);
        }

        #[cfg(target_os = "macos")]
        {
            unsafe {
                pthread_jit_write_protect_np(1);
                sys_icache_invalidate(self.exec_ptr as *mut c_void, protect_len);
            }
        }

        Ok(())
    }
}

impl Drop for ExecutableRegion {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            const MEM_RELEASE: u32 = 0x8000;
            if !self.exec_ptr.is_null() {
                unsafe { VirtualFree(self.exec_ptr as *mut c_void, 0, MEM_RELEASE) };
            }
        }
        #[cfg(unix)]
        {
            if self.single_alloc {
                if !self.exec_ptr.is_null() {
                    unsafe { munmap(self.exec_ptr as *mut c_void, self.exec_len + self.rw_len) };
                }
            } else {
                if !self.exec_ptr.is_null() {
                    unsafe { munmap(self.exec_ptr as *mut c_void, self.exec_len) };
                }
                if !self.rw_ptr.is_null() && self.rw_len > 0 {
                    unsafe { munmap(self.rw_ptr as *mut c_void, self.rw_len) };
                }
            }
        }
    }
}

#[inline]
pub fn align_up(val: usize, align: usize) -> usize {
    (val + align - 1) & !(align - 1)
}

#[inline]
fn page_size() -> usize {
    #[cfg(target_os = "macos")]
    {
        #[cfg(target_arch = "aarch64")]
        return 16384;
        #[cfg(not(target_arch = "aarch64"))]
        return 4096;
    }
    #[cfg(not(target_os = "macos"))]
    {
        4096
    }
}

#[cfg(all(unix, not(target_os = "macos"), target_arch = "aarch64"))]
fn invalidate_arm64_icache(start: *const u8, len: usize) {
    let end = unsafe { start.add(len) } as usize;
    let mut addr = (start as usize) & !63usize;
    while addr < end {
        unsafe {
            std::arch::asm!("dc cvau, {0}", "ic ivau, {0}", in(reg) addr, options(nostack));
        }
        addr += 64;
    }
    unsafe {
        std::arch::asm!("dsb ish", "isb", options(nostack));
    }
}

#[cfg(unix)]
unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: isize) -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn pthread_jit_write_protect_np(enabled: i32);
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
}

#[cfg(target_os = "windows")]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(lpAddress: *mut c_void, dwSize: usize, flAllocationType: u32, flProtect: u32) -> *mut c_void;
    fn VirtualProtect(lpAddress: *mut c_void, dwSize: usize, flNewProtect: u32, lpflOldProtect: *mut u32) -> i32;
    fn VirtualFree(lpAddress: *mut c_void, dwSize: usize, dwFreeType: u32) -> i32;
    fn GetCurrentProcess() -> *mut c_void;
    fn FlushInstructionCache(hProcess: *mut c_void, lpBaseAddress: *const c_void, dwSize: usize) -> i32;
}

