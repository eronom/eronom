use fnv::FnvHashMap;
use crate::vm::bytecode::{Function, Instruction, OpCode, RawScalarKind};
use super::ir::{
    EirBinaryOp, EirExceptionHandler, EirFunction, EirInst, EirModule, EirType, EirUnaryOp,
    StructLayout,
};

fn calculate_max_regs(func: &Function) -> usize {
    let mut num_regs = func.arity;
    for inst in &func.chunk.code {
        let max_accessed = match inst.op {
            OpCode::MakeArray => inst.rb as usize + inst.operand as usize,
            OpCode::MakeObject => inst.rb as usize + 2 * (inst.operand as usize),
            OpCode::Call => inst.rb as usize + 1 + inst.operand as usize,
            OpCode::DefineStruct | OpCode::CloseUpvalue => 0,
            OpCode::GetUpvalue | OpCode::Closure | OpCode::SetUpvalue => inst.ra as usize + 1,
            OpCode::Await => {
                let m = (inst.ra as usize).max(inst.rb as usize);
                m + 1
            }
            _ => {
                let mut m = inst.ra as usize;
                if inst.rb as usize > m { m = inst.rb as usize; }
                if inst.rc as usize > m { m = inst.rc as usize; }
                m + 1
            }
        };
        if max_accessed > num_regs {
            num_regs = max_accessed;
        }
    }
    num_regs
}

fn meet_type(a: EirType, b: EirType) -> EirType {
    if a == b {
        a
    } else {
        EirType::Dynamic
    }
}

fn is_numeric_scalar(ty: EirType) -> bool {
    matches!(ty, EirType::I64 | EirType::F64)
}

fn collect_captured_locals(func: &Function) -> fnv::FnvHashSet<usize> {
    let mut captured = fnv::FnvHashSet::default();
    for &val in &func.chunk.constants {
        if let Some(child_fn) = extract_function(val) {
            for uv in &child_fn.upvalues {
                if uv.is_local {
                    captured.insert(uv.index as usize);
                }
            }
        }
    }
    captured
}

fn aot_analyze_types(
    func: &Function,
    num_regs: usize,
    captured_locals: &fnv::FnvHashSet<usize>,
) -> (Vec<Vec<EirType>>, Vec<Vec<EirType>>) {
    let code = &func.chunk.code;
    let n = code.len();
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut in_types: Vec<Option<Vec<EirType>>> = vec![None; n];
    let mut out_types: Vec<Vec<EirType>> = vec![vec![EirType::Dynamic; num_regs]; n];
    in_types[0] = Some(vec![EirType::Dynamic; num_regs]);

    let mut worklist = vec![0usize];
    let mut in_worklist = vec![false; n];
    in_worklist[0] = true;

    while let Some(pc) = worklist.pop() {
        in_worklist[pc] = false;
        let inst = &code[pc];
        let cur_in = match &in_types[pc] {
            Some(v) => v,
            None => continue,
        };
        let mut out = cur_in.clone();

        let ra = inst.ra as usize;
        let rb = inst.rb as usize;
        let rc = inst.rc as usize;

        match inst.op {
            OpCode::LoadConst => {
                if let Some(&val) = func.chunk.constants.get(inst.operand as usize) {
                    if ra < num_regs {
                        if val.is_number() {
                            let f = val.as_number();
                            if f.fract() != 0.0 || f < i64::MIN as f64 || f > i64::MAX as f64 {
                                out[ra] = EirType::F64;
                            } else {
                                out[ra] = EirType::I64;
                            }
                        } else if val.is_boolean() {
                            out[ra] = EirType::Bool;
                        } else {
                            out[ra] = EirType::Dynamic;
                        }
                    }
                }
            }
            OpCode::LoadNull => {
                if ra < num_regs {
                    out[ra] = EirType::Dynamic;
                }
            }
            OpCode::LoadBool => {
                if ra < num_regs {
                    out[ra] = EirType::Bool;
                }
            }
            OpCode::Move => {
                if ra < num_regs && rb < num_regs {
                    out[ra] = cur_in[rb];
                }
            }
            OpCode::Add | OpCode::Sub | OpCode::Mul => {
                if ra < num_regs {
                    let l_ty = cur_in.get(rb).copied().unwrap_or(EirType::Dynamic);
                    let r_ty = cur_in.get(rc).copied().unwrap_or(EirType::Dynamic);
                    out[ra] = if (l_ty == EirType::I64 && r_ty == EirType::I64)
                        || (inst.op == OpCode::Sub && l_ty == EirType::Ptr && r_ty == EirType::Ptr)
                    {
                        EirType::I64
                    } else if is_numeric_scalar(l_ty) && is_numeric_scalar(r_ty) {
                        EirType::F64
                    } else {
                        EirType::Dynamic
                    };
                }
            }
            OpCode::Div => {
                if ra < num_regs {
                    let l_ty = cur_in.get(rb).copied().unwrap_or(EirType::Dynamic);
                    let r_ty = cur_in.get(rc).copied().unwrap_or(EirType::Dynamic);
                    out[ra] = if is_numeric_scalar(l_ty) && is_numeric_scalar(r_ty) {
                        EirType::F64
                    } else {
                        EirType::Dynamic
                    };
                }
            }
            OpCode::Mod
            | OpCode::BitAnd
            | OpCode::BitOr
            | OpCode::BitXor
            | OpCode::ShiftLeft
            | OpCode::ShiftRight => {
                if ra < num_regs {
                    let l_ty = cur_in.get(rb).copied().unwrap_or(EirType::Dynamic);
                    let r_ty = cur_in.get(rc).copied().unwrap_or(EirType::Dynamic);
                    out[ra] = if l_ty == EirType::I64 && r_ty == EirType::I64 {
                        EirType::I64
                    } else {
                        EirType::Dynamic
                    };
                }
            }
            OpCode::Negate => {
                if ra < num_regs && rb < num_regs {
                    let src_ty = cur_in[rb];
                    out[ra] = match src_ty {
                        EirType::I64 | EirType::F64 => src_ty,
                        _ => EirType::Dynamic,
                    };
                }
            }
            OpCode::BitNot => {
                if ra < num_regs && rb < num_regs {
                    out[ra] = if cur_in[rb] == EirType::I64 {
                        EirType::I64
                    } else {
                        EirType::Dynamic
                    };
                }
            }
            OpCode::Not | OpCode::Equal | OpCode::Greater | OpCode::Less => {
                if ra < num_regs {
                    out[ra] = EirType::Bool;
                }
            }
            OpCode::StackAlloc | OpCode::RawAlloc | OpCode::RawRealloc | OpCode::RawPtrAdd => {
                if ra < num_regs {
                    out[ra] = EirType::Ptr;
                }
            }
            OpCode::RawStrOp => {
                if ra < num_regs {
                    out[ra] = if inst.operand == 2 {
                        EirType::Dynamic
                    } else {
                        EirType::Ptr
                    };
                }
            }
            OpCode::RawArenaOp | OpCode::RawFixedBufOp => {
                if ra < num_regs {
                    let (subop, _, _) = crate::vm::bytecode::unpack_raw_pool_op(inst.operand);
                    out[ra] = if subop <= 2 {
                        EirType::Ptr
                    } else {
                        EirType::Dynamic
                    };
                }
            }
            OpCode::RawDebugOp => {
                if ra < num_regs {
                    out[ra] = EirType::I64;
                }
            }
            OpCode::RawLoad => {
                if ra < num_regs {
                    use crate::vm::bytecode::RawScalarKind;
                    out[ra] = match func
                        .chunk
                        .raw_ops
                        .get(inst.operand as usize)
                        .map(|m| m.kind)
                    {
                        Some(
                            RawScalarKind::I8
                            | RawScalarKind::U8
                            | RawScalarKind::I16
                            | RawScalarKind::U16
                            | RawScalarKind::I32
                            | RawScalarKind::U32
                            | RawScalarKind::I64
                            | RawScalarKind::U64,
                        ) => EirType::I64,
                        Some(RawScalarKind::F32 | RawScalarKind::F64) => EirType::F64,
                        Some(RawScalarKind::Bool) => EirType::Bool,
                        Some(RawScalarKind::Ptr) => EirType::Ptr,
                        Some(RawScalarKind::StrSlice) | None => EirType::Dynamic,
                    };
                }
            }
            // Control-flow and write-side-effect opcodes do not assign `ra`.
            OpCode::Jump
            | OpCode::JumpIfFalse
            | OpCode::Loop
            | OpCode::Return
            | OpCode::DefineGlobal
            | OpCode::SetGlobal
            | OpCode::SetProperty
            | OpCode::SetIndex
            | OpCode::SetUpvalue
            | OpCode::DefineStruct
            | OpCode::CloseUpvalue
            | OpCode::Throw
            | OpCode::RawFree
            | OpCode::RawStore
            | OpCode::RawMemCopy => {}
            _ => {
                if ra < num_regs {
                    out[ra] = EirType::Dynamic;
                }
            }
        }

        for &cap_reg in captured_locals {
            if cap_reg < num_regs {
                out[cap_reg] = EirType::Dynamic;
            }
        }

        out_types[pc] = out.clone();

        let mut successors = Vec::new();
        match inst.op {
            OpCode::Jump => {
                let target = pc + 1 + inst.operand as usize;
                if target < n {
                    successors.push(target);
                }
            }
            OpCode::JumpIfFalse => {
                if pc + 1 < n {
                    successors.push(pc + 1);
                }
                let target = pc + 1 + inst.operand as usize;
                if target < n {
                    successors.push(target);
                }
            }
            OpCode::Loop => {
                let opnd = inst.operand as usize;
                let target = if pc + 1 >= opnd { pc + 1 - opnd } else { 0 };
                if target < n {
                    successors.push(target);
                }
            }
            OpCode::Return | OpCode::Throw => {}
            _ => {
                if pc + 1 < n {
                    successors.push(pc + 1);
                }
            }
        }

        let mut propagate = |target: usize, state: &[EirType]| {
            let mut changed = false;
            match &mut in_types[target] {
                None => {
                    in_types[target] = Some(state.to_vec());
                    changed = true;
                }
                Some(existing) => {
                    for r in 0..num_regs {
                        let merged = meet_type(existing[r], state[r]);
                        if merged != existing[r] {
                            existing[r] = merged;
                            changed = true;
                        }
                    }
                }
            }
            if changed && !in_worklist[target] {
                worklist.push(target);
                in_worklist[target] = true;
            }
        };

        for succ in successors {
            propagate(succ, &out);
        }

        for h in &func.chunk.handlers {
            if pc >= h.try_start && pc < h.try_end && h.catch_ip < n {
                let mut catch_state = out.clone();
                if (h.err_reg as usize) < num_regs {
                    catch_state[h.err_reg as usize] = EirType::Dynamic;
                }
                propagate(h.catch_ip, &catch_state);
            }
        }
    }

    let resolved_in = in_types
        .into_iter()
        .map(|opt| opt.unwrap_or_else(|| vec![EirType::Dynamic; num_regs]))
        .collect();
    (resolved_in, out_types)
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum RegStructState {
    Unknown,
    Exact(String),
    Hinted(String),
}

fn meet_struct_state(a: &RegStructState, b: &RegStructState) -> RegStructState {
    match (a, b) {
        (RegStructState::Exact(sa), RegStructState::Exact(sb)) if sa == sb => {
            RegStructState::Exact(sa.clone())
        }
        (
            RegStructState::Exact(sa) | RegStructState::Hinted(sa),
            RegStructState::Exact(sb) | RegStructState::Hinted(sb),
        ) if sa == sb => RegStructState::Hinted(sa.clone()),
        _ => RegStructState::Unknown,
    }
}

fn meet_opt_str(a: &Option<String>, b: &Option<String>) -> Option<String> {
    match (a, b) {
        (Some(sa), Some(sb)) if sa == sb => Some(sa.clone()),
        _ => None,
    }
}

struct StructLoweringCtx<'a> {
    struct_layouts: &'a FnvHashMap<String, StructLayout>,
    struct_ctors: &'a fnv::FnvHashSet<String>,
    func_return_structs: &'a FnvHashMap<String, String>,
    module_global_structs: &'a FnvHashMap<String, String>,
    main_defined_struct_pcs: &'a FnvHashMap<String, usize>,
    is_main: bool,
}

impl<'a> StructLoweringCtx<'a> {
    fn empty(empty_layouts: &'a FnvHashMap<String, StructLayout>, empty_set: &'a fnv::FnvHashSet<String>, empty_map: &'a FnvHashMap<String, String>, empty_pcs: &'a FnvHashMap<String, usize>) -> Self {
        Self {
            struct_layouts: empty_layouts,
            struct_ctors: empty_set,
            func_return_structs: empty_map,
            module_global_structs: empty_map,
            main_defined_struct_pcs: empty_pcs,
            is_main: false,
        }
    }

