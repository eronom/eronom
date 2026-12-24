use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, Block, InstBuilder, StackSlotData, StackSlotKind};
use cranelift_codegen::settings::{self, Configurable, Flags};
use cranelift_codegen::{isa, Context};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{default_libcall_names, FuncId, Linkage, Module};
use target_lexicon::Triple;

use crate::vm::bytecode::{Function, OpCode, RawScalarKind};
use crate::vm::execute::VM;
use crate::vm::gc::{
    array_layout_offsets, ArrayLayoutOffsets, GcData, GcObject,
    GC_CLOSURE_FN_OFFSET, GC_COLOR_BLACK_U8, GC_DATA_TAG_CLOSURE, GC_DATA_TAG_STRUCT,
    GC_OBJECT_COLOR_OFFSET, GC_OBJECT_DATA_TAG_OFFSET, GC_STRUCT_DESC_ID_OFFSET,
    GC_STRUCT_DESC_OFFSET, GC_STRUCT_FIELDS_CAP_OFFSET, GC_STRUCT_FIELDS_INLINE_OFFSET,
    GC_STRUCT_FIELDS_PTR_OFFSET,
};
use crate::vm::value::{
    PTR_MASK, TAG_ARRAY, TAG_FALSE, TAG_FUNCTION, TAG_METHOD_POP, TAG_METHOD_PUSH, TAG_NULL,
    TAG_NUMBER_MASK, TAG_OBJECT, TAG_RAW_PTR, TAG_TRUE,
};
use crate::vm::value::Value;
use crate::jit::feedback::{
    alloc_call_ic_slot, alloc_global_ic_cell, alloc_prop_ic_slot, clear_all_feedback_slots,
    CALL_IC_ENTRY_ARITY_OFFSET, CALL_IC_ENTRY_CALLEE_OFFSET, CALL_IC_ENTRY_CONSTS_OFFSET,
    CALL_IC_ENTRY_FLAGS_OFFSET, CALL_IC_ENTRY_JIT_OFFSET, CALL_IC_ENTRY_STRIDE,
    CALL_IC_LEN_OFFSET, CALL_IC_WAYS_OFFSET,
    GLOBAL_IC_VALUE_OFFSET, GLOBAL_IC_VERSION_OFFSET, GLOBAL_IC_VM_OFFSET,
    PROP_IC_ENTRY_FIELD_OFFSET, PROP_IC_ENTRY_SHAPE_OFFSET, PROP_IC_ENTRY_STRIDE,
    PROP_IC_LEN_OFFSET, PROP_IC_WAYS_OFFSET,
};
use crate::jit::loop_opt::{
    analyze_unboxed_loops, LoopRegKind, UnboxedLoopPlan, SAFE_I64_MAX, SAFE_I64_MIN,
};

pub type JitFn = unsafe extern "C" fn(
    vm: *mut VM,
    frame_slots: *mut Value,
    constants_ptr: *const Value,
    ip: usize,
    ip_out: *mut usize,
    dest_reg_out: *mut usize,
    func_reg_out: *mut usize,
    arg_count_out: *mut usize,
    ret_val_out: *mut Value,
) -> i64;

pub struct CraneliftJitEngine {
    pub module: JITModule,
    pub ctx: Context,
    pub fn_builder_ctx: FunctionBuilderContext,
    pub helper_funcs: HashMap<String, FuncId>,
    pub func_counter: usize,
    pub array_offsets: ArrayLayoutOffsets,
}

impl CraneliftJitEngine {
    pub fn new() -> anyhow::Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder.set("opt_level", "speed")?;
        flag_builder.set("is_pic", "false")?;
        #[cfg(not(debug_assertions))]
        {
            let _ = flag_builder.set("enable_verifier", "false");
        }
        let flags = Flags::new(flag_builder);

        let target_triple = Triple::host();
        let isa = isa::lookup(target_triple.clone())
            .map_err(|e| anyhow::anyhow!("Unsupported target architecture '{}': {}", target_triple, e))?
            .finish(flags)?;

        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
        register_vm_helpers(&mut builder);

        let mut module = JITModule::new(builder);
        let ctx = module.make_context();
        let fn_builder_ctx = FunctionBuilderContext::new();

        let helper_funcs = declare_vm_helpers(&mut module)?;

