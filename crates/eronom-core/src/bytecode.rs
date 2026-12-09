use fnv::FnvHashMap;
use super::value::Value;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArrayMethodType {
    Push,
    Pop,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UpvalueDescriptor {
    pub is_local: bool,
    pub index: u8,
}

#[derive(Clone)]
pub struct Function {
    pub name: Option<String>,
    pub chunk: Chunk,
    pub arity: usize,
    pub jit_ptr: std::cell::Cell<Option<*const std::ffi::c_void>>,
    pub invocation_count: std::cell::Cell<usize>,
    pub is_async: bool,
    pub has_loop: bool,
    pub upvalues: Vec<UpvalueDescriptor>,
    pub is_pure: bool,
    pub can_suspend: bool,
    pub param_types: Vec<Option<String>>,
    pub return_type: Option<String>,
    pub struct_field_types: FnvHashMap<String, Vec<(String, String)>>,
}

impl Default for Function {
    fn default() -> Self {
        Self {
            name: None,
            chunk: Chunk::default(),
            arity: 0,
            jit_ptr: std::cell::Cell::new(None),
            invocation_count: std::cell::Cell::new(0),
            is_async: false,
            has_loop: false,
            upvalues: Vec::new(),
            is_pure: false,
            can_suspend: true,
            param_types: Vec::new(),
            return_type: None,
            struct_field_types: FnvHashMap::default(),
        }
    }
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpCode {
    LoadConst,
    LoadNull,
    LoadBool,
    Move,
    Negate,
    Not,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    BitNot,
    ShiftLeft,
    ShiftRight,
    TypeOf,
    ToIter,
    ArrayLen,
    Equal,
    Greater,
    Less,
    DefineGlobal,
    GetGlobal,
    SetGlobal,
    GetUpvalue,
    SetUpvalue,
    Closure,
    CloseUpvalue,
    Jump,
    JumpIfFalse,
    Loop,
    Call,
    MakeArray,
    MakeObject,
    GetProperty,
    SetProperty,
    GetIndex,
    SetIndex,
    Await,
    Return,
    DefineStruct,
    Throw,
    /// Allocate a fixed-size unmanaged buffer on the current function stack (`ra` = dest ptr, `rb` = align, `operand` = byte size).
    StackAlloc,
    /// Allocate manual heap memory (`ra` = dest ptr, `rb` = count/bytes reg, `rc` = flags (bit 0: zeroed), `operand` = elem size).
    RawAlloc,
    /// Free manual heap memory (`ra` = ptr reg; null is a no-op).
    RawFree,
    /// Typed pointer / unmanaged struct load (`ra` = dest, `rb` = base ptr, `rc` = index reg, `operand` = index into `chunk.raw_ops`).
    RawLoad,
    /// Typed pointer / unmanaged struct store (`ra` = base ptr, `rb` = value reg, `rc` = index reg, `operand` = index into `chunk.raw_ops`).
    RawStore,
    /// Scaled pointer arithmetic (`ra` = dest ptr, `rb` = base ptr, `rc` = index/offset reg, `operand` = elem size).
    RawPtrAdd,
    /// Raw memory copy (`operand == 0`: copy `rc` bytes from `rb` to `ra`) or fill (`operand == 1`: set `rc` bytes at `ra` to `rb as u8`).
    RawMemCopy,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ExceptionHandler {
    pub try_start: usize,
    pub try_end: usize,
    pub catch_ip: usize,
    pub err_reg: u8,
    pub finally_ip: Option<usize>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Instruction {
    pub op: OpCode,
    pub ra: u8,
    pub rb: u8,
    pub rc: u8,
    pub operand: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RawScalarKind {
    I8 = 0,
    U8 = 1,
    I16 = 2,
    U16 = 3,
    I32 = 4,
    U32 = 5,
    I64 = 6,
    U64 = 7,
    F32 = 8,
    F64 = 9,
    Bool = 10,
    Ptr = 11,
    StrSlice = 12,
}

impl RawScalarKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::I8),
            1 => Some(Self::U8),
            2 => Some(Self::I16),
            3 => Some(Self::U16),
            4 => Some(Self::I32),
            5 => Some(Self::U32),
            6 => Some(Self::I64),
            7 => Some(Self::U64),
            8 => Some(Self::F32),
            9 => Some(Self::F64),
            10 => Some(Self::Bool),
            11 => Some(Self::Ptr),
            12 => Some(Self::StrSlice),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RawOpMeta {
    pub elem_size: usize,
    pub field_offset: usize,
    pub kind: RawScalarKind,
    pub has_index: bool,
}

#[derive(Clone, Default)]
pub struct Chunk {
    pub code: Vec<Instruction>,
    pub constants: Vec<Value>,
    pub handlers: Vec<ExceptionHandler>,
    pub struct_inst_hints: FnvHashMap<usize, String>,
    pub struct_reg_hints: FnvHashMap<usize, String>,
    pub raw_ops: Vec<RawOpMeta>,
    pub return_struct: Option<String>,
    pub return_struct_size: usize,
}

impl Chunk {
    pub fn add_constant(&mut self, value: Value) -> usize {
        self.constants.push(value);
        self.constants.len() - 1
    }

    pub fn write_instruction(&mut self, op: OpCode, ra: u8, rb: u8, rc: u8, operand: u32) {
        self.code.push(Instruction {
            op,
            ra,
            rb,
            rc,
            operand,
        });
    }

    pub fn find_handler(&self, ip: usize) -> Option<&ExceptionHandler> {
        self.handlers
            .iter()
            .filter(|h| ip >= h.try_start && ip < h.try_end)
            .min_by_key(|h| h.try_end - h.try_start)
    }
}