    fn struct_is_defined_at(&self, name: &str, pc: usize) -> bool {
        if !self.struct_layouts.contains_key(name) {
            return false;
        }
        if self.is_main {
            self.main_defined_struct_pcs
                .get(name)
                .is_some_and(|&def_pc| def_pc < pc)
        } else {
            true
        }
    }
}

struct StructFlowResult {
    in_structs: Vec<Vec<RegStructState>>,
    in_const_strs: Vec<Vec<Option<String>>>,
    in_ctors: Vec<Vec<Option<String>>>,
    defined_global_structs: FnvHashMap<String, String>,
}

fn aot_analyze_structs(
    func: &Function,
    num_regs: usize,
    captured_locals: &fnv::FnvHashSet<usize>,
    in_types: &[Vec<EirType>],
    child_syms: &[(usize, String)],
    global_funcs: &FnvHashMap<String, String>,
    func_symbols: &FnvHashMap<usize, String>,
    ctx: &StructLoweringCtx<'_>,
) -> StructFlowResult {
    let code = &func.chunk.code;
    let n = code.len();
    if n == 0 {
        return StructFlowResult {
            in_structs: Vec::new(),
            in_const_strs: Vec::new(),
            in_ctors: Vec::new(),
            defined_global_structs: FnvHashMap::default(),
        };
    }

    let mut init_structs = vec![RegStructState::Unknown; num_regs];
    for r in 0..func.arity.min(num_regs) {
        if let Some(Some(pty)) = func.param_types.get(r) {
            if ctx.struct_layouts.contains_key(pty) && !captured_locals.contains(&r) {
                init_structs[r] = RegStructState::Hinted(pty.clone());
            }
        }
    }

    let mut in_structs: Vec<Option<Vec<RegStructState>>> = vec![None; n];
    let mut in_const_strs: Vec<Option<Vec<Option<String>>>> = vec![None; n];
    let mut in_ctors: Vec<Option<Vec<Option<String>>>> = vec![None; n];
    let mut in_fn_syms: Vec<Option<Vec<Option<String>>>> = vec![None; n];

    in_structs[0] = Some(init_structs);
    in_const_strs[0] = Some(vec![None; num_regs]);
    in_ctors[0] = Some(vec![None; num_regs]);
    in_fn_syms[0] = Some(vec![None; num_regs]);

    let mut local_globals = global_funcs.clone();
    if let Some(ref self_name) = func.name {
        if let Some(sym) = local_globals.get(self_name).cloned() {
            local_globals.insert(self_name.clone(), sym);
        }
    }
    let mut defined_global_structs: FnvHashMap<String, String> = FnvHashMap::default();
    let mut tainted_local_globals: fnv::FnvHashSet<String> = fnv::FnvHashSet::default();
    for inst in code {
        if inst.op == OpCode::SetGlobal {
            if let Some(gname) = func.chunk.constants.get(inst.operand as usize).and_then(|v| v.as_str()) {
                tainted_local_globals.insert(gname.to_string());
            }
        }
    }

    let mut worklist = vec![0usize];
    let mut in_worklist = vec![false; n];
    in_worklist[0] = true;

    while let Some(pc) = worklist.pop() {
        in_worklist[pc] = false;
        let inst = &code[pc];
        let Some(cur_s) = in_structs[pc].clone() else {
            continue;
        };
        let cur_str = in_const_strs[pc].clone().unwrap_or_else(|| vec![None; num_regs]);
        let cur_ctor = in_ctors[pc].clone().unwrap_or_else(|| vec![None; num_regs]);
        let cur_fn = in_fn_syms[pc].clone().unwrap_or_else(|| vec![None; num_regs]);

        let mut out_s = cur_s.clone();
        let mut out_str = cur_str.clone();
        let mut out_ctor = cur_ctor.clone();
        let mut out_fn = cur_fn.clone();

        let ra = inst.ra as usize;
        let rb = inst.rb as usize;
        let operand = inst.operand as usize;

        match inst.op {
            OpCode::LoadConst => {
                if ra < num_regs {
                    out_s[ra] = RegStructState::Unknown;
                    out_ctor[ra] = None;
                    if let Some(&val) = func.chunk.constants.get(operand) {
                        if let Some((fn_key, _)) = extract_function_info(val) {
                            out_fn[ra] = func_symbols.get(&fn_key).cloned();
                            out_str[ra] = None;
                        } else if let Some(s) = val.as_str() {
                            out_str[ra] = Some(s.to_string());
                            out_fn[ra] = None;
                        } else {
                            out_str[ra] = None;
                            out_fn[ra] = None;
                        }
                    } else {
                        out_str[ra] = None;
                        out_fn[ra] = None;
                    }
                }
            }
            OpCode::Closure => {
                if ra < num_regs {
                    out_s[ra] = RegStructState::Unknown;
                    out_str[ra] = None;
                    out_ctor[ra] = None;
                    out_fn[ra] = child_syms
                        .iter()
                        .find(|(cidx, _)| *cidx == operand)
                        .and_then(|(_, sym)| {
                            let has_upvals = func
                                .chunk
                                .constants
                                .get(operand)
                                .and_then(|v| extract_function(*v))
                                .is_some_and(|cf| !cf.upvalues.is_empty());
                            (!has_upvals).then(|| sym.clone())
                        });
                }
            }
            OpCode::Move => {
                if ra < num_regs && rb < num_regs {
                    out_s[ra] = cur_s[rb].clone();
                    out_str[ra] = cur_str[rb].clone();
                    out_ctor[ra] = cur_ctor[rb].clone();
                    out_fn[ra] = cur_fn[rb].clone();
                }
            }
            OpCode::GetGlobal => {
                if ra < num_regs {
                    out_str[ra] = None;
                    let gname = func
                        .chunk
                        .constants
                        .get(operand)
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    if let Some(sym) = local_globals.get(gname).filter(|_| !tainted_local_globals.contains(gname)) {
                        out_fn[ra] = Some(sym.clone());
                        out_ctor[ra] = None;
                        out_s[ra] = RegStructState::Unknown;
                    } else if ctx.struct_ctors.contains(gname) {
                        out_ctor[ra] = Some(gname.to_string());
                        out_fn[ra] = None;
                        out_s[ra] = RegStructState::Unknown;
                    } else if let Some(gs) = ctx.module_global_structs.get(gname) {
                        out_s[ra] = RegStructState::Hinted(gs.clone());
                        out_ctor[ra] = None;
                        out_fn[ra] = None;
                    } else if let Some(gs) = defined_global_structs.get(gname) {
                        out_s[ra] = RegStructState::Hinted(gs.clone());
                        out_ctor[ra] = None;
                        out_fn[ra] = None;
                    } else {
                        out_s[ra] = RegStructState::Unknown;
                        out_ctor[ra] = None;
                        out_fn[ra] = None;
                    }
                }
            }
            OpCode::DefineGlobal | OpCode::SetGlobal => {
                if let Some(gname) = func.chunk.constants.get(operand).and_then(|v| v.as_str()) {
                    if ctx.is_main && inst.op == OpCode::DefineGlobal && ra < num_regs {
                        match &cur_s[ra] {
                            RegStructState::Exact(s) | RegStructState::Hinted(s) => {
                                defined_global_structs.insert(gname.to_string(), s.clone());
                            }
                            RegStructState::Unknown => {}
                        }
                    }
                }
            }
            OpCode::MakeObject => {
                if ra < num_regs {
                    out_str[ra] = None;
                    out_ctor[ra] = None;
                    out_fn[ra] = None;
                    let exact_name = func
                        .chunk
                        .struct_inst_hints
                        .get(&pc)
                        .filter(|s_name| {
                            ctx.struct_is_defined_at(s_name, pc)
                                && ctx.struct_layouts.get(*s_name).is_some_and(|layout| {
                                    (0..operand).all(|i| {
                                        cur_str
                                            .get(rb + i * 2)
                                            .and_then(|k| k.as_ref())
                                            .is_some_and(|k| layout.field_offsets.contains_key(k))
                                    })
                                })
                        })
                        .cloned();
                    out_s[ra] = exact_name.map_or(RegStructState::Unknown, RegStructState::Exact);
                }
            }
            OpCode::Call => {
                if ra < num_regs {
                    out_str[ra] = None;
                    out_ctor[ra] = None;
                    out_fn[ra] = None;
                    if let Some(s_name) = cur_ctor.get(rb).and_then(|c| c.as_ref()) {
                        if ctx.struct_is_defined_at(s_name, pc) {
                            let arg0_safe = operand == 0
                                || operand >= 2
                                || (operand == 1
                                    && (matches!(
                                        in_types.get(pc).and_then(|v| v.get(rb + 1)).copied(),
                                        Some(EirType::I64 | EirType::F64 | EirType::Bool)
                                    ) || cur_str.get(rb + 1).and_then(|s| s.as_ref()).is_some()));
                            out_s[ra] = if arg0_safe {
                                RegStructState::Exact(s_name.clone())
                            } else {
                                RegStructState::Hinted(s_name.clone())
                            };
                        } else {
                            out_s[ra] = RegStructState::Unknown;
                        }
                    } else if let Some(fn_sym) = cur_fn.get(rb).and_then(|f| f.as_ref()) {
                        if let Some(ret_struct) = ctx.func_return_structs.get(fn_sym) {
                            out_s[ra] = RegStructState::Hinted(ret_struct.clone());
                        } else {
                            out_s[ra] = RegStructState::Unknown;
                        }
                    } else {
                        out_s[ra] = RegStructState::Unknown;
                    }
                }
            }
            OpCode::GetProperty => {
                if ra < num_regs {
                    out_str[ra] = None;
                    out_ctor[ra] = None;
                    out_fn[ra] = None;
                    let key = func
                        .chunk
                        .constants
                        .get(operand)
                        .and_then(|v| v.as_str());
                    let parent_struct = match cur_s.get(rb) {
                        Some(RegStructState::Exact(s) | RegStructState::Hinted(s)) => Some(s.as_str()),
                        _ => func.chunk.struct_reg_hints.get(&pc).map(|s| s.as_str()),
                    };
                    out_s[ra] = if let (Some(s_name), Some(k)) = (parent_struct, key) {
                        ctx.struct_layouts
                            .get(s_name)
                            .and_then(|layout| layout.field_types.get(k))
                            .filter(|ft| ctx.struct_layouts.contains_key(*ft))
                            .map_or(RegStructState::Unknown, |ft| RegStructState::Hinted(ft.clone()))
                    } else {
                        RegStructState::Unknown
                    };
                }
            }
            OpCode::Jump
            | OpCode::JumpIfFalse
            | OpCode::Loop
            | OpCode::Return
            | OpCode::SetProperty
            | OpCode::SetIndex
            | OpCode::SetUpvalue
            | OpCode::DefineStruct
            | OpCode::CloseUpvalue
            | OpCode::Throw
            | OpCode::RawFree
            | OpCode::RawStore
            | OpCode::RawMemCopy => {}
            _ => {
                if ra < num_regs {
                    out_s[ra] = RegStructState::Unknown;
                    out_str[ra] = None;
                    out_ctor[ra] = None;
                    out_fn[ra] = None;
                }
            }
        }

        for &cap_reg in captured_locals {
            if cap_reg < num_regs {
                out_s[cap_reg] = RegStructState::Unknown;
                out_str[cap_reg] = None;
                out_ctor[cap_reg] = None;
                out_fn[cap_reg] = None;
            }
        }

        let mut successors = Vec::new();
        match inst.op {
            OpCode::Jump => {
                let target = pc + 1 + inst.operand as usize;
                if target < n {
                    successors.push(target);
                }
            }
            OpCode::JumpIfFalse => {
                if pc + 1 < n {
                    successors.push(pc + 1);
                }
                let target = pc + 1 + inst.operand as usize;
                if target < n {
                    successors.push(target);
                }
            }
            OpCode::Loop => {
                let opnd = inst.operand as usize;
                let target = if pc + 1 >= opnd { pc + 1 - opnd } else { 0 };
                if target < n {
                    successors.push(target);
                }
            }
            OpCode::Return | OpCode::Throw => {}
            _ => {
                if pc + 1 < n {
                    successors.push(pc + 1);
                }
            }
        }

        let mut propagate = |target: usize,
                             st: &[RegStructState],
                             cs: &[Option<String>],
                             ct: &[Option<String>],
                             fs: &[Option<String>]| {
            let mut changed = false;
            match (&mut in_structs[target], &mut in_const_strs[target], &mut in_ctors[target], &mut in_fn_syms[target]) {
                (None, _, _, _) => {
                    in_structs[target] = Some(st.to_vec());
                    in_const_strs[target] = Some(cs.to_vec());
                    in_ctors[target] = Some(ct.to_vec());
                    in_fn_syms[target] = Some(fs.to_vec());
                    changed = true;
                }
                (Some(ex_s), Some(ex_cs), Some(ex_ct), Some(ex_fs)) => {
                    for r in 0..num_regs {
                        let ms = meet_struct_state(&ex_s[r], &st[r]);
                        if ms != ex_s[r] {
                            ex_s[r] = ms;
                            changed = true;
                        }
                        let mcs = meet_opt_str(&ex_cs[r], &cs[r]);
                        if mcs != ex_cs[r] {
                            ex_cs[r] = mcs;
                            changed = true;
                        }
                        let mct = meet_opt_str(&ex_ct[r], &ct[r]);
                        if mct != ex_ct[r] {
                            ex_ct[r] = mct;
                            changed = true;
                        }
                        let mfs = meet_opt_str(&ex_fs[r], &fs[r]);
                        if mfs != ex_fs[r] {
                            ex_fs[r] = mfs;
                            changed = true;
                        }
                    }
                }
                _ => {}
            }
            if changed && !in_worklist[target] {
                worklist.push(target);
                in_worklist[target] = true;
            }
        };

        for succ in successors {
            propagate(succ, &out_s, &out_str, &out_ctor, &out_fn);
        }

        for h in &func.chunk.handlers {
            if pc >= h.try_start && pc < h.try_end && h.catch_ip < n {
                let mut cs_catch = out_s.clone();
                let mut str_catch = out_str.clone();
                let mut ct_catch = out_ctor.clone();
                let mut fs_catch = out_fn.clone();
                if (h.err_reg as usize) < num_regs {
                    cs_catch[h.err_reg as usize] = RegStructState::Unknown;
                    str_catch[h.err_reg as usize] = None;
                    ct_catch[h.err_reg as usize] = None;
                    fs_catch[h.err_reg as usize] = None;
                }
                propagate(h.catch_ip, &cs_catch, &str_catch, &ct_catch, &fs_catch);
            }
        }
    }

    StructFlowResult {
        in_structs: in_structs
            .into_iter()
            .map(|opt| opt.unwrap_or_else(|| vec![RegStructState::Unknown; num_regs]))
            .collect(),
        in_const_strs: in_const_strs
            .into_iter()
            .map(|opt| opt.unwrap_or_else(|| vec![None; num_regs]))
            .collect(),
        in_ctors: in_ctors
            .into_iter()
            .map(|opt| opt.unwrap_or_else(|| vec![None; num_regs]))
            .collect(),
        defined_global_structs,
    }
}

