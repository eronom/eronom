//! Cooperative stackful multi-fiber scheduler for AOT Eronom executables.
//! Powers `Eronom_fiber*`, `Eronom_bracket`, `spawnTask`, `futureAwait`, `std/task`, and `concurrent`.

use std::cell::UnsafeCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};

use fnv::FnvHashMap;

use crate::aot_rt::{SavedFiberExecState, er_aot_has_exc, er_aot_take_exc, swap_active_exec_state};
use crate::aot_rt_arrays::er_aot_call_value;
use crate::aot_rt_async::{
    fulfill_promise_and_wake, reject_promise_and_wake_null, tick_aot_event_loop_timers_and_tasks,
    with_aot_async,
};
use crate::event_loop::{AsyncResult, EventLoopTask, TimerAction};
use crate::fiber_ctx::NativeFiberHandle;
use crate::gc::{
    GcData, GcObject, GcPromise, PromiseState, gc_allocate, gc_mark_object, gc_mark_value,
    get_or_create_string, get_pooled_map,
};
use crate::value::{MapKey, Value};

static NEXT_FIBER_ID: AtomicU64 = AtomicU64::new(2);
const MAX_POOLED_FIBER_HANDLES: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FiberStatus {
    Ready,
    Running,
    Suspended,
    Completed,
    Cancelled,
    Failed,
}

impl FiberStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FiberStatus::Ready => "ready",
            FiberStatus::Running => "running",
            FiberStatus::Suspended => "suspended",
            FiberStatus::Completed => "completed",
            FiberStatus::Cancelled => "cancelled",
            FiberStatus::Failed => "failed",
        }
    }
}

#[derive(Clone)]
enum FiberFinalizer {
    NoArg(Value),
    WithArg(u64, Value, Value),
}

pub struct AotFiber {
    pub id: u64,
    pub parent_id: Option<u64>,
    pub is_main: bool,
    pub status: FiberStatus,
    pub callee: Value,
    pub args: Vec<Value>,
    pub completion_promise: *mut GcObject,
    pub waiting_on: Option<*mut GcObject>,
    pub resumed_value: Value,
    pub result: Value,
    pub error: Option<String>,
    pub interruption_masks: usize,
    pub interrupted: bool,
    finalizers: Vec<FiberFinalizer>,
    pub children: Vec<u64>,
    exec_state: SavedFiberExecState,
    pub handle: Option<Box<NativeFiberHandle>>,
}

impl AotFiber {
    fn new_main() -> Self {
        Self {
            id: 1,
            parent_id: None,
            is_main: true,
            status: FiberStatus::Running,
            callee: Value::null(),
            args: Vec::new(),
            completion_promise: std::ptr::null_mut(),
            waiting_on: None,
            resumed_value: Value::null(),
            result: Value::null(),
            error: None,
            interruption_masks: 0,
            interrupted: false,
            finalizers: Vec::new(),
            children: Vec::new(),
            exec_state: SavedFiberExecState::new(),
            handle: None,
        }
    }

    fn new_worker(id: u64, parent_id: Option<u64>, callee: Value, args: Vec<Value>) -> Self {
        let completion_promise = gc_allocate(GcData::Promise(Box::new(GcPromise::pending())));
        Self {
            id,
            parent_id,
            is_main: false,
            status: FiberStatus::Ready,
            callee,
            args,
            completion_promise,
            waiting_on: None,
            resumed_value: Value::null(),
            result: Value::null(),
            error: None,
            interruption_masks: 0,
            interrupted: false,
            finalizers: Vec::new(),
            children: Vec::new(),
            exec_state: SavedFiberExecState::new(),
            handle: None,
        }
    }
}

pub struct AotScheduler {
    pub current_fiber_id: u64,
    pub fibers: FnvHashMap<u64, AotFiber>,
    pub ready_queue: VecDeque<u64>,
    pub waiting_fibers: FnvHashMap<*mut GcObject, Vec<u64>>,
    hub_handle: Option<Box<NativeFiberHandle>>,
    hub_exec_state: SavedFiberExecState,
    free_handles: Vec<Box<NativeFiberHandle>>,
    just_finished_fiber: Option<u64>,
    main_draining: bool,
    stop_after_one_tick: bool,
    next_bracket_id: u64,
}

impl AotScheduler {
    fn new() -> Self {
        let mut fibers = FnvHashMap::default();
        fibers.insert(1, AotFiber::new_main());
        Self {
            current_fiber_id: 1,
            fibers,
            ready_queue: VecDeque::new(),
            waiting_fibers: FnvHashMap::default(),
            hub_handle: None,
            hub_exec_state: SavedFiberExecState::new(),
            free_handles: Vec::new(),
            just_finished_fiber: None,
            main_draining: false,
            stop_after_one_tick: false,
            next_bracket_id: 1,
        }
    }

