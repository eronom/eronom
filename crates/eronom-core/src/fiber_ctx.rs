//! Cross-platform native coroutine context switching and pooled stack management for AOT fibers.

use std::cell::Cell;
use std::ffi::c_void;

/// Virtual stack reservation per worker fiber (`512 KiB`, lazily committed on Unix / `16 KiB` commit on Windows).
pub const FIBER_STACK_BYTES: usize = 512 * 1024;

#[cfg(all(unix, target_arch = "x86_64"))]
#[repr(C)]
#[derive(Default)]
struct CpuContext {
    rsp: u64,
    rbx: u64,
    rbp: u64,
    r12: u64,
    r13: u64,
    r14: u64,
    r15: u64,
}

#[cfg(all(unix, target_arch = "aarch64"))]
#[repr(C)]
#[derive(Default)]
struct CpuContext {
    x19: u64,
    x20: u64,
    x21: u64,
    x22: u64,
    x23: u64,
    x24: u64,
    x25: u64,
    x26: u64,
    x27: u64,
    x28: u64,
    x29: u64,
    x30: u64,
    sp: u64,
    d8: u64,
    d9: u64,
    d10: u64,
    d11: u64,
    d12: u64,
    d13: u64,
    d14: u64,
    d15: u64,
}

#[cfg(unix)]
struct GuardedStack {
    base: *mut u8,
    total_len: usize,
    usable_top: *mut u8,
}

#[cfg(unix)]
impl GuardedStack {
    fn allocate(usable_bytes: usize) -> Result<Self, String> {
        const PROT_NONE: i32 = 0;
        const PROT_READ: i32 = 1;
        const PROT_WRITE: i32 = 2;
        const MAP_PRIVATE: i32 = 0x0002;
        #[cfg(target_os = "macos")]
        const MAP_ANON: i32 = 0x1000;
        #[cfg(not(target_os = "macos"))]
        const MAP_ANON: i32 = 0x0020;

        let page = page_size();
        let usable_aligned = ((usable_bytes + page - 1) / page) * page;
        let total_len = usable_aligned + page;

        let raw = unsafe {
            mmap(
                std::ptr::null_mut(),
                total_len,
                PROT_READ | PROT_WRITE,
                MAP_PRIVATE | MAP_ANON,
                -1,
                0,
            )
        };
        if raw == usize::MAX as *mut c_void || raw.is_null() {
            return Err("mmap failed allocating fiber stack".to_string());
        }

        let rc = unsafe { mprotect(raw, page, PROT_NONE) };
        if rc != 0 {
            unsafe { munmap(raw, total_len) };
            return Err("mprotect failed placing fiber guard page".to_string());
        }

        let base = raw as *mut u8;
        let usable_top = unsafe { base.add(total_len) };
        Ok(Self {
            base,
            total_len,
            usable_top,
        })
    }
}

#[cfg(unix)]
impl Drop for GuardedStack {
    fn drop(&mut self) {
        if !self.base.is_null() && self.total_len > 0 {
            unsafe {
                munmap(self.base as *mut c_void, self.total_len);
            }
            self.base = std::ptr::null_mut();
            self.total_len = 0;
        }
    }
}

#[cfg(unix)]
#[inline]
fn page_size() -> usize {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        16384
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        4096
    }
}

#[cfg(unix)]
unsafe extern "C" {
    fn mmap(
        addr: *mut c_void,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        offset: isize,
    ) -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
}

#[cfg(all(unix, target_arch = "x86_64"))]
#[unsafe(naked)]
unsafe extern "C" fn er_ctx_switch(_old: *mut CpuContext, _new: *const CpuContext) {
    std::arch::naked_asm!(
        "mov [rdi + 0x00], rsp",
        "mov [rdi + 0x08], rbx",
        "mov [rdi + 0x10], rbp",
        "mov [rdi + 0x18], r12",
        "mov [rdi + 0x20], r13",
        "mov [rdi + 0x28], r14",
        "mov [rdi + 0x30], r15",
        "mov rsp, [rsi + 0x00]",
        "mov rbx, [rsi + 0x08]",
        "mov rbp, [rsi + 0x10]",
        "mov r12, [rsi + 0x18]",
        "mov r13, [rsi + 0x20]",
        "mov r14, [rsi + 0x28]",
        "mov r15, [rsi + 0x30]",
        "ret",
    );
}

#[cfg(all(unix, target_arch = "x86_64"))]
#[unsafe(naked)]
unsafe extern "C" fn unix_x86_64_trampoline() -> ! {
    std::arch::naked_asm!(
        "xor ebp, ebp",
        "mov rdi, r12",
        "jmp r13",
    );
}

