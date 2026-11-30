use fnv::FnvHashMap;
use crate::vm::bytecode::{Function, OpCode};
use super::ir::{EirBinaryOp, EirFunction, EirInst, EirModule, EirType, EirUnaryOp};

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

fn aot_analyze_types(func: &Function, num_regs: usize) -> (Vec<Vec<EirType>>, Vec<Vec<EirType>>) {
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
                    out[ra] = if l_ty == EirType::I64 && r_ty == EirType::I64 {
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
            OpCode::Not | OpCode::Equal | OpCode::Greater | OpCode::Less => {
                if ra < num_regs {
                    out[ra] = EirType::Bool;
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
            | OpCode::Throw => {}
            _ => {
                if ra < num_regs {
                    out[ra] = EirType::Dynamic;
                }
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

        for succ in successors {
            let mut changed = false;
            match &mut in_types[succ] {
                None => {
                    in_types[succ] = Some(out.clone());
                    changed = true;
                }
                Some(existing) => {
                    for r in 0..num_regs {
                        let merged = meet_type(existing[r], out[r]);
                        if merged != existing[r] {
                            existing[r] = merged;
                            changed = true;
                        }
                    }
                }
            }
            if changed && !in_worklist[succ] {
                worklist.push(succ);
                in_worklist[succ] = true;
            }
        }
    }

    let resolved_in = in_types
        .into_iter()
        .map(|opt| opt.unwrap_or_else(|| vec![EirType::Dynamic; num_regs]))
        .collect();
    (resolved_in, out_types)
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
    let name = name_override
        .map(|s| s.to_string())
        .or_else(|| func.name.clone())
        .unwrap_or_else(|| "er_main".to_string());

    let num_regs = calculate_max_regs(func).max(32);
    let (in_types, out_types) = aot_analyze_types(func, num_regs);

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
        let rb_ty = cur_in.get(rb).copied().unwrap_or(EirType::Dynamic);
        let rc_ty = cur_in.get(rc).copied().unwrap_or(EirType::Dynamic);

        let mut is_branch_or_term = false;

        match inst.op {
            OpCode::LoadConst => {
                reg_fns.remove(&ra);
                if let Some(&val) = func.chunk.constants.get(operand) {
                    if val.is_number() {
                        let n = val.as_number();
                        if n.fract() == 0.0 && n >= i64::MIN as f64 && n <= i64::MAX as f64 {
                            emitter.instructions.push(EirInst::ConstI64 { dest: ra, val: n as i64 });
                        } else {
                            emitter.instructions.push(EirInst::ConstF64 { dest: ra, val: n });
                        }
                    } else if val.is_boolean() {
                        emitter.instructions.push(EirInst::ConstBool { dest: ra, val: val.as_boolean() });
                    } else if let Some(s) = val.as_str() {
                        emitter.instructions.push(EirInst::ConstString { dest: ra, val: s.to_string() });
                    } else {
                        emitter.instructions.push(EirInst::ConstI64 { dest: ra, val: 0 });
                    }
                }
            }
            OpCode::LoadNull => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::ConstNull { dest: ra });
            }
            OpCode::LoadBool => {
                reg_fns.remove(&ra);
                emitter.instructions.push(EirInst::ConstBool { dest: ra, val: rb != 0 || operand != 0 });
            }
            OpCode::Move => {
                if let Some(sym) = reg_fns.get(&rb).cloned() {
                    reg_fns.insert(ra, sym);
                } else {
                    reg_fns.remove(&ra);
                }
                emitter.instructions.push(EirInst::Move { dest: ra, src: rb, ty: rb_ty });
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
                emitter.instructions.push(EirInst::Unary {
                    dest: ra,
                    op: EirUnaryOp::Neg,
                    ty: unary_ty,
                    src: src_reg,
                });
            }
            OpCode::Not => {
                emitter.instructions.push(EirInst::Unary {
                    dest: ra,
                    op: EirUnaryOp::Not,
                    ty: rb_ty,
                    src: rb,
                });
            }
            OpCode::Add | OpCode::Sub | OpCode::Mul => {
                let op = match inst.op {
                    OpCode::Add => EirBinaryOp::Add,
                    OpCode::Sub => EirBinaryOp::Sub,
                    _ => EirBinaryOp::Mul,
                };
                let (bin_ty, l_reg, r_reg) = if rb_ty == EirType::I64 && rc_ty == EirType::I64 {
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
                emitter.instructions.push(EirInst::Binary {
                    dest: ra,
                    op,
                    ty: bin_ty,
                    left: l_reg,
                    right: r_reg,
                });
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
                emitter.instructions.push(EirInst::Binary {
                    dest: ra,
                    op: EirBinaryOp::Div,
                    ty: bin_ty,
                    left: l_reg,
                    right: r_reg,
                });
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
                emitter.instructions.push(EirInst::Binary {
                    dest: ra,
                    op,
                    ty: bin_ty,
                    left: l_reg,
                    right: r_reg,
                });
            }
            OpCode::Equal => {
                let (cmp_ty, l_reg, r_reg) = if rb_ty == rc_ty && matches!(rb_ty, EirType::I64 | EirType::F64 | EirType::Bool) {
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
                emitter.instructions.push(EirInst::Binary {
                    dest: ra,
                    op: EirBinaryOp::Eq,
                    ty: cmp_ty,
                    left: l_reg,
                    right: r_reg,
                });
            }
            OpCode::Greater | OpCode::Less => {
                let op = if inst.op == OpCode::Greater {
                    EirBinaryOp::Gt
                } else {
                    EirBinaryOp::Lt
                };
                let (cmp_ty, l_reg, r_reg) = if rb_ty == EirType::I64 && rc_ty == EirType::I64 {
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
                emitter.instructions.push(EirInst::Binary {
                    dest: ra,
                    op,
                    ty: cmp_ty,
                    left: l_reg,
                    right: r_reg,
                });
            }
            OpCode::DefineGlobal | OpCode::SetGlobal => {
                let gname = func
                    .chunk
                    .constants
                    .get(operand)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                if let Some(sym) = reg_fns.get(&ra) {
                    local_globals.insert(gname.clone(), sym.clone());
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
                    let upvalues = if let Some(child_fn) = func.chunk.constants.get(operand).and_then(|v| extract_function(*v)) {
                        child_fn.upvalues.iter().map(|uv| (uv.is_local, uv.index as usize)).collect()
                    } else {
                        Vec::new()
                    };
                    emitter.instructions.push(EirInst::MakeClosure {
                        dest: ra,
                        symbol: sym.clone(),
                        upvalues,
                    });
                    reg_fns.insert(ra, sym.clone());
                } else {
                    emitter.instructions.push(EirInst::ConstNull { dest: ra });
                    reg_fns.remove(&ra);
                }
            }
            OpCode::MakeObject => {
                let mut args_boxed = false;
                for i in 0..operand {
                    let k_reg = rb + i * 2;
                    let v_reg = rb + i * 2 + 1;
                    let k_ty = cur_in.get(k_reg).copied().unwrap_or(EirType::Dynamic);
                    let v_ty = cur_in.get(v_reg).copied().unwrap_or(EirType::Dynamic);
                    if k_ty != EirType::Dynamic {
                        emitter.instructions.push(EirInst::Box { dest: k_reg, src: k_reg, from_ty: k_ty });
                        args_boxed = true;
                    }
                    if v_ty != EirType::Dynamic {
                        emitter.instructions.push(EirInst::Box { dest: v_reg, src: v_reg, from_ty: v_ty });
                        args_boxed = true;
                    }
                }
                let _ = args_boxed;
                emitter.instructions.push(EirInst::MakeObject {
                    dest: ra,
                    start_reg: rb,
                    pair_count: operand,
                });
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
                emitter.instructions.push(EirInst::GetProperty {
                    dest: ra,
                    obj: boxed_obj,
                    key,
                });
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
                emitter.instructions.push(EirInst::SetProperty {
                    obj: boxed_obj,
                    key,
                    val: boxed_val,
                });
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
                if name == "main" {
                    emitter.instructions.push(EirInst::Return { val: Some((ra, ra_ty)) });
                } else {
                    let ret_reg = emitter.ensure_dynamic(ra, ra_ty);
                    emitter.instructions.push(EirInst::Return { val: Some((ret_reg, EirType::Dynamic)) });
                }
            }
            _ => {
                let ra_ty = cur_in.get(ra).copied().unwrap_or(EirType::Dynamic);
                emitter.instructions.push(EirInst::CallNative {
                    dest: ra,
                    symbol: format!("er_jit_op_{:?}", inst.op),
                    args: vec![ra, rb, rc],
                    ret_ty: ra_ty,
                });
            }
        }

        if !is_branch_or_term && idx + 1 < code_len {
            emitter.emit_fallthrough_boxes(cur_out, &in_types[idx + 1], num_regs);
        }

        if inst.op != OpCode::Closure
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

    EirFunction {
        name,
        arity: func.arity,
        param_types,
        return_type: EirType::Dynamic,
        reg_count: emitter.next_temp,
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

fn infer_closure_names(func: &Function) -> FnvHashMap<usize, String> {
    let mut const_to_name: FnvHashMap<usize, String> = FnvHashMap::default();
    let code = &func.chunk.code;
    for (i, inst) in code.iter().enumerate() {
        if inst.op == OpCode::Closure {
            let closure_reg = inst.ra;
            let const_idx = inst.operand as usize;
            for next_inst in code.iter().skip(i + 1) {
                if (next_inst.op == OpCode::DefineGlobal || next_inst.op == OpCode::SetGlobal) && next_inst.ra == closure_reg {
                    if let Some(name_str) = func.chunk.constants.get(next_inst.operand as usize).and_then(|v| v.as_str()) {
                        const_to_name.insert(const_idx, name_str.to_string());
                    }
                    break;
                }
                if next_inst.ra == closure_reg {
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
    used_symbols.insert("main".to_string());

    let mut fn_counter = 0usize;
    let mut scan_queue = vec![main_func.clone()];

    // Pass 1: Discover all functions and register unique global symbols
    while let Some(f) = scan_queue.pop() {
        let inferred_names = infer_closure_names(&f);
        for (idx, &val) in f.chunk.constants.iter().enumerate() {
            if let Some((fn_ptr_key, mut child_fn)) = extract_function_info(val) {
                if !func_symbols.contains_key(&fn_ptr_key) {
                    if child_fn.name.is_none() {
                        if let Some(inferred) = inferred_names.get(&idx) {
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
                    if let Some(ref n) = child_fn.name {
                        if !global_funcs.contains_key(n) {
                            global_funcs.insert(n.clone(), sym.clone());
                        }
                    }
                    global_funcs.insert(sym.clone(), sym);
                    scan_queue.push(child_fn);
                }
            }
        }
    }

    // Pass 2: Lower each function with global function symbols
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
        let eir_fn = lower_function_with_symbols(&func, Some(&name), &child_syms, &global_funcs);
        lowered.push(eir_fn);
    }

    // Order child functions first so that forward declarations and caller functions work cleanly
    lowered.reverse();
    module.functions = lowered;
    module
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
}

