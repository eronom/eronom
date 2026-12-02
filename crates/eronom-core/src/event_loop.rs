//! Shared single-threaded event loop timer heap, thread-safe completion queue,
//! and GC root tracing primitives used by both the VM and AOT runtimes.

use std::collections::BinaryHeap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::gc::{
    GcData, GcObject, gc_alloc_string, gc_allocate, gc_mark_object, get_pooled_map, intern_string,
};
use crate::json::json_parse;
use crate::value::{MapKey, Value};

/// Completion payload delivered from worker threads or timer expirations to the event loop.
pub enum AsyncResult {
    Timeout,
    ResolvePromise(*mut GcObject, Value),
    ResolveFetchPromise(*mut GcObject, Result<String, String>),
    ResolveTextPromise(*mut GcObject, Result<String, String>),
    ResolveJsonPromise(*mut GcObject, Result<String, String>),
    ResolveWritePromise(*mut GcObject, Result<usize, String>),
}

/// Queued work item posted onto an `EventLoopCore` instance.
pub struct EventLoopTask {
    pub callback: Value,
    pub args: Vec<Value>,
    pub result: AsyncResult,
}

unsafe impl Send for EventLoopTask {}
unsafe impl Sync for EventLoopTask {}

/// Action triggered when a scheduled timer expires.
#[derive(Clone)]
pub enum TimerAction {
    Callback {
        callback: Value,
        args: Vec<Value>,
    },
    ResolvePromise {
        promise_ptr: *mut GcObject,
        value: Value,
    },
}

/// Scheduled timer entry ordered in a min-heap by earliest deadline, then insertion ID.
pub struct EventTimer {
    pub id: u64,
    pub due_time: Instant,
    pub action: TimerAction,
}

unsafe impl Send for EventTimer {}
unsafe impl Sync for EventTimer {}

impl PartialEq for EventTimer {
    fn eq(&self, other: &Self) -> bool {
        self.due_time == other.due_time && self.id == other.id
    }
}

impl Eq for EventTimer {}

impl PartialOrd for EventTimer {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for EventTimer {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other
            .due_time
            .cmp(&self.due_time)
            .then_with(|| other.id.cmp(&self.id))
    }
}

/// Callback entry held for pending deferred invocations.
pub struct PendingAsync {
    pub callback: Value,
    pub args: Vec<Value>,
}

unsafe impl Send for PendingAsync {}

/// Shared thread-safe queue and wakeup monitor for background workers.
pub struct EventLoopShared {
    pub queue: Mutex<Vec<EventLoopTask>>,
    pub condvar: Condvar,
    pub active_async_tasks: AtomicUsize,
}

/// Cloneable handle sent to worker threads for posting async completion tasks back to the main thread.
#[derive(Clone)]
pub struct EventLoopSender {
    shared: Arc<EventLoopShared>,
}

impl EventLoopSender {
    #[inline]
    pub fn increment_active_tasks(&self) {
        self.shared.active_async_tasks.fetch_add(1, Ordering::SeqCst);
    }

    #[inline]
    pub fn post_and_decrement(&self, task: EventLoopTask) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.push(task);
        }
        self.shared.active_async_tasks.fetch_sub(1, Ordering::SeqCst);
        self.shared.condvar.notify_all();
    }

    #[inline]
    pub fn enqueue_task(&self, task: EventLoopTask) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.push(task);
        }
        self.shared.condvar.notify_all();
    }
}

/// Single-threaded event loop state owning the timer min-heap and worker notification channel.
pub struct EventLoopCore {
    pub shared: Arc<EventLoopShared>,
    pub pending_callbacks: Vec<PendingAsync>,
    pub timers: BinaryHeap<EventTimer>,
    pub next_timer_id: u64,
}

impl Default for EventLoopCore {
    fn default() -> Self {
        Self::new()
    }
}

