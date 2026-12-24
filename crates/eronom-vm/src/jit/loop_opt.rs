//! Target-neutral natural loop analyzer for header-guarded unboxed `i64` loops.
//!
//! Identifies innermost single-entry loops over pure numeric and boolean
//! instructions so the Cranelift backend can guard operand types once at loop
//! entry, execute in unboxed integer registers, and side-exit via `YieldDeopt`
//! on overflow or domain violations.

use std::collections::{BTreeSet, HashMap};

use crate::vm::bytecode::{ExceptionHandler, Function, Instruction, OpCode};
use crate::vm::value::TAG_NUMBER_MASK;

pub const SAFE_I64_MAX: i64 = 1i64 << 53;
pub const SAFE_I64_MIN: i64 = -(1i64 << 53);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LoopRegKind {
    Int64,
    Bool,
}

#[derive(Clone, Debug)]
pub struct UnboxedLoopPlan {
    pub header: usize,
    pub latch: usize,
    /// Optional single normal exit target outside `[header..=latch]` (typically `latch + 1`).
    pub exit_target: usize,
    /// Classified kind for every register read or written inside `[header..=latch]`.
    pub reg_kinds: HashMap<usize, LoopRegKind>,
    /// Registers that must be guarded and unboxed on loop entry.
    pub live_in_regs: Vec<usize>,
    /// All registers that must be re-boxed on normal exit, GC safepoint, or deopt.
    pub all_regs: Vec<usize>,
    /// Exact integer constant value for each `LoadConst` pc inside `[header..=latch]`.
    pub const_ints: HashMap<usize, i64>,
    /// Boolean constant value for each `LoadBool` pc inside `[header..=latch]`.
    pub const_bools: HashMap<usize, bool>,
}

fn exact_safe_i64(bits: u64) -> Option<i64> {
    if bits >= TAG_NUMBER_MASK {
        return None;
    }
    if bits == 0x8000_0000_0000_0000 {
        return None;
    }
    let f = f64::from_bits(bits);
    if !f.is_finite() || f.trunc() != f {
        return None;
    }
    if f < SAFE_I64_MIN as f64 || f > SAFE_I64_MAX as f64 {
        return None;
    }
    let i = f as i64;
    if (i as f64) == f {
        Some(i)
    } else {
        None
    }
}

fn unify_kind(
    kinds: &mut HashMap<usize, LoopRegKind>,
    reg: usize,
    expected: LoopRegKind,
) -> bool {
    match kinds.get(&reg) {
        Some(&existing) => existing == expected,
        None => {
            kinds.insert(reg, expected);
            true
        }
    }
}

pub fn analyze_unboxed_loops(func: &Function) -> Vec<UnboxedLoopPlan> {
    let const_bits: Vec<u64> = func.chunk.constants.iter().map(|v| v.0).collect();
    analyze_unboxed_loops_raw(&func.chunk.code, &const_bits, &func.chunk.handlers)
}

