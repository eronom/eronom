pub use eronom_core::event_loop::{
    AsyncResult, EventLoopCore as VmEventLoop, EventLoopSender, EventLoopShared, EventLoopTask,
    EventTimer as VmTimer, PendingAsync, TimerAction as VmTimerAction,
};
use fnv::FnvHashMap;

use crate::vm::value::{Value, MapKey};
use crate::vm::gc::{GcObject, ShapePtr};

#[derive(Default)]
pub struct ShapeRegistry {
    pub structs: FnvHashMap<Box<str>, ShapePtr>,
    pub auto_shapes: FnvHashMap<Vec<MapKey>, (ShapePtr, Vec<usize>)>,
    pub last_matched_keys: Vec<Value>,
    pub last_matched_descriptor: Option<ShapePtr>,
    pub last_matched_offsets: Vec<usize>,
}

impl ShapeRegistry {
    pub fn new() -> Self {
        Self::default()
    }
}
pub use crate::vm::frame::CallFrame;

pub struct VM {
    /// Fast error flag at offset 0 — read directly by JIT code without FFI call.
    /// Set to 1 whenever `self.error` is set; cleared when error is consumed.
    pub has_error_flag: u8,
    pub frames: Vec<CallFrame>,
    pub stack: Vec<Value>,
    pub globals: FnvHashMap<Box<str>, Value>,
    pub error: Option<String>,
    pub mir_ctx: Option<*mut std::ffi::c_void>,
    pub use_jit: bool,
    pub jit_threshold: usize,
    pub alloc_count_local: usize,
    pub use_evented_io: bool,
    pub open_upvalues: Vec<*mut GcObject>,
    pub thrown_value: Value,
    pub raw_stack_allocs: Vec<(usize, *mut u8)>,
    pub raw_str_pins: FnvHashMap<String, Box<[u8]>>,

    // Subsystems
    pub shapes: ShapeRegistry,
    pub event_loop: VmEventLoop,
    pub scheduler: super::scheduler::FiberScheduler,
}

pub type JitCompileFn = fn(&mut VM, *mut crate::vm::gc::GcObject) -> *const std::ffi::c_void;
pub type JitResetFn = fn();
pub type JitCleanupFn = unsafe fn(*mut std::ffi::c_void);
pub type JitResetIcFn = fn();

pub static mut JIT_COMPILE_HOOK: Option<JitCompileFn> = None;
pub static mut JIT_RESET_HOOK: Option<JitResetFn> = None;
pub static mut JIT_CLEANUP_HOOK: Option<JitCleanupFn> = None;
pub static mut JIT_RESET_IC_HOOK: Option<JitResetIcFn> = None;

pub fn set_jit_hooks(
    compile: JitCompileFn,
    reset: JitResetFn,
    cleanup: JitCleanupFn,
    reset_ic: JitResetIcFn,
) {
    unsafe {
        JIT_COMPILE_HOOK = Some(compile);
        JIT_RESET_HOOK = Some(reset);
        JIT_CLEANUP_HOOK = Some(cleanup);
        JIT_RESET_IC_HOOK = Some(reset_ic);
    }
}

pub fn trigger_jit_reset() {
    unsafe {
        if let Some(reset) = JIT_RESET_HOOK {
            reset();
        }
    }
}

pub fn trigger_jit_reset_ic() {
    unsafe {
        if let Some(reset_ic) = JIT_RESET_IC_HOOK {
            reset_ic();
        }
    }
}

impl Drop for VM {
    fn drop(&mut self) {
        self.free_raw_stack_for_depth(0);
        self.raw_str_pins.clear();
        trigger_jit_reset_ic();
        if let Some(ctx) = self.mir_ctx {
            unsafe {
                if let Some(cleanup) = JIT_CLEANUP_HOOK {
                    cleanup(ctx);
                }
            }
        }
    }
}

pub fn format_undeclared_var_error(name: &str) -> String {
    format!(
        "Variable '{}' not declared. It needs to be declared with ':=', 'let', or 'const'.",
        name
    )
}
