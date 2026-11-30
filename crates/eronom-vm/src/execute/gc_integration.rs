use std::cell::Cell;
use std::time::{Instant, Duration};
use std::sync::atomic::Ordering;

use crate::vm::value::Value;
use crate::vm::gc::{
    mark_value, gc_step_with_roots, gc_collect_with_roots, GC_NEEDS_STEP,
};
use super::types::VM;

pub static EDS_MARK_HOOK: std::sync::atomic::AtomicPtr<()> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub fn set_eds_mark_hook(hook: fn()) {
    EDS_MARK_HOOK.store(hook as *mut (), std::sync::atomic::Ordering::SeqCst);
}

thread_local! {
    pub static GC_TIME: Cell<Duration> = const { Cell::new(Duration::from_nanos(0)) };
    pub static GC_COUNT: Cell<u64> = const { Cell::new(0) };
}

#[unsafe(no_mangle)]
pub extern "C" fn er_gc_reset_stats() {
    GC_COUNT.with(|c| c.set(0));
    GC_TIME.with(|t| t.set(Duration::default()));
}

#[unsafe(no_mangle)]
pub extern "C" fn er_gc_print_stats() {
    GC_COUNT.with(|c| {
        GC_TIME.with(|t| {
            println!("=== GC Profiler Stats ===");
            println!("  GC Steps: count={:<8} time={:?}", c.get(), t.get());
            println!("=========================");
        });
    });
}

impl VM {
    pub fn gc_step(&mut self) {
        let start_time = Instant::now();
        GC_COUNT.with(|c| c.set(c.get() + 1));
        gc_step_with_roots(|| self.mark_roots());
        if cfg!(debug_assertions) {
            GC_TIME.with(|t| t.set(t.get() + start_time.elapsed()));
        }
    }

    pub fn mark_roots_only(&self) {
        for val in &self.stack {
            mark_value(val);
        }
        for val in self.globals.values() {
            mark_value(val);
        }
        for frame in &self.frames {
            mark_value(&Value::function(frame.function));
        }
        for &upval_ptr in &self.open_upvalues {
            crate::vm::gc::mark_object(upval_ptr);
        }
        for fiber in self.scheduler.fibers.values() {
            for val in &fiber.stack {
                mark_value(val);
            }
            for frame in &fiber.frames {
                mark_value(&Value::function(frame.function));
            }
            for &upval_ptr in &fiber.open_upvalues {
                crate::vm::gc::mark_object(upval_ptr);
            }
            mark_value(&fiber.result);
            if !fiber.completion_promise.is_null() {
                crate::vm::gc::mark_object(fiber.completion_promise);
            }
            for fin in &fiber.finalizers {
                mark_value(fin);
            }
        }
        mark_value(&self.thrown_value);
        self.event_loop.trace_roots(&mut mark_value);
    }

    fn mark_roots(&self) {
        self.mark_roots_only();

        crate::vm::er_http::types::VM_STACK.with(|s| {
            if let Ok(stack) = s.try_borrow() {
                for &vm_ptr in stack.iter() {
                    if !vm_ptr.is_null() && vm_ptr != (self as *const VM as *mut VM) {
                        unsafe {
                            (*vm_ptr).mark_roots_only();
                        }
                    }
                }
            }
        });

        let hook = EDS_MARK_HOOK.load(std::sync::atomic::Ordering::Relaxed);
        if !hook.is_null() {
            let func: fn() = unsafe { std::mem::transmute(hook) };
            func();
        }

        crate::vm::er_http::types::ROUTES.with(|routes| {
            if let Ok(routes) = routes.try_borrow() {
                for route in routes.iter() {
                    mark_value(&route.callback);
                }
            }
        });
        crate::vm::er_http::types::MIDDLEWARES.with(|mws| {
            if let Ok(mws) = mws.try_borrow() {
                for mw in mws.iter() {
                    mark_value(mw);
                }
            }
        });
        crate::vm::er_http::types::WS_ROUTES.with(|routes| {
            if let Ok(routes) = routes.try_borrow() {
                for route in routes.iter() {
                    if let Some(open_cb) = &route.open {
                        mark_value(open_cb);
                    }
                    if let Some(msg_cb) = &route.message {
                        mark_value(msg_cb);
                    }
                    if let Some(close_cb) = &route.close {
                        mark_value(close_cb);
                    }
                }
            }
        });
        crate::vm::er_http::types::ACTIVE_CONNECTIONS.with(|conns| {
            if let Ok(conns) = conns.try_borrow() {
                for obj in conns.values() {
                    mark_value(obj);
                }
            }
        });
    }

    pub fn collect_garbage(&mut self) {
        let start_time = Instant::now();
        gc_collect_with_roots(|| self.mark_roots());
        GC_TIME.with(|t| t.set(t.get() + start_time.elapsed()));
    }

    #[inline(always)]
    pub fn gc_trigger(&mut self) {
        if GC_NEEDS_STEP.load(Ordering::Relaxed) {
            self.collect_garbage();
        }
    }
}