    fn reset(&mut self) {
        debug_assert_eq!(self.current_fiber_id, 1);
        self.fibers.clear();
        self.fibers.insert(1, AotFiber::new_main());
        self.ready_queue.clear();
        self.waiting_fibers.clear();
        self.hub_handle = None;
        self.hub_exec_state = SavedFiberExecState::new();
        self.free_handles.clear();
        self.just_finished_fiber = None;
        self.main_draining = false;
        self.stop_after_one_tick = false;
        self.next_bracket_id = 1;
        NEXT_FIBER_ID.store(2, Ordering::Relaxed);
    }
}

thread_local! {
    static AOT_SCHED: UnsafeCell<AotScheduler> = UnsafeCell::new(AotScheduler::new());
}

#[inline(always)]
pub(crate) fn with_aot_sched<R>(f: impl FnOnce(&mut AotScheduler) -> R) -> R {
    AOT_SCHED.with(|cell| unsafe { f(&mut *cell.get()) })
}

/// Resets fiber scheduler state at `er_aot_init`.
pub fn reset_aot_fibers() {
    with_aot_sched(|s| s.reset());
}

/// Marks all roots held by ready, suspended, or active fibers during GC cycles.
pub fn mark_aot_fiber_roots() {
    with_aot_sched(|s| {
        let cid = s.current_fiber_id;
        for f in s.fibers.values() {
            gc_mark_value(&f.callee);
            for arg in &f.args {
                gc_mark_value(arg);
            }
            if !f.completion_promise.is_null() {
                gc_mark_object(f.completion_promise);
            }
            if let Some(prom) = f.waiting_on {
                if !prom.is_null() {
                    gc_mark_object(prom);
                }
            }
            gc_mark_value(&f.resumed_value);
            gc_mark_value(&f.result);
            for fin in &f.finalizers {
                match fin {
                    FiberFinalizer::NoArg(v) => gc_mark_value(v),
                    FiberFinalizer::WithArg(_, rel, res) => {
                        gc_mark_value(rel);
                        gc_mark_value(res);
                    }
                }
            }
            // Active context (`cid`) has its live shadow frames in `AOT_STATE` (`mark_aot_roots`).
            if f.id != cid
                && matches!(
                    f.status,
                    FiberStatus::Ready | FiberStatus::Suspended | FiberStatus::Running
                )
            {
                for &(ptr, len) in &f.exec_state.shadow_frames {
                    if !ptr.is_null() && len > 0 {
                        let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                        for &raw in slice {
                            gc_mark_value(&Value(raw));
                        }
                    }
                }
                if f.exec_state.exc_pending {
                    gc_mark_value(&f.exec_state.exc_value);
                }
            }
        }
        if cid != 0 {
            for &(ptr, len) in &s.hub_exec_state.shadow_frames {
                if !ptr.is_null() && len > 0 {
                    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                    for &raw in slice {
                        gc_mark_value(&Value(raw));
                    }
                }
            }
        }
        for &prom_ptr in s.waiting_fibers.keys() {
            if !prom_ptr.is_null() {
                gc_mark_object(prom_ptr);
            }
        }
    });
}

#[inline]
fn invoke_rooted_call(callee: Value, args: &[Value]) -> Value {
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
    Value(er_aot_call_value(callee.0, ptr, args.len()))
}