fn inst_reads_reg(inst: &Instruction, reg: usize) -> bool {
    let ra = inst.ra as usize;
    let rb = inst.rb as usize;
    let rc = inst.rc as usize;
    let opnd = inst.operand as usize;
    match inst.op {
        OpCode::LoadConst
        | OpCode::LoadNull
        | OpCode::LoadBool
        | OpCode::RawDebugOp
        | OpCode::GetGlobal
        | OpCode::GetUpvalue
        | OpCode::Closure
        | OpCode::DefineStruct
        | OpCode::CloseUpvalue
        | OpCode::StackAlloc
        | OpCode::Jump
        | OpCode::Loop => false,
        OpCode::Move
        | OpCode::Negate
        | OpCode::Not
        | OpCode::BitNot
        | OpCode::TypeOf
        | OpCode::ToIter
        | OpCode::ArrayLen
        | OpCode::RawAlloc
        | OpCode::GetProperty => rb == reg,
        OpCode::RawRealloc | OpCode::RawStrOp | OpCode::RawArenaOp | OpCode::RawFixedBufOp => {
            ra == reg || rb == reg || rc == reg
        }
        OpCode::JumpIfFalse
        | OpCode::DefineGlobal
        | OpCode::SetGlobal
        | OpCode::SetUpvalue
        | OpCode::Await
        | OpCode::Throw
        | OpCode::RawFree
        | OpCode::Return => ra == reg,
        OpCode::Add
        | OpCode::Sub
        | OpCode::Mul
        | OpCode::Div
        | OpCode::Mod
        | OpCode::BitAnd
        | OpCode::BitOr
        | OpCode::BitXor
        | OpCode::ShiftLeft
        | OpCode::ShiftRight
        | OpCode::Equal
        | OpCode::Greater
        | OpCode::Less
        | OpCode::RawLoad
        | OpCode::RawPtrAdd
        | OpCode::GetIndex => rb == reg || rc == reg,
        OpCode::SetProperty => ra == reg || rb == reg,
        OpCode::SetIndex | OpCode::RawStore | OpCode::RawMemCopy => ra == reg || rb == reg || rc == reg,
        OpCode::Call => reg >= rb && reg <= rb + opnd,
        OpCode::MakeArray => reg >= rb && reg < rb + opnd,
        OpCode::MakeObject => reg >= rb && reg < rb + 2 * opnd,
    }
}

fn inst_writes_reg_unconditionally(inst: &Instruction, reg: usize) -> bool {
    match inst.op {
        OpCode::Jump
        | OpCode::JumpIfFalse
        | OpCode::Loop
        | OpCode::Return
        | OpCode::DefineGlobal
        | OpCode::SetGlobal
        | OpCode::SetProperty
        | OpCode::SetIndex
        | OpCode::SetUpvalue
        | OpCode::DefineStruct
        | OpCode::CloseUpvalue
        | OpCode::Throw
        | OpCode::RawFree
        | OpCode::RawStore
        | OpCode::RawMemCopy => false,
        _ => inst.ra as usize == reg,
    }
}

fn collect_dead_make_object_key_loads(
    func: &Function,
    lowered_make_objs: &fnv::FnvHashSet<usize>,
    captured_locals: &fnv::FnvHashSet<usize>,
) -> fnv::FnvHashSet<usize> {
    let mut dead_pcs = fnv::FnvHashSet::default();
    if lowered_make_objs.is_empty() {
        return dead_pcs;
    }
    let code = &func.chunk.code;
    let n = code.len();
    let mut branch_targets = fnv::FnvHashSet::default();
    for (pc, inst) in code.iter().enumerate() {
        match inst.op {
            OpCode::Jump | OpCode::JumpIfFalse => {
                branch_targets.insert(pc + 1 + inst.operand as usize);
            }
            OpCode::Loop => {
                let opnd = inst.operand as usize;
                branch_targets.insert((pc + 1).saturating_sub(opnd));
            }
            _ => {}
        }
    }
    for h in &func.chunk.handlers {
        branch_targets.insert(h.catch_ip);
        if let Some(fip) = h.finally_ip {
            branch_targets.insert(fip);
        }
    }

    for &mo_pc in lowered_make_objs {
        let mo = &code[mo_pc];
        let rb = mo.rb as usize;
        let pairs = mo.operand as usize;
        for i in 0..pairs {
            let key_reg = rb + i * 2;
            if captured_locals.contains(&key_reg)
                || func.chunk.handlers.iter().any(|h| h.err_reg as usize == key_reg)
            {
                continue;
            }
            // Find the most recent LoadConst writing `key_reg` within straight-line reach or before `mo_pc`
            let mut candidate_pc = None;
            let mut scan = mo_pc;
            while scan > 0 {
                scan -= 1;
                let s_inst = &code[scan];
                if s_inst.op == OpCode::LoadConst && s_inst.ra as usize == key_reg {
                    if func.chunk.constants.get(s_inst.operand as usize).and_then(|v| v.as_str()).is_some() {
                        candidate_pc = Some(scan);
                    }
                    break;
                }
                if inst_reads_reg(s_inst, key_reg) || inst_writes_reg_unconditionally(s_inst, key_reg) {
                    break;
                }
            }
            let Some(k_pc) = candidate_pc else {
                continue;
            };
            if branch_targets.contains(&k_pc) {
                continue;
            }
            // Verify forward CFG from k_pc + 1 only consumes `key_reg` as a key slot of `mo_pc`
            let mut visited = fnv::FnvHashSet::default();
            let mut stack = vec![k_pc + 1];
            let mut safe = true;
            while let Some(pc) = stack.pop() {
                if pc >= n {
                    safe = false;
                    break;
                }
                if !visited.insert(pc) {
                    continue;
                }
                if pc == mo_pc {
                    continue;
                }
                let p_inst = &code[pc];
                if inst_reads_reg(p_inst, key_reg) {
                    safe = false;
                    break;
                }
                if matches!(p_inst.op, OpCode::Return | OpCode::Throw) {
                    safe = false;
                    break;
                }
                if inst_writes_reg_unconditionally(p_inst, key_reg) {
                    continue;
                }
                match p_inst.op {
                    OpCode::Jump => {
                        stack.push(pc + 1 + p_inst.operand as usize);
                    }
                    OpCode::JumpIfFalse => {
                        stack.push(pc + 1);
                        stack.push(pc + 1 + p_inst.operand as usize);
                    }
                    OpCode::Loop => {
                        let target = (pc + 1).saturating_sub(p_inst.operand as usize);
                        if target <= k_pc {
                            safe = false;
                            break;
                        }
                        stack.push(target);
                    }
                    _ => stack.push(pc + 1),
                }
                for h in &func.chunk.handlers {
                    if pc >= h.try_start && pc < h.try_end {
                        safe = false;
                        break;
                    }
                }
                if !safe {
                    break;
                }
            }
            if safe {
                dead_pcs.insert(k_pc);
            }
        }
    }

    dead_pcs
}

struct LowerEmitter {
    next_temp: usize,
    instructions: Vec<EirInst>,
}

impl LowerEmitter {
    fn alloc_temp(&mut self) -> usize {
        let r = self.next_temp;
        self.next_temp += 1;
        r
    }

    fn ensure_dynamic(&mut self, reg: usize, ty: EirType) -> usize {
        if ty == EirType::Dynamic {
            reg
        } else {
            let tmp = self.alloc_temp();
            self.instructions.push(EirInst::Box {
                dest: tmp,
                src: reg,
                from_ty: ty,
            });
            tmp
        }
    }

    fn ensure_f64(&mut self, reg: usize, ty: EirType) -> usize {
        if ty == EirType::F64 {
            reg
        } else {
            let tmp = self.alloc_temp();
            self.instructions.push(EirInst::IntToFloat {
                dest: tmp,
                src: reg,
            });
            tmp
        }
    }

    fn emit_fallthrough_boxes(&mut self, cur_out: &[EirType], next_in: &[EirType], base_regs: usize) {
        for r in 0..base_regs {
            if cur_out[r] != EirType::Dynamic && next_in[r] == EirType::Dynamic {
                self.instructions.push(EirInst::Box {
                    dest: r,
                    src: r,
                    from_ty: cur_out[r],
                });
            }
        }
    }
}

/// Lower a bytecode function into a typed E-IR function with unboxed numeric and control-flow operations.
pub fn lower_function_with_symbols(
    func: &Function,
    name_override: Option<&str>,
    child_syms: &[(usize, String)],
    global_funcs: &FnvHashMap<String, String>,
) -> EirFunction {
    let empty_syms = FnvHashMap::default();
    let empty_layouts = FnvHashMap::default();
    let empty_set = fnv::FnvHashSet::default();
    let empty_map = FnvHashMap::default();
    let empty_pcs = FnvHashMap::default();
    let ctx = StructLoweringCtx::empty(&empty_layouts, &empty_set, &empty_map, &empty_pcs);
    lower_function_with_all_symbols(func, name_override, child_syms, global_funcs, &empty_syms, &ctx)
}