impl EventLoopCore {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(EventLoopShared {
                queue: Mutex::new(Vec::new()),
                condvar: Condvar::new(),
                active_async_tasks: AtomicUsize::new(0),
            }),
            pending_callbacks: Vec::new(),
            timers: BinaryHeap::new(),
            next_timer_id: 1,
        }
    }

    #[inline]
    pub fn sender(&self) -> EventLoopSender {
        EventLoopSender {
            shared: Arc::clone(&self.shared),
        }
    }

    #[inline]
    pub fn enqueue_task(&self, task: EventLoopTask) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.push(task);
        }
        self.shared.condvar.notify_all();
    }

    #[inline]
    pub fn post_and_decrement(&self, task: EventLoopTask) {
        if let Ok(mut q) = self.shared.queue.lock() {
            q.push(task);
        }
        self.shared.active_async_tasks.fetch_sub(1, Ordering::SeqCst);
        self.shared.condvar.notify_all();
    }

    #[inline]
    pub fn increment_active_tasks(&self) {
        self.shared.active_async_tasks.fetch_add(1, Ordering::SeqCst);
    }

    #[inline]
    pub fn decrement_active_tasks(&self) {
        self.shared.active_async_tasks.fetch_sub(1, Ordering::SeqCst);
    }

    #[inline]
    pub fn active_tasks(&self) -> usize {
        self.shared.active_async_tasks.load(Ordering::SeqCst)
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.shared.queue.lock().map_or(true, |q| q.is_empty())
    }

    #[inline]
    pub fn has_timers(&self) -> bool {
        !self.timers.is_empty()
    }

    pub fn take_tasks(&self) -> Vec<EventLoopTask> {
        let mut queue = self.shared.queue.lock().unwrap();
        std::mem::take(&mut *queue)
    }

    pub fn pop_expired_timer(&mut self) -> Option<EventTimer> {
        let now = Instant::now();
        if let Some(top) = self.timers.peek() {
            if top.due_time <= now {
                return self.timers.pop();
            }
        }
        None
    }

    pub fn has_due_timers(&self) -> bool {
        self.timers
            .peek()
            .map_or(false, |t| t.due_time <= Instant::now())
    }

    pub fn next_wait_timeout(&self) -> Duration {
        let now = Instant::now();
        if let Some(top) = self.timers.peek() {
            if top.due_time > now {
                top.due_time
                    .duration_since(now)
                    .min(Duration::from_millis(10))
            } else {
                Duration::from_millis(0)
            }
        } else {
            Duration::from_millis(10)
        }
    }

    pub fn wait_timeout(&self, timeout: Duration) {
        if timeout > Duration::from_millis(0) {
            let queue = self.shared.queue.lock().unwrap();
            if queue.is_empty() {
                let _ = self.shared.condvar.wait_timeout(queue, timeout);
            }
        }
    }

    pub fn schedule_timer(&mut self, due_time: Instant, action: TimerAction) -> u64 {
        let timer_id = self.next_timer_id;
        self.next_timer_id = self.next_timer_id.wrapping_add(1).max(1);
        self.timers.push(EventTimer {
            id: timer_id,
            due_time,
            action,
        });
        self.shared.active_async_tasks.fetch_add(1, Ordering::SeqCst);
        self.shared.condvar.notify_all();
        timer_id
    }

    pub fn cancel_timer(&mut self, timer_id: u64) -> bool {
        let mut remaining: Vec<EventTimer> = self.timers.drain().collect();
        let mut found = false;
        if let Some(pos) = remaining.iter().position(|t| t.id == timer_id) {
            remaining.swap_remove(pos);
            self.shared.active_async_tasks.fetch_sub(1, Ordering::SeqCst);
            found = true;
        }
        for t in remaining {
            self.timers.push(t);
        }
        found
    }

    pub fn clear(&mut self) {
        self.timers.clear();
        self.pending_callbacks.clear();
        if let Ok(mut q) = self.shared.queue.lock() {
            q.clear();
        }
        self.shared.active_async_tasks.store(0, Ordering::SeqCst);
        self.next_timer_id = 1;
    }

    pub fn trace_roots<F>(&self, mut mark_value: F)
    where
        F: FnMut(&Value),
    {
        if let Ok(queue) = self.shared.queue.try_lock() {
            if !queue.is_empty() {
                for task in queue.iter() {
                    mark_value(&task.callback);
                    for arg in task.args.iter() {
                        mark_value(arg);
                    }
                    match &task.result {
                        AsyncResult::ResolvePromise(ptr, val) => {
                            if !ptr.is_null() {
                                gc_mark_object(*ptr);
                            }
                            mark_value(val);
                        }
                        AsyncResult::ResolveFetchPromise(ptr, _)
                        | AsyncResult::ResolveTextPromise(ptr, _)
                        | AsyncResult::ResolveJsonPromise(ptr, _)
                        | AsyncResult::ResolveWritePromise(ptr, _) => {
                            if !ptr.is_null() {
                                gc_mark_object(*ptr);
                            }
                        }
                        AsyncResult::Timeout => {}
                    }
                }
            }
        }
        for item in &self.pending_callbacks {
            mark_value(&item.callback);
            for arg in &item.args {
                mark_value(arg);
            }
        }
        for timer in &self.timers {
            match &timer.action {
                TimerAction::Callback { callback, args } => {
                    mark_value(callback);
                    for arg in args {
                        mark_value(arg);
                    }
                }
                TimerAction::ResolvePromise { promise_ptr, value } => {
                    if !promise_ptr.is_null() {
                        gc_mark_object(*promise_ptr);
                    }
                    mark_value(value);
                }
            }
        }
    }
}