fn switch_between(from_fid: u64, to_fid: u64) {
    debug_assert_ne!(from_fid, to_fid);
    let (from_ptr, to_ptr): (*mut NativeFiberHandle, *const NativeFiberHandle) =
        with_aot_sched(|s| {
            // Ensure handles exist with stable `Box<NativeFiberHandle>` heap addresses.
            if from_fid == 0 {
                if s.hub_handle.is_none() {
                    s.hub_handle = Some(
                        NativeFiberHandle::spawn_worker(scheduler_hub_trampoline, 0)
                            .expect("failed to initialize AOT scheduler hub fiber"),
                    );
                }
            } else if from_fid == 1 {
                let main_f = s.fibers.get_mut(&1).expect("missing main fiber");
                if main_f.handle.is_none() {
                    main_f.handle = Some(
                        NativeFiberHandle::current_thread()
                            .expect("failed to capture AOT main fiber context"),
                    );
                }
            }

            if to_fid == 0 {
                if s.hub_handle.is_none() {
                    s.hub_handle = Some(
                        NativeFiberHandle::spawn_worker(scheduler_hub_trampoline, 0)
                            .expect("failed to initialize AOT scheduler hub fiber"),
                    );
                }
            } else {
                let pooled = s.free_handles.pop();
                let target_f = s.fibers.get_mut(&to_fid).expect("missing target fiber");
                if target_f.handle.is_none() {
                    if to_fid == 1 {
                        target_f.handle = Some(
                            NativeFiberHandle::current_thread()
                                .expect("failed to capture AOT main fiber context"),
                        );
                    } else if let Some(handle) = pooled {
                        handle.set_assigned_fiber_id(to_fid);
                        target_f.handle = Some(handle);
                    } else {
                        target_f.handle = Some(
                            NativeFiberHandle::spawn_worker(worker_trampoline_loop, to_fid)
                                .expect("failed to allocate AOT worker fiber"),
                        );
                    }
                } else if let Some(unused) = pooled {
                    if s.free_handles.len() < MAX_POOLED_FIBER_HANDLES {
                        s.free_handles.push(unused);
                    }
                }
            }

            // Swap AOT shadow-stack & exception state without holding references across switch.
            if from_fid == 0 {
                swap_active_exec_state(&mut s.hub_exec_state);
            } else if let Some(f) = s.fibers.get_mut(&from_fid) {
                swap_active_exec_state(&mut f.exec_state);
            }

            if to_fid == 0 {
                swap_active_exec_state(&mut s.hub_exec_state);
            } else if let Some(f) = s.fibers.get_mut(&to_fid) {
                swap_active_exec_state(&mut f.exec_state);
                f.status = FiberStatus::Running;
            }

            s.current_fiber_id = to_fid;

            let from_h: *mut NativeFiberHandle = if from_fid == 0 {
                s.hub_handle.as_deref_mut().unwrap() as *mut NativeFiberHandle
            } else {
                s.fibers
                    .get_mut(&from_fid)
                    .unwrap()
                    .handle
                    .as_deref_mut()
                    .unwrap() as *mut NativeFiberHandle
            };
            let to_h: *const NativeFiberHandle = if to_fid == 0 {
                s.hub_handle.as_deref().unwrap() as *const NativeFiberHandle
            } else {
                s.fibers
                    .get(&to_fid)
                    .unwrap()
                    .handle
                    .as_deref()
                    .unwrap() as *const NativeFiberHandle
            };
            (from_h, to_h)
        });

    unsafe {
        NativeFiberHandle::switch(from_ptr, to_ptr);
    }
}

fn run_fiber_finalizers(fid: u64) {
    loop {
        let next_fin = with_aot_sched(|s| s.fibers.get_mut(&fid).and_then(|f| f.finalizers.pop()));
        let Some(fin) = next_fin else {
            break;
        };
        match fin {
            FiberFinalizer::NoArg(fn_val) => {
                let _ = invoke_rooted_call(fn_val, &[]);
            }
            FiberFinalizer::WithArg(_, rel_fn, resource) => {
                let _ = invoke_rooted_call(rel_fn, &[resource]);
            }
        }
        if er_aot_has_exc() != 0 {
            let _ = er_aot_take_exc();
        }
    }
}

fn recycle_just_finished_fiber() {
    let finished_fid = with_aot_sched(|s| s.just_finished_fiber.take());
    if let Some(fid) = finished_fid {
        let handle = with_aot_sched(|s| {
            if let Some(f) = s.fibers.get_mut(&fid) {
                f.handle.take()
            } else {
                None
            }
        });
        if let Some(h) = handle {
            with_aot_sched(|s| {
                if s.free_handles.len() < MAX_POOLED_FIBER_HANDLES {
                    s.free_handles.push(h);
                }
            });
        }
        run_fiber_finalizers(fid);
    }
}

extern "C" fn worker_trampoline_loop(slot_ptr: usize) -> ! {
    loop {
        let fid = NativeFiberHandle::read_slot_fiber_id(slot_ptr);
        let callee = with_aot_sched(|s| {
            let f = s.fibers.get_mut(&fid).expect("missing worker fiber");
            f.status = FiberStatus::Running;
            f.callee
        });

        let ret = {
            let mut stack_buf = [0u64; 16];
            let mut heap_buf = Vec::new();
            let arg_len = with_aot_sched(|s| {
                let args = &s.fibers.get(&fid).unwrap().args;
                if args.len() <= stack_buf.len() {
                    for (i, v) in args.iter().enumerate() {
                        stack_buf[i] = v.0;
                    }
                } else {
                    heap_buf.extend(args.iter().map(|v| v.0));
                }
                args.len()
            });
            let ptr = if arg_len == 0 {
                std::ptr::null()
            } else if arg_len <= stack_buf.len() {
                stack_buf.as_ptr()
            } else {
                heap_buf.as_ptr()
            };
            Value(er_aot_call_value(callee.0, ptr, arg_len))
        };

        let uncaught_err = if er_aot_has_exc() != 0 {
            let err_raw = er_aot_take_exc();
            Some(format!("{}", Value(err_raw)))
        } else {
            None
        };

        let comp_prom = with_aot_sched(|s| {
            let f = s.fibers.get_mut(&fid).unwrap();
            f.args.clear();
            if let Some(ref err) = uncaught_err {
                f.status = FiberStatus::Failed;
                f.error = Some(err.clone());
            } else {
                f.status = FiberStatus::Completed;
                f.result = ret;
            }
            f.completion_promise
        });

        if let Some(err) = uncaught_err {
            reject_promise_and_wake_null(comp_prom, err);
        } else {
            fulfill_promise_and_wake(comp_prom, ret);
        }

        with_aot_sched(|s| {
            s.just_finished_fiber = Some(fid);
        });
        switch_between(fid, 0);
    }
}