fn lower_function_with_all_symbols(
    func: &Function,
    name_override: Option<&str>,
    child_syms: &[(usize, String)],
    global_funcs: &FnvHashMap<String, String>,
    func_symbols: &FnvHashMap<usize, String>,
    struct_ctx: &StructLoweringCtx<'_>,
) -> EirFunction {
    let name = name_override
        .map(|s| s.to_string())
        .or_else(|| func.name.clone())
        .unwrap_or_else(|| "er_main".to_string());

    let num_regs = calculate_max_regs(func).max(32);
    let captured_locals = collect_captured_locals(func);
    let (in_types, out_types) = aot_analyze_types(func, num_regs, &captured_locals);
    let struct_flow = aot_analyze_structs(
        func,
        num_regs,
        &captured_locals,
        &in_types,
        child_syms,
        global_funcs,
        func_symbols,
        struct_ctx,
    );

    let mut lowered_make_objs = fnv::FnvHashSet::default();
    for (pc, inst) in func.chunk.code.iter().enumerate() {
        if inst.op == OpCode::MakeObject {
            let rb = inst.rb as usize;
            let pairs = inst.operand as usize;
            if let Some(s_name) = func.chunk.struct_inst_hints.get(&pc) {
                if struct_ctx.struct_is_defined_at(s_name, pc) {
                    if let Some(layout) = struct_ctx.struct_layouts.get(s_name) {
                        let all_known = (0..pairs).all(|i| {
                            struct_flow.in_const_strs[pc]
                                .get(rb + i * 2)
                                .and_then(|k| k.as_ref())
                                .is_some_and(|k| layout.field_offsets.contains_key(k))
                        });
                        if all_known {
                            lowered_make_objs.insert(pc);
                        }
                    }
                }
            }
        }
    }
    let dead_key_loads =
        collect_dead_make_object_key_loads(func, &lowered_make_objs, &captured_locals);

    let mut emitter = LowerEmitter {
        next_temp: num_regs,
        instructions: Vec::with_capacity(func.chunk.code.len() * 2),
    };
    let mut param_types = Vec::with_capacity(func.arity);
    for _ in 0..func.arity {
        param_types.push(EirType::Dynamic);
    }

    let mut reg_fns: FnvHashMap<usize, String> = FnvHashMap::default();
    let mut local_globals = global_funcs.clone();
    if let Some(ref self_name) = func.name {
        local_globals.insert(self_name.clone(), name.clone());
    }

    let code_len = func.chunk.code.len();
    let mut bc_to_eir_start = vec![0usize; code_len];
    let mut branch_trampolines: Vec<(usize, usize, Vec<(usize, EirType)>)> = Vec::new();
    let mut raw_branch_indices: Vec<usize> = Vec::new();

    for (idx, inst) in func.chunk.code.iter().enumerate() {
        bc_to_eir_start[idx] = emitter.instructions.len();
        let ra = inst.ra as usize;
        let rb = inst.rb as usize;
        let rc = inst.rc as usize;
        let operand = inst.operand as usize;

        let cur_in = &in_types[idx];
        let cur_out = &out_types[idx];
        let cur_struct_in = &struct_flow.in_structs[idx];
        let cur_str_in = &struct_flow.in_const_strs[idx];
        let cur_ctor_in = &struct_flow.in_ctors[idx];
        let rb_ty = cur_in.get(rb).copied().unwrap_or(EirType::Dynamic);
        let rc_ty = cur_in.get(rc).copied().unwrap_or(EirType::Dynamic);
        let is_captured_dest = captured_locals.contains(&ra);
        let scalar_dest = |emitter: &mut LowerEmitter, ty: EirType| {
            if is_captured_dest && ty != EirType::Dynamic {
                emitter.alloc_temp()
            } else {
                ra
            }
        };

        let mut is_branch_or_term = false;

        match inst.op {
            OpCode::LoadConst => {
                if dead_key_loads.contains(&idx) {
                    reg_fns.remove(&ra);
                } else if let Some(&val) = func.chunk.constants.get(operand) {
                    if let Some((fn_key, _)) = extract_function_info(val) {
                        if let Some(sym) = func_symbols.get(&fn_key) {
                            reg_fns.insert(ra, sym.clone());
                            emitter.instructions.push(EirInst::ConstFuncPtr { dest: ra, symbol: sym.clone() });
                        } else {
                            reg_fns.remove(&ra);
                            emitter.instructions.push(EirInst::ConstNull { dest: ra });
                        }
                    } else {
                        reg_fns.remove(&ra);
                        if val.is_number() {
                            let n = val.as_number();
                            if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                                let d = scalar_dest(&mut emitter, EirType::I64);
                                emitter.instructions.push(EirInst::ConstI64 { dest: d, val: n as i64 });
                                if d != ra {
                                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: EirType::I64 });
                                }
                            } else {
                                let d = scalar_dest(&mut emitter, EirType::F64);
                                emitter.instructions.push(EirInst::ConstF64 { dest: d, val: n });
                                if d != ra {
                                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: EirType::F64 });
                                }
                            }
                        } else if val.is_boolean() {
                            let d = scalar_dest(&mut emitter, EirType::Bool);
                            emitter.instructions.push(EirInst::ConstBool { dest: d, val: val.as_boolean() });
                            if d != ra {
                                emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: EirType::Bool });
                            }
                        } else if let Some(s) = val.as_str() {
                            emitter.instructions.push(EirInst::ConstString { dest: ra, val: s.to_string() });
                        } else {
                            emitter.instructions.push(EirInst::ConstNull { dest: ra });
                        }
                    }
                } else {
                    reg_fns.remove(&ra);
                }
            }
            OpCode::LoadNull => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::ConstNull { dest: ra });
            }
            OpCode::LoadBool => {
                reg_fns.remove(&ra);
                let d = scalar_dest(&mut emitter, EirType::Bool);
                emitter.instructions.push(EirInst::ConstBool { dest: d, val: rb != 0 || operand != 0 });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: EirType::Bool });
                }
            }
            OpCode::Move => {
                if let Some(sym) = reg_fns.get(&rb).cloned() {
                    reg_fns.insert(ra, sym);
                } else {
                    reg_fns.remove(&ra);
                }
                if is_captured_dest && rb_ty != EirType::Dynamic {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: rb, from_ty: rb_ty });
                } else {
                    emitter.instructions.push(EirInst::Move { dest: ra, src: rb, ty: rb_ty });
                }
            }
            OpCode::Negate => {
                let unary_ty = match rb_ty {
                    EirType::I64 | EirType::F64 => rb_ty,
                    _ => EirType::Dynamic,
                };
                let src_reg = if unary_ty == EirType::Dynamic {
                    emitter.ensure_dynamic(rb, rb_ty)
                } else {
                    rb
                };
                let d = scalar_dest(&mut emitter, unary_ty);
                emitter.instructions.push(EirInst::Unary {
                    dest: d,
                    op: EirUnaryOp::Neg,
                    ty: unary_ty,
                    src: src_reg,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: unary_ty });
                }
            }
            OpCode::BitNot => {
                let unary_ty = if rb_ty == EirType::I64 {
                    EirType::I64
                } else {
                    EirType::Dynamic
                };
                let src_reg = if unary_ty == EirType::Dynamic {
                    emitter.ensure_dynamic(rb, rb_ty)
                } else {
                    rb
                };
                let d = scalar_dest(&mut emitter, unary_ty);
                emitter.instructions.push(EirInst::Unary {
                    dest: d,
                    op: EirUnaryOp::BitNot,
                    ty: unary_ty,
                    src: src_reg,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: unary_ty });
                }
            }
            OpCode::TypeOf => {
                let boxed_src = emitter.ensure_dynamic(rb, rb_ty);
                emitter.instructions.push(EirInst::TypeOf {
                    dest: ra,
                    src: boxed_src,
                });
            }
            OpCode::ToIter => {
                let boxed_src = emitter.ensure_dynamic(rb, rb_ty);
                emitter.instructions.push(EirInst::ToIter {
                    dest: ra,
                    src: boxed_src,
                });
            }
            OpCode::ArrayLen => {
                let boxed_src = emitter.ensure_dynamic(rb, rb_ty);
                emitter.instructions.push(EirInst::ArrayLen {
                    dest: ra,
                    src: boxed_src,
                });
            }
            OpCode::Not => {
                let d = if is_captured_dest { emitter.alloc_temp() } else { ra };
                emitter.instructions.push(EirInst::Unary {
                    dest: d,
                    op: EirUnaryOp::Not,
                    ty: rb_ty,
                    src: rb,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: EirType::Bool });
                }
            }
            OpCode::Add | OpCode::Sub | OpCode::Mul => {
                let op = match inst.op {
                    OpCode::Add => EirBinaryOp::Add,
                    OpCode::Sub => EirBinaryOp::Sub,
                    _ => EirBinaryOp::Mul,
                };
                let (bin_ty, l_reg, r_reg) = if (rb_ty == EirType::I64 && rc_ty == EirType::I64)
                    || (inst.op == OpCode::Sub && rb_ty == EirType::Ptr && rc_ty == EirType::Ptr)
                {
                    (EirType::I64, rb, rc)
                } else if is_numeric_scalar(rb_ty) && is_numeric_scalar(rc_ty) {
                    let l = emitter.ensure_f64(rb, rb_ty);
                    let r = emitter.ensure_f64(rc, rc_ty);
                    (EirType::F64, l, r)
                } else {
                    let l = emitter.ensure_dynamic(rb, rb_ty);
                    let r = emitter.ensure_dynamic(rc, rc_ty);
                    (EirType::Dynamic, l, r)
                };
                let d = scalar_dest(&mut emitter, bin_ty);
                emitter.instructions.push(EirInst::Binary {
                    dest: d,
                    op,
                    ty: bin_ty,
                    left: l_reg,
                    right: r_reg,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: bin_ty });
                }
            }
            OpCode::Div => {
                let (bin_ty, l_reg, r_reg) = if is_numeric_scalar(rb_ty) && is_numeric_scalar(rc_ty) {
                    let l = emitter.ensure_f64(rb, rb_ty);
                    let r = emitter.ensure_f64(rc, rc_ty);
                    (EirType::F64, l, r)
                } else {
                    let l = emitter.ensure_dynamic(rb, rb_ty);
                    let r = emitter.ensure_dynamic(rc, rc_ty);
                    (EirType::Dynamic, l, r)
                };
                let d = scalar_dest(&mut emitter, bin_ty);
                emitter.instructions.push(EirInst::Binary {
                    dest: d,
                    op: EirBinaryOp::Div,
                    ty: bin_ty,
                    left: l_reg,
                    right: r_reg,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: bin_ty });
                }
            }
            OpCode::Mod
            | OpCode::BitAnd
            | OpCode::BitOr
            | OpCode::BitXor
            | OpCode::ShiftLeft
            | OpCode::ShiftRight => {
                let op = match inst.op {
                    OpCode::Mod => EirBinaryOp::Mod,
                    OpCode::BitAnd => EirBinaryOp::BitAnd,
                    OpCode::BitOr => EirBinaryOp::BitOr,
                    OpCode::BitXor => EirBinaryOp::BitXor,
                    OpCode::ShiftLeft => EirBinaryOp::Shl,
                    _ => EirBinaryOp::Shr,
                };
                let (bin_ty, l_reg, r_reg) = if rb_ty == EirType::I64 && rc_ty == EirType::I64 {
                    (EirType::I64, rb, rc)
                } else {
                    let l = emitter.ensure_dynamic(rb, rb_ty);
                    let r = emitter.ensure_dynamic(rc, rc_ty);
                    (EirType::Dynamic, l, r)
                };
                let d = scalar_dest(&mut emitter, bin_ty);
                emitter.instructions.push(EirInst::Binary {
                    dest: d,
                    op,
                    ty: bin_ty,
                    left: l_reg,
                    right: r_reg,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: bin_ty });
                }
            }
            OpCode::Equal => {
                let (cmp_ty, l_reg, r_reg) = if rb_ty == EirType::Ptr || rc_ty == EirType::Ptr {
                    (EirType::Ptr, rb, rc)
                } else if rb_ty == rc_ty && matches!(rb_ty, EirType::I64 | EirType::F64 | EirType::Bool) {
                    (rb_ty, rb, rc)
                } else if is_numeric_scalar(rb_ty) && is_numeric_scalar(rc_ty) {
                    let l = emitter.ensure_f64(rb, rb_ty);
                    let r = emitter.ensure_f64(rc, rc_ty);
                    (EirType::F64, l, r)
                } else {
                    let l = emitter.ensure_dynamic(rb, rb_ty);
                    let r = emitter.ensure_dynamic(rc, rc_ty);
                    (EirType::Dynamic, l, r)
                };
                let d = if is_captured_dest { emitter.alloc_temp() } else { ra };
                emitter.instructions.push(EirInst::Binary {
                    dest: d,
                    op: EirBinaryOp::Eq,
                    ty: cmp_ty,
                    left: l_reg,
                    right: r_reg,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: EirType::Bool });
                }
            }
            OpCode::Greater | OpCode::Less => {
                let op = if inst.op == OpCode::Greater {
                    EirBinaryOp::Gt
                } else {
                    EirBinaryOp::Lt
                };
                let (cmp_ty, l_reg, r_reg) = if (rb_ty == EirType::I64 && rc_ty == EirType::I64)
                    || (rb_ty == EirType::Ptr && rc_ty == EirType::Ptr)
                {
                    (EirType::I64, rb, rc)
                } else if is_numeric_scalar(rb_ty) && is_numeric_scalar(rc_ty) {
                    let l = emitter.ensure_f64(rb, rb_ty);
                    let r = emitter.ensure_f64(rc, rc_ty);
                    (EirType::F64, l, r)
                } else {
                    let l = emitter.ensure_dynamic(rb, rb_ty);
                    let r = emitter.ensure_dynamic(rc, rc_ty);
                    (EirType::Dynamic, l, r)
                };
                let d = if is_captured_dest { emitter.alloc_temp() } else { ra };
                emitter.instructions.push(EirInst::Binary {
                    dest: d,
                    op,
                    ty: cmp_ty,
                    left: l_reg,
                    right: r_reg,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box { dest: ra, src: d, from_ty: EirType::Bool });
                }
            }
            OpCode::DefineGlobal | OpCode::SetGlobal => {
                let gname = func
                    .chunk
                    .constants
                    .get(operand)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if inst.op == OpCode::SetGlobal {
                    local_globals.remove(&gname);
                } else if let Some(sym) = reg_fns.get(&ra) {
                    local_globals.insert(gname.clone(), sym.clone());
                } else {
                    local_globals.remove(&gname);
                }
                let src_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                let boxed_src = emitter.ensure_dynamic(ra, src_ty);
                emitter.instructions.push(EirInst::DefineGlobal { name: gname, src: boxed_src });
            }
            OpCode::GetGlobal => {
                let gname = func
                    .chunk
                    .constants
                    .get(operand)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if let Some(sym) = local_globals.get(&gname) {
                    reg_fns.insert(ra, sym.clone());
                    emitter.instructions.push(EirInst::ConstFuncPtr { dest: ra, symbol: sym.clone() });
                } else {
                    reg_fns.remove(&ra);
                    emitter.instructions.push(EirInst::GetGlobal { dest: ra, name: gname });
                }
            }
            OpCode::Call => {
                if let Some(s_name) = cur_ctor_in.get(rb).and_then(|c| c.as_ref()) {
                    if struct_ctx.struct_is_defined_at(s_name, idx) {
                        if let Some(layout) = struct_ctx.struct_layouts.get(s_name) {
                            let arg0_safe = operand == 0
                                || operand >= 2
                                || (operand == 1
                                    && (matches!(
                                        cur_in.get(rb + 1).copied(),
                                        Some(EirType::I64 | EirType::F64 | EirType::Bool)
                                    ) || cur_str_in.get(rb + 1).and_then(|s| s.as_ref()).is_some()));
                            if arg0_safe {
                                let assign_count = operand.min(layout.field_count);
                                let mut boxed_args = Vec::with_capacity(assign_count);
                                for i in 0..assign_count {
                                    let arg_reg = rb + 1 + i;
                                    let arg_ty = cur_in.get(arg_reg).copied().unwrap_or(EirType::Dynamic);
                                    boxed_args.push(emitter.ensure_dynamic(arg_reg, arg_ty));
                                }
                                emitter.instructions.push(EirInst::AllocStruct {
                                    dest: ra,
                                    name: s_name.clone(),
                                    fields: layout.field_count,
                                });
                                for (i, val_reg) in boxed_args.into_iter().enumerate() {
                                    let field_name = layout
                                        .field_names
                                        .get(i)
                                        .cloned()
                                        .unwrap_or_default();
                                    emitter.instructions.push(EirInst::StructSetField {
                                        struct_reg: ra,
                                        struct_name: s_name.clone(),
                                        field_name,
                                        offset: i,
                                        val: val_reg,
                                        trusted: true,
                                    });
                                }
                                if !is_branch_or_term && idx + 1 < code_len {
                                    emitter.emit_fallthrough_boxes(cur_out, &in_types[idx + 1], num_regs);
                                }
                                reg_fns.remove(&ra);
                                continue;
                            }
                        }
                    }
                }
                let mut args = Vec::with_capacity(operand);
                for i in 1..=operand {
                    let arg_reg = rb + i;
                    let arg_ty = cur_in.get(arg_reg).copied().unwrap_or(EirType::Dynamic);
                    args.push(emitter.ensure_dynamic(arg_reg, arg_ty));
                }
                if let Some(target_fn) = reg_fns.get(&rb) {
                    emitter.instructions.push(EirInst::Call {
                        dest: ra,
                        func_name: target_fn.clone(),
                        args,
                        ret_ty: EirType::Dynamic,
                    });
                } else {
                    let callee_ty = cur_in.get(rb).copied().unwrap_or(EirType::Dynamic);
                    let boxed_callee = emitter.ensure_dynamic(rb, callee_ty);
                    emitter.instructions.push(EirInst::CallDynamic {
                        dest: ra,
                        callee: boxed_callee,
                        args,
                    });
                }
            }
            OpCode::Closure => {
                if let Some((_, sym)) = child_syms.iter().find(|(cidx, _)| *cidx == operand) {
                    let upvalues: Vec<(bool, usize)> = if let Some(child_fn) = func.chunk.constants.get(operand).and_then(|v| extract_function(*v)) {
                        child_fn.upvalues.iter().map(|uv| (uv.is_local, uv.index as usize)).collect()
                    } else {
                        Vec::new()
                    };
                    let has_upvals = !upvalues.is_empty();
                    emitter.instructions.push(EirInst::MakeClosure {
                        dest: ra,
                        symbol: sym.clone(),
                        upvalues,
                    });
                    if has_upvals {
                        reg_fns.remove(&ra);
                    } else {
                        reg_fns.insert(ra, sym.clone());
                    }
                } else {
                    emitter.instructions.push(EirInst::ConstNull { dest: ra });
                    reg_fns.remove(&ra);
                }
            }
            OpCode::MakeObject => {
                if lowered_make_objs.contains(&idx) {
                    let s_name = func.chunk.struct_inst_hints[&idx].clone();
                    let layout = &struct_ctx.struct_layouts[&s_name];
                    let mut field_writes = Vec::with_capacity(operand);
                    for i in 0..operand {
                        let key = cur_str_in[rb + i * 2].clone().unwrap();
                        let offset = layout.field_offsets[&key];
                        let v_reg = rb + i * 2 + 1;
                        let v_ty = cur_in.get(v_reg).copied().unwrap_or(EirType::Dynamic);
                        let boxed_v = emitter.ensure_dynamic(v_reg, v_ty);
                        field_writes.push((offset, key, boxed_v));
                    }
                    emitter.instructions.push(EirInst::AllocStruct {
                        dest: ra,
                        name: s_name.clone(),
                        fields: layout.field_count,
                    });
                    for (offset, key, val_reg) in field_writes {
                        emitter.instructions.push(EirInst::StructSetField {
                            struct_reg: ra,
                            struct_name: s_name.clone(),
                            field_name: key,
                            offset,
                            val: val_reg,
                            trusted: true,
                        });
                    }
                } else {
                    for i in 0..operand {
                        let k_reg = rb + i * 2;
                        let v_reg = rb + i * 2 + 1;
                        let k_ty = cur_in.get(k_reg).copied().unwrap_or(EirType::Dynamic);
                        let v_ty = cur_in.get(v_reg).copied().unwrap_or(EirType::Dynamic);
                        if k_ty != EirType::Dynamic {
                            emitter.instructions.push(EirInst::Box { dest: k_reg, src: k_reg, from_ty: k_ty });
                        }
                        if v_ty != EirType::Dynamic {
                            emitter.instructions.push(EirInst::Box { dest: v_reg, src: v_reg, from_ty: v_ty });
                        }
                    }
                    emitter.instructions.push(EirInst::MakeObject {
                        dest: ra,
                        start_reg: rb,
                        pair_count: operand,
                    });
                }
            }
            OpCode::GetProperty => {
                let key = func
                    .chunk
                    .constants
                    .get(operand)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let boxed_obj = emitter.ensure_dynamic(rb, rb_ty);
                let struct_match = match cur_struct_in.get(rb) {
                    Some(RegStructState::Exact(s)) => Some((s.clone(), true)),
                    Some(RegStructState::Hinted(s)) => Some((s.clone(), false)),
                    _ => func
                        .chunk
                        .struct_reg_hints
                        .get(&idx)
                        .map(|s| (s.clone(), false)),
                };
                if let Some((s_name, trusted)) = struct_match {
                    if let Some(&offset) = struct_ctx
                        .struct_layouts
                        .get(&s_name)
                        .and_then(|l| l.field_offsets.get(&key))
                    {
                        emitter.instructions.push(EirInst::StructGetField {
                            dest: ra,
                            struct_reg: boxed_obj,
                            struct_name: s_name,
                            field_name: key,
                            offset,
                            trusted,
                        });
                    } else {
                        emitter.instructions.push(EirInst::GetProperty {
                            dest: ra,
                            obj: boxed_obj,
                            key,
                        });
                    }
                } else {
                    emitter.instructions.push(EirInst::GetProperty {
                        dest: ra,
                        obj: boxed_obj,
                        key,
                    });
                }
            }
            OpCode::SetProperty => {
                let key = func
                    .chunk
                    .constants
                    .get(operand)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let ra_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                let boxed_obj = emitter.ensure_dynamic(ra, ra_ty);
                let boxed_val = emitter.ensure_dynamic(rb, rb_ty);
                let struct_match = match cur_struct_in.get(ra) {
                    Some(RegStructState::Exact(s)) => Some((s.clone(), true)),
                    Some(RegStructState::Hinted(s)) => Some((s.clone(), false)),
                    _ => func
                        .chunk
                        .struct_reg_hints
                        .get(&idx)
                        .map(|s| (s.clone(), false)),
                };
                if let Some((s_name, trusted)) = struct_match {
                    if let Some(&offset) = struct_ctx
                        .struct_layouts
                        .get(&s_name)
                        .and_then(|l| l.field_offsets.get(&key))
                    {
                        emitter.instructions.push(EirInst::StructSetField {
                            struct_reg: boxed_obj,
                            struct_name: s_name,
                            field_name: key,
                            offset,
                            val: boxed_val,
                            trusted,
                        });
                    } else {
                        emitter.instructions.push(EirInst::SetProperty {
                            obj: boxed_obj,
                            key,
                            val: boxed_val,
                        });
                    }
                } else {
                    emitter.instructions.push(EirInst::SetProperty {
                        obj: boxed_obj,
                        key,
                        val: boxed_val,
                    });
                }
            }
            OpCode::MakeArray => {
                for i in 0..operand {
                    let elem_reg = rb + i;
                    let elem_ty = cur_in.get(elem_reg).copied().unwrap_or(EirType::Dynamic);
                    if elem_ty != EirType::Dynamic {
                        emitter.instructions.push(EirInst::Box { dest: elem_reg, src: elem_reg, from_ty: elem_ty });
                    }
                }
                emitter.instructions.push(EirInst::MakeArray {
                    dest: ra,
                    start_reg: rb,
                    count: operand,
                });
            }
            OpCode::GetIndex => {
                let boxed_arr = emitter.ensure_dynamic(rb, rb_ty);
                let boxed_idx = emitter.ensure_dynamic(rc, rc_ty);
                emitter.instructions.push(EirInst::ArrayGet {
                    dest: ra,
                    arr: boxed_arr,
                    index: boxed_idx,
                });
            }
            OpCode::SetIndex => {
                let ra_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                let boxed_arr = emitter.ensure_dynamic(ra, ra_ty);
                let boxed_idx = emitter.ensure_dynamic(rb, rb_ty);
                let boxed_val = emitter.ensure_dynamic(rc, rc_ty);
                emitter.instructions.push(EirInst::ArraySet {
                    arr: boxed_arr,
                    index: boxed_idx,
                    val: boxed_val,
                });
            }
            OpCode::GetUpvalue => {
                emitter.instructions.push(EirInst::GetUpvalue {
                    dest: ra,
                    upval_idx: operand,
                });
            }
            OpCode::SetUpvalue => {
                let ra_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                let boxed_src = emitter.ensure_dynamic(ra, ra_ty);
                emitter.instructions.push(EirInst::SetUpvalue {
                    src: boxed_src,
                    upval_idx: operand,
                });
            }
            OpCode::DefineStruct => {
                let s_name = func
                    .chunk
                    .constants
                    .get(operand)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let mut field_names = Vec::new();
                if let Some(&fields_val) = func.chunk.constants.get(ra) {
                    if fields_val.is_array() {
                        let ptr = fields_val.as_gc_ptr();
                        unsafe {
                            if let crate::vm::gc::GcData::Array(ref items) = (*ptr).data {
                                for &fv in items {
                                    if let Some(fname) = fv.as_str() {
                                        field_names.push(fname.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                let mut methods = Vec::new();
                if let Some(&methods_val) = func.chunk.constants.get(rb) {
                    for (m_name, fn_ptr_key, method_fn) in extract_struct_methods(methods_val) {
                        if let Some(sym) = func_symbols.get(&fn_ptr_key) {
                            methods.push((m_name, sym.clone(), method_fn.arity));
                        }
                    }
                }
                emitter.instructions.push(EirInst::DefineStruct {
                    name: s_name,
                    fields: field_names,
                    methods,
                });
            }
            OpCode::Jump => {
                is_branch_or_term = true;
                let target_bc = idx + 1 + operand;
                if target_bc < code_len {
                    emitter.emit_fallthrough_boxes(cur_out, &in_types[target_bc], num_regs);
                }
                let j_idx = emitter.instructions.len();
                emitter.instructions.push(EirInst::Jump { target: target_bc });
                raw_branch_indices.push(j_idx);
            }
            OpCode::JumpIfFalse => {
                is_branch_or_term = true;
                let cond_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                let target_bc = idx + 1 + operand;
                let br_idx = emitter.instructions.len();
                emitter.instructions.push(EirInst::BranchIfFalse {
                    cond: ra,
                    cond_ty,
                    target: target_bc,
                });
                raw_branch_indices.push(br_idx);

                if target_bc < code_len {
                    let target_in = &in_types[target_bc];
                    let fixes: Vec<(usize, EirType)> = (0..num_regs)
                        .filter(|&r| cur_out[r] != EirType::Dynamic && target_in[r] == EirType::Dynamic)
                        .map(|r| (r, cur_out[r]))
                        .collect();
                    if !fixes.is_empty() {
                        branch_trampolines.push((br_idx, target_bc, fixes));
                    }
                }
                if idx + 1 < code_len {
                    emitter.emit_fallthrough_boxes(cur_out, &in_types[idx + 1], num_regs);
                }
            }
            OpCode::Loop => {
                is_branch_or_term = true;
                let target_bc = if idx + 1 >= operand { idx + 1 - operand } else { 0 };
                if target_bc < code_len {
                    emitter.emit_fallthrough_boxes(cur_out, &in_types[target_bc], num_regs);
                }
                let j_idx = emitter.instructions.len();
                emitter.instructions.push(EirInst::Jump { target: target_bc });
                raw_branch_indices.push(j_idx);
            }
            OpCode::Return => {
                is_branch_or_term = true;
                let ra_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                if func.chunk.return_struct.is_some() && name != "main" {
                    emitter.instructions.push(EirInst::Return { val: Some((ra, EirType::Ptr)) });
                } else if name == "main" {
                    emitter.instructions.push(EirInst::Return { val: Some((ra, ra_ty)) });
                } else {
                    let ret_reg = emitter.ensure_dynamic(ra, ra_ty);
                    emitter.instructions.push(EirInst::Return { val: Some((ret_reg, EirType::Dynamic)) });
                }
            }
            OpCode::CloseUpvalue => {
                emitter.instructions.push(EirInst::CloseUpvalue { slot: operand });
            }
            OpCode::Await => {
                let ra_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                let boxed_src = emitter.ensure_dynamic(ra, ra_ty);
                emitter.instructions.push(EirInst::Await {
                    dest: ra,
                    src: boxed_src,
                });
            }
            OpCode::Throw => {
                is_branch_or_term = true;
                let ra_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                let boxed_val = emitter.ensure_dynamic(ra, ra_ty);
                emitter.instructions.push(EirInst::Throw { val: boxed_val });
            }
            OpCode::StackAlloc => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::StackAlloc {
                    dest: ra,
                    size: operand.max(1),
                    align: rb.max(1),
                });
            }
            OpCode::RawAlloc => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::RawAlloc {
                    dest: ra,
                    count: rb,
                    elem_size: operand.max(1),
                    zeroed: (rc & 1) != 0,
                });
            }
            OpCode::RawFree => {
                emitter.instructions.push(EirInst::RawFree { ptr: ra });
            }
            OpCode::RawLoad => {
                reg_fns.remove(&ra);
                let meta = func
                    .chunk
                    .raw_ops
                    .get(operand)
                    .copied()
                    .unwrap_or(crate::vm::bytecode::RawOpMeta {
                        elem_size: 8,
                        field_offset: 0,
                        kind: RawScalarKind::I64,
                        has_index: false,
                    });
                let load_ty = cur_out.get(ra).copied().unwrap_or(EirType::Dynamic);
                let d = scalar_dest(&mut emitter, load_ty);
                emitter.instructions.push(EirInst::RawLoad {
                    dest: d,
                    base: rb,
                    index: meta.has_index.then_some(rc),
                    elem_size: meta.elem_size,
                    field_offset: meta.field_offset,
                    kind: meta.kind,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box {
                        dest: ra,
                        src: d,
                        from_ty: load_ty,
                    });
                }
            }
            OpCode::RawStore => {
                let meta = func
                    .chunk
                    .raw_ops
                    .get(operand)
                    .copied()
                    .unwrap_or(crate::vm::bytecode::RawOpMeta {
                        elem_size: 8,
                        field_offset: 0,
                        kind: RawScalarKind::I64,
                        has_index: false,
                    });
                let val_reg = if matches!(meta.kind, RawScalarKind::F32 | RawScalarKind::F64) {
                    emitter.ensure_f64(rb, rb_ty)
                } else {
                    rb
                };
                emitter.instructions.push(EirInst::RawStore {
                    base: ra,
                    val: val_reg,
                    index: meta.has_index.then_some(rc),
                    elem_size: meta.elem_size,
                    field_offset: meta.field_offset,
                    kind: meta.kind,
                });
            }
            OpCode::RawPtrAdd => {
                reg_fns.remove(&ra);
                let d = scalar_dest(&mut emitter, EirType::Ptr);
                emitter.instructions.push(EirInst::PtrAdd {
                    dest: d,
                    base: rb,
                    index: rc,
                    elem_size: operand.max(1),
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box {
                        dest: ra,
                        src: d,
                        from_ty: EirType::Ptr,
                    });
                }
            }
            OpCode::RawMemCopy => {
                if operand == 1 {
                    emitter.instructions.push(EirInst::MemSet {
                        dst: ra,
                        val: rb,
                        bytes: rc,
                    });
                } else if operand == 2 {
                    emitter.instructions.push(EirInst::MemMove {
                        dst: ra,
                        src: rb,
                        bytes: rc,
                    });
                } else {
                    emitter.instructions.push(EirInst::MemCopy {
                        dst: ra,
                        src: rb,
                        bytes: rc,
                    });
                }
            }
            OpCode::RawRealloc => {
                reg_fns.remove(&ra);
                let d = scalar_dest(&mut emitter, EirType::Ptr);
                emitter.instructions.push(EirInst::RawRealloc {
                    dest: d,
                    old_ptr: rb,
                    count: rc,
                    elem_size: operand.max(1),
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box {
                        dest: ra,
                        src: d,
                        from_ty: EirType::Ptr,
                    });
                }
            }
            OpCode::RawStrOp => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::RawStrOp {
                    dest: ra,
                    arg0: rb,
                    arg1: rc,
                    subop: operand as u32,
                });
            }
            OpCode::RawArenaOp => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::RawArenaOp {
                    dest: ra,
                    arg0: rb,
                    arg1: rc,
                    operand: operand as u32,
                });
            }
            OpCode::RawFixedBufOp => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::RawFixedBufOp {
                    dest: ra,
                    arg0: rb,
                    arg1: rc,
                    operand: operand as u32,
                });
            }
            OpCode::RawDebugOp => {
                reg_fns.remove(&ra);
                let d = scalar_dest(&mut emitter, EirType::I64);
                emitter.instructions.push(EirInst::RawDebugOp {
                    dest: d,
                    subop: operand as u32,
                });
                if d != ra {
                    emitter.instructions.push(EirInst::Box {
                        dest: ra,
                        src: d,
                        from_ty: EirType::I64,
                    });
                }
            }
        }

        if !is_branch_or_term && idx + 1 < code_len {
            emitter.emit_fallthrough_boxes(cur_out, &in_types[idx + 1], num_regs);
        }

        if inst.op != OpCode::Closure
            && inst.op != OpCode::LoadConst
            && inst.op != OpCode::GetGlobal
            && inst.op != OpCode::Move
            && inst.op != OpCode::DefineGlobal
            && inst.op != OpCode::SetGlobal
        {
            reg_fns.remove(&ra);
        }
    }

    // Remap bytecode jump targets to E-IR instruction indices
    let end_len = emitter.instructions.len();
    for br_idx in raw_branch_indices {
        match &mut emitter.instructions[br_idx] {
            EirInst::Jump { target } | EirInst::BranchIfFalse { target, .. } => {
                if *target < code_len {
                    *target = bc_to_eir_start[*target];
                } else {
                    *target = end_len;
                }
            }
            _ => {}
        }
    }

    // Emit edge boxing trampolines for conditional taken branches whose register types merge to Dynamic
    for (br_idx, target_bc, fixes) in branch_trampolines {
        let tramp_start = emitter.instructions.len();
        for (r, from_ty) in fixes {
            emitter.instructions.push(EirInst::Box {
                dest: r,
                src: r,
                from_ty,
            });
        }
        let mapped_target = if target_bc < code_len {
            bc_to_eir_start[target_bc]
        } else {
            tramp_start + 1
        };
        emitter.instructions.push(EirInst::Jump { target: mapped_target });
        if let EirInst::BranchIfFalse { target, .. } = &mut emitter.instructions[br_idx] {
            *target = tramp_start;
        }
    }

    let handlers = func
        .chunk
        .handlers
        .iter()
        .map(|h| {
            let map_ip = |ip: usize| -> usize {
                if ip < code_len {
                    bc_to_eir_start[ip]
                } else {
                    end_len
                }
            };
            EirExceptionHandler {
                try_start: map_ip(h.try_start),
                try_end: map_ip(h.try_end),
                catch_ip: map_ip(h.catch_ip),
                err_reg: h.err_reg as usize,
                finally_ip: h.finally_ip.map(map_ip),
            }
        })
        .collect();

    let uses_upvalues = !func.upvalues.is_empty();

    EirFunction {
        name,
        arity: func.arity,
        param_types,
        return_type: EirType::Dynamic,
        return_struct: func.chunk.return_struct.clone(),
        reg_count: emitter.next_temp,
        uses_upvalues,
        handlers,
        instructions: emitter.instructions,
    }
}