/// Converts a promise-resolving `AsyncResult` into its target promise pointer and GC `Value`.
pub fn resolve_async_result_value(result: AsyncResult) -> Option<(*mut GcObject, Value)> {
    match result {
        AsyncResult::Timeout => None,
        AsyncResult::ResolvePromise(ptr, val) => Some((ptr, val)),
        AsyncResult::ResolveFetchPromise(ptr, res) => {
            let val = match res {
                Ok(body_str) => {
                    let mut map = get_pooled_map(2);
                    let body_key = intern_string("_body");
                    let body_val = gc_alloc_string(&body_str);
                    map.insert(MapKey(Value::string(body_key)), Value::string(body_val));
                    let obj_ptr = gc_allocate(GcData::Object(map));
                    Value::object(obj_ptr)
                }
                Err(e) => {
                    eprintln!("[FetchAsyncPromise] Error: {}", e);
                    Value::null()
                }
            };
            Some((ptr, val))
        }
        AsyncResult::ResolveTextPromise(ptr, res) => {
            let val = match res {
                Ok(content) => Value::string(gc_alloc_string(&content)),
                Err(e) => {
                    eprintln!("[FileTextPromise] Error: {}", e);
                    Value::null()
                }
            };
            Some((ptr, val))
        }
        AsyncResult::ResolveJsonPromise(ptr, res) => {
            let val = match res {
                Ok(content) => json_parse(&content).unwrap_or_else(Value::null),
                Err(e) => {
                    eprintln!("[FileJsonPromise] Error: {}", e);
                    Value::null()
                }
            };
            Some((ptr, val))
        }
        AsyncResult::ResolveWritePromise(ptr, res) => {
            let val = match res {
                Ok(bytes) => Value::number(bytes as f64),
                Err(e) => {
                    eprintln!("[FileWritePromise] Error: {}", e);
                    Value::number(0.0)
                }
            };
            Some((ptr, val))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_timer_min_heap_ordering_and_cancel() {
        let mut loop_core = EventLoopCore::new();
        let now = Instant::now();
        let t_late = loop_core.schedule_timer(
            now + Duration::from_millis(50),
            TimerAction::Callback {
                callback: Value::null(),
                args: vec![Value::number(2.0)],
            },
        );
        let t_early = loop_core.schedule_timer(
            now + Duration::from_millis(10),
            TimerAction::Callback {
                callback: Value::null(),
                args: vec![Value::number(1.0)],
            },
        );
        let t_cancel = loop_core.schedule_timer(
            now + Duration::from_millis(5),
            TimerAction::Callback {
                callback: Value::null(),
                args: vec![Value::number(0.0)],
            },
        );

        assert_eq!(loop_core.active_tasks(), 3);
        assert!(loop_core.cancel_timer(t_cancel));
        assert!(!loop_core.cancel_timer(t_cancel));
        assert_eq!(loop_core.active_tasks(), 2);

        let first = loop_core.timers.pop().unwrap();
        let second = loop_core.timers.pop().unwrap();
        assert_eq!(first.id, t_early);
        assert_eq!(second.id, t_late);
    }
}
