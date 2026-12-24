pub mod alloc;
pub mod aot_payload;
pub mod aot_rt;
pub mod aot_rt_arrays;
pub mod aot_rt_async;
pub mod aot_rt_fibers;
pub mod aot_rt_objects;
pub mod bytecode;
pub mod debug_alloc;
pub mod event_loop;
pub mod fiber_ctx;
pub mod frame;
pub mod gc;
pub mod hooks;
pub mod json;
pub mod raw_ops;
pub mod shape;
pub mod stdlib;
pub mod value;

// Re-export key structures
pub use alloc::{
    ShapeStr, alloc_in_shape_arena, alloc_str_in_shape_arena, reset_shape_arena,
};
pub use value::Value;
pub use bytecode::{Function, Chunk, OpCode, ArrayMethodType, UpvalueDescriptor, RawScalarKind, RawOpMeta};
pub use frame::CallFrame;
pub use gc::{
    gc_allocate, gc_free_all, gc_mark_value, gc_mark_object, gc_blacken_object,
    gc_mark_builtin_roots, gc_step_with_roots, gc_collect_with_roots, gc_collect_aot, gc_trigger_aot,
    mark_value, mark_object, gc_write_barrier, gc_epoch,
    gc_vec_new, gc_vec_with_capacity, gc_vec_from_slice,
    GcColor, GcPhase, GcData, GcNativeClosure, GcObject, ShapePtr, StructDescriptor, StructFields,
    GC_COLOR_BLACK_U8, GC_DATA_TAG_ARRAY, GC_DATA_TAG_STRUCT, GC_DATA_TAG_CLOSURE,
    GC_OBJECT_COLOR_OFFSET, GC_OBJECT_DATA_TAG_OFFSET, GC_ARRAY_PAYLOAD_OFFSET,
    GC_CLOSURE_FN_OFFSET, ArrayLayoutOffsets, array_layout_offsets,
    GC_STRUCT_DESC_ID_OFFSET, GC_STRUCT_DESC_OFFSET, GC_STRUCT_FIELDS_PTR_OFFSET,
    GC_STRUCT_FIELDS_CAP_OFFSET, GC_STRUCT_FIELDS_INLINE_OFFSET,
    GC_STATE, GC_ROOTS, GC_NEEDS_STEP,
};
pub use shape::*;
pub use json::{json_parse, json_stringify, escape_json_string};

// Internal alias so submodules can use `crate::vm::...`
pub use crate as vm;
pub use crate as core;