fn dispatch_ready_fiber(next_fid: u64) {
    let is_cancelled = with_aot_sched(|s| {
        s.fibers
            .get(&next_fid)
            .map_or(false, |f| f.interrupted && f.interruption_masks == 0)
    });

    if is_cancelled {
        let comp_prom = with_aot_sched(|s| {
            if let Some(f) = s.fibers.get_mut(&next_fid) {
                f.status = FiberStatus::Cancelled;
                f.args.clear();
                // Drop native stack directly (all caller-side heap allocations dropped before suspend).
                f.handle.take();
                f.completion_promise
            } else {
                std::ptr::null_mut()
            }
        });
        reject_promise_and_wake_null(comp_prom, "FiberCancelled".to_string());
        run_fiber_finalizers(next_fid);
        return;
    }

    switch_between(0, next_fid);
    recycle_just_finished_fiber();
}

extern "C" fn scheduler_hub_trampoline(_slot_ptr: usize) -> ! {
    loop {
        recycle_just_finished_fiber();

        // 1. Fire all expired timers in min-heap order.
        loop {
            let next_timer = with_aot_async(|st| {
                let expired = st.event_loop.pop_expired_timer();
                if expired.is_some() {
                    st.event_loop.decrement_active_tasks();
                }
                expired
            });
            let Some(timer) = next_timer else {
                break;
            };
            match timer.action {
                TimerAction::Callback { callback, args } => {
                    let tfid = spawn_internal_fiber(None, callback, args);
                    dispatch_ready_fiber(tfid);
                }
                TimerAction::ResolvePromise { promise_ptr, value } => {
                    with_aot_async(|st| {
                        st.event_loop.enqueue_task(EventLoopTask {
                            callback: Value::null(),
                            args: Vec::new(),
                            result: AsyncResult::ResolvePromise(promise_ptr, value),
                        });
                    });
                }
            }
        }

        // 2. Process queued async completions (resolves promises and wakes waiting fibers).
        tick_aot_event_loop_timers_and_tasks();

        // 3. Process one bounded tick of currently ready fibers.
        let tick_len = with_aot_sched(|s| s.ready_queue.len());
        for _ in 0..tick_len {
            let Some(next_fid) = with_aot_sched(|s| s.ready_queue.pop_front()) else {
                break;
            };
            dispatch_ready_fiber(next_fid);
        }

        if with_aot_sched(|s| s.stop_after_one_tick) {
            with_aot_sched(|s| s.stop_after_one_tick = false);
            switch_between(0, 1);
            continue;
        }

        let has_ready = with_aot_sched(|s| !s.ready_queue.is_empty());
        let has_async = with_aot_async(|st| {
            st.event_loop.active_tasks() > 0
                || st.event_loop.has_timers()
                || st.event_loop.has_due_timers()
                || !st.event_loop.is_empty()
        });

        if !has_ready && !has_async {
            let main_status = with_aot_sched(|s| s.fibers.get(&1).map(|f| f.status));
            let main_draining = with_aot_sched(|s| s.main_draining);
            if main_draining {
                switch_between(0, 1);
                continue;
            }
            // Prevent permanent deadlock if main fiber awaited an unresolvable promise.
            if main_status == Some(FiberStatus::Suspended) {
                with_aot_sched(|s| {
                    if let Some(m) = s.fibers.get_mut(&1) {
                        m.waiting_on = None;
                        m.resumed_value = Value::null();
                        m.status = FiberStatus::Ready;
                    }
                });
                switch_between(0, 1);
                continue;
            }
        }

        if !has_ready && with_aot_async(|st| st.event_loop.is_empty()) {
            let timeout = with_aot_async(|st| st.event_loop.next_wait_timeout());
            with_aot_async(|st| st.event_loop.wait_timeout(timeout));
        }
    }
}

/// Returns `true` if there are ready or waiting fibers pending execution in the AOT scheduler.
pub fn has_pending_fibers() -> bool {
    with_aot_sched(|s| !s.ready_queue.is_empty() || !s.waiting_fibers.is_empty())
}

