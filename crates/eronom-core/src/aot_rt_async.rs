//! AOT thread-local event loop state, timers (`setTimeout` / `clearTimeout`), promise resolution,
//! and background worker coordination.

use std::cell::UnsafeCell;
use std::time::{Duration, Instant};

use crate::aot_rt_arrays::er_aot_call_value;
use crate::event_loop::{
    AsyncResult, EventLoopCore, EventLoopSender, EventLoopTask, TimerAction,
    resolve_async_result_value,
};
use crate::gc::{
    GcData, GcObject, GcPromise, PromiseState, gc_allocate, gc_mark_object, gc_mark_value,
    gc_write_barrier, get_or_create_string, get_pooled_map,
};
use crate::value::{MapKey, PTR_MASK, TAG_METHOD_RESOLVE, Value};

pub struct AotAsyncState {
    pub event_loop: EventLoopCore,
    pub use_evented_io: bool,
    pub inflight_promises: Vec<*mut GcObject>,
}

impl AotAsyncState {
    fn new() -> Self {
        Self {
            event_loop: EventLoopCore::new(),
            use_evented_io: false,
            inflight_promises: Vec::new(),
        }
    }
}

thread_local! {
    static AOT_ASYNC: UnsafeCell<AotAsyncState> = UnsafeCell::new(AotAsyncState::new());
}

#[inline(always)]
pub(crate) fn with_aot_async<R>(f: impl FnOnce(&mut AotAsyncState) -> R) -> R {
    AOT_ASYNC.with(|cell| unsafe { f(&mut *cell.get()) })
}

/// Resets the thread-local AOT async runtime state (called by `er_aot_init`).
pub fn reset_aot_async() {
    with_aot_async(|state| {
        state.event_loop.clear();
        state.use_evented_io = false;
        state.inflight_promises.clear();
    });
}

/// Marks all active timers, queued tasks, and inflight worker promises during GC.
pub fn mark_aot_async_roots() {
    with_aot_async(|state| {
        state.event_loop.trace_roots(gc_mark_value);
        for &ptr in &state.inflight_promises {
            if !ptr.is_null() {
                gc_mark_object(ptr);
            }
        }
    });
}

/// Returns whether Eronom evented I/O mode (`Io.setMode("evented")`) is active.
#[inline]
pub fn is_evented_io() -> bool {
    with_aot_async(|state| state.use_evented_io)
}

/// Sets Eronom I/O mode (`"evented"` or `"threaded"`).
pub fn set_evented_io(evented: bool) {
    with_aot_async(|state| {
        state.use_evented_io = evented;
    });
}

/// Returns a thread-safe sender to post worker completion tasks back onto the active AOT event loop.
pub fn event_loop_sender() -> EventLoopSender {
    with_aot_async(|state| state.event_loop.sender())
}

/// Allocates a new pending `GcPromise` and roots it until resolved/processed.
pub fn alloc_tracked_promise() -> *mut GcObject {
    let ptr = gc_allocate(GcData::Promise(Box::new(GcPromise::pending())));
    with_aot_async(|state| {
        state.inflight_promises.push(ptr);
    });
    ptr
}

/// Untracks an inflight promise pointer once settled.
pub(crate) fn untrack_promise(promise_ptr: *mut GcObject) {
    with_aot_async(|state| {
        if let Some(pos) = state
            .inflight_promises
            .iter()
            .rposition(|&p| p == promise_ptr)
        {
            state.inflight_promises.swap_remove(pos);
        }
    });
}

