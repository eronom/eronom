use fnv::FnvHashMap;
use crate::vm::value::{MapKey, Value};
use crate::vm::bytecode::Function;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GcColor {
    White = 0,
    Gray = 1,
    Black = 2,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GcPhase {
    Pause,
    Mark,
    Atomic,
    Sweep,
}

#[derive(Clone)]
pub enum PromiseState {
    Pending,
    Fulfilled(Value),
    Rejected(String),
}

#[derive(Clone)]
pub struct GcPromise {
    pub state: PromiseState,
    pub suspended_stack: Vec<Value>,
    pub suspended_frames: Vec<crate::frame::CallFrame>,
}

impl GcPromise {
    #[inline(always)]
    pub fn pending() -> Self {
        Self {
            state: PromiseState::Pending,
            suspended_stack: Vec::new(),
            suspended_frames: Vec::new(),
        }
    }
}

static NEXT_DESCRIPTOR_ID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapePtr(pub *const StructDescriptor);

impl std::ops::Deref for ShapePtr {
    type Target = StructDescriptor;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        unsafe { &*self.0 }
    }
}

#[repr(C)]
#[derive(Debug)]
pub struct StructDescriptor {
    pub id: u32,
    pub _padding: u32,
    pub fast_field_count: usize,
    pub fast_fields: [(Value, usize); 8],
    pub name: crate::alloc::ShapeStr,
    pub field_indices: FnvHashMap<MapKey, usize>,
    pub methods: FnvHashMap<MapKey, Value>,
}

impl StructDescriptor {
    pub fn new(
        name: &str,
        field_indices: FnvHashMap<MapKey, usize>,
        methods: FnvHashMap<MapKey, Value>,
    ) -> Self {
        let mut fast_fields = [(Value::null(), 0); 8];
        let mut count = 0;
        for (&map_key, &idx) in &field_indices {
            if count < 8 {
                fast_fields[count] = (map_key.0, idx);
                count += 1;
            }
        }
        let id = NEXT_DESCRIPTOR_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Self {
            id,
            _padding: 0,
            fast_field_count: count,
            fast_fields,
            name: crate::alloc::alloc_str_in_shape_arena(name),
            field_indices,
            methods,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuiltinMethodId {
    // String methods
    StringToUpperCase,
    StringToLowerCase,
    StringTrim,
    StringTrimStart,
    StringTrimEnd,
    StringSplit,
    StringSlice,
    StringSubstring,
    StringIndexOf,
    StringLastIndexOf,
    StringIncludes,
    StringStartsWith,
    StringEndsWith,
    StringReplace,
    StringReplaceAll,
    StringCharAt,
    StringCharCodeAt,
    StringRepeat,
    StringPadStart,
    StringPadEnd,
    StringConcat,

    // Array methods
    ArrayPush,
    ArrayPop,
    ArrayShift,
    ArrayUnshift,
    ArrayMap,
    ArrayFilter,
    ArrayReduce,
    ArrayForEach,
    ArrayFind,
    ArrayFindIndex,
    ArraySome,
    ArrayEvery,
    ArrayIncludes,
    ArrayIndexOf,
    ArrayLastIndexOf,
    ArraySlice,
    ArrayJoin,
    ArrayConcat,
    ArrayReverse,
    ArraySort,
    ArrayFlat,
    ArrayFlatMap,
    ArrayFill,

    // Object methods
    ObjectKeys,
    ObjectValues,
    ObjectEntries,
    ObjectHasOwnProperty,

    // File & HTTP Response methods
    FileExists,
    FileText,
    FileJson,
    ResponseText,
    ResponseJson,
}

#[derive(Clone)]
pub struct GcBuiltinMethod {
    pub receiver: Value,
    pub method: BuiltinMethodId,
}

#[derive(Clone)]
pub struct GcBoundMethod {
    pub receiver: Value,
    pub function: *mut GcObject,
}

#[repr(C)]
pub struct StructFields {
    pub ptr: *mut Value,
    pub len: u32,
    pub cap: u32,
    pub inline: [Value; 4],
}

impl StructFields {
    #[inline(always)]
    pub fn with_len_null(len: usize) -> Self {
        if len <= 4 {
            Self {
                ptr: std::ptr::null_mut(),
                len: len as u32,
                cap: 0,
                inline: [Value::null(); 4],
            }
        } else {
            let mut v = super::get_pooled_vec(len);
            v.clear();
            v.resize(len, Value::null());
            let mut v = std::mem::ManuallyDrop::new(v);
            Self {
                ptr: v.as_mut_ptr(),
                len: len as u32,
                cap: v.capacity() as u32,
                inline: [Value::null(); 4],
            }
        }
    }

    #[inline(always)]
    pub fn from_pair(a: Value, b: Value) -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            len: 2,
            cap: 0,
            inline: [a, b, Value::null(), Value::null()],
        }
    }

    #[inline(always)]
    pub fn push(&mut self, val: Value) {
        if self.cap == 0 {
            let idx = self.len as usize;
            if idx < 4 {
                self.inline[idx] = val;
                self.len += 1;
            } else {
                let mut v = super::get_pooled_vec(8);
                v.clear();
                v.extend_from_slice(&self.inline[..4]);
                v.push(val);
                let mut v = std::mem::ManuallyDrop::new(v);
                self.ptr = v.as_mut_ptr();
                self.len = v.len() as u32;
                self.cap = v.capacity() as u32;
            }
        } else {
            let mut v = unsafe {
                Vec::from_raw_parts(self.ptr, self.len as usize, self.cap as usize)
            };
            v.push(val);
            let mut v = std::mem::ManuallyDrop::new(v);
            self.ptr = v.as_mut_ptr();
            self.len = v.len() as u32;
            self.cap = v.capacity() as u32;
        }
    }
}

impl Clone for StructFields {
    fn clone(&self) -> Self {
        if self.cap == 0 {
            Self {
                ptr: std::ptr::null_mut(),
                len: self.len,
                cap: 0,
                inline: self.inline,
            }
        } else {
            let slice = unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) };
            let mut v = Vec::with_capacity(slice.len().max(4));
            v.extend_from_slice(slice);
            let mut v = std::mem::ManuallyDrop::new(v);
            Self {
                ptr: v.as_mut_ptr(),
                len: v.len() as u32,
                cap: v.capacity() as u32,
                inline: [Value::null(); 4],
            }
        }
    }
}

