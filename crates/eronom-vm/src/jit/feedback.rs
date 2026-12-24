//! Per-site inline cache storage pinned inside thread-local arenas.
//!
//! Slots are zeroed in place on JIT reset rather than freed so compiled code
//! can never dereference dangling cache storage across resets or reloads.

use std::cell::RefCell;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct PropIcEntry {
    pub shape_id: u32,
    pub field_index: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct PropIcSlot {
    pub ways: [PropIcEntry; 4],
    pub len: u8,
    pub megamorphic: u8,
    pub _pad: [u8; 6],
}

impl PropIcSlot {
    pub const fn new() -> Self {
        Self {
            ways: [PropIcEntry { shape_id: 0, field_index: 0 }; 4],
            len: 0,
            megamorphic: 0,
            _pad: [0; 6],
        }
    }

    pub fn record(&mut self, shape_id: u32, field_index: u32) {
        if self.megamorphic != 0 || shape_id == 0 {
            return;
        }
        let n = self.len as usize;
        for i in 0..n {
            if self.ways[i].shape_id == shape_id {
                self.ways[i].field_index = field_index;
                return;
            }
        }
        if n < 4 {
            self.ways[n] = PropIcEntry { shape_id, field_index };
            self.len = (n + 1) as u8;
        } else {
            self.megamorphic = 1;
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct CallIcEntry {
    pub callee_ptr: usize,
    pub jit_ptr: usize,
    pub constants_ptr: usize,
    pub arity: u32,
    pub flags: u32, // bit 0: is_closure, bit 1: is_pure_leaf
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct CallIcSlot {
    pub ways: [CallIcEntry; 4],
    pub len: u8,
    pub megamorphic: u8,
    pub _pad: [u8; 6],
}

impl CallIcSlot {
    pub const fn new() -> Self {
        Self {
            ways: [CallIcEntry {
                callee_ptr: 0,
                jit_ptr: 0,
                constants_ptr: 0,
                arity: 0,
                flags: 0,
            }; 4],
            len: 0,
            megamorphic: 0,
            _pad: [0; 6],
        }
    }

    pub fn record(&mut self, entry: CallIcEntry) {
        if self.megamorphic != 0 || entry.callee_ptr == 0 || entry.jit_ptr == 0 {
            return;
        }
        let n = self.len as usize;
        for i in 0..n {
            if self.ways[i].callee_ptr == entry.callee_ptr {
                self.ways[i] = entry;
                return;
            }
        }
        if n < 4 {
            self.ways[n] = entry;
            self.len = (n + 1) as u8;
        } else {
            self.megamorphic = 1;
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct GlobalIcCell {
    pub vm_ptr: usize,
    pub version: u64,
    pub value: u64,
}

impl GlobalIcCell {
    pub const fn new() -> Self {
        Self {
            vm_ptr: 0,
            version: u64::MAX,
            value: 0,
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

pub const PROP_IC_WAYS_OFFSET: i32 = std::mem::offset_of!(PropIcSlot, ways) as i32;
pub const PROP_IC_LEN_OFFSET: i32 = std::mem::offset_of!(PropIcSlot, len) as i32;
pub const PROP_IC_ENTRY_STRIDE: i32 = std::mem::size_of::<PropIcEntry>() as i32;
pub const PROP_IC_ENTRY_SHAPE_OFFSET: i32 = std::mem::offset_of!(PropIcEntry, shape_id) as i32;
pub const PROP_IC_ENTRY_FIELD_OFFSET: i32 = std::mem::offset_of!(PropIcEntry, field_index) as i32;

pub const CALL_IC_WAYS_OFFSET: i32 = std::mem::offset_of!(CallIcSlot, ways) as i32;
pub const CALL_IC_LEN_OFFSET: i32 = std::mem::offset_of!(CallIcSlot, len) as i32;
pub const CALL_IC_ENTRY_STRIDE: i32 = std::mem::size_of::<CallIcEntry>() as i32;
pub const CALL_IC_ENTRY_CALLEE_OFFSET: i32 = std::mem::offset_of!(CallIcEntry, callee_ptr) as i32;
pub const CALL_IC_ENTRY_JIT_OFFSET: i32 = std::mem::offset_of!(CallIcEntry, jit_ptr) as i32;
pub const CALL_IC_ENTRY_CONSTS_OFFSET: i32 = std::mem::offset_of!(CallIcEntry, constants_ptr) as i32;
pub const CALL_IC_ENTRY_ARITY_OFFSET: i32 = std::mem::offset_of!(CallIcEntry, arity) as i32;
pub const CALL_IC_ENTRY_FLAGS_OFFSET: i32 = std::mem::offset_of!(CallIcEntry, flags) as i32;

pub const GLOBAL_IC_VM_OFFSET: i32 = std::mem::offset_of!(GlobalIcCell, vm_ptr) as i32;
pub const GLOBAL_IC_VERSION_OFFSET: i32 = std::mem::offset_of!(GlobalIcCell, version) as i32;
pub const GLOBAL_IC_VALUE_OFFSET: i32 = std::mem::offset_of!(GlobalIcCell, value) as i32;

#[derive(Default)]
struct FeedbackArena {
    prop_slots: Vec<Box<PropIcSlot>>,
    call_slots: Vec<Box<CallIcSlot>>,
    global_cells: Vec<Box<GlobalIcCell>>,
}

thread_local! {
    static FEEDBACK_ARENA: RefCell<FeedbackArena> = RefCell::new(FeedbackArena::default());
}

pub fn alloc_prop_ic_slot() -> *mut PropIcSlot {
    FEEDBACK_ARENA.with(|arena| {
        let mut a = arena.borrow_mut();
        let mut boxed = Box::new(PropIcSlot::new());
        let ptr = &mut *boxed as *mut PropIcSlot;
        a.prop_slots.push(boxed);
        ptr
    })
}

pub fn alloc_call_ic_slot() -> *mut CallIcSlot {
    FEEDBACK_ARENA.with(|arena| {
        let mut a = arena.borrow_mut();
        let mut boxed = Box::new(CallIcSlot::new());
        let ptr = &mut *boxed as *mut CallIcSlot;
        a.call_slots.push(boxed);
        ptr
    })
}

pub fn alloc_global_ic_cell() -> *mut GlobalIcCell {
    FEEDBACK_ARENA.with(|arena| {
        let mut a = arena.borrow_mut();
        let mut boxed = Box::new(GlobalIcCell::new());
        let ptr = &mut *boxed as *mut GlobalIcCell;
        a.global_cells.push(boxed);
        ptr
    })
}

pub fn clear_all_feedback_slots() {
    FEEDBACK_ARENA.with(|arena| {
        let mut a = arena.borrow_mut();
        for slot in &mut a.prop_slots {
            slot.clear();
        }
        for slot in &mut a.call_slots {
            slot.clear();
        }
        for cell in &mut a.global_cells {
            cell.clear();
        }
    });
}