/// Fulfills `promise_ptr` with `value` (if still `Pending`), applies the GC write barrier,
/// untracks it from inflight worker roots, and wakes any suspended fibers waiting on it.
pub fn fulfill_promise_and_wake(promise_ptr: *mut GcObject, value: Value) {
    if promise_ptr.is_null() {
        return;
    }
    let transitioned = unsafe {
        if let GcData::Promise(ref mut prom) = (*promise_ptr).data {
            if matches!(prom.state, PromiseState::Pending) {
                prom.state = PromiseState::Fulfilled(value);
                gc_write_barrier(promise_ptr, &value);
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    untrack_promise(promise_ptr);
    if transitioned {
        crate::aot_rt_fibers::wake_promise_waiters(promise_ptr, value);
    }
}

/// Rejects `promise_ptr` with `err` (if still `Pending`), untracks it, and wakes waiters with `null`.
pub fn reject_promise_and_wake_null(promise_ptr: *mut GcObject, err: String) {
    if promise_ptr.is_null() {
        return;
    }
    let transitioned = unsafe {
        if let GcData::Promise(ref mut prom) = (*promise_ptr).data {
            if matches!(prom.state, PromiseState::Pending) {
                prom.state = PromiseState::Rejected(err);
                true
            } else {
                false
            }
        } else {
            false
        }
    };
    untrack_promise(promise_ptr);
    if transitioned {
        crate::aot_rt_fibers::wake_promise_waiters(promise_ptr, Value::null());
    }
}

fn invoke_callback_rooted(callback: Value, args: &[Value]) {
    let mut stack_buf = [0u64; 16];
    let mut heap_buf = Vec::new();
    let ptr = if args.is_empty() {
        std::ptr::null()
    } else if args.len() <= stack_buf.len() {
        for (i, v) in args.iter().enumerate() {
            stack_buf[i] = v.0;
        }
        stack_buf.as_ptr()
    } else {
        heap_buf.extend(args.iter().map(|v| v.0));
        heap_buf.as_ptr()
    };
    let _ = er_aot_call_value(callback.0, ptr, args.len());
}

/// Processes queued worker completion tasks (resolving promises and waking waiting fibers).
pub(crate) fn tick_aot_event_loop_timers_and_tasks() {
    let tasks = with_aot_async(|state| state.event_loop.take_tasks());
    for task in tasks {
        match task.result {
            AsyncResult::ResolvePromise(..)
            | AsyncResult::ResolveFetchPromise(..)
            | AsyncResult::ResolveTextPromise(..)
            | AsyncResult::ResolveJsonPromise(..)
            | AsyncResult::ResolveWritePromise(..) => {
                if let Some((promise_ptr, resolved_val)) = resolve_async_result_value(task.result) {
                    fulfill_promise_and_wake(promise_ptr, resolved_val);
                }
            }
            AsyncResult::Timeout => {
                if !task.callback.is_native_function() && !task.callback.is_function() {
                    continue;
                }
                invoke_callback_rooted(task.callback, &task.args);
            }
        }
    }
}

/// Executes one non-blocking tick of due timers and queued worker completions.
/// Returns `true` if any work remains pending or active.
pub fn tick_aot_event_loop_once() -> bool {
    loop {
        let next_timer = with_aot_async(|state| {
            let expired = state.event_loop.pop_expired_timer();
            if expired.is_some() {
                state.event_loop.decrement_active_tasks();
            }
            expired
        });

        let Some(timer) = next_timer else {
            break;
        };

        match timer.action {
            TimerAction::Callback { callback, args } => {
                invoke_callback_rooted(callback, &args);
            }
            TimerAction::ResolvePromise { promise_ptr, value } => {
                with_aot_async(|state| {
                    state.event_loop.enqueue_task(EventLoopTask {
                        callback: Value::null(),
                        args: Vec::new(),
                        result: AsyncResult::ResolvePromise(promise_ptr, value),
                    });
                });
            }
        }
    }

    tick_aot_event_loop_timers_and_tasks();

    with_aot_async(|state| {
        state.event_loop.active_tasks() > 0
            || state.event_loop.has_timers()
            || !state.event_loop.is_empty()
    }) || crate::aot_rt_fibers::has_pending_fibers()
}

/// Drains all pending timers, spawned fibers, and async worker tasks on the main AOT thread.
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_drain_event_loop() {
    let has_work = with_aot_async(|state| {
        state.event_loop.active_tasks() > 0
            || state.event_loop.has_timers()
            || state.event_loop.has_due_timers()
            || !state.event_loop.is_empty()
    }) || crate::aot_rt_fibers::has_pending_fibers();

    if has_work {
        crate::aot_rt_fibers::drain_scheduler_from_main();
    }
}

/// Performs one non-blocking event loop pass (used between requests in AOT HTTP servers).
#[unsafe(no_mangle)]
pub extern "C" fn er_aot_tick_event_loop() {
    let has_work = with_aot_async(|state| {
        state.event_loop.has_due_timers() || !state.event_loop.is_empty()
    }) || crate::aot_rt_fibers::has_pending_fibers();

    if has_work {
        crate::aot_rt_fibers::tick_scheduler_once_nonblocking();
    }
}

/// Sets the active I/O execution mode (`"evented"` or `"threaded"`) for AOT runtimes (`setIoMode`).
pub fn native_aot_set_io_mode(args: Vec<Value>) -> Value {
    if let Some(mode) = args.first().and_then(|v| v.as_str()) {
        set_evented_io(mode == "evented");
    }
    Value::null()
}

/// Returns the active I/O execution mode (`"evented"` or `"threaded"`) (`getIoMode`).
pub fn native_aot_get_io_mode(_args: Vec<Value>) -> Value {
    let mode = if is_evented_io() { "evented" } else { "threaded" };
    Value::string(get_or_create_string(mode))
}

/// Returns a timer-backed `Promise` that fulfills with `null` after `delay_ms` milliseconds (`sleep`).
pub fn native_aot_sleep(args: Vec<Value>) -> Value {
    let delay_ms = args.first().map_or(0u64, |v| {
        if !v.is_number() {
            0
        } else {
            let raw = v.as_number();
            if !raw.is_finite() || raw <= 0.0 {
                0
            } else {
                raw as u64
            }
        }
    });
    let promise_ptr = alloc_tracked_promise();
    let due_time = Instant::now() + Duration::from_millis(delay_ms);
    with_aot_async(|state| {
        state.event_loop.schedule_timer(
            due_time,
            TimerAction::ResolvePromise {
                promise_ptr,
                value: Value::null(),
            },
        );
    });
    Value::promise(promise_ptr)
}

/// Offloads blocking I/O work onto a background thread and suspends only the current fiber until resolved.
pub fn run_evented_on_worker<F>(work: F) -> Value
where
    F: FnOnce(*mut GcObject) -> AsyncResult + Send + 'static,
{
    let promise_ptr = alloc_tracked_promise();
    let sender = event_loop_sender();
    sender.increment_active_tasks();
    let prom_usize = promise_ptr as usize;
    std::thread::spawn(move || {
        let ptr = prom_usize as *mut GcObject;
        let res = work(ptr);
        sender.post_and_decrement(EventLoopTask {
            callback: Value::null(),
            args: Vec::new(),
            result: res,
        });
    });
    crate::aot_rt_fibers::suspend_on_promise(promise_ptr)
}

/// Schedules a callback after `delay_ms` milliseconds (`setTimeout`), returning a numeric timer ID.
pub fn native_aot_set_timeout(args: Vec<Value>) -> Value {
    if args.len() < 2 {
        eprintln!("[setTimeout] Error: callback and delay are required");
        return Value::null();
    }
    let callback = args[0];
    let delay_val = args[1];
    if !callback.is_function() && !callback.is_native_function() {
        eprintln!("[setTimeout] Error: first argument must be a function");
        return Value::null();
    }
    if !delay_val.is_number() {
        eprintln!("[setTimeout] Error: second argument must be a number");
        return Value::null();
    }
    let delay_ms = {
        let raw = delay_val.as_number();
        if !raw.is_finite() || raw <= 0.0 {
            0u64
        } else {
            raw as u64
        }
    };
    let mut cb_args = Vec::new();
    if args.len() > 2 {
        cb_args.extend_from_slice(&args[2..]);
    }

    let due_time = Instant::now() + Duration::from_millis(delay_ms);
    let timer_id = with_aot_async(|state| {
        state
            .event_loop
            .schedule_timer(due_time, TimerAction::Callback { callback, args: cb_args })
    });
    Value::number(timer_id as f64)
}

/// Cancels a scheduled timer previously created with `setTimeout` (`clearTimeout`).
pub fn native_aot_clear_timeout(args: Vec<Value>) -> Value {
    if args.is_empty() || !args[0].is_number() {
        return Value::null();
    }
    let raw = args[0].as_number();
    if !raw.is_finite() || raw <= 0.0 {
        return Value::null();
    }
    let timer_id = raw as u64;
    with_aot_async(|state| {
        state.event_loop.cancel_timer(timer_id);
    });
    Value::null()
}

/// Creates a `{ promise, resolve }` pair (`createPromisePair`).
pub fn native_aot_create_promise_pair(_args: Vec<Value>) -> Value {
    let promise_ptr = gc_allocate(GcData::Promise(Box::new(GcPromise::pending())));
    let promise_val = Value::promise(promise_ptr);
    let resolver = Value(TAG_METHOD_RESOLVE | (promise_ptr as u64 & PTR_MASK));

    let mut map = get_pooled_map(2);
    let promise_key = get_or_create_string("promise");
    let resolve_key = get_or_create_string("resolve");
    map.insert(MapKey(Value::string(promise_key)), promise_val);
    map.insert(MapKey(Value::string(resolve_key)), resolver);
    let ptr = gc_allocate(GcData::Object(map));
    Value::object(ptr)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aot_rt::{er_aot_cleanup, er_aot_init};
    use crate::gc::TEST_GC_LOCK;

    #[test]
    fn test_aot_set_and_clear_timeout() {
        let _lock = TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        er_aot_init();

        static HIT_COUNT: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        HIT_COUNT.store(0, std::sync::atomic::Ordering::SeqCst);

        fn cb(args: Vec<Value>) -> Value {
            let add = args.first().map(|v| v.as_number() as usize).unwrap_or(1);
            HIT_COUNT.fetch_add(add, std::sync::atomic::Ordering::SeqCst);
            Value::null()
        }

        let cb_val = Value::native_function(cb);
        let cancel_id = native_aot_set_timeout(vec![cb_val, Value::number(5.0), Value::number(100.0)]);
        let _keep_id = native_aot_set_timeout(vec![cb_val, Value::number(10.0), Value::number(7.0)]);
        native_aot_clear_timeout(vec![cancel_id]);

        er_aot_drain_event_loop();
        assert_eq!(HIT_COUNT.load(std::sync::atomic::Ordering::SeqCst), 7);

        er_aot_cleanup();
    }
}