fn extract_function_info(val: crate::vm::Value) -> Option<(usize, Function)> {
    if !val.is_function() {
        return None;
    }
    unsafe {
        let ptr = val.as_gc_ptr();
        if ptr.is_null() {
            return None;
        }
        match &(*ptr).data {
            crate::vm::gc::GcData::Function(f) => {
                let fn_ptr = (&**f) as *const Function as usize;
                Some((fn_ptr, *f.clone()))
            }
            crate::vm::gc::GcData::Closure(c) => {
                if !c.function.is_null() {
                    if let crate::vm::gc::GcData::Function(f) = &(*c.function).data {
                        let fn_ptr = (&**f) as *const Function as usize;
                        return Some((fn_ptr, *f.clone()));
                    }
                }
                None
            }
            _ => None,
        }
    }
}

fn extract_function(val: crate::vm::Value) -> Option<Function> {
    extract_function_info(val).map(|(_, f)| f)
}

fn extract_struct_field_names(fields_val: crate::vm::Value) -> Vec<String> {
    let mut field_names = Vec::new();
    if fields_val.is_array() {
        let ptr = fields_val.as_gc_ptr();
        if !ptr.is_null() {
            unsafe {
                if let crate::vm::gc::GcData::Array(ref items) = (*ptr).data {
                    for &fv in items {
                        if let Some(fname) = fv.as_str() {
                            field_names.push(fname.to_string());
                        }
                    }
                }
            }
        }
    }
    field_names
}