/// Performs one non-blocking scheduler hub pass covering due timers, async tasks, and ready fibers.
pub fn tick_scheduler_once_nonblocking() {
    let cid = with_aot_sched(|s| s.current_fiber_id);
    if cid != 1 {
        return;
    }
    with_aot_sched(|s| s.stop_after_one_tick = true);
    switch_between(1, 0);
}

/// Drains remaining timers, async tasks, and spawned fibers from the main OS thread (`fid == 1`).
pub fn drain_scheduler_from_main() {
    with_aot_sched(|s| {
        s.main_draining = true;
        if let Some(m) = s.fibers.get_mut(&1) {
            m.status = FiberStatus::Completed;
        }
    });
    switch_between(1, 0);
    with_aot_sched(|s| {
        s.main_draining = false;
        if let Some(m) = s.fibers.get_mut(&1) {
            m.status = FiberStatus::Running;
        }
    });
}

fn spawn_internal_fiber(parent_id: Option<u64>, callee: Value, args: Vec<Value>) -> u64 {
    let id = NEXT_FIBER_ID.fetch_add(1, Ordering::Relaxed);
    let worker = AotFiber::new_worker(id, parent_id, callee, args);
    with_aot_sched(|s| {
        s.fibers.insert(id, worker);
        if let Some(pid) = parent_id {
            if let Some(parent) = s.fibers.get_mut(&pid) {
                parent.children.push(id);
            }
        }
    });
    id
}

/// Spawns a cooperative AOT fiber onto `ready_queue`, returning `(fiber_id, completion_promise_ptr)`.
pub fn spawn_fiber(parent_id: Option<u64>, callee: Value, args: Vec<Value>) -> (u64, *mut GcObject) {
    let id = spawn_internal_fiber(parent_id, callee, args);
    let prom_ptr = with_aot_sched(|s| {
        s.ready_queue.push_back(id);
        s.fibers[&id].completion_promise
    });
    (id, prom_ptr)
}

/// Wakes all fibers suspended waiting on `promise_ptr`, supplying `value`.
pub fn wake_promise_waiters(promise_ptr: *mut GcObject, value: Value) -> usize {
    if promise_ptr.is_null() {
        return 0;
    }
    let waiting = with_aot_sched(|s| s.waiting_fibers.remove(&promise_ptr));
    let Some(fiber_ids) = waiting else {
        return 0;
    };
    let mut awakened = 0usize;
    with_aot_sched(|s| {
        for fid in fiber_ids {
            if let Some(f) = s.fibers.get_mut(&fid) {
                if f.status == FiberStatus::Suspended {
                    f.status = FiberStatus::Ready;
                    f.waiting_on = None;
                    f.resumed_value = value;
                    s.ready_queue.push_back(fid);
                    awakened += 1;
                }
            }
        }
    });
    awakened
}

/// Yields the current fiber back to the ready queue and switches control to the scheduler hub.
pub fn yield_current_fiber() {
    let cid = with_aot_sched(|s| s.current_fiber_id);
    if cid == 0 {
        return;
    }
    with_aot_sched(|s| {
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.status = FiberStatus::Ready;
        }
        s.ready_queue.push_back(cid);
    });
    switch_between(cid, 0);
}

/// Suspends the current fiber waiting on `promise_ptr` until it resolves, returning the settled value.
pub fn suspend_on_promise(promise_ptr: *mut GcObject) -> Value {
    if promise_ptr.is_null() {
        return Value::null();
    }
    unsafe {
        if let GcData::Promise(ref prom) = (*promise_ptr).data {
            match &prom.state {
                PromiseState::Fulfilled(v) => return *v,
                PromiseState::Rejected(err) => {
                    eprintln!("[Future Await] Error: {}", err);
                    return Value::null();
                }
                PromiseState::Pending => {}
            }
        } else {
            return Value::null();
        }
    }

    let cid = with_aot_sched(|s| s.current_fiber_id);
    if cid == 0 {
        // Fallback if invoked directly inside scheduler hub without an active fiber frame.
        return Value::null();
    }

    with_aot_sched(|s| {
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.status = FiberStatus::Suspended;
            f.waiting_on = Some(promise_ptr);
            f.resumed_value = Value::null();
        }
        s.waiting_fibers.entry(promise_ptr).or_default().push(cid);
    });

    switch_between(cid, 0);

    with_aot_sched(|s| {
        s.fibers
            .get_mut(&cid)
            .map(|f| std::mem::replace(&mut f.resumed_value, Value::null()))
            .unwrap_or_else(Value::null)
    })
}