#[cfg(all(unix, target_arch = "aarch64"))]
#[unsafe(naked)]
unsafe extern "C" fn er_ctx_switch(_old: *mut CpuContext, _new: *const CpuContext) {
    std::arch::naked_asm!(
        "stp x19, x20, [x0, #0]",
        "stp x21, x22, [x0, #16]",
        "stp x23, x24, [x0, #32]",
        "stp x25, x26, [x0, #48]",
        "stp x27, x28, [x0, #64]",
        "stp x29, x30, [x0, #80]",
        "mov x2, sp",
        "str x2, [x0, #96]",
        "stp d8, d9, [x0, #104]",
        "stp d10, d11, [x0, #120]",
        "stp d12, d13, [x0, #136]",
        "stp d14, d15, [x0, #152]",
        "ldp x19, x20, [x1, #0]",
        "ldp x21, x22, [x1, #16]",
        "ldp x23, x24, [x1, #32]",
        "ldp x25, x26, [x1, #48]",
        "ldp x27, x28, [x1, #64]",
        "ldp x29, x30, [x1, #80]",
        "ldr x2, [x1, #96]",
        "mov sp, x2",
        "ldp d8, d9, [x1, #104]",
        "ldp d10, d11, [x1, #120]",
        "ldp d12, d13, [x1, #136]",
        "ldp d14, d15, [x1, #152]",
        "ret",
    );
}

#[cfg(all(unix, target_arch = "aarch64"))]
#[unsafe(naked)]
unsafe extern "C" fn unix_aarch64_trampoline() -> ! {
    std::arch::naked_asm!(
        "mov x0, x19",
        "br x20",
    );
}

#[cfg(target_os = "windows")]
mod win_fibers {
    use std::ffi::c_void;

    pub const FIBER_FLAG_FLOAT_SWITCH: u32 = 0x1;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        pub fn IsThreadAFiber() -> i32;
        pub fn ConvertThreadToFiberEx(lpParameter: *mut c_void, dwFlags: u32) -> *mut c_void;
        pub fn CreateFiberEx(
            dwStackCommitSize: usize,
            dwStackReserveSize: usize,
            dwFlags: u32,
            lpStartAddress: extern "system" fn(*mut c_void),
            lpParameter: *mut c_void,
        ) -> *mut c_void;
        pub fn SwitchToFiber(lpFiber: *mut c_void);
        pub fn DeleteFiber(lpFiber: *mut c_void);
    }

    #[cfg(target_arch = "x86_64")]
    #[inline]
    pub unsafe fn current_fiber_teb() -> *mut c_void {
        let ptr: *mut c_void;
        unsafe {
            std::arch::asm!("mov {}, gs:[0x20]", out(reg) ptr, options(nostack, readonly));
        }
        ptr
    }

    #[cfg(not(target_arch = "x86_64"))]
    #[inline]
    pub unsafe fn current_fiber_teb() -> *mut c_void {
        std::ptr::null_mut()
    }
}

/// Stable heap-allocated coroutine context capable of running fibers and recycling clean stacks.
pub struct NativeFiberHandle {
    #[cfg(unix)]
    ctx: CpuContext,
    #[cfg(unix)]
    _stack: Option<GuardedStack>,
    #[cfg(target_os = "windows")]
    win_fiber: *mut c_void,
    #[cfg(target_os = "windows")]
    owns_win_fiber: bool,
    assigned_fid: Box<Cell<u64>>,
    #[allow(dead_code)]
    user_entry: Option<extern "C" fn(usize) -> !>,
}

#[cfg(target_os = "windows")]
struct WinTrampolinePayload {
    entry: extern "C" fn(usize) -> !,
    slot_ptr: usize,
}

#[cfg(target_os = "windows")]
extern "system" fn win_fiber_trampoline(param: *mut c_void) {
    let payload = unsafe { Box::from_raw(param as *mut WinTrampolinePayload) };
    (payload.entry)(payload.slot_ptr);
}