fn extract_struct_methods(methods_val: crate::vm::Value) -> Vec<(String, usize, Function)> {
    let mut out = Vec::new();
    if !methods_val.is_object() {
        return out;
    }
    unsafe {
        let ptr = methods_val.as_gc_ptr();
        if ptr.is_null() {
            return out;
        }
        if let crate::vm::gc::GcData::Object(ref map) = (*ptr).data {
            for (k, &v) in map {
                if let (Some(m_name), Some((fn_ptr_key, method_fn))) = (k.0.as_str(), extract_function_info(v)) {
                    out.push((m_name.to_string(), fn_ptr_key, method_fn));
                }
            }
        }
    }
    out
}

fn infer_closure_names(func: &Function) -> FnvHashMap<usize, String> {
    let mut const_to_name: FnvHashMap<usize, String> = FnvHashMap::default();
    let code = &func.chunk.code;
    for (i, inst) in code.iter().enumerate() {
        if inst.op == OpCode::Closure {
            let closure_reg = inst.ra;
            let const_idx = inst.operand as usize;
            for next_inst in code.iter().skip(i + 1) {
                if next_inst.op == OpCode::DefineGlobal && next_inst.ra == closure_reg {
                    if let Some(name_str) = func.chunk.constants.get(next_inst.operand as usize).and_then(|v| v.as_str()) {
                        const_to_name.insert(const_idx, name_str.to_string());
                    }
                    break;
                }
                let reg_consumed_in_aggregate = matches!(
                    next_inst.op,
                    OpCode::MakeObject | OpCode::MakeArray | OpCode::Call | OpCode::SetProperty | OpCode::SetIndex
                );
                if next_inst.ra == closure_reg || reg_consumed_in_aggregate {
                    break;
                }
            }
        }
    }
    const_to_name
}

