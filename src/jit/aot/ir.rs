use fnv::FnvHashMap;
pub use eronom_core::RawScalarKind;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EirType {
    I64,
    F64,
    Bool,
    Ptr,
    Void,
    Dynamic,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EirBinaryOp {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EirUnaryOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone, Debug)]
pub enum EirInst {
    ConstI64 { dest: usize, val: i64 },
    ConstF64 { dest: usize, val: f64 },
    ConstBool { dest: usize, val: bool },
    ConstString { dest: usize, val: String },
    ConstNull { dest: usize },
    ConstFuncPtr { dest: usize, symbol: String },
    MakeClosure {
        dest: usize,
        symbol: String,
        upvalues: Vec<(bool, usize)>,
    },
    GetUpvalue {
        dest: usize,
        upval_idx: usize,
    },
    SetUpvalue {
        src: usize,
        upval_idx: usize,
    },
    CloseUpvalue {
        slot: usize,
    },
    Move { dest: usize, src: usize, ty: EirType },
    Box { dest: usize, src: usize, from_ty: EirType },
    IntToFloat { dest: usize, src: usize },
    Binary {
        dest: usize,
        op: EirBinaryOp,
        ty: EirType,
        left: usize,
        right: usize,
    },
    Unary {
        dest: usize,
        op: EirUnaryOp,
        ty: EirType,
        src: usize,
    },
    DefineGlobal {
        name: String,
        src: usize,
    },
    GetGlobal {
        dest: usize,
        name: String,
    },
    GetProperty {
        dest: usize,
        obj: usize,
        key: String,
    },
    SetProperty {
        obj: usize,
        key: String,
        val: usize,
    },
    MakeObject {
        dest: usize,
        start_reg: usize,
        pair_count: usize,
    },
    MakeArray {
        dest: usize,
        start_reg: usize,
        count: usize,
    },
    Call {
        dest: usize,
        func_name: String,
        args: Vec<usize>,
        ret_ty: EirType,
    },
    CallDynamic {
        dest: usize,
        callee: usize,
        args: Vec<usize>,
    },
    CallNative {
        dest: usize,
        symbol: String,
        args: Vec<usize>,
        ret_ty: EirType,
    },
    Print { reg: usize, ty: EirType },
    Println { reg: usize, ty: EirType },
    Jump { target: usize },
    BranchIfFalse { cond: usize, cond_ty: EirType, target: usize },
    Return { val: Option<(usize, EirType)> },
    AllocArray { dest: usize, cap: usize },
    ArrayPush { arr: usize, val: usize },
    ArrayGet { dest: usize, arr: usize, index: usize },
    ArraySet { arr: usize, index: usize, val: usize },
    AllocStruct { dest: usize, name: String, fields: usize },
    StackAlloc { dest: usize, size: usize, align: usize },
    RawAlloc { dest: usize, count: usize, elem_size: usize, zeroed: bool },
    RawFree { ptr: usize },
    RawLoad {
        dest: usize,
        base: usize,
        index: Option<usize>,
        elem_size: usize,
        field_offset: usize,
        kind: RawScalarKind,
    },
    RawStore {
        base: usize,
        val: usize,
        index: Option<usize>,
        elem_size: usize,
        field_offset: usize,
        kind: RawScalarKind,
    },
    PtrAdd { dest: usize, base: usize, index: usize, elem_size: usize },
    MemCopy { dst: usize, src: usize, bytes: usize },
    MemMove { dst: usize, src: usize, bytes: usize },
    MemSet { dst: usize, val: usize, bytes: usize },
    RawRealloc { dest: usize, old_ptr: usize, count: usize, elem_size: usize },
    RawStrOp { dest: usize, arg0: usize, arg1: usize, subop: u32 },
    RawArenaOp { dest: usize, arg0: usize, arg1: usize, operand: u32 },
    RawFixedBufOp { dest: usize, arg0: usize, arg1: usize, operand: u32 },
    RawDebugOp { dest: usize, subop: u32 },
    DefineStruct {
        name: String,
        fields: Vec<String>,
        methods: Vec<(String, String, usize)>,
    },
    StructGetField {
        dest: usize,
        struct_reg: usize,
        struct_name: String,
        field_name: String,
        offset: usize,
        trusted: bool,
    },
    StructSetField {
        struct_reg: usize,
        struct_name: String,
        field_name: String,
        offset: usize,
        val: usize,
        trusted: bool,
    },
    TypeOf { dest: usize, src: usize },
    ToIter { dest: usize, src: usize },
    ArrayLen { dest: usize, src: usize },
    Await { dest: usize, src: usize },
    Throw { val: usize },
}

#[derive(Clone, Debug)]
pub struct EirExceptionHandler {
    pub try_start: usize,
    pub try_end: usize,
    pub catch_ip: usize,
    pub err_reg: usize,
    pub finally_ip: Option<usize>,
}

#[derive(Clone, Debug)]
pub struct StructLayout {
    pub name: String,
    pub field_offsets: FnvHashMap<String, usize>,
    pub field_byte_offsets: FnvHashMap<String, usize>,
    pub field_sizes: FnvHashMap<String, usize>,
    pub field_names: Vec<String>,
    pub field_types: FnvHashMap<String, String>,
    pub field_count: usize,
    pub size_bytes: usize,
    pub align_bytes: usize,
    pub is_unmanaged: bool,
}

#[derive(Clone, Debug)]
pub struct EirFunction {
    pub name: String,
    pub arity: usize,
    pub param_types: Vec<EirType>,
    pub return_type: EirType,
    pub return_struct: Option<String>,
    pub reg_count: usize,
    pub uses_upvalues: bool,
    pub handlers: Vec<EirExceptionHandler>,
    pub instructions: Vec<EirInst>,
}

#[derive(Clone, Debug)]
pub struct EirModule {
    pub name: String,
    pub functions: Vec<EirFunction>,
    pub struct_layouts: FnvHashMap<String, StructLayout>,
}

impl EirModule {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            functions: Vec::new(),
            struct_layouts: FnvHashMap::default(),
        }
    }
}