/// Resolves either a direct `Promise` or an object/struct exposing `._promise`, awaiting if pending.
pub fn await_value_blocking_fiber(val: Value, pass_through_non_promise: bool) -> Value {
    let promise_ptr = if val.is_promise() {
        val.as_gc_ptr()
    } else if val.is_object() {
        let ptr = val.as_gc_ptr();
        unsafe {
            match &(*ptr).data {
                GcData::Object(map) => {
                    let key = get_or_create_string("_promise");
                    match map.get(&MapKey(Value::string(key))) {
                        Some(pv) if pv.is_promise() => pv.as_gc_ptr(),
                        _ => {
                            return if pass_through_non_promise {
                                val
                            } else {
                                Value::null()
                            };
                        }
                    }
                }
                GcData::Struct(s) => match s.get_field_by_name("_promise") {
                    Some(pv) if pv.is_promise() => pv.as_gc_ptr(),
                    _ => {
                        return if pass_through_non_promise {
                            val
                        } else {
                            Value::null()
                        };
                    }
                },
                _ => {
                    return if pass_through_non_promise {
                        val
                    } else {
                        Value::null()
                    };
                }
            }
        }
    } else {
        return if pass_through_non_promise {
            val
        } else {
            Value::null()
        };
    };

    suspend_on_promise(promise_ptr)
}

fn extract_fiber_id(target: Value) -> u64 {
    if target.is_number() {
        target.as_number() as u64
    } else if target.is_object() {
        unsafe {
            match &(*target.as_gc_ptr()).data {
                GcData::Object(map) => {
                    let id_key = get_or_create_string("id");
                    map.get(&MapKey(Value::string(id_key)))
                        .and_then(|v| {
                            if v.is_number() {
                                Some(v.as_number() as u64)
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0)
                }
                _ => 0,
            }
        }
    } else {
        0
    }
}

fn build_fiber_handle_object(fiber_id: u64, comp_prom: *mut GcObject) -> Value {
    let mut map = get_pooled_map(4);
    let id_key = get_or_create_string("id");
    let prom_key = get_or_create_string("_promise");
    map.insert(MapKey(Value::string(id_key)), Value::number(fiber_id as f64));
    if !comp_prom.is_null() {
        map.insert(MapKey(Value::string(prom_key)), Value::promise(comp_prom));
    }
    Value::object(gc_allocate(GcData::Object(map)))
}

fn extract_spawn_args(args: Vec<Value>) -> Option<(Value, Vec<Value>)> {
    if args.is_empty() {
        return None;
    }
    let callee = args[0];
    if !callee.is_function() && !callee.is_native_function() {
        return None;
    }
    let mut arg_list = Vec::new();
    if args.len() > 1 && args[1].is_array() {
        let ptr = args[1].as_gc_ptr();
        unsafe {
            if let GcData::Array(ref arr) = (*ptr).data {
                arg_list.extend_from_slice(arr);
            }
        }
    } else if args.len() > 1 {
        arg_list.extend_from_slice(&args[1..]);
    }
    Some((callee, arg_list))
}

/// Spawns a concurrent fiber (`Eronom_fiberSpawn`), returning `{ id, _promise }`.
pub fn native_aot_fiber_spawn(args: Vec<Value>) -> Value {
    let Some((callee, arg_list)) = extract_spawn_args(args) else {
        return Value::null();
    };
    let parent_id = with_aot_sched(|s| Some(s.current_fiber_id));
    let (fid, comp_prom) = spawn_fiber(parent_id, callee, arg_list);
    build_fiber_handle_object(fid, comp_prom)
}

/// Spawns a concurrent fiber task (`spawnTask` / `spawn`), returning its completion `Promise`.
pub fn native_aot_spawn_task(args: Vec<Value>) -> Value {
    let Some((callee, arg_list)) = extract_spawn_args(args) else {
        return Value::null();
    };
    let parent_id = with_aot_sched(|s| Some(s.current_fiber_id));
    let (_, comp_prom) = spawn_fiber(parent_id, callee, arg_list);
    if comp_prom.is_null() {
        Value::null()
    } else {
        Value::promise(comp_prom)
    }
}

/// Cooperatively yields the current fiber's timeslice (`Eronom_fiberYield`).
pub fn native_aot_fiber_yield(args: Vec<Value>) -> Value {
    drop(args);
    yield_current_fiber();
    Value::null()
}

/// Awaits a `Promise` or `{ _promise }` handle, suspending only the current fiber (`futureAwait`).
pub fn native_aot_future_await(args: Vec<Value>) -> Value {
    let Some(&val) = args.first() else {
        return Value::null();
    };
    drop(args);
    await_value_blocking_fiber(val, false)
}

/// Returns the active fiber ID (`Eronom_fiberCurrentId`).
pub fn native_aot_fiber_current_id(_args: Vec<Value>) -> Value {
    let cid = with_aot_sched(|s| s.current_fiber_id);
    Value::number(cid as f64)
}

/// Returns the status string of a fiber handle (`Eronom_fiberStatus`).
pub fn native_aot_fiber_status(args: Vec<Value>) -> Value {
    let Some(&target) = args.first() else {
        return Value::null();
    };
    let fid = extract_fiber_id(target);
    if fid == 0 {
        return Value::null();
    }
    let status_opt = with_aot_sched(|s| s.fibers.get(&fid).map(|f| f.status.as_str()));
    match status_opt {
        Some(st) => Value::string(get_or_create_string(st)),
        None => Value::null(),
    }
}

/// Marks a fiber interrupted, cancelling ready/suspended unmasked fibers cleanly (`Eronom_fiberInterrupt`).
pub fn native_aot_fiber_interrupt(args: Vec<Value>) -> Value {
    let Some(&target) = args.first() else {
        return Value::boolean(false);
    };
    let fid = extract_fiber_id(target);
    if fid == 0 {
        return Value::boolean(false);
    }
    let cancel_prom: Option<*mut GcObject> = with_aot_sched(|s| {
        let cid = s.current_fiber_id;
        let can_cancel_now = s.fibers.get(&fid).is_some_and(|f| {
            fid != cid
                && f.interruption_masks == 0
                && matches!(f.status, FiberStatus::Ready | FiberStatus::Suspended)
        });
        let Some(f) = s.fibers.get_mut(&fid) else {
            return None;
        };
        f.interrupted = true;
        if can_cancel_now {
            if let Some(prom) = f.waiting_on.take() {
                if let Some(list) = s.waiting_fibers.get_mut(&prom) {
                    list.retain(|&id| id != fid);
                }
            }
            f.status = FiberStatus::Cancelled;
            f.args.clear();
            f.handle.take();
            let comp = f.completion_promise;
            s.ready_queue.retain(|&id| id != fid);
            Some(comp)
        } else {
            None
        }
    });

    let exists = with_aot_sched(|s| s.fibers.contains_key(&fid));
    if !exists {
        return Value::boolean(false);
    }
    if let Some(comp_prom) = cancel_prom {
        reject_promise_and_wake_null(comp_prom, "FiberCancelled".to_string());
        run_fiber_finalizers(fid);
    }
    Value::boolean(true)
}

/// Executes `action()` with fiber interruption masked (`Eronom_fiberMask`).
pub fn native_aot_fiber_mask(args: Vec<Value>) -> Value {
    let Some(&closure) = args.first() else {
        return Value::null();
    };
    let cid = with_aot_sched(|s| {
        let cid = s.current_fiber_id;
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.interruption_masks += 1;
        }
        cid
    });
    let res = invoke_rooted_call(closure, &[]);
    with_aot_sched(|s| {
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.interruption_masks = f.interruption_masks.saturating_sub(1);
        }
    });
    res
}