impl Drop for StructFields {
    fn drop(&mut self) {
        if self.cap > 0 && !self.ptr.is_null() {
            unsafe {
                drop(Vec::from_raw_parts(
                    self.ptr,
                    self.len as usize,
                    self.cap as usize,
                ));
            }
            self.ptr = std::ptr::null_mut();
            self.len = 0;
            self.cap = 0;
        }
    }
}

impl std::ops::Deref for StructFields {
    type Target = [Value];

    #[inline(always)]
    fn deref(&self) -> &[Value] {
        if self.cap == 0 {
            unsafe { self.inline.get_unchecked(..(self.len as usize)) }
        } else {
            unsafe { std::slice::from_raw_parts(self.ptr, self.len as usize) }
        }
    }
}

impl std::ops::DerefMut for StructFields {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut [Value] {
        if self.cap == 0 {
            unsafe { self.inline.get_unchecked_mut(..(self.len as usize)) }
        } else {
            unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len as usize) }
        }
    }
}

impl<'a> IntoIterator for &'a StructFields {
    type Item = &'a Value;
    type IntoIter = std::slice::Iter<'a, Value>;

    #[inline(always)]
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

#[repr(C)]
#[derive(Clone)]
pub struct GcStruct {
    pub descriptor: ShapePtr,
    pub fields: StructFields,
}

impl GcStruct {
    #[inline(always)]
    pub fn get_field(&self, name_val: Value) -> Option<Value> {
        for i in 0..self.descriptor.fast_field_count {
            let (k, idx) = self.descriptor.fast_fields[i];
            if k.0 == name_val.0 {
                return Some(self.fields[idx]);
            }
        }
        let idx = self.descriptor.field_indices.get(&MapKey(name_val))?;
        Some(self.fields[*idx])
    }