/// Lower a bytecode function into a typed E-IR function.
pub fn lower_function(func: &Function, name_override: Option<&str>) -> EirFunction {
    let dummy = FnvHashMap::default();
    lower_function_with_symbols(func, name_override, &[], &dummy)
}

/// Lower a compiled program into an E-IR module ready for ahead-of-time code generation.
pub fn lower_program(main_func: &Function, module_name: &str) -> EirModule {
    let mut module = EirModule::new(module_name);
    let mut func_symbols: FnvHashMap<usize, String> = FnvHashMap::default();
    let mut used_symbols: fnv::FnvHashSet<String> = fnv::FnvHashSet::default();
    let mut global_funcs = FnvHashMap::default();
    let mut tainted_globals: fnv::FnvHashSet<String> = fnv::FnvHashSet::default();
    let mut struct_ctors: fnv::FnvHashSet<String> = fnv::FnvHashSet::default();
    let mut func_return_structs: FnvHashMap<String, String> = FnvHashMap::default();
    let mut main_defined_struct_pcs: FnvHashMap<String, usize> = FnvHashMap::default();
    used_symbols.insert("main".to_string());

    let mut fn_counter = 0usize;
    let mut scan_queue = vec![(main_func.clone(), true)];

    // Pass 1: Discover all functions (closures, constants, and struct methods) and register unique global symbols
    while let Some((f, is_root)) = scan_queue.pop() {
        let inferred_names = infer_closure_names(&f);
        let mut const_to_sym: FnvHashMap<usize, (String, usize)> = FnvHashMap::default();
        for (idx, &val) in f.chunk.constants.iter().enumerate() {
            if let Some((fn_ptr_key, mut child_fn)) = extract_function_info(val) {
                let upval_count = child_fn.upvalues.len();
                let sym = if let Some(existing) = func_symbols.get(&fn_ptr_key).cloned() {
                    existing
                } else {
                    if let Some(inferred) = inferred_names.get(&idx) {
                        if child_fn.name.is_none() {
                            child_fn.name = Some(inferred.clone());
                        }
                    }
                    let base_name = child_fn.name.as_deref().unwrap_or("");
                    let sym = if !base_name.is_empty() && !used_symbols.contains(&format!("er_fn_{}", base_name)) {
                        format!("er_fn_{}", base_name)
                    } else {
                        fn_counter += 1;
                        if base_name.is_empty() {
                            format!("er_fn_{}", fn_counter)
                        } else {
                            format!("er_fn_{}_{}", base_name, fn_counter)
                        }
                    };
                    used_symbols.insert(sym.clone());
                    func_symbols.insert(fn_ptr_key, sym.clone());
                    global_funcs.insert(sym.clone(), sym.clone());
                    if let Some(ref ret_ty) = child_fn.return_type {
                        func_return_structs.insert(sym.clone(), ret_ty.clone());
                    }
                    scan_queue.push((child_fn, false));
                    sym
                };
                const_to_sym.insert(idx, (sym, upval_count));
            }
        }
        if is_root {
            for (const_idx, gname) in &inferred_names {
                if let Some((sym, upval_count)) = const_to_sym.get(const_idx) {
                    if *upval_count == 0 && !global_funcs.contains_key(gname) {
                        global_funcs.insert(gname.clone(), sym.clone());
                    }
                }
            }
        }
        for (i, inst) in f.chunk.code.iter().enumerate() {
            if inst.op == OpCode::SetGlobal || !is_root && inst.op == OpCode::DefineGlobal {
                if let Some(gname) = f.chunk.constants.get(inst.operand as usize).and_then(|v| v.as_str()) {
                    tainted_globals.insert(gname.to_string());
                }
            } else if is_root && inst.op == OpCode::DefineGlobal {
                let is_direct_closure = i > 0
                    && f.chunk.code[i - 1].op == OpCode::Closure
                    && f.chunk.code[i - 1].ra == inst.ra;
                if !is_direct_closure {
                    if let Some(gname) = f.chunk.constants.get(inst.operand as usize).and_then(|v| v.as_str()) {
                        tainted_globals.insert(gname.to_string());
                    }
                }
            } else if inst.op == OpCode::DefineStruct {
                let s_name = f
                    .chunk
                    .constants
                    .get(inst.operand as usize)
                    .and_then(|v| v.as_str())
                    .unwrap_or("struct")
                    .to_string();
                if is_root {
                    main_defined_struct_pcs.entry(s_name.clone()).or_insert(i);
                }
                struct_ctors.insert(s_name.clone());
                let field_names = f
                    .chunk
                    .constants
                    .get(inst.ra as usize)
                    .map(|&fv| extract_struct_field_names(fv))
                    .unwrap_or_default();
                let mut field_offsets = FnvHashMap::default();
                for (f_idx, fname) in field_names.iter().enumerate() {
                    field_offsets.insert(fname.clone(), f_idx);
                }
                let mut field_types = FnvHashMap::default();
                if let Some(declared_fields) = main_func.struct_field_types.get(&s_name) {
                    for (fname, fty) in declared_fields {
                        field_types.insert(fname.clone(), fty.clone());
                    }
                }
                let field_count = field_names.len();
                module.struct_layouts.insert(
                    s_name.clone(),
                    StructLayout {
                        name: s_name.clone(),
                        field_offsets,
                        field_byte_offsets: FnvHashMap::default(),
                        field_sizes: FnvHashMap::default(),
                        field_names,
                        field_types,
                        field_count,
                        size_bytes: field_count * 8,
                        align_bytes: 8,
                        is_unmanaged: false,
                    },
                );
                if let Some(&methods_val) = f.chunk.constants.get(inst.rb as usize) {
                    for (m_name, fn_ptr_key, method_fn) in extract_struct_methods(methods_val) {
                        if !func_symbols.contains_key(&fn_ptr_key) {
                            let candidate = format!("er_fn_m_{}_{}", s_name, m_name);
                            let sym = if !used_symbols.contains(&candidate) {
                                candidate
                            } else {
                                fn_counter += 1;
                                format!("{}_{}", candidate, fn_counter)
                            };
                            used_symbols.insert(sym.clone());
                            func_symbols.insert(fn_ptr_key, sym.clone());
                            global_funcs.insert(sym.clone(), sym);
                            scan_queue.push((method_fn, false));
                        }
                    }
                }
            }
        }
    }
    for bad in &tainted_globals {
        global_funcs.remove(bad);
        struct_ctors.remove(bad);
    }
    func_return_structs.retain(|_, ret_ty| module.struct_layouts.contains_key(ret_ty));

    for (s_name, fields) in &main_func.struct_field_types {
        if !module.struct_layouts.contains_key(s_name) {
            let mut field_offsets = FnvHashMap::default();
            let mut field_names = Vec::with_capacity(fields.len());
            let mut field_types = FnvHashMap::default();
            for (idx, (fname, fty)) in fields.iter().enumerate() {
                field_offsets.insert(fname.clone(), idx);
                field_names.push(fname.clone());
                field_types.insert(fname.clone(), fty.clone());
            }
            module.struct_layouts.insert(
                s_name.clone(),
                StructLayout {
                    name: s_name.clone(),
                    field_offsets,
                    field_byte_offsets: FnvHashMap::default(),
                    field_sizes: FnvHashMap::default(),
                    field_names,
                    field_types,
                    field_count: fields.len(),
                    size_bytes: 0,
                    align_bytes: 1,
                    is_unmanaged: true,
                },
            );
        }
    }
    // Compute exact packed ABI byte offsets, sizes, alignments, and unmanaged eligibility
    let mut layout_inputs = std::collections::HashMap::new();
    for (s_name, sl) in &module.struct_layouts {
        let fields = sl
            .field_names
            .iter()
            .map(|fname| {
                let fty_str = sl.field_types.get(fname).map(|s| s.as_str()).unwrap_or("any");
                (fname.clone(), crate::frontend::ast::TypeNode::from_type_str(fty_str))
            })
            .collect();
        layout_inputs.insert(
            s_name.clone(),
            crate::frontend::layout::StructLayoutInput {
                composed: Vec::new(),
                fields,
            },
        );
    }
    for (s_name, sl) in module.struct_layouts.iter_mut() {
        let mut visiting = std::collections::HashSet::new();
        if let Ok(byte_layout) = crate::frontend::layout::compute_struct_layout(s_name, &layout_inputs, &mut visiting) {
            sl.size_bytes = byte_layout.size_bytes;
            sl.align_bytes = byte_layout.align_bytes;
            sl.is_unmanaged = byte_layout.is_unmanaged;
            for fl in byte_layout.fields {
                sl.field_byte_offsets.insert(fl.name.clone(), fl.offset);
                sl.field_sizes.insert(fl.name, fl.size);
            }
        }
    }

    let empty_global_structs = FnvHashMap::default();
    let main_num_regs = calculate_max_regs(main_func).max(32);
    let main_captured = collect_captured_locals(main_func);
    let (main_in_types, _) = aot_analyze_types(main_func, main_num_regs, &main_captured);
    let main_child_syms: Vec<(usize, String)> = main_func
        .chunk
        .constants
        .iter()
        .enumerate()
        .filter_map(|(cidx, &val)| {
            extract_function_info(val)
                .and_then(|(k, _)| func_symbols.get(&k).cloned().map(|s| (cidx, s)))
        })
        .collect();
    let pre_ctx = StructLoweringCtx {
        struct_layouts: &module.struct_layouts,
        struct_ctors: &struct_ctors,
        func_return_structs: &func_return_structs,
        module_global_structs: &empty_global_structs,
        main_defined_struct_pcs: &main_defined_struct_pcs,
        is_main: true,
    };
    let main_struct_flow = aot_analyze_structs(
        main_func,
        main_num_regs,
        &main_captured,
        &main_in_types,
        &main_child_syms,
        &global_funcs,
        &func_symbols,
        &pre_ctx,
    );
    let module_global_structs = main_struct_flow.defined_global_structs;

    // Pass 2: Lower each function with global and struct method symbols
    let mut lowered = Vec::new();
    let mut pending = vec![(main_func.clone(), "main".to_string())];
    let mut visited_funcs: fnv::FnvHashSet<usize> = fnv::FnvHashSet::default();

    while let Some((func, name)) = pending.pop() {
        let mut child_syms = Vec::new();
        for (const_idx, &val) in func.chunk.constants.iter().enumerate() {
            if let Some((fn_ptr_key, child_fn)) = extract_function_info(val) {
                let sym = func_symbols.get(&fn_ptr_key).cloned().unwrap_or_else(|| {
                    fn_counter += 1;
                    format!("er_fn_{}", fn_counter)
                });
                child_syms.push((const_idx, sym.clone()));
                if visited_funcs.insert(fn_ptr_key) {
                    pending.push((child_fn, sym));
                }
            }
        }
        for inst in &func.chunk.code {
            if inst.op == OpCode::DefineStruct {
                if let Some(&methods_val) = func.chunk.constants.get(inst.rb as usize) {
                    for (_, fn_ptr_key, method_fn) in extract_struct_methods(methods_val) {
                        if let Some(sym) = func_symbols.get(&fn_ptr_key).cloned() {
                            if visited_funcs.insert(fn_ptr_key) {
                                pending.push((method_fn, sym));
                            }
                        }
                    }
                }
            }
        }
        let struct_ctx = StructLoweringCtx {
            struct_layouts: &module.struct_layouts,
            struct_ctors: &struct_ctors,
            func_return_structs: &func_return_structs,
            module_global_structs: &module_global_structs,
            main_defined_struct_pcs: &main_defined_struct_pcs,
            is_main: name == "main",
        };
        let eir_fn = lower_function_with_all_symbols(
            &func,
            Some(&name),
            &child_syms,
            &global_funcs,
            &func_symbols,
            &struct_ctx,
        );
        lowered.push(eir_fn);
    }

    // Order child functions first so that forward declarations and caller functions work cleanly
    lowered.reverse();
    module.functions = prune_unreachable_functions(lowered);
    module
}