pub fn analyze_unboxed_loops_raw(
    code: &[Instruction],
    constants_bits: &[u64],
    handlers: &[ExceptionHandler],
) -> Vec<UnboxedLoopPlan> {
    let mut plans: Vec<UnboxedLoopPlan> = Vec::new();
    let mut occupied: Vec<(usize, usize)> = Vec::new();

    for (latch, inst) in code.iter().enumerate() {
        if inst.op != OpCode::Loop {
            continue;
        }
        let header_i32 = latch as i32 + 1 - inst.operand as i32;
        if header_i32 < 0 || header_i32 as usize >= latch {
            continue;
        }
        let header = header_i32 as usize;
        let exit_target = latch + 1;

        if exit_target > code.len() {
            continue;
        }
        if occupied.iter().any(|&(h, l)| !(latch < h || header > l)) {
            continue;
        }
        // Only innermost loops without nested back-edges.
        if code[header..latch].iter().any(|i| i.op == OpCode::Loop) {
            continue;
        }
        // Skip loops covered by exception handlers so unwinding remains trivial.
        if !handlers.is_empty()
            && (header..=latch).any(|pc| {
                handlers
                    .iter()
                    .any(|h| pc >= h.try_start && pc < h.try_end)
            })
        {
            continue;
        }

        // Verify single entry: no jump outside `[header..=latch]` targets `(header..=latch]`.
        let mut single_entry = true;
        for (pc, outer) in code.iter().enumerate() {
            if pc >= header && pc <= latch {
                continue;
            }
            let target = match outer.op {
                OpCode::Jump | OpCode::JumpIfFalse => {
                    Some((pc as i32 + 1 + outer.operand as i32) as usize)
                }
                OpCode::Loop => Some((pc as i32 + 1 - outer.operand as i32) as usize),
                _ => None,
            };
            if let Some(t) = target {
                if t > header && t <= latch {
                    single_entry = false;
                    break;
                }
            }
        }
        if !single_entry {
            continue;
        }

        // Verify all opcodes and branch targets inside `[header..=latch]`.
        let mut valid = true;
        let mut const_ints = HashMap::new();
        let mut const_bools = HashMap::new();
        let mut reg_kinds: HashMap<usize, LoopRegKind> = HashMap::new();
        let mut reads_before_write = BTreeSet::new();
        let mut written = BTreeSet::new();

        for pc in header..=latch {
            let op = code[pc];
            let ra = op.ra as usize;
            let rb = op.rb as usize;
            let rc = op.rc as usize;
            match op.op {
                OpCode::LoadConst => {
                    let Some(&c_bits) = constants_bits.get(op.operand as usize) else {
                        valid = false;
                        break;
                    };
                    let Some(i) = exact_safe_i64(c_bits) else {
                        valid = false;
                        break;
                    };
                    if !unify_kind(&mut reg_kinds, ra, LoopRegKind::Int64) {
                        valid = false;
                        break;
                    }
                    const_ints.insert(pc, i);
                    written.insert(ra);
                }
                OpCode::LoadBool => {
                    if !unify_kind(&mut reg_kinds, ra, LoopRegKind::Bool) {
                        valid = false;
                        break;
                    }
                    const_bools.insert(pc, op.rb != 0);
                    written.insert(ra);
                }
                OpCode::Move => {
                    if !written.contains(&rb) {
                        reads_before_write.insert(rb);
                    }
                    written.insert(ra);
                }
                OpCode::Add
                | OpCode::Sub
                | OpCode::Mul
                | OpCode::Mod
                | OpCode::BitAnd
                | OpCode::BitOr
                | OpCode::BitXor
                | OpCode::ShiftLeft
                | OpCode::ShiftRight => {
                    if !written.contains(&rb) {
                        reads_before_write.insert(rb);
                    }
                    if !written.contains(&rc) {
                        reads_before_write.insert(rc);
                    }
                    if !unify_kind(&mut reg_kinds, ra, LoopRegKind::Int64)
                        || !unify_kind(&mut reg_kinds, rb, LoopRegKind::Int64)
                        || !unify_kind(&mut reg_kinds, rc, LoopRegKind::Int64)
                    {
                        valid = false;
                        break;
                    }
                    written.insert(ra);
                }
                OpCode::Negate | OpCode::BitNot => {
                    if !written.contains(&rb) {
                        reads_before_write.insert(rb);
                    }
                    if !unify_kind(&mut reg_kinds, ra, LoopRegKind::Int64)
                        || !unify_kind(&mut reg_kinds, rb, LoopRegKind::Int64)
                    {
                        valid = false;
                        break;
                    }
                    written.insert(ra);
                }
                OpCode::Less | OpCode::Greater | OpCode::Equal => {
                    if !written.contains(&rb) {
                        reads_before_write.insert(rb);
                    }
                    if !written.contains(&rc) {
                        reads_before_write.insert(rc);
                    }
                    if !unify_kind(&mut reg_kinds, ra, LoopRegKind::Bool)
                        || !unify_kind(&mut reg_kinds, rb, LoopRegKind::Int64)
                        || !unify_kind(&mut reg_kinds, rc, LoopRegKind::Int64)
                    {
                        valid = false;
                        break;
                    }
                    written.insert(ra);
                }
                OpCode::Not => {
                    if !written.contains(&rb) {
                        reads_before_write.insert(rb);
                    }
                    if !unify_kind(&mut reg_kinds, ra, LoopRegKind::Bool)
                        || !unify_kind(&mut reg_kinds, rb, LoopRegKind::Bool)
                    {
                        valid = false;
                        break;
                    }
                    written.insert(ra);
                }
                OpCode::Jump => {
                    let t = (pc as i32 + 1 + op.operand as i32) as usize;
                    if !((t >= header && t <= latch) || t == exit_target) {
                        valid = false;
                        break;
                    }
                }
                OpCode::JumpIfFalse => {
                    if !written.contains(&ra) {
                        reads_before_write.insert(ra);
                    }
                    if !unify_kind(&mut reg_kinds, ra, LoopRegKind::Bool) {
                        valid = false;
                        break;
                    }
                    let t = (pc as i32 + 1 + op.operand as i32) as usize;
                    if !((t >= header && t <= latch) || t == exit_target) {
                        valid = false;
                        break;
                    }
                }
                OpCode::Loop => {
                    if pc != latch {
                        valid = false;
                        break;
                    }
                }
                _ => {
                    valid = false;
                    break;
                }
            }
        }
        if !valid {
            continue;
        }

        // Propagate Move types until fixed point (default unclassified Moves to Int64? No — reject).
        loop {
            let mut changed = false;
            for pc in header..=latch {
                let op = code[pc];
                if op.op == OpCode::Move {
                    let ra = op.ra as usize;
                    let rb = op.rb as usize;
                    match (reg_kinds.get(&ra).copied(), reg_kinds.get(&rb).copied()) {
                        (Some(k), None) => {
                            reg_kinds.insert(rb, k);
                            changed = true;
                        }
                        (None, Some(k)) => {
                            reg_kinds.insert(ra, k);
                            changed = true;
                        }
                        (Some(ka), Some(kb)) if ka != kb => {
                            valid = false;
                            break;
                        }
                        _ => {}
                    }
                }
            }
            if !valid || !changed {
                break;
            }
        }
        if !valid {
            continue;
        }

        // Ensure every Move register got a concrete kind.
        for pc in header..=latch {
            if code[pc].op == OpCode::Move {
                if !reg_kinds.contains_key(&(code[pc].ra as usize))
                    || !reg_kinds.contains_key(&(code[pc].rb as usize))
                {
                    valid = false;
                    break;
                }
            }
        }
        if !valid || reg_kinds.is_empty() {
            continue;
        }

        let mut all_regs: Vec<usize> = reg_kinds.keys().copied().collect();
        all_regs.sort_unstable();

        // Compute upward-exposed reads (definitely-assigned straight-line prefix from header).
        let mut def_prefix = BTreeSet::new();
        let mut upward_reads = reads_before_write;
        let mut saw_branch = false;
        for pc in header..=latch {
            let op = code[pc];
            let ra = op.ra as usize;
            let rb = op.rb as usize;
            let rc = op.rc as usize;
            if matches!(op.op, OpCode::Jump | OpCode::JumpIfFalse) {
                saw_branch = true;
            }
            let read_reg = |r: usize, def_p: &BTreeSet<usize>, up: &mut BTreeSet<usize>| {
                if !def_p.contains(&r) {
                    up.insert(r);
                }
            };
            match op.op {
                OpCode::Move | OpCode::Negate | OpCode::BitNot | OpCode::Not => {
                    read_reg(rb, &def_prefix, &mut upward_reads);
                }
                OpCode::Add
                | OpCode::Sub
                | OpCode::Mul
                | OpCode::Mod
                | OpCode::BitAnd
                | OpCode::BitOr
                | OpCode::BitXor
                | OpCode::ShiftLeft
                | OpCode::ShiftRight
                | OpCode::Less
                | OpCode::Greater
                | OpCode::Equal => {
                    read_reg(rb, &def_prefix, &mut upward_reads);
                    read_reg(rc, &def_prefix, &mut upward_reads);
                }
                OpCode::JumpIfFalse => {
                    read_reg(ra, &def_prefix, &mut upward_reads);
                }
                _ => {}
            }
            if !saw_branch
                && matches!(
                    op.op,
                    OpCode::LoadConst
                        | OpCode::LoadBool
                        | OpCode::Move
                        | OpCode::Add
                        | OpCode::Sub
                        | OpCode::Mul
                        | OpCode::Mod
                        | OpCode::BitAnd
                        | OpCode::BitOr
                        | OpCode::BitXor
                        | OpCode::BitNot
                        | OpCode::ShiftLeft
                        | OpCode::ShiftRight
                        | OpCode::Negate
                        | OpCode::Less
                        | OpCode::Greater
                        | OpCode::Equal
                        | OpCode::Not
                )
            {
                def_prefix.insert(ra);
            }
        }

        // Check registers read after `exit_target` before being overwritten.
        let mut live_out_regs = BTreeSet::new();
        for pc in exit_target..code.len() {
            let op = code[pc];
            let (reads, _write): (&[usize], Option<usize>) = match op.op {
                OpCode::Return | OpCode::Throw | OpCode::DefineGlobal | OpCode::SetGlobal | OpCode::SetUpvalue | OpCode::Await => {
                    let r = [op.ra as usize];
                    if r[0] < 256 && reg_kinds.contains_key(&r[0]) {
                        live_out_regs.insert(r[0]);
                    }
                    continue;
                }
                OpCode::Move | OpCode::Negate | OpCode::BitNot | OpCode::Not | OpCode::TypeOf | OpCode::ToIter | OpCode::ArrayLen | OpCode::GetProperty => {
                    if reg_kinds.contains_key(&(op.rb as usize)) {
                        live_out_regs.insert(op.rb as usize);
                    }
                    continue;
                }
                OpCode::Add
                | OpCode::Sub
                | OpCode::Mul
                | OpCode::Mod
                | OpCode::Div
                | OpCode::BitAnd
                | OpCode::BitOr
                | OpCode::BitXor
                | OpCode::ShiftLeft
                | OpCode::ShiftRight
                | OpCode::Less
                | OpCode::Greater
                | OpCode::Equal
                | OpCode::GetIndex => {
                    if reg_kinds.contains_key(&(op.rb as usize)) {
                        live_out_regs.insert(op.rb as usize);
                    }
                    if reg_kinds.contains_key(&(op.rc as usize)) {
                        live_out_regs.insert(op.rc as usize);
                    }
                    continue;
                }
                OpCode::SetProperty => {
                    if reg_kinds.contains_key(&(op.ra as usize)) {
                        live_out_regs.insert(op.ra as usize);
                    }
                    if reg_kinds.contains_key(&(op.rb as usize)) {
                        live_out_regs.insert(op.rb as usize);
                    }
                    continue;
                }
                OpCode::SetIndex => {
                    if reg_kinds.contains_key(&(op.ra as usize)) {
                        live_out_regs.insert(op.ra as usize);
                    }
                    if reg_kinds.contains_key(&(op.rb as usize)) {
                        live_out_regs.insert(op.rb as usize);
                    }
                    if reg_kinds.contains_key(&(op.rc as usize)) {
                        live_out_regs.insert(op.rc as usize);
                    }
                    continue;
                }
                OpCode::Call => {
                    let start = op.rb as usize;
                    let end = start + op.operand as usize;
                    for r in start..=end {
                        if reg_kinds.contains_key(&r) {
                            live_out_regs.insert(r);
                        }
                    }
                    continue;
                }
                _ => {
                    (&[], None)
                }
            };
            let _ = reads;
        }

        // Only require guarding upward-exposed reads at loop entry.
        // Any register read inside after a branch must also be in live_in_regs.
        let live_in_regs: Vec<usize> = upward_reads
            .into_iter()
            .filter(|r| reg_kinds.contains_key(r))
            .collect();

        // Any live-out register not guarded at entry and not definitely written on the header
        // exit path could hold an uninitialized/boxed value at exit; keep it safe by rejecting
        // the loop only if such a register exists (Wait: for `for` loops, loop counter & sum are
        // in `live_in_regs`, and `r_cond`/`r_tmp` are never in `live_out_regs` unless reused).
        let mut exit_def_ok = true;
        for &r in &live_out_regs {
            if !live_in_regs.contains(&r) && !def_prefix.contains(&r) {
                exit_def_ok = false;
                break;
            }
        }
        if !exit_def_ok {
            continue;
        }

        occupied.push((header, latch));
        plans.push(UnboxedLoopPlan {
            header,
            latch,
            exit_target,
            reg_kinds,
            live_in_regs,
            all_regs,
            const_ints,
            const_bools,
        });
    }

    plans
}