    pub fn get_field_by_name(&self, name: &str) -> Option<Value> {
        for (map_key, &idx) in &self.descriptor.field_indices {
            let k_str = map_key.0.as_str().unwrap_or("");
            if k_str == name {
                return Some(self.fields[idx]);
            }
        }
        None
    }

    #[inline(always)]
    pub fn set_field(&mut self, name_val: Value, val: Value) -> bool {
        for i in 0..self.descriptor.fast_field_count {
            let (k, idx) = self.descriptor.fast_fields[i];
            if k.0 == name_val.0 {
                self.fields[idx] = val;
                return true;
            }
        }
        if let Some(idx) = self.descriptor.field_indices.get(&MapKey(name_val)) {
            self.fields[*idx] = val;
            true
        } else {
            false
        }
    }
}

#[derive(Clone, Debug)]
pub enum UpvalueLocation {
    Open(usize),
    Closed(Value),
}

#[derive(Clone, Debug)]
pub struct GcUpvalue {
    pub location: UpvalueLocation,
}

#[repr(C)]
#[derive(Clone)]
pub struct GcClosure {
    pub function: *mut GcObject,
    pub upvalues: Vec<*mut GcObject>,
}

/// Ahead-of-time compiled native closure metadata and captured upvalue cells.
#[repr(C)]
#[derive(Clone)]
pub struct GcNativeClosure {
    pub fn_ptr: *const std::ffi::c_void,
    pub thunk_ptr: *const std::ffi::c_void,
    pub arity: usize,
    pub upvalues: Vec<*mut GcObject>,
}

#[repr(C)]
#[derive(Clone)]
pub struct GcInlineString {
    pub len: u8,
    pub bytes: [u8; 31],
}

#[derive(Clone)]
pub enum GcString {
    Inline(GcInlineString),
    Heap(Box<str>),
}

impl GcString {
    #[inline(always)]
    pub fn as_str(&self) -> &str {
        match self {
            GcString::Inline(inline) => unsafe {
                std::str::from_utf8_unchecked(&inline.bytes[..inline.len as usize])
            },
            GcString::Heap(s) => s.as_ref(),
        }
    }
}

#[repr(C, u8)]
pub enum GcData {
    Empty,
    String(GcString),
    Array(Vec<Value>),
    Object(FnvHashMap<MapKey, Value>),
    Function(Box<Function>),
    Promise(Box<GcPromise>),
    Struct(GcStruct),
    BoundMethod(GcBoundMethod),
    BuiltinMethod(GcBuiltinMethod),
    StructConstructor(ShapePtr),
    Closure(GcClosure),
    NativeClosure(GcNativeClosure),
    Upvalue(GcUpvalue),
}

#[repr(C)]
pub struct GcObject {
    pub color: GcColor,
    pub next: *mut GcObject,
    pub data: GcData,
}

pub const GC_COLOR_BLACK_U8: u8 = GcColor::Black as u8;
pub const GC_DATA_TAG_ARRAY: u8 = 2;
pub const GC_DATA_TAG_STRUCT: u8 = 6;
pub const GC_DATA_TAG_CLOSURE: u8 = 10;
pub const GC_OBJECT_COLOR_OFFSET: i32 = std::mem::offset_of!(GcObject, color) as i32;
pub const GC_OBJECT_DATA_TAG_OFFSET: i32 = std::mem::offset_of!(GcObject, data) as i32;

const GC_DATA_ARRAY_PAYLOAD_OFFSET: usize = {
    let tag_off = std::mem::offset_of!(GcObject, data);
    let align = std::mem::align_of::<Vec<Value>>();
    ((tag_off + 1) + (align - 1)) & !(align - 1)
};

const GC_DATA_CLOSURE_PAYLOAD_OFFSET: usize = {
    let tag_off = std::mem::offset_of!(GcObject, data);
    let align = std::mem::align_of::<GcClosure>();
    ((tag_off + 1) + (align - 1)) & !(align - 1)
};

pub const GC_ARRAY_PAYLOAD_OFFSET: i32 = GC_DATA_ARRAY_PAYLOAD_OFFSET as i32;
pub const GC_CLOSURE_FN_OFFSET: i32 =
    (GC_DATA_CLOSURE_PAYLOAD_OFFSET + std::mem::offset_of!(GcClosure, function)) as i32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArrayLayoutOffsets {
    pub ptr: i32,
    pub len: i32,
    pub cap: i32,
}

/// Probes the exact byte offsets of `Vec<Value>`'s `(ptr, len, cap)` fields inside
/// `GcObject` once per process so native codegen never hardcodes `Vec` field ordering.
pub fn array_layout_offsets() -> ArrayLayoutOffsets {
    static OFFSETS: std::sync::OnceLock<ArrayLayoutOffsets> = std::sync::OnceLock::new();
    *OFFSETS.get_or_init(|| {
        let mut v: Vec<Value> = Vec::with_capacity(11);
        v.push(Value::number(1.0));
        v.push(Value::number(2.0));
        v.push(Value::number(3.0));
        let expected_ptr = v.as_ptr() as usize;
        let expected_len = v.len();
        let expected_cap = v.capacity();
        let obj = GcObject {
            color: GcColor::White,
            next: std::ptr::null_mut(),
            data: GcData::Array(v),
        };
        let base = (&obj as *const GcObject) as usize + GC_DATA_ARRAY_PAYLOAD_OFFSET;
        let words = unsafe { std::slice::from_raw_parts(base as *const usize, 3) };
        let mut ptr_off = None;
        let mut len_off = None;
        let mut cap_off = None;
        for (i, &w) in words.iter().enumerate() {
            let off = (GC_DATA_ARRAY_PAYLOAD_OFFSET + i * std::mem::size_of::<usize>()) as i32;
            if w == expected_ptr {
                ptr_off = Some(off);
            } else if w == expected_len {
                len_off = Some(off);
            } else if w == expected_cap {
                cap_off = Some(off);
            }
        }
        ArrayLayoutOffsets {
            ptr: ptr_off.expect("Failed to locate Vec<Value> ptr offset in GcObject"),
            len: len_off.expect("Failed to locate Vec<Value> len offset in GcObject"),
            cap: cap_off.expect("Failed to locate Vec<Value> cap offset in GcObject"),
        }
    })
}

const GC_DATA_STRUCT_PAYLOAD_OFFSET: usize = {
    let tag_off = std::mem::offset_of!(GcObject, data);
    let align = std::mem::align_of::<GcStruct>();
    ((tag_off + 1) + (align - 1)) & !(align - 1)
};

pub const GC_STRUCT_DESC_ID_OFFSET: i32 = std::mem::offset_of!(StructDescriptor, id) as i32;
pub const GC_STRUCT_DESC_OFFSET: i32 =
    (GC_DATA_STRUCT_PAYLOAD_OFFSET + std::mem::offset_of!(GcStruct, descriptor)) as i32;
pub const GC_STRUCT_FIELDS_PTR_OFFSET: i32 = (GC_DATA_STRUCT_PAYLOAD_OFFSET
    + std::mem::offset_of!(GcStruct, fields)
    + std::mem::offset_of!(StructFields, ptr)) as i32;
pub const GC_STRUCT_FIELDS_CAP_OFFSET: i32 = (GC_DATA_STRUCT_PAYLOAD_OFFSET
    + std::mem::offset_of!(GcStruct, fields)
    + std::mem::offset_of!(StructFields, cap)) as i32;
pub const GC_STRUCT_FIELDS_INLINE_OFFSET: i32 = (GC_DATA_STRUCT_PAYLOAD_OFFSET
    + std::mem::offset_of!(GcStruct, fields)
    + std::mem::offset_of!(StructFields, inline)) as i32;

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn test_gc_struct_repr_c_offsets() {
        let obj = GcObject {
            color: GcColor::Black,
            next: std::ptr::null_mut(),
            data: GcData::Struct(GcStruct {
                descriptor: ShapePtr(std::ptr::null()),
                fields: StructFields::with_len_null(2),
            }),
        };
        let base = (&obj as *const GcObject) as usize;
        unsafe {
            assert_eq!(
                *((base + GC_OBJECT_COLOR_OFFSET as usize) as *const u8),
                GC_COLOR_BLACK_U8
            );
            assert_eq!(
                *((base + GC_OBJECT_DATA_TAG_OFFSET as usize) as *const u8),
                GC_DATA_TAG_STRUCT
            );
            if let GcData::Struct(ref s) = obj.data {
                assert_eq!(
                    (std::ptr::addr_of!(s.descriptor) as usize) - base,
                    GC_STRUCT_DESC_OFFSET as usize
                );
                assert_eq!(
                    (std::ptr::addr_of!(s.fields.ptr) as usize) - base,
                    GC_STRUCT_FIELDS_PTR_OFFSET as usize
                );
                assert_eq!(
                    (std::ptr::addr_of!(s.fields.cap) as usize) - base,
                    GC_STRUCT_FIELDS_CAP_OFFSET as usize
                );
                assert_eq!(
                    (std::ptr::addr_of!(s.fields.inline) as usize) - base,
                    GC_STRUCT_FIELDS_INLINE_OFFSET as usize
                );
            } else {
                panic!("Expected GcData::Struct");
            }
        }
    }