/// Retains only E-IR functions transitively reachable from `"main"`.
fn prune_unreachable_functions(functions: Vec<EirFunction>) -> Vec<EirFunction> {
    if !functions.iter().any(|f| f.name == "main") {
        return functions;
    }

    let by_name: FnvHashMap<&str, usize> = functions
        .iter()
        .enumerate()
        .map(|(idx, f)| (f.name.as_str(), idx))
        .collect();

    let mut visited = fnv::FnvHashSet::default();
    let mut queue = std::collections::VecDeque::new();
    visited.insert("main".to_string());
    queue.push_back("main".to_string());

    while let Some(name) = queue.pop_front() {
        let Some(&idx) = by_name.get(name.as_str()) else {
            continue;
        };
        for inst in &functions[idx].instructions {
            match inst {
                EirInst::ConstFuncPtr { symbol, .. }
                | EirInst::MakeClosure { symbol, .. } => {
                    if by_name.contains_key(symbol.as_str()) && visited.insert(symbol.clone()) {
                        queue.push_back(symbol.clone());
                    }
                }
                EirInst::Call { func_name, .. } => {
                    if by_name.contains_key(func_name.as_str()) && visited.insert(func_name.clone())
                    {
                        queue.push_back(func_name.clone());
                    }
                }
                EirInst::DefineStruct { methods, .. } => {
                    for (_, closure_sym, _) in methods {
                        if by_name.contains_key(closure_sym.as_str())
                            && visited.insert(closure_sym.clone())
                        {
                            queue.push_back(closure_sym.clone());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    functions
        .into_iter()
        .filter(|f| visited.contains(&f.name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::bytecode::{Chunk, Instruction, OpCode};
    use crate::vm::value::Value;

    #[test]
    fn test_lower_arithmetic_function() {
        let mut chunk = Chunk::default();
        chunk.constants.push(Value::number(10.0));
        chunk.constants.push(Value::number(20.0));
        chunk.code.push(Instruction { op: OpCode::LoadConst, ra: 0, rb: 0, rc: 0, operand: 0 });
        chunk.code.push(Instruction { op: OpCode::LoadConst, ra: 1, rb: 0, rc: 0, operand: 1 });
        chunk.code.push(Instruction { op: OpCode::Add, ra: 2, rb: 0, rc: 1, operand: 0 });
        chunk.code.push(Instruction { op: OpCode::Return, ra: 2, rb: 0, rc: 0, operand: 0 });

        let func = Function {
            name: Some("test_add".to_string()),
            chunk,
            arity: 0,
            ..Default::default()
        };

        let eir = lower_function(&func, None);
        assert_eq!(eir.name, "test_add");
        assert_eq!(eir.instructions.len(), 5);
        assert!(matches!(eir.instructions[0], EirInst::ConstI64 { dest: 0, val: 10 }));
        assert!(matches!(eir.instructions[1], EirInst::ConstI64 { dest: 1, val: 20 }));
        assert!(matches!(eir.instructions[2], EirInst::Binary { dest: 2, op: EirBinaryOp::Add, left: 0, right: 1, .. }));
        assert!(matches!(eir.instructions[3], EirInst::Box { src: 2, from_ty: EirType::I64, .. }));
        assert!(matches!(eir.instructions[4], EirInst::Return { .. }));
    }

    #[test]
    fn test_lower_mixed_branch_inserts_edge_box() {
        let mut chunk = Chunk::default();
        chunk.constants.push(Value::number(1.0));
        chunk.constants.push(Value::string_from_str("hello"));
        // r0 = 1 (I64); if !false jump over "hello"; r0 = "hello" (Dynamic); return r0
        chunk.code.push(Instruction { op: OpCode::LoadConst, ra: 0, rb: 0, rc: 0, operand: 0 });
        chunk.code.push(Instruction { op: OpCode::LoadBool, ra: 1, rb: 0, rc: 0, operand: 0 });
        chunk.code.push(Instruction { op: OpCode::JumpIfFalse, ra: 1, rb: 0, rc: 0, operand: 1 });
        chunk.code.push(Instruction { op: OpCode::LoadConst, ra: 0, rb: 0, rc: 0, operand: 1 });
        chunk.code.push(Instruction { op: OpCode::Return, ra: 0, rb: 0, rc: 0, operand: 0 });

        let func = Function {
            name: Some("test_mix".to_string()),
            chunk,
            arity: 0,
            ..Default::default()
        };

        let eir = lower_function(&func, None);
        let has_edge_box = eir
            .instructions
            .iter()
            .any(|i| matches!(i, EirInst::Box { dest: 0, src: 0, from_ty: EirType::I64 }));
        assert!(has_edge_box, "Expected edge boxing for r0 merging I64 and String: {:?}", eir.instructions);
    }

    #[test]
    fn test_lower_fib_recursive_call() {
        let stmts = crate::frontend::parse_and_resolve_imports(std::path::Path::new("fib.er")).unwrap();
        let compiler = crate::vm::compiler::Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir_module = lower_program(&function, "fib");
        let fib_fn = eir_module.functions.iter().find(|f| f.name == "er_fn_fib").expect("fib function should exist");
        let direct_calls: Vec<_> = fib_fn.instructions.iter().filter(|i| matches!(i, EirInst::Call { func_name, .. } if func_name == "er_fn_fib")).collect();
        assert_eq!(direct_calls.len(), 2, "fib should have 2 direct recursive calls");
    }

    #[test]
    fn test_prune_unreachable_functions_drops_dead_eir_functions() {
        let mk_fn = |name: &str, instructions: Vec<EirInst>| EirFunction {
            name: name.to_string(),
            arity: 0,
            param_types: Vec::new(),
            return_type: EirType::Dynamic,
            return_struct: None,
            reg_count: 1,
            uses_upvalues: false,
            handlers: Vec::new(),
            instructions,
        };

        let funcs = vec![
            mk_fn("dead_leaf", vec![]),
            mk_fn(
                "dead_caller",
                vec![EirInst::Call {
                    dest: 0,
                    func_name: "dead_leaf".to_string(),
                    args: vec![],
                    ret_ty: EirType::Dynamic,
                }],
            ),
            mk_fn("live_helper", vec![]),
            mk_fn(
                "live_closure",
                vec![EirInst::ConstFuncPtr {
                    dest: 0,
                    symbol: "live_helper".to_string(),
                }],
            ),
            mk_fn(
                "main",
                vec![EirInst::MakeClosure {
                    dest: 0,
                    symbol: "live_closure".to_string(),
                    upvalues: vec![],
                }],
            ),
        ];

        let kept: Vec<String> = prune_unreachable_functions(funcs)
            .into_iter()
            .map(|f| f.name)
            .collect();
        assert_eq!(kept, vec!["live_helper", "live_closure", "main"]);
    }

    #[test]
    fn test_lower_struct_inst_emits_alloc_and_set_field_and_skips_dead_keys() {
        let code = r#"
struct Point { x: int, y: int }
let p = Point { y: 20, x: 10 }
let gsum = p.x + p.y
fn localSum(): int {
    let lp = Point { y: 20, x: 10 }
    return lp.x + lp.y
}
let lsum = localSum()
"#;
        let tokens = crate::frontend::lex(code);
        let mut parser = crate::frontend::Parser::new(tokens);
        let stmts = parser.parse().unwrap();
        let compiler = crate::vm::compiler::Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir = lower_program(&function, "struct_inst_test");

        let layout = eir.struct_layouts.get("Point").expect("Point layout missing");
        assert_eq!(layout.field_offsets.get("x"), Some(&0));
        assert_eq!(layout.field_offsets.get("y"), Some(&1));

        let main_fn = eir.functions.iter().find(|f| f.name == "main").unwrap();
        assert!(
            main_fn.instructions.iter().any(|i| matches!(i, EirInst::AllocStruct { name, fields: 2, .. } if name == "Point")),
            "Expected AllocStruct for Point: {:?}",
            main_fn.instructions
        );
        assert!(
            !main_fn.instructions.iter().any(|i| matches!(i, EirInst::MakeObject { .. })),
            "Did not expect MakeObject fallback for Point: {:?}",
            main_fn.instructions
        );
        assert!(
            !main_fn.instructions.iter().any(|i| matches!(i, EirInst::ConstString { val, .. } if val == "x" || val == "y")),
            "Dead key ConstString loads should be elided: {:?}",
            main_fn.instructions
        );
        assert!(
            main_fn.instructions.iter().any(|i| matches!(i, EirInst::StructSetField { struct_name, offset: 1, trusted: true, .. } if struct_name == "Point")),
            "Expected trusted StructSetField at offset 1 for y: {:?}",
            main_fn.instructions
        );
        assert!(
            main_fn.instructions.iter().any(|i| matches!(i, EirInst::StructSetField { struct_name, offset: 0, trusted: true, .. } if struct_name == "Point")),
            "Expected trusted StructSetField at offset 0 for x: {:?}",
            main_fn.instructions
        );
        assert!(
            main_fn.instructions.iter().any(|i| matches!(i, EirInst::StructGetField { struct_name, offset: 0, trusted: false, .. } if struct_name == "Point")),
            "Expected shape-guarded StructGetField for global p.x: {:?}",
            main_fn.instructions
        );

        let local_fn = eir.functions.iter().find(|f| f.name == "er_fn_localSum").unwrap();
        assert!(
            local_fn.instructions.iter().any(|i| matches!(i, EirInst::StructGetField { struct_name, offset: 0, trusted: true, .. } if struct_name == "Point")),
            "Expected trusted StructGetField for local lp.x: {:?}",
            local_fn.instructions
        );
        assert!(
            local_fn.instructions.iter().any(|i| matches!(i, EirInst::StructGetField { struct_name, offset: 1, trusted: true, .. } if struct_name == "Point")),
            "Expected trusted StructGetField for local lp.y: {:?}",
            local_fn.instructions
        );
    }

    #[test]
    fn test_lower_typed_param_nested_and_ctor_calls() {
        let code = r#"
struct Inner { z: int }
struct Outer {
    inner: Inner,
    w: int,
    fn getW() {
        return this.w
    }
}
fn readNested(o: Outer): int {
    let m = o.getW()
    return o.inner.z + m
}
let a = Outer()
let b = Outer({ w: 1 }, 2)
let c = Outer([{ w: 3 }])
let r = readNested(a)
"#;
        let tokens = crate::frontend::lex(code);
        let mut parser = crate::frontend::Parser::new(tokens);
        let stmts = parser.parse().unwrap();
        let compiler = crate::vm::compiler::Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir = lower_program(&function, "struct_nested_test");

        let read_fn = eir.functions.iter().find(|f| f.name == "er_fn_readNested").unwrap();
        assert!(
            read_fn.instructions.iter().any(|i| matches!(i, EirInst::StructGetField { struct_name, field_name, offset: 0, trusted: false, .. } if struct_name == "Outer" && field_name == "inner")),
            "Expected guarded StructGetField for o.inner: {:?}",
            read_fn.instructions
        );
        assert!(
            read_fn.instructions.iter().any(|i| matches!(i, EirInst::StructGetField { struct_name, field_name, offset: 0, trusted: false, .. } if struct_name == "Inner" && field_name == "z")),
            "Expected guarded StructGetField for o.inner.z: {:?}",
            read_fn.instructions
        );
        assert!(
            read_fn.instructions.iter().any(|i| matches!(i, EirInst::GetProperty { key, .. } if key == "getW")),
            "Methods should still use GetProperty: {:?}",
            read_fn.instructions
        );

        let main_fn = eir.functions.iter().find(|f| f.name == "main").unwrap();
        let alloc_count = main_fn
            .instructions
            .iter()
            .filter(|i| matches!(i, EirInst::AllocStruct { name, .. } if name == "Outer"))
            .count();
        assert_eq!(alloc_count, 2, "Expected Outer() and Outer(a, b) to lower to AllocStruct: {:?}", main_fn.instructions);
        assert!(
            main_fn.instructions.iter().any(|i| matches!(i, EirInst::CallDynamic { .. })),
            "Expected single-arg dynamic Outer(arr) to remain CallDynamic: {:?}",
            main_fn.instructions
        );
    }

    #[test]
    fn test_lower_packed_struct_layout_and_unmanaged_flag() {
        let code = r#"
struct MixedRaw {
    tag: u8,
    count: i32,
    ptr: *u8,
    flag: bool,
}
struct ManagedHolder {
    text: string,
}
"#;
        let tokens = crate::frontend::lex(code);
        let mut parser = crate::frontend::Parser::new(tokens);
        let stmts = parser.parse().unwrap();
        let compiler = crate::vm::compiler::Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir = lower_program(&function, "packed_layout_test");

        let raw_layout = eir.struct_layouts.get("MixedRaw").unwrap();
        assert!(raw_layout.is_unmanaged);
        assert_eq!(raw_layout.align_bytes, 8);
        assert_eq!(raw_layout.size_bytes, 24);
        assert_eq!(raw_layout.field_byte_offsets.get("tag"), Some(&0));
        assert_eq!(raw_layout.field_byte_offsets.get("count"), Some(&4));
        assert_eq!(raw_layout.field_byte_offsets.get("ptr"), Some(&8));
        assert_eq!(raw_layout.field_byte_offsets.get("flag"), Some(&16));

        let managed_layout = eir.struct_layouts.get("ManagedHolder").unwrap();
        assert!(!managed_layout.is_unmanaged);
    }
}