impl NativeFiberHandle {
    /// Captures the currently executing OS thread as a switchable fiber handle.
    pub fn current_thread() -> Result<Box<Self>, String> {
        #[cfg(unix)]
        {
            Ok(Box::new(Self {
                ctx: CpuContext::default(),
                _stack: None,
                assigned_fid: Box::new(Cell::new(1)),
                user_entry: None,
            }))
        }
        #[cfg(target_os = "windows")]
        {
            let win_fiber = unsafe {
                if win_fibers::IsThreadAFiber() != 0 {
                    win_fibers::current_fiber_teb()
                } else {
                    win_fibers::ConvertThreadToFiberEx(
                        std::ptr::null_mut(),
                        win_fibers::FIBER_FLAG_FLOAT_SWITCH,
                    )
                }
            };
            if win_fiber.is_null() {
                return Err("ConvertThreadToFiberEx failed for AOT fiber thread".to_string());
            }
            Ok(Box::new(Self {
                win_fiber,
                owns_win_fiber: false,
                assigned_fid: Box::new(Cell::new(1)),
                user_entry: None,
            }))
        }
    }

    /// Allocates a fresh coroutine stack running `entry(slot_ptr)`, where `slot_ptr` points to a stable `Cell<u64>`.
    pub fn spawn_worker(entry: extern "C" fn(usize) -> !, initial_fid: u64) -> Result<Box<Self>, String> {
        let assigned_fid = Box::new(Cell::new(initial_fid));
        let slot_ptr = (&*assigned_fid as *const Cell<u64>) as usize;

        #[cfg(all(unix, target_arch = "x86_64"))]
        {
            let stack = GuardedStack::allocate(FIBER_STACK_BYTES)?;
            let top = (stack.usable_top as usize) & !15usize;
            let sp = top - 16;
            unsafe {
                *(sp as *mut u64) = unix_x86_64_trampoline as *const () as usize as u64;
            }
            let ctx = CpuContext {
                rsp: sp as u64,
                rbx: 0,
                rbp: 0,
                r12: slot_ptr as u64,
                r13: entry as *const () as usize as u64,
                r14: 0,
                r15: 0,
            };
            Ok(Box::new(Self {
                ctx,
                _stack: Some(stack),
                assigned_fid,
                user_entry: Some(entry),
            }))
        }

        #[cfg(all(unix, target_arch = "aarch64"))]
        {
            let stack = GuardedStack::allocate(FIBER_STACK_BYTES)?;
            let top = (stack.usable_top as usize) & !15usize;
            let mut ctx = CpuContext::default();
            ctx.x19 = slot_ptr as u64;
            ctx.x20 = entry as *const () as usize as u64;
            ctx.x30 = unix_aarch64_trampoline as *const () as usize as u64;
            ctx.sp = top as u64;
            Ok(Box::new(Self {
                ctx,
                _stack: Some(stack),
                assigned_fid,
                user_entry: Some(entry),
            }))
        }

        #[cfg(target_os = "windows")]
        {
            let payload = Box::new(WinTrampolinePayload { entry, slot_ptr });
            let param_ptr = Box::into_raw(payload) as *mut c_void;
            let win_fiber = unsafe {
                win_fibers::CreateFiberEx(
                    16 * 1024,
                    FIBER_STACK_BYTES,
                    win_fibers::FIBER_FLAG_FLOAT_SWITCH,
                    win_fiber_trampoline,
                    param_ptr,
                )
            };
            if win_fiber.is_null() {
                unsafe {
                    drop(Box::from_raw(param_ptr as *mut WinTrampolinePayload));
                }
                return Err("CreateFiberEx failed allocating AOT worker fiber".to_string());
            }
            Ok(Box::new(Self {
                win_fiber,
                owns_win_fiber: true,
                assigned_fid,
                user_entry: Some(entry),
            }))
        }
    }

    #[inline]
    pub fn set_assigned_fiber_id(&self, fid: u64) {
        self.assigned_fid.set(fid);
    }

    #[inline]
    pub fn read_slot_fiber_id(slot_ptr: usize) -> u64 {
        unsafe { (*(slot_ptr as *const Cell<u64>)).get() }
    }

    /// Switches execution context from `from` to `to`.
    ///
    /// # Safety
    /// Both pointers must reference distinct, live `NativeFiberHandle` allocations on the same OS thread,
    /// and caller must hold no active `&mut` borrows across the switch point.
    #[inline]
    pub unsafe fn switch(from: *mut Self, to: *const Self) {
        #[cfg(unix)]
        unsafe {
            er_ctx_switch(&mut (*from).ctx, &(*to).ctx);
        }
        #[cfg(target_os = "windows")]
        unsafe {
            let _ = from;
            win_fibers::SwitchToFiber((*to).win_fiber);
        }
    }
}

impl Drop for NativeFiberHandle {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        {
            if self.owns_win_fiber && !self.win_fiber.is_null() {
                unsafe {
                    win_fibers::DeleteFiber(self.win_fiber);
                }
                self.win_fiber = std::ptr::null_mut();
            }
        }
    }
}