/// Pushes a LIFO finalizer onto the current fiber (`Eronom_fiberAddFinalizer`).
pub fn native_aot_fiber_add_finalizer(args: Vec<Value>) -> Value {
    let Some(&fin) = args.first() else {
        return Value::null();
    };
    with_aot_sched(|s| {
        let cid = s.current_fiber_id;
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.finalizers.push(FiberFinalizer::NoArg(fin));
        }
    });
    Value::null()
}

/// Safe resource bracket (`Eronom_bracket(acquire, useFn, release)`), masking interruption during `acquire`/`release`.
pub fn native_aot_bracket(args: Vec<Value>) -> Value {
    if args.len() < 3 {
        return Value::null();
    }
    let acquire = args[0];
    let use_fn = args[1];
    let release = args[2];
    drop(args);

    let cid = with_aot_sched(|s| {
        let cid = s.current_fiber_id;
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.interruption_masks += 1;
        }
        cid
    });

    let resource = invoke_rooted_call(acquire, &[]);
    if er_aot_has_exc() != 0 {
        with_aot_sched(|s| {
            if let Some(f) = s.fibers.get_mut(&cid) {
                f.interruption_masks = f.interruption_masks.saturating_sub(1);
            }
        });
        return Value::null();
    }

    let bracket_id = with_aot_sched(|s| {
        let bid = s.next_bracket_id;
        s.next_bracket_id += 1;
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.finalizers
                .push(FiberFinalizer::WithArg(bid, release, resource));
            f.interruption_masks = f.interruption_masks.saturating_sub(1);
        }
        bid
    });

    let use_res = invoke_rooted_call(use_fn, &[resource]);
    let saved_exc = if er_aot_has_exc() != 0 {
        Some(er_aot_take_exc())
    } else {
        None
    };

    with_aot_sched(|s| {
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.interruption_masks += 1;
            if let Some(pos) = f.finalizers.iter().rposition(|entry| {
                matches!(entry, FiberFinalizer::WithArg(id, _, _) if *id == bracket_id)
            }) {
                f.finalizers.remove(pos);
            }
        }
    });

    let _ = invoke_rooted_call(release, &[resource]);
    if er_aot_has_exc() != 0 && saved_exc.is_some() {
        let _ = er_aot_take_exc();
    }
    if let Some(raw_exc) = saved_exc {
        crate::aot_rt::er_aot_throw(raw_exc);
    }

    with_aot_sched(|s| {
        if let Some(f) = s.fibers.get_mut(&cid) {
            f.interruption_masks = f.interruption_masks.saturating_sub(1);
        }
    });

    use_res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aot_rt::{er_aot_cleanup, er_aot_init};
    use crate::aot_rt_async::er_aot_drain_event_loop;
    use crate::gc::TEST_GC_LOCK;

    #[test]
    fn test_1000_cooperative_fibers_interleaved() {
        let _lock = TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        er_aot_init();

        static COUNTER: std::sync::atomic::AtomicUsize =
            std::sync::atomic::AtomicUsize::new(0);
        COUNTER.store(0, Ordering::SeqCst);

        fn worker(_args: Vec<Value>) -> Value {
            COUNTER.fetch_add(1, Ordering::SeqCst);
            yield_current_fiber();
            COUNTER.fetch_add(1, Ordering::SeqCst);
            Value::number(1.0)
        }

        let w_fn = Value::native_function(worker);
        let mut promises = Vec::new();
        for _ in 0..1000 {
            let (_fid, prom) = spawn_fiber(Some(1), w_fn, Vec::new());
            promises.push(Value::promise(prom));
        }

        for p in promises {
            let res = await_value_blocking_fiber(p, false);
            assert_eq!(res.as_number(), 1.0);
        }
        er_aot_drain_event_loop();
        assert_eq!(COUNTER.load(Ordering::SeqCst), 2000);
        er_aot_cleanup();
    }

    #[test]
    fn test_fiber_interrupt_runs_lifo_finalizers() {
        let _lock = TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        er_aot_init();

        static LOG: std::sync::Mutex<Vec<i32>> = std::sync::Mutex::new(Vec::new());
        LOG.lock().unwrap().clear();

        fn f1(_: Vec<Value>) -> Value {
            LOG.lock().unwrap().push(1);
            Value::null()
        }
        fn f2(_: Vec<Value>) -> Value {
            LOG.lock().unwrap().push(2);
            Value::null()
        }
        fn worker(_: Vec<Value>) -> Value {
            native_aot_fiber_add_finalizer(vec![Value::native_function(f1)]);
            native_aot_fiber_add_finalizer(vec![Value::native_function(f2)]);
            loop {
                yield_current_fiber();
            }
        }

        let handle = native_aot_fiber_spawn(vec![Value::native_function(worker)]);
        assert_eq!(
            native_aot_fiber_status(vec![handle]).as_str(),
            Some("ready")
        );
        yield_current_fiber();
        assert_eq!(native_aot_fiber_interrupt(vec![handle]).as_boolean(), true);
        er_aot_drain_event_loop();

        assert_eq!(
            native_aot_fiber_status(vec![handle]).as_str(),
            Some("cancelled")
        );
        assert_eq!(*LOG.lock().unwrap(), vec![2, 1]);
        er_aot_cleanup();
    }

    #[test]
    fn test_gc_during_suspended_fibers_and_evented_sleep() {
        let _lock = TEST_GC_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        er_aot_init();

        fn suspended_worker(_: Vec<Value>) -> Value {
            let kept = Value::string(crate::gc::gc_alloc_string(
                "eronom_suspended_fiber_heap_string_preserved_across_gc",
            ));
            let frame = [kept.0];
            crate::aot_rt::er_aot_push_roots(frame.as_ptr(), frame.len());
            let _ = await_value_blocking_fiber(
                crate::aot_rt_async::native_aot_sleep(vec![Value::number(25.0)]),
                false,
            );
            let out = Value(frame[0]);
            crate::aot_rt::er_aot_pop_roots();
            out
        }

        fn gc_worker(_: Vec<Value>) -> Value {
            let _garbage = Value::string(crate::gc::gc_alloc_string("temporary_garbage_string_collectible"));
            crate::aot_rt::er_aot_gc_collect();
            Value::number(1.0)
        }

        let (_, p1) = spawn_fiber(Some(1), Value::native_function(suspended_worker), Vec::new());
        let (_, p2) = spawn_fiber(Some(1), Value::native_function(gc_worker), Vec::new());

        let r2 = await_value_blocking_fiber(Value::promise(p2), false);
        assert_eq!(r2.as_number(), 1.0);
        let r1 = await_value_blocking_fiber(Value::promise(p1), false);
        assert_eq!(
            r1.as_str(),
            Some("eronom_suspended_fiber_heap_string_preserved_across_gc")
        );

        er_aot_drain_event_loop();
        er_aot_cleanup();
    }
}