    #[test]
    fn test_gc_array_and_closure_offsets() {
        let offsets = array_layout_offsets();
        let mut arr = Vec::with_capacity(17);
        arr.push(Value::number(10.0));
        arr.push(Value::number(20.0));
        let expected_ptr = arr.as_ptr() as usize;
        let arr_obj = GcObject {
            color: GcColor::White,
            next: std::ptr::null_mut(),
            data: GcData::Array(arr),
        };
        let arr_base = (&arr_obj as *const GcObject) as usize;
        unsafe {
            assert_eq!(
                *((arr_base + GC_OBJECT_DATA_TAG_OFFSET as usize) as *const u8),
                GC_DATA_TAG_ARRAY
            );
            assert_eq!(*((arr_base + offsets.ptr as usize) as *const usize), expected_ptr);
            assert_eq!(*((arr_base + offsets.len as usize) as *const usize), 2);
            assert_eq!(*((arr_base + offsets.cap as usize) as *const usize), 17);
        }

        let sentinel_fn = 0x1234_5678usize as *mut GcObject;
        let cls_obj = GcObject {
            color: GcColor::White,
            next: std::ptr::null_mut(),
            data: GcData::Closure(GcClosure {
                function: sentinel_fn,
                upvalues: Vec::new(),
            }),
        };
        let cls_base = (&cls_obj as *const GcObject) as usize;
        unsafe {
            assert_eq!(
                *((cls_base + GC_OBJECT_DATA_TAG_OFFSET as usize) as *const u8),
                GC_DATA_TAG_CLOSURE
            );
            assert_eq!(
                *((cls_base + GC_CLOSURE_FN_OFFSET as usize) as *const *mut GcObject),
                sentinel_fn
            );
        }
    }

    #[test]
    fn test_struct_fields_inline_and_heap_push_clone() {
        let mut f = StructFields::with_len_null(3);
        assert_eq!(f.cap, 0);
        assert_eq!(f.len(), 3);
        f[0] = Value::number(1.0);
        f.push(Value::number(4.0));
        assert_eq!(f.cap, 0);
        assert_eq!(f.len(), 4);
        f.push(Value::number(5.0));
        assert!(f.cap > 0);
        assert_eq!(f.len(), 5);
        assert_eq!(f[0].as_number(), 1.0);
        assert_eq!(f[4].as_number(), 5.0);

        let cloned = f.clone();
        assert_eq!(cloned.len(), 5);
        assert_eq!(cloned[4].as_number(), 5.0);
    }
}
