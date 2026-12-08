#![allow(clippy::not_unsafe_ptr_arg_deref)]

mod types;
mod trace;
mod string_cache;

pub use types::*;
pub use trace::*;
pub use string_cache::*;

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, Ordering};
use fnv::FnvHashMap;
use crate::vm::value::{MapKey, Value};

pub type ObjectMap = FnvHashMap<MapKey, Value>;

pub struct GcState {
    pub head: *mut GcObject,
    pub alloc_count: usize,
    pub alloc_threshold: usize,
    pub live_count: usize,
    pub phase: GcPhase,
    pub gray_stack: Vec<*mut GcObject>,
    pub sweep_ptr: *mut GcObject,
    pub prev_sweep_ptr: *mut GcObject,
    pub free_list: Vec<*mut GcObject>,
    pub current_chunk_ptr: *mut GcObject,
    pub chunk_remaining: usize,
    pub chunks: Vec<*mut GcObject>,
    pub vector_pool: Vec<Vec<Value>>,
    pub map_pool: Vec<ObjectMap>,
}

thread_local! {
    pub static GC_STATE: std::cell::UnsafeCell<GcState> = const { std::cell::UnsafeCell::new(GcState {
        head: std::ptr::null_mut(),
        alloc_count: 0,
        alloc_threshold: 512,
        live_count: 0,
        phase: GcPhase::Pause,
        gray_stack: Vec::new(),
        sweep_ptr: std::ptr::null_mut(),
        prev_sweep_ptr: std::ptr::null_mut(),
        free_list: Vec::new(),
        current_chunk_ptr: std::ptr::null_mut(),
        chunk_remaining: 0,
        chunks: Vec::new(),
        vector_pool: Vec::new(),
        map_pool: Vec::new(),
    }) };
    pub static GC_ROOTS: RefCell<Vec<Box<dyn Fn()>>> = RefCell::new(Vec::new());
    pub static GC_TEMP_SLICES: RefCell<Vec<(*const Value, usize)>> = RefCell::new(Vec::new());
    pub static GC_EPOCH: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub static TEST_GC_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[inline(always)]
pub fn gc_epoch() -> u64 {
    GC_EPOCH.with(|e| e.get())
}

#[inline(always)]
pub fn gc_push_temp_slice(ptr: *const Value, len: usize) {
    GC_TEMP_SLICES.with(|s| {
        s.borrow_mut().push((ptr, len));
    });
}

#[inline(always)]
pub fn gc_pop_temp_slice() {
    GC_TEMP_SLICES.with(|s| {
        s.borrow_mut().pop();
    });
}

pub static GC_NEEDS_STEP: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub fn gc_with_state<R>(f: impl FnOnce(&mut GcState) -> R) -> R {
    GC_STATE.with(|state| unsafe { f(&mut *state.get()) })
}

#[inline(always)]
pub fn gc_vec_new<T>() -> Vec<T> {
    Vec::new()
}

#[inline(always)]
pub fn gc_vec_with_capacity<T>(capacity: usize) -> Vec<T> {
    Vec::with_capacity(capacity)
}

#[inline(always)]
pub fn gc_vec_from_slice<T: Copy>(slice: &[T]) -> Vec<T> {
    let mut v = Vec::with_capacity(slice.len().max(4));
    v.extend_from_slice(slice);
    v
}

#[inline(always)]
pub fn get_pooled_vec(capacity: usize) -> Vec<Value> {
    GC_STATE.with(|state| unsafe {
        let s = &mut *state.get();
        if let Some(mut v) = s.vector_pool.pop() {
            if v.capacity() < capacity {
                v.reserve(capacity - v.capacity());
            }
            v
        } else {
            Vec::with_capacity(capacity.max(4))
        }
    })
}

#[inline(always)]
pub fn get_pooled_map(capacity: usize) -> ObjectMap {
    GC_STATE.with(|state| unsafe {
        let s = &mut *state.get();
        if let Some(mut m) = s.map_pool.pop() {
            if m.capacity() < capacity {
                m.reserve(capacity - m.capacity());
            }
            m
        } else {
            ObjectMap::with_capacity_and_hasher(capacity.max(4), Default::default())
        }
    })
}

#[inline(always)]
pub fn gc_alloc_array(slice: &[Value]) -> *mut GcObject {
    GC_STATE.with(|state| unsafe {
        let s = &mut *state.get();
        let cap = slice.len().max(4);
        let mut elements = if let Some(mut v) = s.vector_pool.pop() {
            if v.capacity() < cap {
                v.reserve(cap - v.capacity());
            }
            v.clear();
            v
        } else {
            Vec::with_capacity(cap)
        };
        elements.extend_from_slice(slice);
        let ptr = gc_alloc_object(s, GcData::Array(elements));
        (*ptr).next = s.head;
        s.head = ptr;
        s.alloc_count += 1;
        if s.alloc_count >= s.alloc_threshold {
            GC_NEEDS_STEP.store(true, Ordering::Relaxed);
        }
        ptr
    })
}

const GC_POOL_MAX: usize = 128;

#[inline(always)]
pub fn gc_recycle_data(state: &mut GcState, data: &mut GcData) {
    unsafe {
        match data {
            GcData::Array(arr) => {
                let mut vec = std::ptr::read(arr);
                vec.clear();
                if state.vector_pool.len() < GC_POOL_MAX {
                    state.vector_pool.push(vec);
                }
            }
            GcData::Object(obj) => {
                let mut map = std::ptr::read(obj);
                map.clear();
                if state.map_pool.len() < GC_POOL_MAX {
                    state.map_pool.push(map);
                }
            }
            GcData::Struct(s) => {
                if s.fields.cap > 0 && !s.fields.ptr.is_null() {
                    let mut vec = Vec::from_raw_parts(
                        s.fields.ptr,
                        s.fields.len as usize,
                        s.fields.cap as usize,
                    );
                    vec.clear();
                    if state.vector_pool.len() < GC_POOL_MAX {
                        state.vector_pool.push(vec);
                    }
                    s.fields.ptr = std::ptr::null_mut();
                    s.fields.len = 0;
                    s.fields.cap = 0;
                }
            }
            _ => {
                std::ptr::drop_in_place(data);
            }
        }
        std::ptr::write(data, GcData::Empty);
    }
}

const CHUNK_COUNT: usize = 256;

#[inline(always)]
pub fn gc_alloc_object(state: &mut GcState, data: GcData) -> *mut GcObject {
    if let Some(ptr) = state.free_list.pop() {
        unsafe {
            std::ptr::write(ptr, GcObject {
                color: GcColor::White,
                next: std::ptr::null_mut(),
                data,
            });
        }
        ptr
    } else if state.chunk_remaining > 0 {
        let ptr = state.current_chunk_ptr;
        unsafe {
            state.current_chunk_ptr = state.current_chunk_ptr.add(1);
            state.chunk_remaining -= 1;
            std::ptr::write(ptr, GcObject {
                color: GcColor::White,
                next: std::ptr::null_mut(),
                data,
            });
        }
        ptr
    } else {
        let layout = std::alloc::Layout::array::<GcObject>(CHUNK_COUNT).unwrap();
        let raw = unsafe { std::alloc::alloc(layout) as *mut GcObject };
        if raw.is_null() {
            std::alloc::handle_alloc_error(layout);
        }
        state.chunks.push(raw);
        state.current_chunk_ptr = unsafe { raw.add(1) };
        state.chunk_remaining = CHUNK_COUNT - 1;
        unsafe {
            std::ptr::write(raw, GcObject {
                color: GcColor::White,
                next: std::ptr::null_mut(),
                data,
            });
            raw
        }
    }
}

#[inline(always)]
pub fn gc_dealloc_object(state: &mut GcState, ptr: *mut GcObject) {
    unsafe {
        gc_recycle_data(state, &mut (*ptr).data);
    }
    state.free_list.push(ptr);
}

#[inline(always)]
pub fn gc_allocate(data: GcData) -> *mut GcObject {
    GC_STATE.with(|state| unsafe {
        let s_ref = &mut *state.get();
        let ptr = gc_alloc_object(s_ref, data);
        (*ptr).next = s_ref.head;
        s_ref.head = ptr;

        if let GcPhase::Sweep = s_ref.phase {
            if s_ref.prev_sweep_ptr.is_null() {
                s_ref.prev_sweep_ptr = ptr;
            }
        }

        s_ref.alloc_count += 1;
        if s_ref.alloc_count >= s_ref.alloc_threshold {
            GC_NEEDS_STEP.store(true, Ordering::Relaxed);
        }
        ptr
    })
}

#[inline(always)]
pub fn gc_free_all() {
    GC_EPOCH.with(|e| e.set(e.get() + 1));
    unsafe {
        GC_STATE.with(|state| {
            let s_ref = &mut *state.get();
            let mut curr = s_ref.head;
            s_ref.head = std::ptr::null_mut();
            while !curr.is_null() {
                let next = (*curr).next;
                gc_recycle_data(s_ref, &mut (*curr).data);
                curr = next;
            }
            s_ref.free_list.clear();
            s_ref.current_chunk_ptr = std::ptr::null_mut();
            s_ref.chunk_remaining = 0;
            let layout = std::alloc::Layout::array::<GcObject>(CHUNK_COUNT).unwrap();
            for chunk in s_ref.chunks.drain(..) {
                std::alloc::dealloc(chunk as *mut u8, layout);
            }
            s_ref.vector_pool.clear();
            s_ref.map_pool.clear();
            s_ref.alloc_count = 0;
            s_ref.alloc_threshold = 512;
            s_ref.live_count = 0;
            s_ref.phase = GcPhase::Pause;
            s_ref.gray_stack.clear();
            s_ref.sweep_ptr = std::ptr::null_mut();
            s_ref.prev_sweep_ptr = std::ptr::null_mut();
            GC_NEEDS_STEP.store(false, Ordering::Relaxed);
        });
        gc_clear_string_cache();
        crate::shape::reset_shape_state();
        crate::hooks::trigger_jit_reset_ic();
        crate::alloc::scavenge_idle_memory();
        crate::aot_rt::reset_aot_rt();
    }
}

/// Marks built-in thread-local GC roots shared between the VM and standalone AOT binaries.
pub fn gc_mark_builtin_roots() {
    GC_TEMP_SLICES.with(|slices| {
        if let Ok(borrowed) = slices.try_borrow() {
            for &(ptr, len) in borrowed.iter() {
                if !ptr.is_null() && len > 0 {
                    let slice = unsafe { std::slice::from_raw_parts(ptr, len) };
                    for val in slice {
                        mark_value(val);
                    }
                }
            }
        }
    });
    GC_ROOTS.with(|roots| {
        if let Ok(borrowed) = roots.try_borrow() {
            for root_fn in borrowed.iter() {
                root_fn();
            }
        }
    });
    crate::aot_rt::mark_aot_roots();
}

#[inline(always)]
fn update_gc_live_threshold(state: &mut GcState) {
    let mut live_objects: usize = 0;
    let mut curr_count = state.head;
    while !curr_count.is_null() {
        unsafe {
            live_objects += 1;
            curr_count = (*curr_count).next;
        }
    }
    state.live_count = live_objects;
    state.alloc_threshold = (live_objects * 2).clamp(512, 65536);
    state.phase = GcPhase::Pause;
    state.alloc_count = 0;
    state.sweep_ptr = std::ptr::null_mut();
    state.prev_sweep_ptr = std::ptr::null_mut();
}

/// Advances one incremental tri-color GC step using an optional caller root marker.
pub fn gc_step_with_roots(mut mark_extra_roots: impl FnMut()) {
    let phase = gc_with_state(|state| state.phase);
    match phase {
        GcPhase::Pause => {
            let should_mark = gc_with_state(|state| {
                if state.alloc_count >= state.alloc_threshold {
                    state.phase = GcPhase::Mark;
                    state.gray_stack.clear();
                    true
                } else {
                    false
                }
            });
            if should_mark {
                mark_extra_roots();
                gc_mark_builtin_roots();
            }
        }
        GcPhase::Mark => {
            gc_with_state(|state| {
                for _ in 0..128 {
                    if let Some(ptr) = state.gray_stack.pop() {
                        gc_blacken_object(ptr);
                    } else {
                        state.phase = GcPhase::Atomic;
                        break;
                    }
                }
            });
        }
        GcPhase::Atomic => {
            gc_with_state(|state| {
                state.phase = GcPhase::Sweep;
                state.sweep_ptr = state.head;
                state.prev_sweep_ptr = std::ptr::null_mut();
            });

            mark_extra_roots();
            gc_mark_builtin_roots();

            loop {
                let gray_opt = gc_with_state(|s| s.gray_stack.pop());
                if let Some(ptr) = gray_opt {
                    gc_blacken_object(ptr);
                } else {
                    break;
                }
            }
            gc_sweep_string_cache();
        }
        GcPhase::Sweep => {
            gc_with_state(|state| {
                for _ in 0..256 {
                    let curr = state.sweep_ptr;
                    if curr.is_null() {
                        update_gc_live_threshold(state);
                        GC_NEEDS_STEP.store(false, Ordering::Relaxed);
                        break;
                    }

                    unsafe {
                        let next = (*curr).next;
                        if (*curr).color == GcColor::White {
                            let prev = state.prev_sweep_ptr;
                            if prev.is_null() {
                                state.head = next;
                            } else {
                                (*prev).next = next;
                            }
                            gc_dealloc_object(state, curr);
                            state.sweep_ptr = next;
                        } else {
                            (*curr).color = GcColor::White;
                            state.prev_sweep_ptr = curr;
                            state.sweep_ptr = next;
                        }
                    }
                }
            });
        }
    }
}

/// Runs a complete mark-and-sweep GC cycle with built-in roots and an optional caller root marker.
pub fn gc_collect_with_roots(mut mark_extra_roots: impl FnMut()) {
    gc_with_state(|state| {
        state.gray_stack.clear();
    });

    mark_extra_roots();
    gc_mark_builtin_roots();

    loop {
        let gray_opt = gc_with_state(|state| state.gray_stack.pop());
        if let Some(ptr) = gray_opt {
            gc_blacken_object(ptr);
        } else {
            break;
        }
    }

    gc_sweep_string_cache();

    gc_with_state(|state| {
        let mut curr = state.head;
        state.head = std::ptr::null_mut();
        let mut prev: *mut GcObject = std::ptr::null_mut();

        while !curr.is_null() {
            unsafe {
                let next = (*curr).next;
                if (*curr).color == GcColor::White {
                    gc_dealloc_object(state, curr);
                } else {
                    (*curr).color = GcColor::White;
                    (*curr).next = std::ptr::null_mut();
                    if prev.is_null() {
                        state.head = curr;
                    } else {
                        (*prev).next = curr;
                    }
                    prev = curr;
                }
                curr = next;
            }
        }

        update_gc_live_threshold(state);
    });
    GC_NEEDS_STEP.store(false, Ordering::Relaxed);
}

/// Runs a standalone AOT garbage collection cycle without requiring a VM instance.
pub fn gc_collect_aot() {
    gc_collect_with_roots(|| {});
}

/// Triggers an AOT garbage collection cycle if the allocation threshold has been reached.
#[inline(always)]
pub fn gc_trigger_aot() {
    if GC_NEEDS_STEP.load(Ordering::Relaxed) {
        gc_collect_aot();
    }
}