        Ok(Self {
            module,
            ctx,
            fn_builder_ctx,
            helper_funcs,
            func_counter: 0,
            array_offsets: array_layout_offsets(),
        })
    }

    pub fn compile_function(&mut self, func: &Function, func_obj: Option<*mut GcObject>) -> anyhow::Result<*const c_void> {
        let id = self.func_counter;
        self.func_counter += 1;
        let func_name = format!("clif_jit_fn_{}", id);

        let mut sig = self.module.make_signature();
        // 9 pointer/integer arguments matching JitFn
        for _ in 0..9 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));

        let func_id = self.module.declare_function(&func_name, Linkage::Export, &sig)?;
        let jit_sig_ref_sig = sig.clone();
        self.ctx.func.signature = sig;

        let num_regs = calculate_num_regs(func);
        let is_resume_target = calculate_resume_targets(func);

        let array_offsets = self.array_offsets;
        {
            let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.fn_builder_ctx);
            let mut helper_refs = HashMap::new();
            for (name, &fid) in &self.helper_funcs {
                let f_ref = self.module.declare_func_in_func(fid, builder.func);
                helper_refs.insert(name.as_str(), f_ref);
            }

            let self_fref = self.module.declare_func_in_func(func_id, builder.func);
            let jit_sig_ref = builder.import_signature(jit_sig_ref_sig);
            let caller_slots_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                3,
            ));
            let call_dest_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                3,
            ));

            let call_helper = |b: &mut FunctionBuilder, name: &str, args: &[cranelift_codegen::ir::Value]| {
                let f_ref = helper_refs[name];
                let call_inst = b.ins().call(f_ref, args);
                let results = b.inst_results(call_inst);
                if !results.is_empty() {
                    results[0]
                } else {
                    b.ins().iconst(types::I64, 0)
                }
            };

            let entry_block = builder.create_block();
            builder.append_block_params_for_function_params(entry_block);
            builder.switch_to_block(entry_block);

            let params = builder.block_params(entry_block).to_vec();
            let vm_val = params[0];
            let frame_slots_param = params[1];
            let _constants_ptr_val = params[2];
            let start_ip_val = params[3];
            let ip_out_val = params[4];
            let dest_reg_out_val = params[5];
            let func_reg_out_val = params[6];
            let arg_count_out_val = params[7];
            let ret_val_out_val = params[8];

            let frame_slots_var = builder.declare_var(types::I64);
            builder.def_var(frame_slots_var, frame_slots_param);
            builder.ins().stack_store(types::I64, frame_slots_param, caller_slots_slot, 0);

            let has_handlers = !func.chunk.handlers.is_empty();
            let reg_vars_for_err: std::cell::RefCell<Vec<cranelift_frontend::Variable>> =
                std::cell::RefCell::new(Vec::new());
            let mut reg_vars = Vec::with_capacity(num_regs);
            for _ in 0..num_regs {
                reg_vars.push(builder.declare_var(types::I64));
            }
            *reg_vars_for_err.borrow_mut() = reg_vars.clone();

            let check_vm_err = |b: &mut FunctionBuilder, err_pc: usize| {
                let flag = b.ins().load(types::I8, MemFlags::new(), vm_val, crate::vm::execute::types::VM_HAS_ERROR_FLAG_OFFSET);
                let is_err = b.ins().icmp_imm_s(IntCC::NotEqual, flag, 0);
                let err_blk = b.create_block();
                let ok_blk = b.create_block();
                b.ins().brif(is_err, err_blk, &[], ok_blk, &[]);

                b.switch_to_block(err_blk);
                if has_handlers {
                    let fs = b.use_var(frame_slots_var);
                    for (i, &rv) in reg_vars_for_err.borrow().iter().enumerate() {
                        let v = b.use_var(rv);
                        b.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                    }
                }
                let ip_c = b.ins().iconst(types::I64, err_pc as i64);
                b.ins().store(MemFlags::new(), ip_c, ip_out_val, 0);
                let null_val = b.ins().iconst(types::I64, TAG_NULL as i64);
                b.ins().store(MemFlags::new(), null_val, ret_val_out_val, 0);
                let err_status = b.ins().iconst(types::I64, -1);
                b.ins().return_(&[err_status]);

                b.switch_to_block(ok_blk);
            };

            let spills_upvalues = func.chunk.code.iter().any(|inst| {
                matches!(inst.op, OpCode::Closure | OpCode::CloseUpvalue)
            });

            // Load arguments into initial registers from frame_slots
            let null_const = builder.ins().iconst(types::I64, TAG_NULL as i64);
            for i in 0..num_regs {
                if i < func.arity {
                    let offset = (i * 8) as i32;
                    let arg_val = builder.ins().load(types::I64, cranelift_codegen::ir::MemFlagsData::new(), frame_slots_param, offset);
                    builder.def_var(reg_vars[i], arg_val);
                } else {
                    builder.def_var(reg_vars[i], null_const);
                }
            }

            // Analyze innermost pure numeric loops for header-guarded unboxed `i64` lowering.
            let unboxed_loops = analyze_unboxed_loops(func);
            let mut loop_preheaders: HashMap<usize, Block> = HashMap::new();
            let mut loop_by_header: HashMap<usize, &UnboxedLoopPlan> = HashMap::new();
            for plan in &unboxed_loops {
                let pre = builder.create_block();
                loop_preheaders.insert(plan.header, pre);
                loop_by_header.insert(plan.header, plan);
            }

            // Create basic blocks for branch and jump targets
            let mut block_map: HashMap<usize, Block> = HashMap::new();
            block_map.insert(0, builder.create_block());

            for (pc, inst) in func.chunk.code.iter().enumerate() {
                match inst.op {
                    OpCode::Jump => {
                        let target = (pc as i32 + 1 + inst.operand as i32) as usize;
                        block_map.entry(target).or_insert_with(|| builder.create_block());
                    }
                    OpCode::JumpIfFalse => {
                        let target = (pc as i32 + 1 + inst.operand as i32) as usize;
                        block_map.entry(target).or_insert_with(|| builder.create_block());
                        block_map.entry(pc + 1).or_insert_with(|| builder.create_block());
                    }
                    OpCode::Loop => {
                        let target = (pc as i32 + 1 - inst.operand as i32) as usize;
                        block_map.entry(target).or_insert_with(|| builder.create_block());
                        block_map.entry(pc + 1).or_insert_with(|| builder.create_block());
                    }
                    _ => {}
                }
                if is_resume_target[pc] {
                    block_map.entry(pc).or_insert_with(|| builder.create_block());
                }
            }

            // Dispatch resume targets via jump table (`Switch` lowers dense targets to `br_table`).
            let any_resume = is_resume_target.iter().any(|&b| b);
            if any_resume {
                let zero = builder.ins().iconst(types::I64, 0);
                let is_zero = builder.ins().icmp(IntCC::Equal, start_ip_val, zero);
                let resume_block = builder.create_block();
                builder.ins().brif(is_zero, block_map[&0], &[], resume_block, &[]);

                builder.switch_to_block(resume_block);
                let fs_resume = builder.use_var(frame_slots_var);
                for i in 0..num_regs {
                    let offset = (i * 8) as i32;
                    let val = builder.ins().load(types::I64, MemFlags::new(), fs_resume, offset);
                    builder.def_var(reg_vars[i], val);
                }
                let mut switch = Switch::new();
                for (&target, &blk) in &block_map {
                    if target > 0 && target < is_resume_target.len() && is_resume_target[target] {
                        let dest = loop_preheaders.get(&target).copied().unwrap_or(blk);
                        switch.set_entry(target as u128, dest);
                    }
                }
                let entry_dest = loop_preheaders.get(&0).copied().unwrap_or(block_map[&0]);
                switch.emit(&mut builder, start_ip_val, entry_dest);
            } else {
                let entry_dest = loop_preheaders.get(&0).copied().unwrap_or(block_map[&0]);
                builder.ins().jump(entry_dest, &[]);
            }

            let mut terminated = true;

            for (pc, inst) in func.chunk.code.iter().enumerate() {
                if let Some(&block) = block_map.get(&pc) {
                    if !terminated {
                        let fallthrough = loop_preheaders
                            .get(&pc)
                            .copied()
                            .filter(|_| pc > 0 && !loop_by_header.get(&pc).is_some_and(|p| pc - 1 >= p.header && pc - 1 <= p.latch))
                            .unwrap_or(block);
                        builder.ins().jump(fallthrough, &[]);
                    }
                    builder.switch_to_block(block);
                    terminated = false;
                }

                if terminated {
                    continue;
                }

                let ra = inst.ra as usize;
                let rb = inst.rb as usize;
                let rc = inst.rc as usize;
                let operand = inst.operand as usize;
                let in_try_handler = has_handlers && func.chunk.find_handler(pc).is_some();

                match inst.op {
                    OpCode::LoadConst => {
                        let v = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                        builder.def_var(reg_vars[ra], v);
                    }
                    OpCode::LoadNull => {
                        let v = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        builder.def_var(reg_vars[ra], v);
                    }
                    OpCode::LoadBool => {
                        let tag = if inst.rb != 0 { TAG_TRUE as i64 } else { TAG_FALSE as i64 };
                        let v = builder.ins().iconst(types::I64, tag);
                        builder.def_var(reg_vars[ra], v);
                    }
                    OpCode::Move => {
                        let v = builder.use_var(reg_vars[rb]);
                        builder.def_var(reg_vars[ra], v);
                    }
                    OpCode::Add => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let fres = builder.ins().fadd(fb, fc);
                        let ires = builder.ins().bitcast(types::I64, MemFlags::new(), fres);
                        let res_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, ires, tag_num_mask);

                        let valid_res_block = builder.create_block();
                        builder.ins().brif(res_is_num, valid_res_block, &[], slow_block, &[]);

                        builder.switch_to_block(valid_res_block);
                        builder.def_var(reg_vars[ra], ires);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_add", &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Sub => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let fres = builder.ins().fsub(fb, fc);
                        let ires = builder.ins().bitcast(types::I64, MemFlags::new(), fres);
                        let res_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, ires, tag_num_mask);

                        let valid_res_block = builder.create_block();
                        builder.ins().brif(res_is_num, valid_res_block, &[], slow_block, &[]);

                        builder.switch_to_block(valid_res_block);
                        builder.def_var(reg_vars[ra], ires);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_sub", &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Mul => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let fres = builder.ins().fmul(fb, fc);
                        let ires = builder.ins().bitcast(types::I64, MemFlags::new(), fres);
                        let res_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, ires, tag_num_mask);

                        let valid_res_block = builder.create_block();
                        builder.ins().brif(res_is_num, valid_res_block, &[], slow_block, &[]);

                        builder.switch_to_block(valid_res_block);
                        builder.def_var(reg_vars[ra], ires);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_mul", &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Div => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let fres = builder.ins().fdiv(fb, fc);
                        let ires = builder.ins().bitcast(types::I64, MemFlags::new(), fres);
                        let res_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, ires, tag_num_mask);

                        let valid_res_block = builder.create_block();
                        builder.ins().brif(res_is_num, valid_res_block, &[], slow_block, &[]);

                        builder.switch_to_block(valid_res_block);
                        builder.def_var(reg_vars[ra], ires);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_div", &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Mod => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let check_int_block = builder.create_block();
                        let fast_mod_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, check_int_block, &[], slow_block, &[]);

                        builder.switch_to_block(check_int_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let ib = builder.ins().fcvt_to_sint_sat(types::I64, fb);
                        let ic = builder.ins().fcvt_to_sint_sat(types::I64, fc);
                        let fb_rt = builder.ins().fcvt_from_sint(types::F64, ib);
                        let fc_rt = builder.ins().fcvt_from_sint(types::F64, ic);
                        let b_exact = builder.ins().fcmp(FloatCC::Equal, fb, fb_rt);
                        let c_exact = builder.ins().fcmp(FloatCC::Equal, fc, fc_rt);
                        // Restrict fast integer path to non-negative dividend (excluding -0.0) and positive divisor
                        // so remainder matches IEEE floating-point remainder bit-for-bit.
                        let b_nonneg = builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, ib, 0);
                        let neg_zero = builder.ins().iconst(types::I64, 0x8000_0000_0000_0000u64 as i64);
                        let b_not_negzero = builder.ins().icmp(IntCC::NotEqual, vb, neg_zero);
                        let c_pos = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, ic, 0);
                        let ok1 = builder.ins().band(b_exact, c_exact);
                        let ok2 = builder.ins().band(b_nonneg, b_not_negzero);
                        let ok3 = builder.ins().band(ok1, ok2);
                        let ok = builder.ins().band(ok3, c_pos);
                        builder.ins().brif(ok, fast_mod_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_mod_block);
                        let irem = builder.ins().srem(ib, ic);
                        let frem = builder.ins().fcvt_from_sint(types::F64, irem);
                        let res_bits = builder.ins().bitcast(types::I64, MemFlags::new(), frem);
                        builder.def_var(reg_vars[ra], res_bits);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_mod", &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Negate => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(b_is_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fres = builder.ins().fneg(fb);
                        let ires = builder.ins().bitcast(types::I64, MemFlags::new(), fres);
                        builder.def_var(reg_vars[ra], ires);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_negate", &[vm_val, vb]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Not => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let false_tag = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                        let null_tag = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        let true_tag = builder.ins().iconst(types::I64, TAG_TRUE as i64);

                        let is_false = builder.ins().icmp(IntCC::Equal, vb, false_tag);
                        let is_null = builder.ins().icmp(IntCC::Equal, vb, null_tag);
                        let is_falsey = builder.ins().bor(is_false, is_null);
                        let res = builder.ins().select(is_falsey, true_tag, false_tag);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::Equal => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let cmp = builder.ins().fcmp(FloatCC::Equal, fb, fc);
                        let true_tag = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                        let false_tag = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                        let res_bool = builder.ins().select(cmp, true_tag, false_tag);
                        builder.def_var(reg_vars[ra], res_bool);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_equal", &[vm_val, vb, vc]);
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Greater => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let cmp = builder.ins().fcmp(FloatCC::GreaterThan, fb, fc);
                        let true_tag = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                        let false_tag = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                        let res_bool = builder.ins().select(cmp, true_tag, false_tag);
                        builder.def_var(reg_vars[ra], res_bool);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_greater", &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::Less => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let cmp = builder.ins().fcmp(FloatCC::LessThan, fb, fc);
                        let true_tag = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                        let false_tag = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                        let res_bool = builder.ins().select(cmp, true_tag, false_tag);
                        builder.def_var(reg_vars[ra], res_bool);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_less", &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::BitAnd | OpCode::BitOr | OpCode::BitXor | OpCode::ShiftLeft | OpCode::ShiftRight => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let vc = builder.use_var(reg_vars[rc]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);
                        let c_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vc, tag_num_mask);
                        let both_num = builder.ins().band(b_is_num, c_is_num);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(both_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let fc = builder.ins().bitcast(types::F64, MemFlags::new(), vc);
                        let ib = builder.ins().fcvt_to_sint_sat(types::I64, fb);
                        let ic = builder.ins().fcvt_to_sint_sat(types::I64, fc);
                        let ires = match inst.op {
                            OpCode::BitAnd => builder.ins().band(ib, ic),
                            OpCode::BitOr => builder.ins().bor(ib, ic),
                            OpCode::BitXor => builder.ins().bxor(ib, ic),
                            OpCode::ShiftLeft => {
                                let sh = builder.ins().band_imm_u(ic, 63);
                                builder.ins().ishl(ib, sh)
                            }
                            OpCode::ShiftRight => {
                                let sh = builder.ins().band_imm_u(ic, 63);
                                builder.ins().sshr(ib, sh)
                            }
                            _ => unreachable!(),
                        };
                        let fres = builder.ins().fcvt_from_sint(types::F64, ires);
                        let res_bits = builder.ins().bitcast(types::I64, MemFlags::new(), fres);
                        builder.def_var(reg_vars[ra], res_bits);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let helper_name = match inst.op {
                            OpCode::BitAnd => "er_jit_bit_and",
                            OpCode::BitOr => "er_jit_bit_or",
                            OpCode::BitXor => "er_jit_bit_xor",
                            OpCode::ShiftLeft => "er_jit_shift_left",
                            OpCode::ShiftRight => "er_jit_shift_right",
                            _ => unreachable!(),
                        };
                        let res = call_helper(&mut builder, helper_name, &[vm_val, vb, vc]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::BitNot => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let b_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, vb, tag_num_mask);

                        let fast_block = builder.create_block();
                        let slow_block = builder.create_block();
                        let merge_block = builder.create_block();

                        builder.ins().brif(b_is_num, fast_block, &[], slow_block, &[]);

                        builder.switch_to_block(fast_block);
                        let fb = builder.ins().bitcast(types::F64, MemFlags::new(), vb);
                        let ib = builder.ins().fcvt_to_sint_sat(types::I64, fb);
                        let ires = builder.ins().bnot(ib);
                        let fres = builder.ins().fcvt_from_sint(types::F64, ires);
                        let res_bits = builder.ins().bitcast(types::I64, MemFlags::new(), fres);
                        builder.def_var(reg_vars[ra], res_bits);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(slow_block);
                        let res = call_helper(&mut builder, "er_jit_bit_not", &[vm_val, vb]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(merge_block);
                    }
                    OpCode::TypeOf => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let res = call_helper(&mut builder, "er_jit_typeof", &[vm_val, vb]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::ToIter => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let res = call_helper(&mut builder, "er_jit_to_iter", &[vm_val, vb]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::ArrayLen => {
                        let vb = builder.use_var(reg_vars[rb]);
                        let res = call_helper(&mut builder, "er_jit_array_len_op", &[vm_val, vb]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::DefineGlobal => {
                        let name_val = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                        let va = builder.use_var(reg_vars[ra]);
                        call_helper(&mut builder, "er_jit_define_global", &[vm_val, name_val, va]);
                    }
                    OpCode::GetGlobal => {
                        let is_self_fn_get = if let Some(ref fn_name) = func.name {
                            if let Some(c_val) = func.chunk.constants.get(operand as usize) {
                                c_val.as_str() == Some(fn_name.as_str()) && func_obj.is_some()
                            } else {
                                false
                            }
                        } else {
                            false
                        };

                        if is_self_fn_get {
                            let f_obj = func_obj.unwrap();
                            let self_val = Value::function(f_obj).0 as i64;
                            let self_const = builder.ins().iconst(types::I64, self_val);
                            builder.def_var(reg_vars[ra], self_const);
                        } else {
                            let name_val = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                            let cell_ptr_addr = alloc_global_ic_cell() as usize as i64;
                            let cell_ptr = builder.ins().iconst(types::I64, cell_ptr_addr);
                            let vm_ver = builder.ins().load(
                                types::I64,
                                MemFlags::new(),
                                vm_val,
                                crate::vm::execute::types::VM_GLOBALS_VERSION_OFFSET,
                            );
                            let cell_vm = builder.ins().load(types::I64, MemFlags::new(), cell_ptr, GLOBAL_IC_VM_OFFSET);
                            let cell_ver = builder.ins().load(types::I64, MemFlags::new(), cell_ptr, GLOBAL_IC_VERSION_OFFSET);
                            let same_vm = builder.ins().icmp(IntCC::Equal, cell_vm, vm_val);
                            let same_ver = builder.ins().icmp(IntCC::Equal, cell_ver, vm_ver);
                            let hit = builder.ins().band(same_vm, same_ver);

                            let hit_blk = builder.create_block();
                            let miss_blk = builder.create_block();
                            let merge_blk = builder.create_block();
                            builder.ins().brif(hit, hit_blk, &[], miss_blk, &[]);

                            builder.switch_to_block(hit_blk);
                            let cached_val = builder.ins().load(types::I64, MemFlags::new(), cell_ptr, GLOBAL_IC_VALUE_OFFSET);
                            builder.def_var(reg_vars[ra], cached_val);
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(miss_blk);
                            let res = call_helper(&mut builder, "er_jit_get_global_ic", &[vm_val, name_val, cell_ptr]);
                            if in_try_handler {
                                check_vm_err(&mut builder, pc);
                            }
                            builder.def_var(reg_vars[ra], res);
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(merge_blk);
                        }
                    }
                    OpCode::SetGlobal => {
                        let name_val = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                        let va = builder.use_var(reg_vars[ra]);
                        let err = call_helper(&mut builder, "er_jit_set_global", &[vm_val, va, name_val]);
                        let zero = builder.ins().iconst(types::I64, 0);
                        let is_err = builder.ins().icmp(IntCC::NotEqual, err, zero);
                        let err_block = builder.create_block();
                        let ok_block = builder.create_block();
                        builder.ins().brif(is_err, err_block, &[], ok_block, &[]);

                        builder.switch_to_block(err_block);
                        if has_handlers {
                            let fs = builder.use_var(frame_slots_var);
                            for i in 0..num_regs {
                                let v = builder.use_var(reg_vars[i]);
                                builder.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                            }
                        }
                        let ip_c = builder.ins().iconst(types::I64, pc as i64);
                        builder.ins().store(MemFlags::new(), ip_c, ip_out_val, 0);
                        let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        builder.ins().store(MemFlags::new(), null_val, ret_val_out_val, 0);
                        let err_status = builder.ins().iconst(types::I64, -1);
                        builder.ins().return_(&[err_status]);

                        builder.switch_to_block(ok_block);
                    }
                    OpCode::MakeArray => {
                        let count = inst.operand as usize;
                        let fs = builder.use_var(frame_slots_var);
                        for i in 0..count {
                            let v = builder.use_var(reg_vars[rb + i]);
                            builder.ins().store(MemFlags::new(), v, fs, ((rb + i) * 8) as i32);
                        }
                        let start_offset = builder.ins().iconst(types::I64, (rb * 8) as i64);
                        let start_ptr = builder.ins().iadd(fs, start_offset);
                        let count_const = builder.ins().iconst(types::I64, count as i64);
                        let res = call_helper(&mut builder, "er_jit_make_array", &[vm_val, start_ptr, count_const]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::MakeObject => {
                        let count = inst.operand as usize;
                        let fs = builder.use_var(frame_slots_var);
                        for i in 0..(2 * count) {
                            let v = builder.use_var(reg_vars[rb + i]);
                            builder.ins().store(MemFlags::new(), v, fs, ((rb + i) * 8) as i32);
                        }
                        let start_offset = builder.ins().iconst(types::I64, (rb * 8) as i64);
                        let start_ptr = builder.ins().iadd(fs, start_offset);
                        let count_const = builder.ins().iconst(types::I64, count as i64);
                        let res = call_helper(&mut builder, "er_jit_make_object", &[vm_val, start_ptr, count_const]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::GetProperty => {
                        let name_val = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                        let obj = builder.use_var(reg_vars[rb]);
                        let slot_ptr_addr = alloc_prop_ic_slot() as usize as i64;
                        let slot_ptr = builder.ins().iconst(types::I64, slot_ptr_addr);

                        let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                        let obj_tag = builder.ins().band(obj, tag_mask);
                        let expected_obj_tag = builder.ins().iconst(types::I64, TAG_OBJECT as i64);
                        let is_obj = builder.ins().icmp(IntCC::Equal, obj_tag, expected_obj_tag);

                        let check_struct_blk = builder.create_block();
                        let check_ic_blk = builder.create_block();
                        let hit_blk = builder.create_block();
                        let slow_blk = builder.create_block();
                        let merge_blk = builder.create_block();

                        let field_idx_var = builder.declare_var(types::I64);
                        let obj_ptr_var = builder.declare_var(types::I64);

                        builder.ins().brif(is_obj, check_struct_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(check_struct_blk);
                        let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                        let obj_ptr = builder.ins().band(obj, ptr_mask);
                        builder.def_var(obj_ptr_var, obj_ptr);
                        let data_tag = builder.ins().load(types::I8, MemFlags::new(), obj_ptr, GC_OBJECT_DATA_TAG_OFFSET);
                        let is_struct = builder.ins().icmp_imm_u(IntCC::Equal, data_tag, GC_DATA_TAG_STRUCT as i64);
                        builder.ins().brif(is_struct, check_ic_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(check_ic_blk);
                        let desc_ptr = builder.ins().load(types::I64, MemFlags::new(), obj_ptr, GC_STRUCT_DESC_OFFSET);
                        let desc_id = builder.ins().load(types::I32, MemFlags::new(), desc_ptr, GC_STRUCT_DESC_ID_OFFSET);
                        let ic_len = builder.ins().load(types::I8, MemFlags::new(), slot_ptr, PROP_IC_LEN_OFFSET);
                        for way in 0..4i32 {
                            let way_off = PROP_IC_WAYS_OFFSET + way * PROP_IC_ENTRY_STRIDE;
                            let next_check = if way < 3 { builder.create_block() } else { slow_blk };
                            let way_hit = builder.create_block();
                            if way == 0 {
                                let cached_id = builder.ins().load(types::I32, MemFlags::new(), slot_ptr, way_off + PROP_IC_ENTRY_SHAPE_OFFSET);
                                let matched = builder.ins().icmp(IntCC::Equal, desc_id, cached_id);
                                builder.ins().brif(matched, way_hit, &[], next_check, &[]);
                            } else {
                                let has_way = builder.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, ic_len, way as i64);
                                let cmp_blk = builder.create_block();
                                builder.ins().brif(has_way, cmp_blk, &[], slow_blk, &[]);
                                builder.switch_to_block(cmp_blk);
                                let cached_id = builder.ins().load(types::I32, MemFlags::new(), slot_ptr, way_off + PROP_IC_ENTRY_SHAPE_OFFSET);
                                let matched = builder.ins().icmp(IntCC::Equal, desc_id, cached_id);
                                builder.ins().brif(matched, way_hit, &[], next_check, &[]);
                            }
                            builder.switch_to_block(way_hit);
                            let fidx_32 = builder.ins().load(types::I32, MemFlags::new(), slot_ptr, way_off + PROP_IC_ENTRY_FIELD_OFFSET);
                            let fidx_64 = builder.ins().uextend(types::I64, fidx_32);
                            builder.def_var(field_idx_var, fidx_64);
                            builder.ins().jump(hit_blk, &[]);
                            if way < 3 {
                                builder.switch_to_block(next_check);
                            }
                        }

                        builder.switch_to_block(hit_blk);
                        let obj_p = builder.use_var(obj_ptr_var);
                        let fidx = builder.use_var(field_idx_var);
                        let cap = builder.ins().load(types::I32, MemFlags::new(), obj_p, GC_STRUCT_FIELDS_CAP_OFFSET);
                        let is_inline = builder.ins().icmp_imm_u(IntCC::Equal, cap, 0);
                        let inline_base = builder.ins().iadd_imm_s(obj_p, GC_STRUCT_FIELDS_INLINE_OFFSET as i64);
                        let heap_base = builder.ins().load(types::I64, MemFlags::new(), obj_p, GC_STRUCT_FIELDS_PTR_OFFSET);
                        let fields_base = builder.ins().select(is_inline, inline_base, heap_base);
                        let field_off = builder.ins().ishl_imm_u(fidx, 3);
                        let field_addr = builder.ins().iadd(fields_base, field_off);
                        let hit_val = builder.ins().load(types::I64, MemFlags::new(), field_addr, 0);
                        builder.def_var(reg_vars[ra], hit_val);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(slow_blk);
                        let res = call_helper(&mut builder, "er_jit_get_property_ic", &[vm_val, obj, name_val, slot_ptr]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(merge_blk);
                    }
                    OpCode::SetProperty => {
                        let name_val = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                        let obj = builder.use_var(reg_vars[ra]);
                        let val = builder.use_var(reg_vars[rb]);
                        let slot_ptr_addr = alloc_prop_ic_slot() as usize as i64;
                        let slot_ptr = builder.ins().iconst(types::I64, slot_ptr_addr);

                        let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                        let obj_tag = builder.ins().band(obj, tag_mask);
                        let expected_obj_tag = builder.ins().iconst(types::I64, TAG_OBJECT as i64);
                        let is_obj = builder.ins().icmp(IntCC::Equal, obj_tag, expected_obj_tag);

                        let check_struct_blk = builder.create_block();
                        let check_ic_blk = builder.create_block();
                        let hit_blk = builder.create_block();
                        let wb_blk = builder.create_block();
                        let slow_blk = builder.create_block();
                        let merge_blk = builder.create_block();

                        let field_idx_var = builder.declare_var(types::I64);
                        let obj_ptr_var = builder.declare_var(types::I64);

                        builder.ins().brif(is_obj, check_struct_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(check_struct_blk);
                        let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                        let obj_ptr = builder.ins().band(obj, ptr_mask);
                        builder.def_var(obj_ptr_var, obj_ptr);
                        let data_tag = builder.ins().load(types::I8, MemFlags::new(), obj_ptr, GC_OBJECT_DATA_TAG_OFFSET);
                        let is_struct = builder.ins().icmp_imm_u(IntCC::Equal, data_tag, GC_DATA_TAG_STRUCT as i64);
                        builder.ins().brif(is_struct, check_ic_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(check_ic_blk);
                        let desc_ptr = builder.ins().load(types::I64, MemFlags::new(), obj_ptr, GC_STRUCT_DESC_OFFSET);
                        let desc_id = builder.ins().load(types::I32, MemFlags::new(), desc_ptr, GC_STRUCT_DESC_ID_OFFSET);
                        let ic_len = builder.ins().load(types::I8, MemFlags::new(), slot_ptr, PROP_IC_LEN_OFFSET);
                        for way in 0..4i32 {
                            let way_off = PROP_IC_WAYS_OFFSET + way * PROP_IC_ENTRY_STRIDE;
                            let next_check = if way < 3 { builder.create_block() } else { slow_blk };
                            let way_hit = builder.create_block();
                            if way == 0 {
                                let cached_id = builder.ins().load(types::I32, MemFlags::new(), slot_ptr, way_off + PROP_IC_ENTRY_SHAPE_OFFSET);
                                let matched = builder.ins().icmp(IntCC::Equal, desc_id, cached_id);
                                builder.ins().brif(matched, way_hit, &[], next_check, &[]);
                            } else {
                                let has_way = builder.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, ic_len, way as i64);
                                let cmp_blk = builder.create_block();
                                builder.ins().brif(has_way, cmp_blk, &[], slow_blk, &[]);
                                builder.switch_to_block(cmp_blk);
                                let cached_id = builder.ins().load(types::I32, MemFlags::new(), slot_ptr, way_off + PROP_IC_ENTRY_SHAPE_OFFSET);
                                let matched = builder.ins().icmp(IntCC::Equal, desc_id, cached_id);
                                builder.ins().brif(matched, way_hit, &[], next_check, &[]);
                            }
                            builder.switch_to_block(way_hit);
                            let fidx_32 = builder.ins().load(types::I32, MemFlags::new(), slot_ptr, way_off + PROP_IC_ENTRY_FIELD_OFFSET);
                            let fidx_64 = builder.ins().uextend(types::I64, fidx_32);
                            builder.def_var(field_idx_var, fidx_64);
                            builder.ins().jump(hit_blk, &[]);
                            if way < 3 {
                                builder.switch_to_block(next_check);
                            }
                        }

                        builder.switch_to_block(hit_blk);
                        let obj_p = builder.use_var(obj_ptr_var);
                        let fidx = builder.use_var(field_idx_var);
                        let cap = builder.ins().load(types::I32, MemFlags::new(), obj_p, GC_STRUCT_FIELDS_CAP_OFFSET);
                        let is_inline = builder.ins().icmp_imm_u(IntCC::Equal, cap, 0);
                        let inline_base = builder.ins().iadd_imm_s(obj_p, GC_STRUCT_FIELDS_INLINE_OFFSET as i64);
                        let heap_base = builder.ins().load(types::I64, MemFlags::new(), obj_p, GC_STRUCT_FIELDS_PTR_OFFSET);
                        let fields_base = builder.ins().select(is_inline, inline_base, heap_base);
                        let field_off = builder.ins().ishl_imm_u(fidx, 3);
                        let field_addr = builder.ins().iadd(fields_base, field_off);
                        builder.ins().store(MemFlags::new(), val, field_addr, 0);

                        let color_byte = builder.ins().load(types::I8, MemFlags::new(), obj_p, GC_OBJECT_COLOR_OFFSET);
                        let is_black = builder.ins().icmp_imm_u(IntCC::Equal, color_byte, GC_COLOR_BLACK_U8 as i64);
                        builder.ins().brif(is_black, wb_blk, &[], merge_blk, &[]);

                        builder.switch_to_block(wb_blk);
                        call_helper(&mut builder, "er_jit_write_barrier", &[obj_p, val]);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(slow_blk);
                        call_helper(&mut builder, "er_jit_set_property_ic", &[vm_val, obj, val, name_val, slot_ptr]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(merge_blk);
                    }
                    OpCode::GetIndex => {
                        let obj = builder.use_var(reg_vars[rb]);
                        let idx = builder.use_var(reg_vars[rc]);

                        let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                        let obj_tag = builder.ins().band(obj, tag_mask);
                        let arr_tag = builder.ins().iconst(types::I64, TAG_ARRAY as i64);
                        let is_arr = builder.ins().icmp(IntCC::Equal, obj_tag, arr_tag);
                        let num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let is_num = builder.ins().icmp(IntCC::UnsignedLessThan, idx, num_mask);
                        let can_fast = builder.ins().band(is_arr, is_num);

                        let bounds_blk = builder.create_block();
                        let fast_blk = builder.create_block();
                        let slow_blk = builder.create_block();
                        let merge_blk = builder.create_block();
                        let idx_var = builder.declare_var(types::I64);
                        let arr_ptr_var = builder.declare_var(types::I64);

                        builder.ins().brif(can_fast, bounds_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(bounds_blk);
                        let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                        let arr_ptr = builder.ins().band(obj, ptr_mask);
                        builder.def_var(arr_ptr_var, arr_ptr);
                        let idx_f = builder.ins().bitcast(types::F64, MemFlags::new(), idx);
                        let idx_i = builder.ins().fcvt_to_sint_sat(types::I64, idx_f);
                        let idx_rt = builder.ins().fcvt_from_sint(types::F64, idx_i);
                        let is_exact = builder.ins().fcmp(FloatCC::Equal, idx_f, idx_rt);
                        let is_nonneg = builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, idx_i, 0);
                        let len = builder.ins().load(types::I64, MemFlags::new(), arr_ptr, array_offsets.len);
                        let in_len = builder.ins().icmp(IntCC::SignedLessThan, idx_i, len);
                        let ok1 = builder.ins().band(is_exact, is_nonneg);
                        let ok = builder.ins().band(ok1, in_len);
                        builder.def_var(idx_var, idx_i);
                        builder.ins().brif(ok, fast_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(fast_blk);
                        let ap = builder.use_var(arr_ptr_var);
                        let i_val = builder.use_var(idx_var);
                        let buf_ptr = builder.ins().load(types::I64, MemFlags::new(), ap, array_offsets.ptr);
                        let elem_off = builder.ins().ishl_imm_u(i_val, 3);
                        let elem_addr = builder.ins().iadd(buf_ptr, elem_off);
                        let elem_val = builder.ins().load(types::I64, MemFlags::new(), elem_addr, 0);
                        builder.def_var(reg_vars[ra], elem_val);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(slow_blk);
                        let res = call_helper(&mut builder, "er_jit_get_index", &[vm_val, obj, idx]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(merge_blk);
                    }
                    OpCode::SetIndex => {
                        let obj = builder.use_var(reg_vars[ra]);
                        let idx = builder.use_var(reg_vars[rb]);
                        let val = builder.use_var(reg_vars[rc]);

                        let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                        let obj_tag = builder.ins().band(obj, tag_mask);
                        let arr_tag = builder.ins().iconst(types::I64, TAG_ARRAY as i64);
                        let is_arr = builder.ins().icmp(IntCC::Equal, obj_tag, arr_tag);
                        let num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let is_num = builder.ins().icmp(IntCC::UnsignedLessThan, idx, num_mask);
                        let can_fast = builder.ins().band(is_arr, is_num);

                        let bounds_blk = builder.create_block();
                        let fast_blk = builder.create_block();
                        let wb_blk = builder.create_block();
                        let slow_blk = builder.create_block();
                        let merge_blk = builder.create_block();
                        let idx_var = builder.declare_var(types::I64);
                        let arr_ptr_var = builder.declare_var(types::I64);

                        builder.ins().brif(can_fast, bounds_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(bounds_blk);
                        let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                        let arr_ptr = builder.ins().band(obj, ptr_mask);
                        builder.def_var(arr_ptr_var, arr_ptr);
                        let idx_f = builder.ins().bitcast(types::F64, MemFlags::new(), idx);
                        let idx_i = builder.ins().fcvt_to_sint_sat(types::I64, idx_f);
                        let idx_rt = builder.ins().fcvt_from_sint(types::F64, idx_i);
                        let is_exact = builder.ins().fcmp(FloatCC::Equal, idx_f, idx_rt);
                        let is_nonneg = builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, idx_i, 0);
                        let len = builder.ins().load(types::I64, MemFlags::new(), arr_ptr, array_offsets.len);
                        let in_len = builder.ins().icmp(IntCC::SignedLessThan, idx_i, len);
                        let ok1 = builder.ins().band(is_exact, is_nonneg);
                        let ok = builder.ins().band(ok1, in_len);
                        builder.def_var(idx_var, idx_i);
                        builder.ins().brif(ok, fast_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(fast_blk);
                        let ap = builder.use_var(arr_ptr_var);
                        let i_val = builder.use_var(idx_var);
                        let buf_ptr = builder.ins().load(types::I64, MemFlags::new(), ap, array_offsets.ptr);
                        let elem_off = builder.ins().ishl_imm_u(i_val, 3);
                        let elem_addr = builder.ins().iadd(buf_ptr, elem_off);
                        builder.ins().store(MemFlags::new(), val, elem_addr, 0);

                        let color_byte = builder.ins().load(types::I8, MemFlags::new(), ap, GC_OBJECT_COLOR_OFFSET);
                        let is_black = builder.ins().icmp_imm_u(IntCC::Equal, color_byte, GC_COLOR_BLACK_U8 as i64);
                        builder.ins().brif(is_black, wb_blk, &[], merge_blk, &[]);

                        builder.switch_to_block(wb_blk);
                        call_helper(&mut builder, "er_jit_write_barrier", &[ap, val]);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(slow_blk);
                        call_helper(&mut builder, "er_jit_set_index", &[vm_val, obj, idx, val]);
                        if in_try_handler {
                            check_vm_err(&mut builder, pc);
                        }
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(merge_blk);
                    }
                    OpCode::DefineStruct => {
                        let name_val = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                        let fields_val = builder.ins().iconst(types::I64, func.chunk.constants[ra].0 as i64);
                        let methods_val = builder.ins().iconst(types::I64, func.chunk.constants[rb].0 as i64);
                        call_helper(&mut builder, "er_jit_define_struct", &[vm_val, name_val, fields_val, methods_val]);
                    }
                    OpCode::GetUpvalue => {
                        let idx_val = builder.ins().iconst(types::I64, operand as i64);
                        let res = call_helper(&mut builder, "er_jit_get_upvalue", &[vm_val, idx_val]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::SetUpvalue => {
                        let idx_val = builder.ins().iconst(types::I64, operand as i64);
                        let val = builder.use_var(reg_vars[ra]);
                        call_helper(&mut builder, "er_jit_set_upvalue", &[vm_val, idx_val, val]);
                    }
                    OpCode::Closure => {
                        let fs = builder.use_var(frame_slots_var);
                        for i in 0..num_regs {
                            let v = builder.use_var(reg_vars[i]);
                            builder.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                        }
                        let raw_fn_val = builder.ins().iconst(types::I64, func.chunk.constants[operand].0 as i64);
                        let res = call_helper(&mut builder, "er_jit_make_closure", &[vm_val, raw_fn_val]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::CloseUpvalue => {
                        let fs = builder.use_var(frame_slots_var);
                        for i in 0..num_regs {
                            let v = builder.use_var(reg_vars[i]);
                            builder.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                        }
                        let slot_val = builder.ins().iconst(types::I64, operand as i64);
                        call_helper(&mut builder, "er_jit_close_upvalues", &[vm_val, slot_val]);
                    }
                    OpCode::Jump => {
                        let target = (pc as i32 + 1 + inst.operand as i32) as usize;
                        let dest = loop_preheaders
                            .get(&target)
                            .copied()
                            .filter(|_| !loop_by_header.get(&target).is_some_and(|p| pc >= p.header && pc <= p.latch))
                            .unwrap_or(block_map[&target]);
                        builder.ins().jump(dest, &[]);
                        terminated = true;
                    }
                    OpCode::JumpIfFalse => {
                        let target = (pc as i32 + 1 + inst.operand as i32) as usize;
                        let cond = builder.use_var(reg_vars[ra]);
                        let false_tag = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                        let null_tag = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        let is_false = builder.ins().icmp(IntCC::Equal, cond, false_tag);
                        let is_null = builder.ins().icmp(IntCC::Equal, cond, null_tag);
                        let is_falsey = builder.ins().bor(is_false, is_null);
                        let t_dest = loop_preheaders
                            .get(&target)
                            .copied()
                            .filter(|_| !loop_by_header.get(&target).is_some_and(|p| pc >= p.header && pc <= p.latch))
                            .unwrap_or(block_map[&target]);
                        let f_dest = loop_preheaders
                            .get(&(pc + 1))
                            .copied()
                            .filter(|_| !loop_by_header.get(&(pc + 1)).is_some_and(|p| pc >= p.header && pc <= p.latch))
                            .unwrap_or(block_map[&(pc + 1)]);
                        builder.ins().brif(is_falsey, t_dest, &[], f_dest, &[]);
                        terminated = true;
                    }
                    OpCode::Loop => {
                        let target = (pc as i32 + 1 - inst.operand as i32) as usize;
                        let gc_flag_ptr = builder.ins().iconst(
                            types::I64,
                            (&crate::vm::gc::GC_NEEDS_STEP as *const std::sync::atomic::AtomicBool) as usize as i64,
                        );
                        let needs_gc = builder.ins().load(types::I8, MemFlags::new(), gc_flag_ptr, 0);
                        let do_gc = builder.ins().icmp_imm_s(IntCC::NotEqual, needs_gc, 0);
                        let gc_block = builder.create_block();
                        builder.ins().brif(do_gc, gc_block, &[], block_map[&target], &[]);

                        builder.switch_to_block(gc_block);
                        let fs = builder.use_var(frame_slots_var);
                        for i in 0..num_regs {
                            let v = builder.use_var(reg_vars[i]);
                            builder.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                        }
                        let ip_c = builder.ins().iconst(types::I64, target as i64);
                        builder.ins().store(MemFlags::new(), ip_c, ip_out_val, 0);
                        let gc_status = builder.ins().iconst(types::I64, 2);
                        builder.ins().return_(&[gc_status]);
                        terminated = true;
                    }
                    OpCode::Call => {
                        let callee = builder.use_var(reg_vars[rb]);
                        let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                        let callee_tag = builder.ins().band(callee, tag_mask);
                        let ptr_mask = builder.ins().iconst(types::I64, 0x0000_ffff_ffff_ffffu64 as i64);

                        let merge_block = builder.create_block();

                        // Fast-path: Inline Array Push if operand == 1
                        let check_pop_or_self_block = if operand == 1 {
                            let push_tag = builder.ins().iconst(types::I64, TAG_METHOD_PUSH as i64);
                            let is_push = builder.ins().icmp(IntCC::Equal, callee_tag, push_tag);
                            let push_block = builder.create_block();
                            let next_check_block = builder.create_block();
                            builder.ins().brif(is_push, push_block, &[], next_check_block, &[]);

                            builder.switch_to_block(push_block);
                            let obj_ptr = builder.ins().band(callee, ptr_mask);
                            let len = builder.ins().load(types::I64, MemFlags::new(), obj_ptr, array_offsets.len);
                            let cap = builder.ins().load(types::I64, MemFlags::new(), obj_ptr, array_offsets.cap);
                            let can_fit = builder.ins().icmp(IntCC::SignedLessThan, len, cap);
                            let fast_push_block = builder.create_block();
                            let fallback_push_block = builder.create_block();
                            builder.ins().brif(can_fit, fast_push_block, &[], fallback_push_block, &[]);

                            builder.switch_to_block(fast_push_block);
                            let buf_ptr = builder.ins().load(types::I64, MemFlags::new(), obj_ptr, array_offsets.ptr);
                            let elem_offset = builder.ins().ishl_imm_u(len, 3);
                            let elem_addr = builder.ins().iadd(buf_ptr, elem_offset);
                            let arg = builder.use_var(reg_vars[rb + 1]);
                            builder.ins().store(MemFlags::new(), arg, elem_addr, 0);
                            let new_len = builder.ins().iadd_imm_s(len, 1);
                            builder.ins().store(MemFlags::new(), new_len, obj_ptr, array_offsets.len);

                            let color_byte = builder.ins().load(types::I8, MemFlags::new(), obj_ptr, GC_OBJECT_COLOR_OFFSET);
                            let black_val = builder.ins().iconst(types::I8, GC_COLOR_BLACK_U8 as i64);
                            let is_black = builder.ins().icmp(IntCC::Equal, color_byte, black_val);
                            let wb_block = builder.create_block();
                            let after_wb_block = builder.create_block();
                            builder.ins().brif(is_black, wb_block, &[], after_wb_block, &[]);

                            builder.switch_to_block(wb_block);
                            call_helper(&mut builder, "er_jit_write_barrier", &[obj_ptr, arg]);
                            builder.ins().jump(after_wb_block, &[]);

                            builder.switch_to_block(after_wb_block);
                            let f_len = builder.ins().fcvt_from_sint(types::F64, new_len);
                            let res_push = builder.ins().bitcast(types::I64, MemFlags::new(), f_len);
                            builder.def_var(reg_vars[ra], res_push);
                            builder.ins().jump(merge_block, &[]);

                            builder.switch_to_block(fallback_push_block);
                            let res_fallback = call_helper(&mut builder, "er_jit_array_push", &[callee, arg]);
                            builder.def_var(reg_vars[ra], res_fallback);
                            builder.ins().jump(merge_block, &[]);

                            next_check_block
                        } else {
                            builder.current_block().unwrap()
                        };

                        // Fast-path: Inline Array Pop if operand == 0
                        let check_self_block = if operand == 0 {
                            if builder.current_block() != Some(check_pop_or_self_block) {
                                builder.switch_to_block(check_pop_or_self_block);
                            }
                            let pop_tag = builder.ins().iconst(types::I64, TAG_METHOD_POP as i64);
                            let is_pop = builder.ins().icmp(IntCC::Equal, callee_tag, pop_tag);
                            let pop_block = builder.create_block();
                            let next_check_block = builder.create_block();
                            builder.ins().brif(is_pop, pop_block, &[], next_check_block, &[]);

                            builder.switch_to_block(pop_block);
                            let obj_ptr = builder.ins().band(callee, ptr_mask);
                            let len = builder.ins().load(types::I64, MemFlags::new(), obj_ptr, array_offsets.len);
                            let zero = builder.ins().iconst(types::I64, 0);
                            let has_elems = builder.ins().icmp(IntCC::SignedGreaterThan, len, zero);
                            let pop_has_block = builder.create_block();
                            let pop_empty_block = builder.create_block();
                            builder.ins().brif(has_elems, pop_has_block, &[], pop_empty_block, &[]);

                            builder.switch_to_block(pop_has_block);
                            let new_len = builder.ins().iadd_imm_s(len, -1);
                            builder.ins().store(MemFlags::new(), new_len, obj_ptr, array_offsets.len);
                            let buf_ptr = builder.ins().load(types::I64, MemFlags::new(), obj_ptr, array_offsets.ptr);
                            let elem_offset = builder.ins().ishl_imm_u(new_len, 3);
                            let elem_addr = builder.ins().iadd(buf_ptr, elem_offset);
                            let pop_val = builder.ins().load(types::I64, MemFlags::new(), elem_addr, 0);
                            builder.def_var(reg_vars[ra], pop_val);
                            builder.ins().jump(merge_block, &[]);

                            builder.switch_to_block(pop_empty_block);
                            let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
                            builder.def_var(reg_vars[ra], null_val);
                            builder.ins().jump(merge_block, &[]);

                            next_check_block
                        } else {
                            check_pop_or_self_block
                        };

                        if builder.current_block() != Some(check_self_block) {
                            builder.switch_to_block(check_self_block);
                        }

                        let is_self_recurse_candidate = operand == func.arity && !func.is_async && !has_handlers && func_obj.is_some();
                        let not_self_call_block = builder.create_block();

                        if is_self_recurse_candidate {
                            let f_obj = func_obj.unwrap();
                            let self_val = Value::function(f_obj).0 as i64;
                            let func_obj_addr = f_obj as usize as i64;

                            let self_const = builder.ins().iconst(types::I64, self_val);
                            let is_self_direct = builder.ins().icmp(IntCC::Equal, callee, self_const);

                            let check_closure_block = builder.create_block();
                            let self_call_block = builder.create_block();

                            builder.ins().brif(is_self_direct, self_call_block, &[], check_closure_block, &[]);

                            builder.switch_to_block(check_closure_block);
                            let fn_tag = builder.ins().iconst(types::I64, TAG_FUNCTION as i64);
                            let is_fn = builder.ins().icmp(IntCC::Equal, callee_tag, fn_tag);
                            let check_data_block = builder.create_block();
                            builder.ins().brif(is_fn, check_data_block, &[], not_self_call_block, &[]);

                            builder.switch_to_block(check_data_block);
                            let callee_ptr = builder.ins().band(callee, ptr_mask);
                            let data_tag = builder.ins().load(types::I8, MemFlags::new(), callee_ptr, GC_OBJECT_DATA_TAG_OFFSET);
                            let closure_tag_val = builder.ins().iconst(types::I8, GC_DATA_TAG_CLOSURE as i64);
                            let is_closure = builder.ins().icmp(IntCC::Equal, data_tag, closure_tag_val);
                            let check_inner_fn_block = builder.create_block();
                            builder.ins().brif(is_closure, check_inner_fn_block, &[], not_self_call_block, &[]);

                            builder.switch_to_block(check_inner_fn_block);
                            let inner_fn = builder.ins().load(types::I64, MemFlags::new(), callee_ptr, GC_CLOSURE_FN_OFFSET);
                            let expected_fn = builder.ins().iconst(types::I64, func_obj_addr);
                            let is_same_fn = builder.ins().icmp(IntCC::Equal, inner_fn, expected_fn);
                            builder.ins().brif(is_same_fn, self_call_block, &[], not_self_call_block, &[]);

                            builder.switch_to_block(self_call_block);
                            let fs_self = builder.use_var(frame_slots_var);
                            for i in 0..operand {
                                let arg_v = builder.use_var(reg_vars[rb + 1 + i]);
                                let offset = ((rb + 1 + i) * 8) as i32;
                                builder.ins().store(MemFlags::new(), arg_v, fs_self, offset);
                            }
                            let callee_slots = builder.ins().iadd_imm_s(fs_self, ((rb + 1) * 8) as i64);
                            let zero = builder.ins().iconst(types::I64, 0);
                            let call_inst = builder.ins().call(self_fref, &[
                                vm_val,
                                callee_slots,
                                _constants_ptr_val,
                                zero,
                                ip_out_val,
                                dest_reg_out_val,
                                func_reg_out_val,
                                arg_count_out_val,
                                ret_val_out_val,
                            ]);
                            let status = builder.inst_results(call_inst)[0];

                            let one = builder.ins().iconst(types::I64, 1);
                            let is_normal_ret = builder.ins().icmp(IntCC::Equal, status, one);
                            let normal_ret_block = builder.create_block();
                            let not_normal_ret_block = builder.create_block();
                            builder.ins().brif(is_normal_ret, normal_ret_block, &[], not_normal_ret_block, &[]);

                            builder.switch_to_block(normal_ret_block);
                            let ret_val = builder.ins().load(types::I64, MemFlags::new(), ret_val_out_val, 0);
                            builder.def_var(reg_vars[ra], ret_val);
                            builder.ins().jump(merge_block, &[]);

                            builder.switch_to_block(not_normal_ret_block);
                            builder.ins().return_(&[status]);
                        } else {
                            builder.ins().jump(not_self_call_block, &[]);
                        }

                        builder.switch_to_block(not_self_call_block);
                        let call_ic_addr = alloc_call_ic_slot() as usize as i64;
                        let call_ic_ptr = builder.ins().iconst(types::I64, call_ic_addr);

                        let fn_tag_c = builder.ins().iconst(types::I64, TAG_FUNCTION as i64);
                        let is_fn_ic = builder.ins().icmp(IntCC::Equal, callee_tag, fn_tag_c);
                        let check_ic_blk = builder.create_block();
                        let leaf_hit_blk = builder.create_block();
                        let fast_bridge_blk = builder.create_block();
                        let yield_call_blk = builder.create_block();
                        builder.ins().brif(is_fn_ic, check_ic_blk, &[], yield_call_blk, &[]);

                        let ic_jit_var = builder.declare_var(types::I64);
                        let ic_consts_var = builder.declare_var(types::I64);

                        builder.switch_to_block(check_ic_blk);
                        let ic_callee_ptr = builder.ins().band(callee, ptr_mask);
                        let ic_len = builder.ins().load(types::I8, MemFlags::new(), call_ic_ptr, CALL_IC_LEN_OFFSET);
                        for way in 0..4i32 {
                            let way_off = CALL_IC_WAYS_OFFSET + way * CALL_IC_ENTRY_STRIDE;
                            let next_blk = if way < 3 { builder.create_block() } else { fast_bridge_blk };
                            let way_match_blk = builder.create_block();
                            let has_way = builder.ins().icmp_imm_u(IntCC::UnsignedGreaterThan, ic_len, way as i64);
                            let cmp_blk = builder.create_block();
                            builder.ins().brif(has_way, cmp_blk, &[], fast_bridge_blk, &[]);

                            builder.switch_to_block(cmp_blk);
                            let cached_callee = builder.ins().load(types::I64, MemFlags::new(), call_ic_ptr, way_off + CALL_IC_ENTRY_CALLEE_OFFSET);
                            let matched_ptr = builder.ins().icmp(IntCC::Equal, ic_callee_ptr, cached_callee);
                            builder.ins().brif(matched_ptr, way_match_blk, &[], next_blk, &[]);

                            builder.switch_to_block(way_match_blk);
                            let cached_flags = builder.ins().load(types::I32, MemFlags::new(), call_ic_ptr, way_off + CALL_IC_ENTRY_FLAGS_OFFSET);
                            let is_leaf_bit = builder.ins().band_imm_u(cached_flags, 2);
                            let is_leaf = builder.ins().icmp_imm_u(IntCC::NotEqual, is_leaf_bit, 0);
                            let cached_arity = builder.ins().load(types::I32, MemFlags::new(), call_ic_ptr, way_off + CALL_IC_ENTRY_ARITY_OFFSET);
                            let arity_ok = builder.ins().icmp_imm_u(IntCC::Equal, cached_arity, operand as i64);
                            let can_leaf = builder.ins().band(is_leaf, arity_ok);
                            let load_leaf_blk = builder.create_block();
                            builder.ins().brif(can_leaf, load_leaf_blk, &[], fast_bridge_blk, &[]);

                            builder.switch_to_block(load_leaf_blk);
                            let j_ptr = builder.ins().load(types::I64, MemFlags::new(), call_ic_ptr, way_off + CALL_IC_ENTRY_JIT_OFFSET);
                            let c_ptr = builder.ins().load(types::I64, MemFlags::new(), call_ic_ptr, way_off + CALL_IC_ENTRY_CONSTS_OFFSET);
                            builder.def_var(ic_jit_var, j_ptr);
                            builder.def_var(ic_consts_var, c_ptr);
                            builder.ins().jump(leaf_hit_blk, &[]);

                            if way < 3 {
                                builder.switch_to_block(next_blk);
                            }
                        }

                        // Direct inline call_indirect for pure non-allocating leaf functions.
                        builder.switch_to_block(leaf_hit_blk);
                        let fs_leaf = builder.use_var(frame_slots_var);
                        for i in 0..operand {
                            let arg_v = builder.use_var(reg_vars[rb + 1 + i]);
                            builder.ins().store(MemFlags::new(), arg_v, fs_leaf, ((rb + 1 + i) * 8) as i32);
                        }
                        let leaf_slots = builder.ins().iadd_imm_s(fs_leaf, ((rb + 1) * 8) as i64);
                        let j_ptr = builder.use_var(ic_jit_var);
                        let c_ptr = builder.use_var(ic_consts_var);
                        let zero_ip = builder.ins().iconst(types::I64, 0);
                        let leaf_call = builder.ins().call_indirect(jit_sig_ref, j_ptr, &[
                            vm_val,
                            leaf_slots,
                            c_ptr,
                            zero_ip,
                            ip_out_val,
                            dest_reg_out_val,
                            func_reg_out_val,
                            arg_count_out_val,
                            ret_val_out_val,
                        ]);
                        let leaf_status = builder.inst_results(leaf_call)[0];
                        let leaf_ok = builder.ins().icmp_imm_s(IntCC::Equal, leaf_status, 1);
                        let leaf_ret_blk = builder.create_block();
                        let leaf_err_blk = builder.create_block();
                        builder.ins().brif(leaf_ok, leaf_ret_blk, &[], leaf_err_blk, &[]);

                        builder.switch_to_block(leaf_ret_blk);
                        let leaf_ret = builder.ins().load(types::I64, MemFlags::new(), ret_val_out_val, 0);
                        builder.def_var(reg_vars[ra], leaf_ret);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(leaf_err_blk);
                        if has_handlers {
                            for i in 0..num_regs {
                                let v = builder.use_var(reg_vars[i]);
                                builder.ins().store(MemFlags::new(), v, fs_leaf, (i * 8) as i32);
                            }
                        }
                        let leaf_pc = builder.ins().iconst(types::I64, pc as i64);
                        builder.ins().store(MemFlags::new(), leaf_pc, ip_out_val, 0);
                        builder.ins().return_(&[leaf_status]);

                        // General compiled call bridge (handles closures, nested calls, GC, stack resize).
                        builder.switch_to_block(fast_bridge_blk);
                        let fs_bridge = builder.use_var(frame_slots_var);
                        for i in 0..num_regs {
                            let v = builder.use_var(reg_vars[i]);
                            builder.ins().store(MemFlags::new(), v, fs_bridge, (i * 8) as i32);
                        }
                        builder.ins().stack_store(types::I64, fs_bridge, caller_slots_slot, 0);
                        let caller_slots_io = builder.ins().stack_addr(types::I64, caller_slots_slot, 0);
                        let call_dest_addr = builder.ins().stack_addr(types::I64, call_dest_slot, 0);
                        let f_reg_c = builder.ins().iconst(types::I64, rb as i64);
                        let arg_cnt_c = builder.ins().iconst(types::I64, operand as i64);
                        let inst_idx_c = builder.ins().iconst(types::I64, pc as i64);
                        let dest_reg_c = builder.ins().iconst(types::I64, ra as i64);
                        let bridge_status = call_helper(
                            &mut builder,
                            "er_jit_call_fast_ic",
                            &[
                                vm_val,
                                callee,
                                f_reg_c,
                                arg_cnt_c,
                                caller_slots_io,
                                call_dest_addr,
                                inst_idx_c,
                                dest_reg_c,
                                call_ic_ptr,
                            ],
                        );
                        let bridge_ok = builder.ins().icmp_imm_s(IntCC::Equal, bridge_status, 0);
                        let bridge_ok_blk = builder.create_block();
                        let bridge_non_ok_blk = builder.create_block();
                        builder.ins().brif(bridge_ok, bridge_ok_blk, &[], bridge_non_ok_blk, &[]);

                        builder.switch_to_block(bridge_ok_blk);
                        let new_fs = builder.ins().stack_load(types::I64, types::I64, caller_slots_slot, 0);
                        builder.def_var(frame_slots_var, new_fs);
                        if spills_upvalues {
                            for i in 0..num_regs {
                                let reloaded = builder.ins().load(types::I64, MemFlags::new(), new_fs, (i * 8) as i32);
                                builder.def_var(reg_vars[i], reloaded);
                            }
                        }
                        let bridge_ret = builder.ins().stack_load(types::I64, types::I64, call_dest_slot, 0);
                        builder.def_var(reg_vars[ra], bridge_ret);
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(bridge_non_ok_blk);
                        let is_fallback = builder.ins().icmp_imm_s(IntCC::Equal, bridge_status, -1);
                        let bridge_err_or_susp = builder.create_block();
                        builder.ins().brif(is_fallback, yield_call_blk, &[], bridge_err_or_susp, &[]);

                        builder.switch_to_block(bridge_err_or_susp);
                        let is_suspend = builder.ins().icmp_imm_s(IntCC::Equal, bridge_status, -3);
                        let bridge_susp_blk = builder.create_block();
                        let bridge_err_blk = builder.create_block();
                        builder.ins().brif(is_suspend, bridge_susp_blk, &[], bridge_err_blk, &[]);

                        builder.switch_to_block(bridge_susp_blk);
                        let susp_st = builder.ins().iconst(types::I64, 3);
                        builder.ins().return_(&[susp_st]);

                        builder.switch_to_block(bridge_err_blk);
                        let err_fs = builder.ins().stack_load(types::I64, types::I64, caller_slots_slot, 0);
                        builder.def_var(frame_slots_var, err_fs);
                        let err_pc_c = builder.ins().iconst(types::I64, pc as i64);
                        builder.ins().store(MemFlags::new(), err_pc_c, ip_out_val, 0);
                        let null_ret = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        builder.ins().store(MemFlags::new(), null_ret, ret_val_out_val, 0);
                        let err_st = builder.ins().iconst(types::I64, -1);
                        builder.ins().return_(&[err_st]);

                        // YieldCall fallback for native functions, constructors, async callees, cold functions.
                        builder.switch_to_block(yield_call_blk);
                        let fs_yield = builder.use_var(frame_slots_var);
                        for i in 0..num_regs {
                            let v = builder.use_var(reg_vars[i]);
                            builder.ins().store(MemFlags::new(), v, fs_yield, (i * 8) as i32);
                        }
                        let ip_c = builder.ins().iconst(types::I64, pc as i64);
                        builder.ins().store(MemFlags::new(), ip_c, ip_out_val, 0);
                        let dest_c = builder.ins().iconst(types::I64, ra as i64);
                        builder.ins().store(MemFlags::new(), dest_c, dest_reg_out_val, 0);
                        let func_c = builder.ins().iconst(types::I64, rb as i64);
                        builder.ins().store(MemFlags::new(), func_c, func_reg_out_val, 0);
                        let args_c = builder.ins().iconst(types::I64, inst.operand as i64);
                        builder.ins().store(MemFlags::new(), args_c, arg_count_out_val, 0);
                        let ret_status = builder.ins().iconst(types::I64, 0);
                        builder.ins().return_(&[ret_status]);

                        builder.switch_to_block(merge_block);
                        terminated = false;
                    }
                    OpCode::Return => {
                        if spills_upvalues {
                            let fs = builder.use_var(frame_slots_var);
                            for i in 0..num_regs {
                                let v = builder.use_var(reg_vars[i]);
                                builder.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                            }
                        }
                        let ret_val = builder.use_var(reg_vars[ra]);
                        builder.ins().store(MemFlags::new(), ret_val, ret_val_out_val, 0);
                        // Return status 1 (YieldReturn)
                        let ret_status = builder.ins().iconst(types::I64, 1);
                        builder.ins().return_(&[ret_status]);
                        terminated = true;
                    }
                    OpCode::Await => {
                        let fs = builder.use_var(frame_slots_var);
                        for i in 0..num_regs {
                            let v = builder.use_var(reg_vars[i]);
                            builder.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                        }
                        let ip_c = builder.ins().iconst(types::I64, pc as i64);
                        builder.ins().store(MemFlags::new(), ip_c, ip_out_val, 0);
                        let func_c = builder.ins().iconst(types::I64, ra as i64);
                        builder.ins().store(MemFlags::new(), func_c, func_reg_out_val, 0);
                        // Return status 3 (YieldSuspend)
                        let ret_status = builder.ins().iconst(types::I64, 3);
                        builder.ins().return_(&[ret_status]);
                        terminated = true;
                    }
                    OpCode::Throw => {
                        let fs = builder.use_var(frame_slots_var);
                        for i in 0..num_regs {
                            let v = builder.use_var(reg_vars[i]);
                            builder.ins().store(MemFlags::new(), v, fs, (i * 8) as i32);
                        }
                        let thrown_val = builder.use_var(reg_vars[ra]);
                        builder.ins().store(MemFlags::new(), thrown_val, ret_val_out_val, 0);
                        let ip_c = builder.ins().iconst(types::I64, pc as i64);
                        builder.ins().store(MemFlags::new(), ip_c, ip_out_val, 0);
                        let ret_status = builder.ins().iconst(types::I64, -1);
                        builder.ins().return_(&[ret_status]);
                        terminated = true;
                    }
                    OpCode::StackAlloc => {
                        let sz_c = builder.ins().iconst(types::I64, operand as i64);
                        let al_c = builder.ins().iconst(types::I64, rb as i64);
                        let res = call_helper(&mut builder, "er_jit_stack_alloc", &[vm_val, sz_c, al_c]);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::RawAlloc => {
                        let cnt = builder.use_var(reg_vars[rb]);
                        let es_c = builder.ins().iconst(types::I64, operand.max(1) as i64);
                        let zero_c = builder.ins().iconst(types::I64, if (rc & 1) != 0 { 1 } else { 0 });
                        let res = call_helper(&mut builder, "er_jit_raw_alloc", &[vm_val, cnt, es_c, zero_c]);
                        check_vm_err(&mut builder, pc);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::RawFree => {
                        let ptr = builder.use_var(reg_vars[ra]);
                        call_helper(&mut builder, "er_jit_raw_free", &[vm_val, ptr]);
                        check_vm_err(&mut builder, pc);
                    }
                    OpCode::RawLoad => {
                        let meta = func.chunk.raw_ops[operand];
                        let base = builder.use_var(reg_vars[rb]);
                        let idx = if meta.has_index {
                            builder.use_var(reg_vars[rc])
                        } else {
                            builder.ins().iconst(types::I64, TAG_NULL as i64)
                        };
                        if meta.kind == RawScalarKind::StrSlice {
                            let packed = ((meta.kind as u64)
                                | if meta.has_index { 1u64 << 8 } else { 0 }
                                | ((meta.elem_size as u64) << 16)) as i64;
                            let packed_c = builder.ins().iconst(types::I64, packed);
                            let off_c = builder.ins().iconst(types::I64, meta.field_offset as i64);
                            let res = call_helper(
                                &mut builder,
                                "er_jit_raw_load",
                                &[vm_val, packed_c, off_c, base, idx],
                            );
                            check_vm_err(&mut builder, pc);
                            builder.def_var(reg_vars[ra], res);
                        } else {
                            let dbg_ptr = builder.ins().iconst(
                                types::I64,
                                eronom_core::debug_alloc::enabled_flag_ptr() as usize as i64,
                            );
                            let dbg_on = builder.ins().load(types::I8, MemFlags::new(), dbg_ptr, 0);
                            let dbg_off = builder.ins().icmp_imm_u(IntCC::Equal, dbg_on, 0);
                            let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                            let base_tag = builder.ins().band(base, tag_mask);
                            let raw_tag = builder.ins().iconst(types::I64, TAG_RAW_PTR as i64);
                            let is_raw = builder.ins().icmp(IntCC::Equal, base_tag, raw_tag);
                            let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                            let raw_ptr = builder.ins().band(base, ptr_mask);
                            let non_null = builder.ins().icmp_imm_u(IntCC::NotEqual, raw_ptr, 0);
                            let is_raw_nn = builder.ins().band(is_raw, non_null);
                            let ok_base = builder.ins().band(dbg_off, is_raw_nn);
                            let ok_all = if meta.has_index {
                                let num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                                let idx_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, idx, num_mask);
                                builder.ins().band(ok_base, idx_is_num)
                            } else {
                                ok_base
                            };

                            let fast_blk = builder.create_block();
                            let slow_blk = builder.create_block();
                            let merge_blk = builder.create_block();
                            builder.ins().brif(ok_all, fast_blk, &[], slow_blk, &[]);

                            builder.switch_to_block(fast_blk);
                            let addr = if meta.has_index {
                                let idx_f = builder.ins().bitcast(types::F64, MemFlags::new(), idx);
                                let idx_i = builder.ins().fcvt_to_sint_sat(types::I64, idx_f);
                                let elem_sz = builder.ins().iconst(types::I64, meta.elem_size.max(1) as i64);
                                let scaled = builder.ins().imul(idx_i, elem_sz);
                                let p1 = builder.ins().iadd(raw_ptr, scaled);
                                if meta.field_offset != 0 {
                                    builder.ins().iadd_imm_s(p1, meta.field_offset as i64)
                                } else {
                                    p1
                                }
                            } else if meta.field_offset != 0 {
                                builder.ins().iadd_imm_s(raw_ptr, meta.field_offset as i64)
                            } else {
                                raw_ptr
                            };
                            let loaded_val = match meta.kind {
                                RawScalarKind::I8 => {
                                    let v = builder.ins().sload8(types::I64, MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_sint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::U8 => {
                                    let v = builder.ins().uload8(types::I64, MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_uint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::I16 => {
                                    let v = builder.ins().sload16(types::I64, MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_sint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::U16 => {
                                    let v = builder.ins().uload16(types::I64, MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_uint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::I32 => {
                                    let v = builder.ins().sload32(MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_sint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::U32 => {
                                    let v = builder.ins().uload32(MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_uint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::I64 => {
                                    let v = builder.ins().load(types::I64, MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_sint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::U64 => {
                                    let v = builder.ins().load(types::I64, MemFlags::new(), addr, 0);
                                    let f = builder.ins().fcvt_from_uint(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::F32 => {
                                    let v = builder.ins().load(types::F32, MemFlags::new(), addr, 0);
                                    let f = builder.ins().fpromote(types::F64, v);
                                    builder.ins().bitcast(types::I64, MemFlags::new(), f)
                                }
                                RawScalarKind::F64 => {
                                    builder.ins().load(types::I64, MemFlags::new(), addr, 0)
                                }
                                RawScalarKind::Bool => {
                                    let v = builder.ins().uload8(types::I64, MemFlags::new(), addr, 0);
                                    let is_true = builder.ins().icmp_imm_u(IntCC::NotEqual, v, 0);
                                    let t_v = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                                    let f_v = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                                    builder.ins().select(is_true, t_v, f_v)
                                }
                                RawScalarKind::Ptr => {
                                    let p = builder.ins().load(types::I64, MemFlags::new(), addr, 0);
                                    let is_null = builder.ins().icmp_imm_u(IntCC::Equal, p, 0);
                                    let p_masked = builder.ins().band(p, ptr_mask);
                                    let tagged = builder.ins().bor(raw_tag, p_masked);
                                    let null_v = builder.ins().iconst(types::I64, TAG_NULL as i64);
                                    builder.ins().select(is_null, null_v, tagged)
                                }
                                RawScalarKind::StrSlice => unreachable!(),
                            };
                            builder.def_var(reg_vars[ra], loaded_val);
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(slow_blk);
                            let packed = ((meta.kind as u64)
                                | if meta.has_index { 1u64 << 8 } else { 0 }
                                | ((meta.elem_size as u64) << 16)) as i64;
                            let packed_c = builder.ins().iconst(types::I64, packed);
                            let off_c = builder.ins().iconst(types::I64, meta.field_offset as i64);
                            let res = call_helper(
                                &mut builder,
                                "er_jit_raw_load",
                                &[vm_val, packed_c, off_c, base, idx],
                            );
                            check_vm_err(&mut builder, pc);
                            builder.def_var(reg_vars[ra], res);
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(merge_blk);
                        }
                    }
                    OpCode::RawStore => {
                        let meta = func.chunk.raw_ops[operand];
                        let base = builder.use_var(reg_vars[ra]);
                        let val = builder.use_var(reg_vars[rb]);
                        let idx = if meta.has_index {
                            builder.use_var(reg_vars[rc])
                        } else {
                            builder.ins().iconst(types::I64, TAG_NULL as i64)
                        };
                        if meta.kind == RawScalarKind::StrSlice {
                            let packed = ((meta.kind as u64)
                                | if meta.has_index { 1u64 << 8 } else { 0 }
                                | ((meta.elem_size as u64) << 16)) as i64;
                            let packed_c = builder.ins().iconst(types::I64, packed);
                            let off_c = builder.ins().iconst(types::I64, meta.field_offset as i64);
                            call_helper(
                                &mut builder,
                                "er_jit_raw_store",
                                &[vm_val, packed_c, off_c, base, val, idx],
                            );
                            check_vm_err(&mut builder, pc);
                        } else {
                            let dbg_ptr = builder.ins().iconst(
                                types::I64,
                                eronom_core::debug_alloc::enabled_flag_ptr() as usize as i64,
                            );
                            let dbg_on = builder.ins().load(types::I8, MemFlags::new(), dbg_ptr, 0);
                            let dbg_off = builder.ins().icmp_imm_u(IntCC::Equal, dbg_on, 0);
                            let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                            let base_tag = builder.ins().band(base, tag_mask);
                            let raw_tag = builder.ins().iconst(types::I64, TAG_RAW_PTR as i64);
                            let is_raw = builder.ins().icmp(IntCC::Equal, base_tag, raw_tag);
                            let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                            let raw_ptr = builder.ins().band(base, ptr_mask);
                            let non_null = builder.ins().icmp_imm_u(IntCC::NotEqual, raw_ptr, 0);
                            let is_raw_nn = builder.ins().band(is_raw, non_null);
                            let ok_base = builder.ins().band(dbg_off, is_raw_nn);
                            let num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                            let ok_idx = if meta.has_index {
                                let idx_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, idx, num_mask);
                                builder.ins().band(ok_base, idx_is_num)
                            } else {
                                ok_base
                            };
                            let ok_val = match meta.kind {
                                RawScalarKind::Bool => ok_idx,
                                RawScalarKind::Ptr => {
                                    let null_tag = builder.ins().iconst(types::I64, TAG_NULL as i64);
                                    let val_is_null = builder.ins().icmp(IntCC::Equal, val, null_tag);
                                    let val_tag = builder.ins().band(val, tag_mask);
                                    let val_is_raw = builder.ins().icmp(IntCC::Equal, val_tag, raw_tag);
                                    let ok_ptr = builder.ins().bor(val_is_null, val_is_raw);
                                    builder.ins().band(ok_idx, ok_ptr)
                                }
                                _ => {
                                    let val_is_num = builder.ins().icmp(IntCC::UnsignedLessThan, val, num_mask);
                                    builder.ins().band(ok_idx, val_is_num)
                                }
                            };

                            let fast_blk = builder.create_block();
                            let slow_blk = builder.create_block();
                            let merge_blk = builder.create_block();
                            builder.ins().brif(ok_val, fast_blk, &[], slow_blk, &[]);

                            builder.switch_to_block(fast_blk);
                            let addr = if meta.has_index {
                                let idx_f = builder.ins().bitcast(types::F64, MemFlags::new(), idx);
                                let idx_i = builder.ins().fcvt_to_sint_sat(types::I64, idx_f);
                                let elem_sz = builder.ins().iconst(types::I64, meta.elem_size.max(1) as i64);
                                let scaled = builder.ins().imul(idx_i, elem_sz);
                                let p1 = builder.ins().iadd(raw_ptr, scaled);
                                if meta.field_offset != 0 {
                                    builder.ins().iadd_imm_s(p1, meta.field_offset as i64)
                                } else {
                                    p1
                                }
                            } else if meta.field_offset != 0 {
                                builder.ins().iadd_imm_s(raw_ptr, meta.field_offset as i64)
                            } else {
                                raw_ptr
                            };
                            match meta.kind {
                                RawScalarKind::I8 | RawScalarKind::U8 => {
                                    let f = builder.ins().bitcast(types::F64, MemFlags::new(), val);
                                    let i = builder.ins().fcvt_to_sint_sat(types::I64, f);
                                    builder.ins().istore8(MemFlags::new(), i, addr, 0);
                                }
                                RawScalarKind::I16 | RawScalarKind::U16 => {
                                    let f = builder.ins().bitcast(types::F64, MemFlags::new(), val);
                                    let i = builder.ins().fcvt_to_sint_sat(types::I64, f);
                                    builder.ins().istore16(MemFlags::new(), i, addr, 0);
                                }
                                RawScalarKind::I32 | RawScalarKind::U32 => {
                                    let f = builder.ins().bitcast(types::F64, MemFlags::new(), val);
                                    let i = builder.ins().fcvt_to_sint_sat(types::I64, f);
                                    builder.ins().istore32(MemFlags::new(), i, addr, 0);
                                }
                                RawScalarKind::I64 | RawScalarKind::U64 => {
                                    let f = builder.ins().bitcast(types::F64, MemFlags::new(), val);
                                    let i = builder.ins().fcvt_to_sint_sat(types::I64, f);
                                    builder.ins().store(MemFlags::new(), i, addr, 0);
                                }
                                RawScalarKind::F32 => {
                                    let f64_v = builder.ins().bitcast(types::F64, MemFlags::new(), val);
                                    let f32_v = builder.ins().fdemote(types::F32, f64_v);
                                    builder.ins().store(MemFlags::new(), f32_v, addr, 0);
                                }
                                RawScalarKind::F64 => {
                                    builder.ins().store(MemFlags::new(), val, addr, 0);
                                }
                                RawScalarKind::Bool => {
                                    let false_tag = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                                    let null_tag = builder.ins().iconst(types::I64, TAG_NULL as i64);
                                    let is_f = builder.ins().icmp(IntCC::Equal, val, false_tag);
                                    let is_n = builder.ins().icmp(IntCC::Equal, val, null_tag);
                                    let is_falsey = builder.ins().bor(is_f, is_n);
                                    let one = builder.ins().iconst(types::I8, 1);
                                    let zero = builder.ins().iconst(types::I8, 0);
                                    let b = builder.ins().select(is_falsey, zero, one);
                                    builder.ins().store(MemFlags::new(), b, addr, 0);
                                }
                                RawScalarKind::Ptr => {
                                    let null_tag = builder.ins().iconst(types::I64, TAG_NULL as i64);
                                    let is_n = builder.ins().icmp(IntCC::Equal, val, null_tag);
                                    let raw_v = builder.ins().band(val, ptr_mask);
                                    let zero = builder.ins().iconst(types::I64, 0);
                                    let p = builder.ins().select(is_n, zero, raw_v);
                                    builder.ins().store(MemFlags::new(), p, addr, 0);
                                }
                                RawScalarKind::StrSlice => unreachable!(),
                            }
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(slow_blk);
                            let packed = ((meta.kind as u64)
                                | if meta.has_index { 1u64 << 8 } else { 0 }
                                | ((meta.elem_size as u64) << 16)) as i64;
                            let packed_c = builder.ins().iconst(types::I64, packed);
                            let off_c = builder.ins().iconst(types::I64, meta.field_offset as i64);
                            call_helper(
                                &mut builder,
                                "er_jit_raw_store",
                                &[vm_val, packed_c, off_c, base, val, idx],
                            );
                            check_vm_err(&mut builder, pc);
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(merge_blk);
                        }
                    }
                    OpCode::RawPtrAdd => {
                        let base = builder.use_var(reg_vars[rb]);
                        let idx = builder.use_var(reg_vars[rc]);
                        let elem_size = operand.max(1) as i64;

                        let tag_mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000u64 as i64);
                        let base_tag = builder.ins().band(base, tag_mask);
                        let raw_tag = builder.ins().iconst(types::I64, TAG_RAW_PTR as i64);
                        let is_raw = builder.ins().icmp(IntCC::Equal, base_tag, raw_tag);
                        let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                        let raw_ptr = builder.ins().band(base, ptr_mask);
                        let non_null = builder.ins().icmp_imm_u(IntCC::NotEqual, raw_ptr, 0);
                        let num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
                        let is_num = builder.ins().icmp(IntCC::UnsignedLessThan, idx, num_mask);
                        let nn_num = builder.ins().band(non_null, is_num);
                        let ok = builder.ins().band(is_raw, nn_num);

                        let fast_blk = builder.create_block();
                        let slow_blk = builder.create_block();
                        let merge_blk = builder.create_block();
                        builder.ins().brif(ok, fast_blk, &[], slow_blk, &[]);

                        builder.switch_to_block(fast_blk);
                        let idx_f = builder.ins().bitcast(types::F64, MemFlags::new(), idx);
                        let idx_i = builder.ins().fcvt_to_sint_sat(types::I64, idx_f);
                        let es_c = builder.ins().iconst(types::I64, elem_size);
                        let byte_delta = builder.ins().imul(idx_i, es_c);
                        let new_ptr = builder.ins().iadd(raw_ptr, byte_delta);
                        let is_z = builder.ins().icmp_imm_u(IntCC::Equal, new_ptr, 0);
                        let new_masked = builder.ins().band(new_ptr, ptr_mask);
                        let tagged = builder.ins().bor(raw_tag, new_masked);
                        let null_v = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        let fast_res = builder.ins().select(is_z, null_v, tagged);
                        builder.def_var(reg_vars[ra], fast_res);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(slow_blk);
                        let es_s = builder.ins().iconst(types::I64, elem_size);
                        let res = call_helper(
                            &mut builder,
                            "er_jit_raw_ptr_add",
                            &[vm_val, base, idx, es_s],
                        );
                        check_vm_err(&mut builder, pc);
                        builder.def_var(reg_vars[ra], res);
                        builder.ins().jump(merge_blk, &[]);

                        builder.switch_to_block(merge_blk);
                    }
                    OpCode::RawMemCopy => {
                        let dst = builder.use_var(reg_vars[ra]);
                        let src = builder.use_var(reg_vars[rb]);
                        let bytes = builder.use_var(reg_vars[rc]);
                        let mode = builder.ins().iconst(types::I64, operand as i64);
                        call_helper(
                            &mut builder,
                            "er_jit_raw_memcpy",
                            &[vm_val, dst, src, bytes, mode],
                        );
                        check_vm_err(&mut builder, pc);
                    }
                    OpCode::RawRealloc => {
                        let old_ptr = builder.use_var(reg_vars[rb]);
                        let count = builder.use_var(reg_vars[rc]);
                        let es = builder.ins().iconst(types::I64, operand.max(1) as i64);
                        let res = call_helper(
                            &mut builder,
                            "er_jit_raw_realloc",
                            &[vm_val, old_ptr, count, es],
                        );
                        check_vm_err(&mut builder, pc);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::RawStrOp => {
                        let dst_v = builder.use_var(reg_vars[ra]);
                        let a0 = builder.use_var(reg_vars[rb]);
                        let a1 = builder.use_var(reg_vars[rc]);
                        let subop = builder.ins().iconst(types::I64, operand as i64);
                        let res = call_helper(
                            &mut builder,
                            "er_jit_raw_str_op",
                            &[vm_val, dst_v, a0, a1, subop],
                        );
                        check_vm_err(&mut builder, pc);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::RawArenaOp => {
                        let dst_v = builder.use_var(reg_vars[ra]);
                        let a0 = builder.use_var(reg_vars[rb]);
                        let a1 = builder.use_var(reg_vars[rc]);
                        let opnd = builder.ins().iconst(types::I64, operand as i64);
                        let res = call_helper(
                            &mut builder,
                            "er_jit_raw_arena_op",
                            &[vm_val, dst_v, a0, a1, opnd],
                        );
                        check_vm_err(&mut builder, pc);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::RawFixedBufOp => {
                        let dst_v = builder.use_var(reg_vars[ra]);
                        let a0 = builder.use_var(reg_vars[rb]);
                        let a1 = builder.use_var(reg_vars[rc]);
                        let opnd = builder.ins().iconst(types::I64, operand as i64);
                        let res = call_helper(
                            &mut builder,
                            "er_jit_raw_fb_op",
                            &[vm_val, dst_v, a0, a1, opnd],
                        );
                        check_vm_err(&mut builder, pc);
                        builder.def_var(reg_vars[ra], res);
                    }
                    OpCode::RawDebugOp => {
                        let subop = builder.ins().iconst(types::I64, operand as i64);
                        let res = call_helper(
                            &mut builder,
                            "er_jit_raw_debug_op",
                            &[vm_val, subop],
                        );
                        builder.def_var(reg_vars[ra], res);
                    }
                }
            }

            if !terminated {
                let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
                builder.ins().store(MemFlags::new(), null_val, ret_val_out_val, 0);
                let ret_status = builder.ins().iconst(types::I64, 1);
                builder.ins().return_(&[ret_status]);
            }

            // Emit header-guarded unboxed `i64` loop clones with `YieldDeopt` side exits.
            for plan in &unboxed_loops {
                let preheader_blk = loop_preheaders[&plan.header];
                let boxed_header_blk = block_map[&plan.header];
                let boxed_exit_blk = block_map[&plan.exit_target];
                emit_unboxed_loop(
                    &mut builder,
                    func,
                    plan,
                    preheader_blk,
                    boxed_header_blk,
                    boxed_exit_blk,
                    &reg_vars,
                    frame_slots_var,
                    ip_out_val,
                    num_regs,
                );
            }

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }

        self.module.define_function(func_id, &mut self.ctx)?;
        self.module.clear_context(&mut self.ctx);
        self.module.finalize_definitions()?;

        let code_ptr = self.module.get_finalized_function(func_id);
        Ok(code_ptr as *const c_void)
    }
}

type MemFlags = cranelift_codegen::ir::MemFlagsData;

#[allow(clippy::too_many_arguments)]
fn emit_unboxed_loop(
    builder: &mut FunctionBuilder,
    func: &Function,
    plan: &UnboxedLoopPlan,
    preheader_blk: Block,
    boxed_header_blk: Block,
    boxed_exit_blk: Block,
    reg_vars: &[cranelift_frontend::Variable],
    frame_slots_var: cranelift_frontend::Variable,
    ip_out_val: cranelift_codegen::ir::Value,
    num_regs: usize,
) {
    let rebox_val = |b: &mut FunctionBuilder, kind: LoopRegKind, uval: cranelift_codegen::ir::Value| {
        match kind {
            LoopRegKind::Int64 => {
                let f = b.ins().fcvt_from_sint(types::F64, uval);
                b.ins().bitcast(types::I64, MemFlags::new(), f)
            }
            LoopRegKind::Bool => {
                let is_t = b.ins().icmp_imm_u(IntCC::NotEqual, uval, 0);
                let t_tag = b.ins().iconst(types::I64, TAG_TRUE as i64);
                let f_tag = b.ins().iconst(types::I64, TAG_FALSE as i64);
                b.ins().select(is_t, t_tag, f_tag)
            }
        }
    };

    builder.switch_to_block(preheader_blk);
    let mut u_vars: HashMap<usize, cranelift_frontend::Variable> = HashMap::new();
    for &r in &plan.all_regs {
        let ty = match plan.reg_kinds[&r] {
            LoopRegKind::Int64 => types::I64,
            LoopRegKind::Bool => types::I8,
        };
        let v = builder.declare_var(ty);
        u_vars.insert(r, v);
    }

    // Guard every upward-exposed register once before entering the unboxed loop.
    let unbox_init_blk = builder.create_block();
    let tag_num_mask = builder.ins().iconst(types::I64, TAG_NUMBER_MASK as i64);
    let neg_zero = builder.ins().iconst(types::I64, 0x8000_0000_0000_0000u64 as i64);
    let safe_min_f = builder.ins().f64const(SAFE_I64_MIN as f64);
    let safe_max_f = builder.ins().f64const(SAFE_I64_MAX as f64);

    let mut pending_unbox: Vec<(usize, LoopRegKind, cranelift_codegen::ir::Value)> = Vec::new();
    for &r in &plan.live_in_regs {
        let kind = plan.reg_kinds[&r];
        let boxed = builder.use_var(reg_vars[r]);
        let next_guard = builder.create_block();
        match kind {
            LoopRegKind::Int64 => {
                let is_num = builder.ins().icmp(IntCC::UnsignedLessThan, boxed, tag_num_mask);
                let not_nz = builder.ins().icmp(IntCC::NotEqual, boxed, neg_zero);
                let g1 = builder.ins().band(is_num, not_nz);
                let check_exact = builder.create_block();
                builder.ins().brif(g1, check_exact, &[], boxed_header_blk, &[]);

                builder.switch_to_block(check_exact);
                let f = builder.ins().bitcast(types::F64, MemFlags::new(), boxed);
                let ge_min = builder.ins().fcmp(FloatCC::GreaterThanOrEqual, f, safe_min_f);
                let le_max = builder.ins().fcmp(FloatCC::LessThanOrEqual, f, safe_max_f);
                let in_range = builder.ins().band(ge_min, le_max);
                let i = builder.ins().fcvt_to_sint_sat(types::I64, f);
                let f_rt = builder.ins().fcvt_from_sint(types::F64, i);
                let is_exact = builder.ins().fcmp(FloatCC::Equal, f, f_rt);
                let ok = builder.ins().band(in_range, is_exact);
                builder.ins().brif(ok, next_guard, &[], boxed_header_blk, &[]);
                pending_unbox.push((r, kind, i));
            }
            LoopRegKind::Bool => {
                let t_tag = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                let f_tag = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                let is_t = builder.ins().icmp(IntCC::Equal, boxed, t_tag);
                let is_f = builder.ins().icmp(IntCC::Equal, boxed, f_tag);
                let ok = builder.ins().bor(is_t, is_f);
                let one_i8 = builder.ins().iconst(types::I8, 1);
                let zero_i8 = builder.ins().iconst(types::I8, 0);
                let b_val = builder.ins().select(is_t, one_i8, zero_i8);
                builder.ins().brif(ok, next_guard, &[], boxed_header_blk, &[]);
                pending_unbox.push((r, kind, b_val));
            }
        }
        builder.switch_to_block(next_guard);
    }
    builder.ins().jump(unbox_init_blk, &[]);

    builder.switch_to_block(unbox_init_blk);
    // Spill boxed registers once so any future deopt keeps non-loop & untouched temp slots exact.
    let fs_init = builder.use_var(frame_slots_var);
    for i in 0..num_regs {
        let v = builder.use_var(reg_vars[i]);
        builder.ins().store(MemFlags::new(), v, fs_init, (i * 8) as i32);
    }
    for &r in &plan.all_regs {
        match plan.reg_kinds[&r] {
            LoopRegKind::Int64 => {
                let z = builder.ins().iconst(types::I64, 0);
                builder.def_var(u_vars[&r], z);
            }
            LoopRegKind::Bool => {
                let z = builder.ins().iconst(types::I8, 0);
                builder.def_var(u_vars[&r], z);
            }
        }
    }
    for (r, _kind, val) in pending_unbox {
        builder.def_var(u_vars[&r], val);
    }

    // Create basic blocks for the unboxed loop body.
    let mut ublocks: HashMap<usize, Block> = HashMap::new();
    ublocks.insert(plan.header, builder.create_block());
    for pc in plan.header..=plan.latch {
        let op = func.chunk.code[pc];
        if op.op == OpCode::Jump {
            let t = (pc as i32 + 1 + op.operand as i32) as usize;
            if t >= plan.header && t <= plan.latch {
                ublocks.entry(t).or_insert_with(|| builder.create_block());
            }
        } else if op.op == OpCode::JumpIfFalse {
            let t = (pc as i32 + 1 + op.operand as i32) as usize;
            if t >= plan.header && t <= plan.latch {
                ublocks.entry(t).or_insert_with(|| builder.create_block());
            }
            if pc + 1 <= plan.latch {
                ublocks.entry(pc + 1).or_insert_with(|| builder.create_block());
            }
        }
    }
    let exit_rebox_blk = builder.create_block();
    let gc_rebox_blk = builder.create_block();
    let unboxed_header_blk = ublocks[&plan.header];
    builder.ins().jump(unboxed_header_blk, &[]);

    let live_in_set: std::collections::BTreeSet<usize> = plan.live_in_regs.iter().copied().collect();
    let mut written_in_block: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut safe_prefix_writes: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut saw_branch = false;
    let mut terminated = true;

    let emit_deopt_guard = |b: &mut FunctionBuilder,
                            cond_ok: cranelift_codegen::ir::Value,
                            deopt_pc: usize,
                            written: &std::collections::BTreeSet<usize>| {
        let deopt_blk = b.create_block();
        let cont_blk = b.create_block();
        b.ins().brif(cond_ok, cont_blk, &[], deopt_blk, &[]);

        b.switch_to_block(deopt_blk);
        let fs = b.use_var(frame_slots_var);
        for &r in &plan.all_regs {
            if live_in_set.contains(&r) || written.contains(&r) {
                let uval = b.use_var(u_vars[&r]);
                let boxed = rebox_val(b, plan.reg_kinds[&r], uval);
                b.ins().store(MemFlags::new(), boxed, fs, (r * 8) as i32);
            }
        }
        let ip_c = b.ins().iconst(types::I64, deopt_pc as i64);
        b.ins().store(MemFlags::new(), ip_c, ip_out_val, 0);
        let status_deopt = b.ins().iconst(types::I64, 4);
        b.ins().return_(&[status_deopt]);

        b.switch_to_block(cont_blk);
    };

    let check_safe_i64 = |b: &mut FunctionBuilder, v: cranelift_codegen::ir::Value| {
        let offset = b.ins().iconst(types::I64, SAFE_I64_MAX);
        let shifted = b.ins().iadd(v, offset);
        let span = b.ins().iconst(types::I64, 1i64 << 54);
        b.ins().icmp(IntCC::UnsignedLessThanOrEqual, shifted, span)
    };

    for pc in plan.header..=plan.latch {
        if let Some(&blk) = ublocks.get(&pc) {
            if !terminated {
                builder.ins().jump(blk, &[]);
            }
            builder.switch_to_block(blk);
            terminated = false;
            if pc != plan.header {
                written_in_block.clear();
            }
        }
        if terminated {
            continue;
        }
        let inst = func.chunk.code[pc];
        let ra = inst.ra as usize;
        let rb = inst.rb as usize;
        let rc = inst.rc as usize;
        match inst.op {
            OpCode::LoadConst => {
                let c = builder.ins().iconst(types::I64, plan.const_ints[&pc]);
                builder.def_var(u_vars[&ra], c);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::LoadBool => {
                let c = builder.ins().iconst(types::I8, if plan.const_bools[&pc] { 1 } else { 0 });
                builder.def_var(u_vars[&ra], c);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Move => {
                let v = builder.use_var(u_vars[&rb]);
                builder.def_var(u_vars[&ra], v);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Add => {
                let a = builder.use_var(u_vars[&rb]);
                let b_v = builder.use_var(u_vars[&rc]);
                let (res, ovf) = builder.ins().sadd_overflow(a, b_v);
                let no_ovf = builder.ins().icmp_imm_u(IntCC::Equal, ovf, 0);
                let in_safe = check_safe_i64(builder, res);
                let ok = builder.ins().band(no_ovf, in_safe);
                emit_deopt_guard(builder, ok, pc, &written_in_block);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Sub => {
                let a = builder.use_var(u_vars[&rb]);
                let b_v = builder.use_var(u_vars[&rc]);
                let (res, ovf) = builder.ins().ssub_overflow(a, b_v);
                let no_ovf = builder.ins().icmp_imm_u(IntCC::Equal, ovf, 0);
                let in_safe = check_safe_i64(builder, res);
                let ok = builder.ins().band(no_ovf, in_safe);
                emit_deopt_guard(builder, ok, pc, &written_in_block);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Mul => {
                let a = builder.use_var(u_vars[&rb]);
                let b_v = builder.use_var(u_vars[&rc]);
                let (res, ovf) = builder.ins().smul_overflow(a, b_v);
                let no_ovf = builder.ins().icmp_imm_u(IntCC::Equal, ovf, 0);
                let in_safe = check_safe_i64(builder, res);
                let ok = builder.ins().band(no_ovf, in_safe);
                emit_deopt_guard(builder, ok, pc, &written_in_block);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Mod => {
                let a = builder.use_var(u_vars[&rb]);
                let b_v = builder.use_var(u_vars[&rc]);
                let a_nonneg = builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, a, 0);
                let b_pos = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, b_v, 0);
                let ok = builder.ins().band(a_nonneg, b_pos);
                emit_deopt_guard(builder, ok, pc, &written_in_block);
                let res = builder.ins().srem(a, b_v);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Negate => {
                let a = builder.use_var(u_vars[&rb]);
                let not_zero = builder.ins().icmp_imm_s(IntCC::NotEqual, a, 0);
                emit_deopt_guard(builder, not_zero, pc, &written_in_block);
                let res = builder.ins().ineg(a);
                let in_safe = check_safe_i64(builder, res);
                emit_deopt_guard(builder, in_safe, pc, &written_in_block);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::BitAnd | OpCode::BitOr | OpCode::BitXor | OpCode::ShiftLeft | OpCode::ShiftRight => {
                let a = builder.use_var(u_vars[&rb]);
                let b_v = builder.use_var(u_vars[&rc]);
                let res = match inst.op {
                    OpCode::BitAnd => builder.ins().band(a, b_v),
                    OpCode::BitOr => builder.ins().bor(a, b_v),
                    OpCode::BitXor => builder.ins().bxor(a, b_v),
                    OpCode::ShiftLeft => {
                        let sh = builder.ins().band_imm_u(b_v, 63);
                        builder.ins().ishl(a, sh)
                    }
                    OpCode::ShiftRight => {
                        let sh = builder.ins().band_imm_u(b_v, 63);
                        builder.ins().sshr(a, sh)
                    }
                    _ => unreachable!(),
                };
                if inst.op == OpCode::ShiftLeft {
                    let in_safe = check_safe_i64(builder, res);
                    emit_deopt_guard(builder, in_safe, pc, &written_in_block);
                }
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::BitNot => {
                let a = builder.use_var(u_vars[&rb]);
                let res = builder.ins().bnot(a);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Less | OpCode::Greater | OpCode::Equal => {
                let a = builder.use_var(u_vars[&rb]);
                let b_v = builder.use_var(u_vars[&rc]);
                let cc = match inst.op {
                    OpCode::Less => IntCC::SignedLessThan,
                    OpCode::Greater => IntCC::SignedGreaterThan,
                    OpCode::Equal => IntCC::Equal,
                    _ => unreachable!(),
                };
                let cmp = builder.ins().icmp(cc, a, b_v);
                let res = builder.ins().uextend(types::I8, cmp);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Not => {
                let a = builder.use_var(u_vars[&rb]);
                let res = builder.ins().bxor_imm_u(a, 1);
                builder.def_var(u_vars[&ra], res);
                written_in_block.insert(ra);
                if !saw_branch {
                    safe_prefix_writes.insert(ra);
                }
            }
            OpCode::Jump => {
                saw_branch = true;
                let t = (pc as i32 + 1 + inst.operand as i32) as usize;
                let dest = if t == plan.exit_target { exit_rebox_blk } else { ublocks[&t] };
                builder.ins().jump(dest, &[]);
                terminated = true;
            }
            OpCode::JumpIfFalse => {
                saw_branch = true;
                let t = (pc as i32 + 1 + inst.operand as i32) as usize;
                let cond = builder.use_var(u_vars[&ra]);
                let is_false = builder.ins().icmp_imm_u(IntCC::Equal, cond, 0);
                let t_dest = if t == plan.exit_target { exit_rebox_blk } else { ublocks[&t] };
                let f_dest = if pc + 1 == plan.exit_target { exit_rebox_blk } else { ublocks[&(pc + 1)] };
                builder.ins().brif(is_false, t_dest, &[], f_dest, &[]);
                terminated = true;
            }
            OpCode::Loop => {
                let gc_flag_ptr = builder.ins().iconst(
                    types::I64,
                    (&crate::vm::gc::GC_NEEDS_STEP as *const std::sync::atomic::AtomicBool) as usize as i64,
                );
                let needs_gc = builder.ins().load(types::I8, MemFlags::new(), gc_flag_ptr, 0);
                let do_gc = builder.ins().icmp_imm_s(IntCC::NotEqual, needs_gc, 0);
                builder.ins().brif(do_gc, gc_rebox_blk, &[], unboxed_header_blk, &[]);
                terminated = true;
            }
            _ => unreachable!("Unexpected opcode in unboxed loop plan"),
        }
    }

    // GC safepoint re-box block.
    builder.switch_to_block(gc_rebox_blk);
    let fs_gc = builder.use_var(frame_slots_var);
    for &r in &plan.all_regs {
        if live_in_set.contains(&r) || safe_prefix_writes.contains(&r) {
            let uval = builder.use_var(u_vars[&r]);
            let boxed = rebox_val(builder, plan.reg_kinds[&r], uval);
            builder.ins().store(MemFlags::new(), boxed, fs_gc, (r * 8) as i32);
        }
    }
    let gc_ip = builder.ins().iconst(types::I64, plan.header as i64);
    builder.ins().store(MemFlags::new(), gc_ip, ip_out_val, 0);
    let gc_status = builder.ins().iconst(types::I64, 2);
    builder.ins().return_(&[gc_status]);

    // Normal exit re-box block.
    builder.switch_to_block(exit_rebox_blk);
    for &r in &plan.all_regs {
        if live_in_set.contains(&r) || safe_prefix_writes.contains(&r) {
            let uval = builder.use_var(u_vars[&r]);
            let boxed = rebox_val(builder, plan.reg_kinds[&r], uval);
            builder.def_var(reg_vars[r], boxed);
        }
    }
    builder.ins().jump(boxed_exit_blk, &[]);
}

fn declare_vm_helpers(module: &mut JITModule) -> anyhow::Result<HashMap<String, FuncId>> {
    let mut map = HashMap::new();

    let helpers_3_args = [
        "er_jit_add", "er_jit_sub", "er_jit_mul", "er_jit_div", "er_jit_mod",
        "er_jit_bit_and", "er_jit_bit_or", "er_jit_bit_xor", "er_jit_shift_left", "er_jit_shift_right",
        "er_jit_equal", "er_jit_greater", "er_jit_less", "er_jit_define_global", "er_jit_set_global",
        "er_jit_make_array", "er_jit_make_object", "er_jit_get_property", "er_jit_get_index", "er_jit_set_upvalue",
        "er_jit_stack_alloc", "er_jit_get_global_ic",
    ];

    for name in helpers_3_args {
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let fid = module.declare_function(name, Linkage::Import, &sig)?;
        map.insert(name.to_string(), fid);
    }

    let helpers_1_arg = [
        "er_jit_array_pop",
    ];

    for name in helpers_1_arg {
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let fid = module.declare_function(name, Linkage::Import, &sig)?;
        map.insert(name.to_string(), fid);
    }

    let helpers_2_args = [
        "er_jit_negate", "er_jit_not", "er_jit_bit_not", "er_jit_typeof", "er_jit_to_iter",
        "er_jit_array_len_op", "er_jit_get_global", "er_jit_get_upvalue",
        "er_jit_make_closure", "er_jit_close_upvalues",
        "er_jit_array_push", "er_jit_write_barrier",
        "er_jit_raw_free", "er_jit_raw_debug_op",
    ];

    for name in helpers_2_args {
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let fid = module.declare_function(name, Linkage::Import, &sig)?;
        map.insert(name.to_string(), fid);
    }

    let helpers_4_args = [
        "er_jit_set_property", "er_jit_set_index", "er_jit_define_struct",
        "er_jit_raw_alloc", "er_jit_raw_ptr_add", "er_jit_raw_realloc",
        "er_jit_get_property_ic",
    ];

    for name in helpers_4_args {
        let mut sig = module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let fid = module.declare_function(name, Linkage::Import, &sig)?;
        map.insert(name.to_string(), fid);
    }

    for name in [
        "er_jit_raw_memcpy",
        "er_jit_raw_load",
        "er_jit_raw_str_op",
        "er_jit_raw_arena_op",
        "er_jit_raw_fb_op",
        "er_jit_set_property_ic",
    ] {
        let mut sig = module.make_signature();
        for _ in 0..5 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let fid = module.declare_function(name, Linkage::Import, &sig)?;
        map.insert(name.to_string(), fid);
    }

    {
        let mut sig = module.make_signature();
        for _ in 0..6 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let fid = module.declare_function("er_jit_raw_store", Linkage::Import, &sig)?;
        map.insert("er_jit_raw_store".to_string(), fid);
    }

    {
        let mut sig = module.make_signature();
        for _ in 0..9 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let fid = module.declare_function("er_jit_call_fast_ic", Linkage::Import, &sig)?;
        map.insert("er_jit_call_fast_ic".to_string(), fid);
    }

    Ok(map)
}

fn register_vm_helpers(builder: &mut JITBuilder) {
    use crate::jit::helpers;

    let helpers: &[(&str, *const u8)] = &[
        ("er_jit_negate", helpers::er_jit_negate as *const u8),
        ("er_jit_not", helpers::er_jit_not as *const u8),
        ("er_jit_add", helpers::er_jit_add as *const u8),
        ("er_jit_sub", helpers::er_jit_sub as *const u8),
        ("er_jit_mul", helpers::er_jit_mul as *const u8),
        ("er_jit_div", helpers::er_jit_div as *const u8),
        ("er_jit_mod", helpers::er_jit_mod as *const u8),
        ("er_jit_bit_and", helpers::er_jit_bit_and as *const u8),
        ("er_jit_bit_or", helpers::er_jit_bit_or as *const u8),
        ("er_jit_bit_xor", helpers::er_jit_bit_xor as *const u8),
        ("er_jit_bit_not", helpers::er_jit_bit_not as *const u8),
        ("er_jit_shift_left", helpers::er_jit_shift_left as *const u8),
        ("er_jit_shift_right", helpers::er_jit_shift_right as *const u8),
        ("er_jit_typeof", helpers::er_jit_typeof as *const u8),
        ("er_jit_to_iter", helpers::er_jit_to_iter as *const u8),
        ("er_jit_array_len_op", helpers::er_jit_array_len_op as *const u8),
        ("er_jit_equal", helpers::er_jit_equal as *const u8),
        ("er_jit_greater", helpers::er_jit_greater as *const u8),
        ("er_jit_less", helpers::er_jit_less as *const u8),
        ("er_jit_define_global", helpers::er_jit_define_global as *const u8),
        ("er_jit_get_global", helpers::er_jit_get_global as *const u8),
        ("er_jit_get_global_ic", helpers::er_jit_get_global_ic as *const u8),
        ("er_jit_set_global", helpers::er_jit_set_global as *const u8),
        ("er_jit_make_array", helpers::er_jit_make_array as *const u8),
        ("er_jit_make_object", helpers::er_jit_make_object as *const u8),
        ("er_jit_get_property", helpers::er_jit_get_property as *const u8),
        ("er_jit_get_property_ic", helpers::er_jit_get_property_ic as *const u8),
        ("er_jit_set_property", helpers::er_jit_set_property as *const u8),
        ("er_jit_set_property_ic", helpers::er_jit_set_property_ic as *const u8),
        ("er_jit_get_index", helpers::er_jit_get_index as *const u8),
        ("er_jit_set_index", helpers::er_jit_set_index as *const u8),
        ("er_jit_call_fast", helpers::er_jit_call_fast as *const u8),
        ("er_jit_call_fast_ic", helpers::er_jit_call_fast_ic as *const u8),
        ("er_jit_call_non_vm", helpers::er_jit_call_non_vm as *const u8),
        ("er_jit_array_push", helpers::er_jit_array_push as *const u8),
        ("er_jit_array_pop", helpers::er_jit_array_pop as *const u8),
        ("er_jit_has_error", helpers::er_jit_has_error as *const u8),
        ("er_jit_needs_gc", helpers::er_jit_needs_gc as *const u8),
        ("er_jit_define_struct", helpers::er_jit_define_struct as *const u8),
        ("er_jit_get_upvalue", helpers::er_jit_get_upvalue as *const u8),
        ("er_jit_set_upvalue", helpers::er_jit_set_upvalue as *const u8),
        ("er_jit_make_closure", helpers::er_jit_make_closure as *const u8),
        ("er_jit_close_upvalues", helpers::er_jit_close_upvalues as *const u8),
        ("er_jit_await", helpers::er_jit_await as *const u8),
        ("er_jit_write_barrier", helpers::er_jit_write_barrier as *const u8),
        ("er_jit_stack_alloc", helpers::er_jit_stack_alloc as *const u8),
        ("er_jit_raw_alloc", helpers::er_jit_raw_alloc as *const u8),
        ("er_jit_raw_realloc", helpers::er_jit_raw_realloc as *const u8),
        ("er_jit_raw_free", helpers::er_jit_raw_free as *const u8),
        ("er_jit_raw_ptr_add", helpers::er_jit_raw_ptr_add as *const u8),
        ("er_jit_raw_memcpy", helpers::er_jit_raw_memcpy as *const u8),
        ("er_jit_raw_load", helpers::er_jit_raw_load as *const u8),
        ("er_jit_raw_store", helpers::er_jit_raw_store as *const u8),
        ("er_jit_raw_str_op", helpers::er_jit_raw_str_op as *const u8),
        ("er_jit_raw_arena_op", helpers::er_jit_raw_arena_op as *const u8),
        ("er_jit_raw_fb_op", helpers::er_jit_raw_fb_op as *const u8),
        ("er_jit_raw_debug_op", helpers::er_jit_raw_debug_op as *const u8),
    ];

    for &(name, ptr) in helpers {
        builder.symbol(name, ptr);
    }
}

fn calculate_num_regs(func: &Function) -> usize {
    let mut max_reg = 0;
    for inst in &func.chunk.code {
        max_reg = max_reg.max(inst.ra as usize).max(inst.rb as usize).max(inst.rc as usize);
        if inst.op == OpCode::Call || inst.op == OpCode::MakeArray {
            max_reg = max_reg.max(inst.rb as usize + inst.operand as usize);
        } else if inst.op == OpCode::MakeObject {
            max_reg = max_reg.max(inst.rb as usize + (inst.operand as usize * 2));
        }
    }
    (max_reg + 1).max(func.arity).max(1)
}

fn calculate_resume_targets(func: &Function) -> Vec<bool> {
    let mut targets = vec![false; func.chunk.code.len()];
    for (pc, inst) in func.chunk.code.iter().enumerate() {
        if matches!(inst.op, OpCode::Call | OpCode::Await) {
            if pc + 1 < targets.len() {
                targets[pc + 1] = true;
            }
        } else if inst.op == OpCode::Loop {
            let target = (pc as i32 + 1 - inst.operand as i32) as usize;
            if target < targets.len() {
                targets[target] = true;
            }
        }
    }
    targets
}

type JitCacheKey = (Vec<crate::vm::bytecode::Instruction>, Vec<u64>, Option<String>);

thread_local! {
    static CLIF_JIT_ENGINE: RefCell<Option<CraneliftJitEngine>> = const { RefCell::new(None) };
    static CLIF_JIT_CACHE: RefCell<HashMap<JitCacheKey, *const c_void>> = RefCell::new(HashMap::new());
}

pub fn get_or_init_clif_jit() -> *mut c_void {
    CLIF_JIT_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = Some(CraneliftJitEngine::new().expect("Failed to initialize Cranelift JIT engine"));
        }
        borrow.as_mut().unwrap() as *mut CraneliftJitEngine as *mut c_void
    })
}

fn func_bakes_self_ptr(func: &Function) -> bool {
    let has_self_get = func.name.as_deref().is_some_and(|fn_name| {
        func.chunk.code.iter().any(|inst| {
            inst.op == OpCode::GetGlobal
                && func
                    .chunk
                    .constants
                    .get(inst.operand as usize)
                    .and_then(|v| v.as_str())
                    == Some(fn_name)
        })
    });
    let has_self_call = !func.is_async
        && func
            .chunk
            .code
            .iter()
            .any(|inst| inst.op == OpCode::Call && inst.operand as usize == func.arity);
    has_self_get || has_self_call
}

pub fn clif_compile_function(_vm: &mut VM, func_obj: *mut GcObject) -> *const c_void {
    let func = match unsafe { &(*func_obj).data } {
        GcData::Function(f) => f,
        _ => panic!("Expected function object"),
    };

    if let Some(ptr) = func.jit_ptr.get() {
        return ptr;
    }

    let can_cache = !func_bakes_self_ptr(func);
    let cache_key = can_cache.then(|| {
        (
            func.chunk.code.clone(),
            func.chunk.constants.iter().map(|v| v.0).collect::<Vec<u64>>(),
            func.name.clone(),
        )
    });
    if let Some(ref key) = cache_key {
        let cached = CLIF_JIT_CACHE.with(|cache| cache.borrow().get(key).copied());
        if let Some(ptr) = cached {
            func.jit_ptr.set(Some(ptr));
            return ptr;
        }
    }

    CLIF_JIT_ENGINE.with(|cell| {
        let mut borrow = cell.borrow_mut();
        if borrow.is_none() {
            *borrow = Some(CraneliftJitEngine::new().expect("Failed to initialize Cranelift JIT engine"));
        }
        let engine = borrow.as_mut().unwrap();
        let code_ptr = engine.compile_function(func, Some(func_obj)).expect("Failed to compile function with Cranelift JIT");
        func.jit_ptr.set(Some(code_ptr));
        if let Some(key) = cache_key {
            CLIF_JIT_CACHE.with(|cache| cache.borrow_mut().insert(key, code_ptr));
        }
        code_ptr
    })
}

pub fn clif_reset_jit_state() {
    clear_all_feedback_slots();
    CLIF_JIT_CACHE.with(|cache| cache.borrow_mut().clear());
    CLIF_JIT_ENGINE.with(|cell| {
        *cell.borrow_mut() = None;
    });
}
