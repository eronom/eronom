use fnv::FnvHashMap;
use crate::vm::bytecode::{Function, OpCode};
use super::ir::{
    EirBinaryOp, EirExceptionHandler, EirFunction, EirInst, EirModule, EirType, EirUnaryOp,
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
    lower_function_with_all_symbols(func, name_override, child_syms, global_funcs, &empty_syms)
}

fn lower_function_with_all_symbols(
    func: &Function,
    name_override: Option<&str>,
    child_syms: &[(usize, String)],
    global_funcs: &FnvHashMap<String, String>,
    func_symbols: &FnvHashMap<usize, String>,
) -> EirFunction {
    let name = name_override
        .map(|s| s.to_string())
        .or_else(|| func.name.clone())
        .unwrap_or_else(|| "er_main".to_string());

    let num_regs = calculate_max_regs(func).max(32);
    let captured_locals = collect_captured_locals(func);
    let (in_types, out_types) = aot_analyze_types(func, num_regs, &captured_locals);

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
                if let Some(&val) = func.chunk.constants.get(operand) {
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
                if name == "main" {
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
                    .unwrap_or("struct");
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
    }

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
        let eir_fn = lower_function_with_all_symbols(
            &func,
            Some(&name),
            &child_syms,
            &global_funcs,
            &func_symbols,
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
}

