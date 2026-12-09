use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, AbiParam, InstBuilder, MemFlagsData, UserExternalName, UserFuncName};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{FuncId, Linkage, Module};

use eronom::jit::aot::ir::{EirInst, EirModule};
use eronom_core::bytecode::unpack_raw_pool_op;
use eronom_core::value::{PTR_MASK, TAG_STRING};
use eronom_core::RawScalarKind;

use super::CraneliftBackend;

// x86_64 Linux syscall: mmap(NULL, len /* rdi->rsi */, PROT_READ|PROT_WRITE, MAP_PRIVATE|MAP_ANONYMOUS, -1, 0)
pub(crate) const X86_64_SYS_MMAP_BYTES: &[u8] = &[
    0x48, 0x89, 0xfe,                         // mov %rdi, %rsi
    0x31, 0xff,                               // xor %edi, %edi
    0xba, 0x03, 0x00, 0x00, 0x00,             // mov $3, %edx
    0x41, 0xba, 0x22, 0x00, 0x00, 0x00,       // mov $0x22, %r10d
    0x49, 0xc7, 0xc0, 0xff, 0xff, 0xff, 0xff, // mov $-1, %r8
    0x45, 0x31, 0xc9,                         // xor %r9d, %r9d
    0xb8, 0x09, 0x00, 0x00, 0x00,             // mov $9, %eax (SYS_mmap)
    0x0f, 0x05,                               // syscall
    0xc3,                                     // ret
];

// x86_64 Linux syscall: munmap(addr /* rdi */, len /* rsi */)
pub(crate) const X86_64_SYS_MUNMAP_BYTES: &[u8] = &[
    0xb8, 0x0b, 0x00, 0x00, 0x00, // mov $11, %eax (SYS_munmap)
    0x0f, 0x05,                   // syscall
    0xc3,                         // ret
];

pub(crate) fn eir_uses_raw_memory_ops(eir: &EirModule) -> bool {
    eir.functions.iter().any(|f| {
        f.return_struct.is_some()
            || f.instructions.iter().any(|inst| {
                matches!(
                    inst,
                    EirInst::StackAlloc { .. }
                        | EirInst::RawAlloc { .. }
                        | EirInst::RawRealloc { .. }
                        | EirInst::RawFree { .. }
                        | EirInst::RawLoad { .. }
                        | EirInst::RawStore { .. }
                        | EirInst::PtrAdd { .. }
                        | EirInst::MemCopy { .. }
                        | EirInst::MemMove { .. }
                        | EirInst::MemSet { .. }
                        | EirInst::RawStrOp { .. }
                        | EirInst::RawArenaOp { .. }
                        | EirInst::RawFixedBufOp { .. }
                        | EirInst::RawDebugOp { .. }
                )
            })
    })
}

impl CraneliftBackend {
    pub(crate) fn declare_non_gc_raw_helpers(&mut self, eir: &EirModule) -> anyhow::Result<()> {
        if self.uses_gc_stub || !eir_uses_raw_memory_ops(eir) {
            return Ok(());
        }

        let memcpy_fid = self.define_ir_raw_memcpy()?;
        self.raw_memcpy_fid = Some(memcpy_fid);

        let memset_fid = self.define_ir_raw_memset()?;
        self.raw_memset_fid = Some(memset_fid);

        let strlen_fid = self.define_ir_cstr_len()?;
        self.cstr_len_fid = Some(strlen_fid);

        let is_windows =
            self.target_triple.operating_system == target_lexicon::OperatingSystem::Windows;
        let is_macos = matches!(
            self.target_triple.operating_system,
            target_lexicon::OperatingSystem::Darwin(_)
                | target_lexicon::OperatingSystem::MacOSX { .. }
        );

        let (alloc_fid, realloc_fid, free_fid) = if is_macos {
            self.define_macos_raw_alloc_free()?
        } else if !is_windows
            && self.target_triple.architecture == target_lexicon::Architecture::X86_64
        {
            self.define_linux_mmap_raw_alloc_free()?
        } else {
            self.define_fallback_raw_alloc_free()?
        };

        self.raw_alloc_fid = Some(alloc_fid);
        self.raw_realloc_fid = Some(realloc_fid);
        self.raw_free_fid = Some(free_fid);

        let memmove_fid = self.define_ir_raw_memmove(memcpy_fid)?;
        self.raw_memmove_fid = Some(memmove_fid);

        let str_op_fid = self.define_ir_raw_str_op(alloc_fid, free_fid, memcpy_fid, strlen_fid)?;
        self.raw_str_op_fid = Some(str_op_fid);

        let arena_op_fid = self.define_ir_raw_arena_op(alloc_fid, free_fid)?;
        self.raw_arena_op_fid = Some(arena_op_fid);

        let fb_op_fid = self.define_ir_raw_fb_op()?;
        self.raw_fb_op_fid = Some(fb_op_fid);
        Ok(())
    }

    fn define_linux_mmap_raw_alloc_free(&mut self) -> anyhow::Result<(FuncId, FuncId, FuncId)> {
        let mut mmap_sig = self.module.make_signature();
        mmap_sig.params.push(AbiParam::new(types::I64));
        mmap_sig.returns.push(AbiParam::new(types::I64));
        let mmap_fid = self
            .module
            .declare_function("er_sys_mmap", Linkage::Export, &mmap_sig)?;
        self.module
            .define_function_bytes(mmap_fid, 16, X86_64_SYS_MMAP_BYTES, &[])?;

        let mut munmap_sig = self.module.make_signature();
        munmap_sig.params.push(AbiParam::new(types::I64));
        munmap_sig.params.push(AbiParam::new(types::I64));
        munmap_sig.returns.push(AbiParam::new(types::I64));
        let munmap_fid =
            self.module
                .declare_function("er_sys_munmap", Linkage::Export, &munmap_sig)?;
        self.module
            .define_function_bytes(munmap_fid, 16, X86_64_SYS_MUNMAP_BYTES, &[])?;

        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();

        // er_raw_alloc(bytes: i64, zeroed: i64) -> i64
        let mut alloc_sig = self.module.make_signature();
        alloc_sig.params.push(AbiParam::new(types::I64));
        alloc_sig.params.push(AbiParam::new(types::I64));
        alloc_sig.returns.push(AbiParam::new(types::I64));
        let alloc_fid =
            self.module
                .declare_function("er_raw_alloc", Linkage::Export, &alloc_sig)?;
        ctx.func.signature = alloc_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(alloc_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let err_blk = builder.create_block();
            let ok_blk = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let req_bytes = builder.block_params(entry)[0];
            let min_bytes = builder.ins().iconst(types::I64, 16);
            let is_small = builder.ins().icmp(IntCC::SignedLessThan, req_bytes, min_bytes);
            let clamped = builder.ins().select(is_small, min_bytes, req_bytes);
            let total_bytes = builder.ins().iadd_imm_s(clamped, 16);

            let mmap_ref = self.module.declare_func_in_func(mmap_fid, builder.func);
            let mmap_call = builder.ins().call(mmap_ref, &[total_bytes]);
            let base_ptr = builder.inst_results(mmap_call)[0];

            let is_zero = builder.ins().icmp_imm_s(IntCC::Equal, base_ptr, 0);
            let err_thresh = builder.ins().iconst(types::I64, -4095_i64);
            let is_neg_err =
                builder
                    .ins()
                    .icmp(IntCC::UnsignedGreaterThanOrEqual, base_ptr, err_thresh);
            let is_err = builder.ins().bor(is_zero, is_neg_err);
            builder.ins().brif(is_err, err_blk, &[], ok_blk, &[]);

            builder.switch_to_block(err_blk);
            if let Some(exit_fid) = self.sys_exit_fid {
                let exit_ref = self.module.declare_func_in_func(exit_fid, builder.func);
                let one = builder.ins().iconst(types::I64, 1);
                builder.ins().call(exit_ref, &[one]);
            }
            let zero_ret = builder.ins().iconst(types::I64, 0);
            builder.ins().return_(&[zero_ret]);

            builder.switch_to_block(ok_blk);
            builder
                .ins()
                .store(MemFlagsData::new(), total_bytes, base_ptr, 0);
            let user_ptr = builder.ins().iadd_imm_s(base_ptr, 16);
            builder.ins().return_(&[user_ptr]);

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(alloc_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        // er_raw_free(ptr: i64)
        let mut free_sig = self.module.make_signature();
        free_sig.params.push(AbiParam::new(types::I64));
        let free_fid =
            self.module
                .declare_function("er_raw_free", Linkage::Export, &free_sig)?;
        ctx.func.signature = free_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(free_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let do_free = builder.create_block();
            let done = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let raw_ptr = builder.block_params(entry)[0];
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
            let ptr = builder.ins().band(raw_ptr, mask);
            let is_null = builder.ins().icmp_imm_s(IntCC::Equal, ptr, 0);
            builder.ins().brif(is_null, done, &[], do_free, &[]);

            builder.switch_to_block(do_free);
            let base_ptr = builder.ins().iadd_imm_s(ptr, -16);
            let total_bytes = builder
                .ins()
                .load(types::I64, MemFlagsData::new(), base_ptr, 0);
            let munmap_ref = self.module.declare_func_in_func(munmap_fid, builder.func);
            builder.ins().call(munmap_ref, &[base_ptr, total_bytes]);
            builder.ins().jump(done, &[]);

            builder.switch_to_block(done);
            builder.ins().return_(&[]);

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(free_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        // er_raw_realloc(old_ptr: i64, new_bytes: i64) -> i64
        let mut realloc_sig = self.module.make_signature();
        realloc_sig.params.push(AbiParam::new(types::I64));
        realloc_sig.params.push(AbiParam::new(types::I64));
        realloc_sig.returns.push(AbiParam::new(types::I64));
        let realloc_fid =
            self.module
                .declare_function("er_raw_realloc", Linkage::Export, &realloc_sig)?;
        ctx.func.signature = realloc_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(realloc_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let copy_old = builder.create_block();
            let loop_hdr = builder.create_block();
            let loop_body = builder.create_block();
            let after_copy = builder.create_block();
            builder.append_block_param(loop_hdr, types::I64);
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let raw_old = builder.block_params(entry)[0];
            let new_bytes = builder.block_params(entry)[1];
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
            let old_ptr = builder.ins().band(raw_old, mask);

            let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
            let z = builder.ins().iconst(types::I64, 0);
            let new_call = builder.ins().call(alloc_ref, &[new_bytes, z]);
            let new_ptr = builder.inst_results(new_call)[0];

            let is_old_null = builder.ins().icmp_imm_s(IntCC::Equal, old_ptr, 0);
            builder.ins().brif(is_old_null, after_copy, &[], copy_old, &[]);

            builder.switch_to_block(copy_old);
            let base_ptr = builder.ins().iadd_imm_s(old_ptr, -16);
            let old_total = builder.ins().load(types::I64, MemFlagsData::new(), base_ptr, 0);
            let old_cap = builder.ins().iadd_imm_s(old_total, -16);
            let old_smaller = builder.ins().icmp(IntCC::SignedLessThan, old_cap, new_bytes);
            let copy_len = builder.ins().select(old_smaller, old_cap, new_bytes);
            builder.ins().jump(loop_hdr, &[z.into()]);

            builder.switch_to_block(loop_hdr);
            let idx = builder.block_params(loop_hdr)[0];
            let cond = builder.ins().icmp(IntCC::SignedLessThan, idx, copy_len);
            builder.ins().brif(cond, loop_body, &[], after_copy, &[]);

            builder.switch_to_block(loop_body);
            let sp = builder.ins().iadd(old_ptr, idx);
            let dp = builder.ins().iadd(new_ptr, idx);
            let byte = builder.ins().load(types::I8, MemFlagsData::new(), sp, 0);
            builder.ins().store(MemFlagsData::new(), byte, dp, 0);
            let next = builder.ins().iadd_imm_s(idx, 1);
            builder.ins().jump(loop_hdr, &[next.into()]);

            builder.switch_to_block(after_copy);
            let free_ref = self.module.declare_func_in_func(free_fid, builder.func);
            builder.ins().call(free_ref, &[old_ptr]);
            builder.ins().return_(&[new_ptr]);

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(realloc_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        Ok((alloc_fid, realloc_fid, free_fid))
    }

    fn define_macos_raw_alloc_free(&mut self) -> anyhow::Result<(FuncId, FuncId, FuncId)> {
        let mut malloc_sig = self.module.make_signature();
        malloc_sig.params.push(AbiParam::new(types::I64));
        malloc_sig.returns.push(AbiParam::new(types::I64));
        let malloc_fid = self
            .module
            .declare_function("malloc", Linkage::Import, &malloc_sig)?;

        let mut calloc_sig = self.module.make_signature();
        calloc_sig.params.push(AbiParam::new(types::I64));
        calloc_sig.params.push(AbiParam::new(types::I64));
        calloc_sig.returns.push(AbiParam::new(types::I64));
        let calloc_fid = self
            .module
            .declare_function("calloc", Linkage::Import, &calloc_sig)?;

        let mut free_imp_sig = self.module.make_signature();
        free_imp_sig.params.push(AbiParam::new(types::I64));
        let free_imp_fid =
            self.module
                .declare_function("free", Linkage::Import, &free_imp_sig)?;

        let mut realloc_imp_sig = self.module.make_signature();
        realloc_imp_sig.params.push(AbiParam::new(types::I64));
        realloc_imp_sig.params.push(AbiParam::new(types::I64));
        realloc_imp_sig.returns.push(AbiParam::new(types::I64));
        let realloc_imp_fid =
            self.module
                .declare_function("realloc", Linkage::Import, &realloc_imp_sig)?;

        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();

        let mut alloc_sig = self.module.make_signature();
        alloc_sig.params.push(AbiParam::new(types::I64));
        alloc_sig.params.push(AbiParam::new(types::I64));
        alloc_sig.returns.push(AbiParam::new(types::I64));
        let alloc_fid =
            self.module
                .declare_function("er_raw_alloc", Linkage::Export, &alloc_sig)?;
        ctx.func.signature = alloc_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(alloc_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let zero_blk = builder.create_block();
            let uninit_blk = builder.create_block();
            let merge_blk = builder.create_block();
            builder.append_block_param(merge_blk, types::I64);
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let bytes = builder.block_params(entry)[0];
            let zeroed = builder.block_params(entry)[1];
            let one = builder.ins().iconst(types::I64, 1);
            let is_pos = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, bytes, 0);
            let safe_bytes = builder.ins().select(is_pos, bytes, one);
            let want_zero = builder.ins().icmp_imm_s(IntCC::NotEqual, zeroed, 0);
            builder.ins().brif(want_zero, zero_blk, &[], uninit_blk, &[]);

            builder.switch_to_block(zero_blk);
            let calloc_ref = self.module.declare_func_in_func(calloc_fid, builder.func);
            let c_call = builder.ins().call(calloc_ref, &[one, safe_bytes]);
            let c_res = builder.inst_results(c_call)[0];
            builder.ins().jump(merge_blk, &[c_res.into()]);

            builder.switch_to_block(uninit_blk);
            let malloc_ref = self.module.declare_func_in_func(malloc_fid, builder.func);
            let m_call = builder.ins().call(malloc_ref, &[safe_bytes]);
            let m_res = builder.inst_results(m_call)[0];
            builder.ins().jump(merge_blk, &[m_res.into()]);

            builder.switch_to_block(merge_blk);
            let ret_v = builder.block_params(merge_blk)[0];
            builder.ins().return_(&[ret_v]);

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(alloc_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        let mut free_sig = self.module.make_signature();
        free_sig.params.push(AbiParam::new(types::I64));
        let free_fid =
            self.module
                .declare_function("er_raw_free", Linkage::Export, &free_sig)?;
        ctx.func.signature = free_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(free_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let raw_ptr = builder.block_params(entry)[0];
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
            let ptr = builder.ins().band(raw_ptr, mask);
            let free_ref = self.module.declare_func_in_func(free_imp_fid, builder.func);
            builder.ins().call(free_ref, &[ptr]);
            builder.ins().return_(&[]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(free_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        let mut realloc_sig = self.module.make_signature();
        realloc_sig.params.push(AbiParam::new(types::I64));
        realloc_sig.params.push(AbiParam::new(types::I64));
        realloc_sig.returns.push(AbiParam::new(types::I64));
        let realloc_fid =
            self.module
                .declare_function("er_raw_realloc", Linkage::Export, &realloc_sig)?;
        ctx.func.signature = realloc_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(realloc_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let raw_ptr = builder.block_params(entry)[0];
            let new_bytes = builder.block_params(entry)[1];
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
            let ptr = builder.ins().band(raw_ptr, mask);
            let one = builder.ins().iconst(types::I64, 1);
            let is_pos = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, new_bytes, 0);
            let safe_bytes = builder.ins().select(is_pos, new_bytes, one);
            let r_ref = self.module.declare_func_in_func(realloc_imp_fid, builder.func);
            let c = builder.ins().call(r_ref, &[ptr, safe_bytes]);
            let res = builder.inst_results(c)[0];
            builder.ins().return_(&[res]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(realloc_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        Ok((alloc_fid, realloc_fid, free_fid))
    }

    fn define_fallback_raw_alloc_free(&mut self) -> anyhow::Result<(FuncId, FuncId, FuncId)> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();

        let mut alloc_sig = self.module.make_signature();
        alloc_sig.params.push(AbiParam::new(types::I64));
        alloc_sig.params.push(AbiParam::new(types::I64));
        alloc_sig.returns.push(AbiParam::new(types::I64));
        let alloc_fid =
            self.module
                .declare_function("er_raw_alloc", Linkage::Export, &alloc_sig)?;
        ctx.func.signature = alloc_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(alloc_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let z = builder.ins().iconst(types::I64, 0);
            builder.ins().return_(&[z]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(alloc_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        let mut free_sig = self.module.make_signature();
        free_sig.params.push(AbiParam::new(types::I64));
        let free_fid =
            self.module
                .declare_function("er_raw_free", Linkage::Export, &free_sig)?;
        ctx.func.signature = free_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(free_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            builder.ins().return_(&[]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(free_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        let mut realloc_sig = self.module.make_signature();
        realloc_sig.params.push(AbiParam::new(types::I64));
        realloc_sig.params.push(AbiParam::new(types::I64));
        realloc_sig.returns.push(AbiParam::new(types::I64));
        let realloc_fid =
            self.module
                .declare_function("er_raw_realloc", Linkage::Export, &realloc_sig)?;
        ctx.func.signature = realloc_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(realloc_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let z = builder.ins().iconst(types::I64, 0);
            builder.ins().return_(&[z]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(realloc_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);

        Ok((alloc_fid, realloc_fid, free_fid))
    }

    fn define_ir_raw_memmove(&mut self, memcpy_fid: FuncId) -> anyhow::Result<FuncId> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        let fid = self
            .module
            .declare_function("er_raw_memmove", Linkage::Export, &sig)?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let fwd_blk = builder.create_block();
            let bwd_hdr = builder.create_block();
            let bwd_body = builder.create_block();
            let done_blk = builder.create_block();
            builder.append_block_param(bwd_hdr, types::I64);
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let dst = builder.block_params(entry)[0];
            let src = builder.block_params(entry)[1];
            let bytes = builder.block_params(entry)[2];
            let non_pos = builder.ins().icmp_imm_s(IntCC::SignedLessThanOrEqual, bytes, 0);
            let same = builder.ins().icmp(IntCC::Equal, dst, src);
            let skip = builder.ins().bor(non_pos, same);
            let check_dir = builder.create_block();
            builder.ins().brif(skip, done_blk, &[], check_dir, &[]);

            builder.switch_to_block(check_dir);
            let dst_gt = builder.ins().icmp(IntCC::UnsignedGreaterThan, dst, src);
            builder.ins().brif(dst_gt, bwd_hdr, &[bytes.into()], fwd_blk, &[]);

            builder.switch_to_block(fwd_blk);
            let mc_ref = self.module.declare_func_in_func(memcpy_fid, builder.func);
            builder.ins().call(mc_ref, &[dst, src, bytes]);
            builder.ins().jump(done_blk, &[]);

            builder.switch_to_block(bwd_hdr);
            let rem = builder.block_params(bwd_hdr)[0];
            let has_more = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, rem, 0);
            builder.ins().brif(has_more, bwd_body, &[], done_blk, &[]);

            builder.switch_to_block(bwd_body);
            let idx = builder.ins().iadd_imm_s(rem, -1);
            let sp = builder.ins().iadd(src, idx);
            let dp = builder.ins().iadd(dst, idx);
            let byte = builder.ins().load(types::I8, MemFlagsData::new(), sp, 0);
            builder.ins().store(MemFlagsData::new(), byte, dp, 0);
            builder.ins().jump(bwd_hdr, &[idx.into()]);

            builder.switch_to_block(done_blk);
            builder.ins().return_(&[]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(fid)
    }

    fn define_ir_raw_str_op(
        &mut self,
        alloc_fid: FuncId,
        free_fid: FuncId,
        memcpy_fid: FuncId,
        strlen_fid: FuncId,
    ) -> anyhow::Result<FuncId> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();
        let mut sig = self.module.make_signature();
        for _ in 0..4 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let fid = self
            .module
            .declare_function("er_raw_str_op", Linkage::Export, &sig)?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let blk_concat = builder.create_block();
            let blk_from_cstr = builder.create_block();
            let blk_as_str = builder.create_block();
            let blk_free = builder.create_block();
            let blk_from_slice = builder.create_block();
            let blk_check_1 = builder.create_block();
            let blk_check_2 = builder.create_block();
            let blk_check_3 = builder.create_block();
            let blk_ret_zero = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let subop = builder.block_params(entry)[0];
            let dst = builder.block_params(entry)[1];
            let arg0 = builder.block_params(entry)[2];
            let arg1 = builder.block_params(entry)[3];
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
            let flags = MemFlagsData::new();

            let is0 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 0);
            builder.ins().brif(is0, blk_concat, &[], blk_check_1, &[]);
            builder.switch_to_block(blk_check_1);
            let is1 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 1);
            builder.ins().brif(is1, blk_from_cstr, &[], blk_check_2, &[]);
            builder.switch_to_block(blk_check_2);
            let is2 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 2);
            builder.ins().brif(is2, blk_as_str, &[], blk_check_3, &[]);
            builder.switch_to_block(blk_check_3);
            let is3 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 3);
            builder.ins().brif(is3, blk_free, &[], blk_from_slice, &[]);

            builder.switch_to_block(blk_concat);
            {
                let a_p = builder.ins().band(arg0, mask);
                let b_p = builder.ins().band(arg1, mask);
                let len_ref = self.module.declare_func_in_func(strlen_fid, builder.func);
                let c_la = builder.ins().call(len_ref, &[a_p]);
                let la = builder.inst_results(c_la)[0];
                let c_lb = builder.ins().call(len_ref, &[b_p]);
                let lb = builder.inst_results(c_lb)[0];
                let total = builder.ins().iadd(la, lb);
                let cap = builder.ins().iadd_imm_s(total, 1);
                let zero = builder.ins().iconst(types::I64, 0);
                let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
                let c_buf = builder.ins().call(alloc_ref, &[cap, zero]);
                let buf = builder.inst_results(c_buf)[0];
                let mc_ref = self.module.declare_func_in_func(memcpy_fid, builder.func);
                builder.ins().call(mc_ref, &[buf, a_p, la]);
                let dst_b = builder.ins().iadd(buf, la);
                builder.ins().call(mc_ref, &[dst_b, b_p, lb]);
                let nul_p = builder.ins().iadd(buf, total);
                let z8 = builder.ins().iconst(types::I8, 0);
                builder.ins().store(flags, z8, nul_p, 0);
                let d_p = builder.ins().band(dst, mask);
                builder.ins().store(flags, buf, d_p, 0);
                builder.ins().store(flags, total, d_p, 8);
                builder.ins().store(flags, cap, d_p, 16);
                builder.ins().return_(&[d_p]);
            }

            builder.switch_to_block(blk_from_cstr);
            {
                let s_p = builder.ins().band(arg0, mask);
                let len_ref = self.module.declare_func_in_func(strlen_fid, builder.func);
                let c_len = builder.ins().call(len_ref, &[s_p]);
                let len = builder.inst_results(c_len)[0];
                let cap = builder.ins().iadd_imm_s(len, 1);
                let zero = builder.ins().iconst(types::I64, 0);
                let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
                let c_buf = builder.ins().call(alloc_ref, &[cap, zero]);
                let buf = builder.inst_results(c_buf)[0];
                let mc_ref = self.module.declare_func_in_func(memcpy_fid, builder.func);
                builder.ins().call(mc_ref, &[buf, s_p, len]);
                let nul_p = builder.ins().iadd(buf, len);
                let z8 = builder.ins().iconst(types::I8, 0);
                builder.ins().store(flags, z8, nul_p, 0);
                let d_p = builder.ins().band(dst, mask);
                builder.ins().store(flags, buf, d_p, 0);
                builder.ins().store(flags, len, d_p, 8);
                builder.ins().store(flags, cap, d_p, 16);
                builder.ins().return_(&[d_p]);
            }

            builder.switch_to_block(blk_as_str);
            {
                let s_p = builder.ins().band(arg0, mask);
                let is_null = builder.ins().icmp_imm_s(IntCC::Equal, s_p, 0);
                let load_blk = builder.create_block();
                builder.ins().brif(is_null, blk_ret_zero, &[], load_blk, &[]);
                builder.switch_to_block(load_blk);
                let raw_p = builder.ins().load(types::I64, flags, s_p, 0);
                let p_masked = builder.ins().band(raw_p, mask);
                let p_null = builder.ins().icmp_imm_s(IntCC::Equal, p_masked, 0);
                let tag_blk = builder.create_block();
                builder.ins().brif(p_null, blk_ret_zero, &[], tag_blk, &[]);
                builder.switch_to_block(tag_blk);
                let str_tag = builder.ins().iconst(types::I64, TAG_STRING as i64);
                let tagged = builder.ins().bor(p_masked, str_tag);
                builder.ins().return_(&[tagged]);
            }

            builder.switch_to_block(blk_free);
            {
                let s_p = builder.ins().band(arg0, mask);
                let is_null = builder.ins().icmp_imm_s(IntCC::Equal, s_p, 0);
                let check_cap = builder.create_block();
                let do_free = builder.create_block();
                let zero_fields = builder.create_block();
                builder.ins().brif(is_null, blk_ret_zero, &[], check_cap, &[]);
                builder.switch_to_block(check_cap);
                let p = builder.ins().load(types::I64, flags, s_p, 0);
                let cap = builder.ins().load(types::I64, flags, s_p, 16);
                let has_cap = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, cap, 0);
                builder.ins().brif(has_cap, do_free, &[], zero_fields, &[]);
                builder.switch_to_block(do_free);
                let free_ref = self.module.declare_func_in_func(free_fid, builder.func);
                builder.ins().call(free_ref, &[p]);
                builder.ins().jump(zero_fields, &[]);
                builder.switch_to_block(zero_fields);
                let z = builder.ins().iconst(types::I64, 0);
                builder.ins().store(flags, z, s_p, 0);
                builder.ins().store(flags, z, s_p, 8);
                builder.ins().store(flags, z, s_p, 16);
                builder.ins().return_(&[z]);
            }

            builder.switch_to_block(blk_from_slice);
            {
                let sp = builder.ins().band(arg0, mask);
                let s_ptr = builder.ins().load(types::I64, flags, sp, 0);
                let p = builder.ins().band(s_ptr, mask);
                let len = builder.ins().load(types::I64, flags, sp, 8);
                let cap = builder.ins().iadd_imm_s(len, 1);
                let zero = builder.ins().iconst(types::I64, 0);
                let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
                let c_buf = builder.ins().call(alloc_ref, &[cap, zero]);
                let buf = builder.inst_results(c_buf)[0];
                let mc_ref = self.module.declare_func_in_func(memcpy_fid, builder.func);
                builder.ins().call(mc_ref, &[buf, p, len]);
                let nul_p = builder.ins().iadd(buf, len);
                let z8 = builder.ins().iconst(types::I8, 0);
                builder.ins().store(flags, z8, nul_p, 0);
                let d_p = builder.ins().band(dst, mask);
                builder.ins().store(flags, buf, d_p, 0);
                builder.ins().store(flags, len, d_p, 8);
                builder.ins().store(flags, cap, d_p, 16);
                builder.ins().return_(&[d_p]);
            }

            builder.switch_to_block(blk_ret_zero);
            {
                let z = builder.ins().iconst(types::I64, 0);
                builder.ins().return_(&[z]);
            }

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(fid)
    }

    fn define_ir_raw_arena_op(
        &mut self,
        alloc_fid: FuncId,
        free_fid: FuncId,
    ) -> anyhow::Result<FuncId> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();
        let mut sig = self.module.make_signature();
        for _ in 0..4 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let fid = self
            .module
            .declare_function("er_raw_arena_op", Linkage::Export, &sig)?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let blk_new = builder.create_block();
            let blk_check_1 = builder.create_block();
            let blk_alloc = builder.create_block();
            let blk_check_2 = builder.create_block();
            let blk_reset = builder.create_block();
            let blk_destroy = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let operand = builder.block_params(entry)[0];
            let dst = builder.block_params(entry)[1];
            let arg0 = builder.block_params(entry)[2];
            let arg1 = builder.block_params(entry)[3];
            let flags = MemFlagsData::new();
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);

            let s28 = builder.ins().ushr_imm_u(operand, 28);
            let subop = builder.ins().band_imm_u(s28, 0xf);
            let s20 = builder.ins().ushr_imm_u(operand, 20);
            let raw_align = builder.ins().band_imm_u(s20, 0xff);
            let raw_es = builder.ins().band_imm_u(operand, 0xf_ffff);
            let one = builder.ins().iconst(types::I64, 1);
            let is_es_zero = builder.ins().icmp_imm_s(IntCC::SignedLessThan, raw_es, 1);
            let elem_size = builder.ins().select(is_es_zero, one, raw_es);
            let is_al_zero = builder.ins().icmp_imm_s(IntCC::SignedLessThan, raw_align, 1);
            let align = builder.ins().select(is_al_zero, one, raw_align);

            let is0 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 0);
            builder.ins().brif(is0, blk_new, &[], blk_check_1, &[]);
            builder.switch_to_block(blk_check_1);
            let is1 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 1);
            builder.ins().brif(is1, blk_alloc, &[], blk_check_2, &[]);
            builder.switch_to_block(blk_check_2);
            let is2 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 2);
            builder.ins().brif(is2, blk_reset, &[], blk_destroy, &[]);

            builder.switch_to_block(blk_new);
            {
                let c64 = builder.ins().iconst(types::I64, 64);
                let small = builder.ins().icmp(IntCC::SignedLessThan, arg0, c64);
                let cap = builder.ins().select(small, c64, arg0);
                let slab_bytes = builder.ins().iadd_imm_s(cap, 16);
                let zero = builder.ins().iconst(types::I64, 0);
                let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
                let c_slab = builder.ins().call(alloc_ref, &[slab_bytes, zero]);
                let slab = builder.inst_results(c_slab)[0];
                builder.ins().store(flags, zero, slab, 0);
                builder.ins().store(flags, cap, slab, 8);
                let base = builder.ins().iadd_imm_s(slab, 16);
                let end = builder.ins().iadd(base, cap);
                let a_p = builder.ins().band(dst, mask);
                builder.ins().store(flags, slab, a_p, 0);
                builder.ins().store(flags, base, a_p, 8);
                builder.ins().store(flags, end, a_p, 16);
                builder.ins().store(flags, cap, a_p, 24);
                builder.ins().return_(&[a_p]);
            }

            builder.switch_to_block(blk_alloc);
            {
                let a_p = builder.ins().band(arg0, mask);
                let raw_bytes = builder.ins().imul(arg1, elem_size);
                let is_b0 = builder.ins().icmp_imm_s(IntCC::SignedLessThan, raw_bytes, 1);
                let bytes = builder.ins().select(is_b0, one, raw_bytes);
                let slabs = builder.ins().load(types::I64, flags, a_p, 0);
                let cursor = builder.ins().load(types::I64, flags, a_p, 8);
                let end = builder.ins().load(types::I64, flags, a_p, 16);
                let slab_size_raw = builder.ins().load(types::I64, flags, a_p, 24);
                let c64 = builder.ins().iconst(types::I64, 64);
                let ss_small = builder.ins().icmp(IntCC::SignedLessThan, slab_size_raw, c64);
                let slab_size = builder.ins().select(ss_small, c64, slab_size_raw);

                let a_m1 = builder.ins().iadd_imm_s(align, -1);
                let not_am1 = builder.ins().bnot(a_m1);
                let cur_plus = builder.ins().iadd(cursor, a_m1);
                let aligned = builder.ins().band(cur_plus, not_am1);
                let next_cur = builder.ins().iadd(aligned, bytes);

                let has_slab = builder.ins().icmp_imm_s(IntCC::NotEqual, slabs, 0);
                let fits = builder.ins().icmp(IntCC::UnsignedLessThanOrEqual, next_cur, end);
                let fast_ok = builder.ins().band(has_slab, fits);
                let fast_blk = builder.create_block();
                let slow_blk = builder.create_block();
                builder.ins().brif(fast_ok, fast_blk, &[], slow_blk, &[]);

                builder.switch_to_block(fast_blk);
                builder.ins().store(flags, next_cur, a_p, 8);
                builder.ins().return_(&[aligned]);

                builder.switch_to_block(slow_blk);
                let need = builder.ins().iadd(bytes, align);
                let ss_smaller = builder.ins().icmp(IntCC::SignedLessThan, slab_size, need);
                let new_cap = builder.ins().select(ss_smaller, need, slab_size);
                let slab_bytes = builder.ins().iadd_imm_s(new_cap, 16);
                let zero = builder.ins().iconst(types::I64, 0);
                let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
                let c_new = builder.ins().call(alloc_ref, &[slab_bytes, zero]);
                let new_slab = builder.inst_results(c_new)[0];
                builder.ins().store(flags, slabs, new_slab, 0);
                builder.ins().store(flags, new_cap, new_slab, 8);
                let base_n = builder.ins().iadd_imm_s(new_slab, 16);
                let plus_n = builder.ins().iadd(base_n, a_m1);
                let aligned_n = builder.ins().band(plus_n, not_am1);
                let next_n = builder.ins().iadd(aligned_n, bytes);
                let end_n = builder.ins().iadd(base_n, new_cap);
                builder.ins().store(flags, new_slab, a_p, 0);
                builder.ins().store(flags, next_n, a_p, 8);
                builder.ins().store(flags, end_n, a_p, 16);
                builder.ins().store(flags, slab_size, a_p, 24);
                builder.ins().return_(&[aligned_n]);
            }

            builder.switch_to_block(blk_reset);
            {
                let a_p = builder.ins().band(arg0, mask);
                let first = builder.ins().load(types::I64, flags, a_p, 0);
                let loop_blk = builder.create_block();
                let step_blk = builder.create_block();
                let free_extra = builder.create_block();
                let keep_root = builder.create_block();
                let empty_done = builder.create_block();
                builder.append_block_param(loop_blk, types::I64);
                builder.ins().jump(loop_blk, &[first.into()]);

                builder.switch_to_block(loop_blk);
                let cur = builder.block_params(loop_blk)[0];
                let is_null = builder.ins().icmp_imm_s(IntCC::Equal, cur, 0);
                builder.ins().brif(is_null, empty_done, &[], step_blk, &[]);

                builder.switch_to_block(step_blk);
                let prev = builder.ins().load(types::I64, flags, cur, 0);
                let has_prev = builder.ins().icmp_imm_s(IntCC::NotEqual, prev, 0);
                builder.ins().brif(has_prev, free_extra, &[], keep_root, &[]);

                builder.switch_to_block(free_extra);
                let free_ref = self.module.declare_func_in_func(free_fid, builder.func);
                builder.ins().call(free_ref, &[cur]);
                builder.ins().jump(loop_blk, &[prev.into()]);

                builder.switch_to_block(keep_root);
                let cap = builder.ins().load(types::I64, flags, cur, 8);
                let base = builder.ins().iadd_imm_s(cur, 16);
                let end = builder.ins().iadd(base, cap);
                builder.ins().store(flags, cur, a_p, 0);
                builder.ins().store(flags, base, a_p, 8);
                builder.ins().store(flags, end, a_p, 16);
                let z = builder.ins().iconst(types::I64, 0);
                builder.ins().return_(&[z]);

                builder.switch_to_block(empty_done);
                let z2 = builder.ins().iconst(types::I64, 0);
                builder.ins().store(flags, z2, a_p, 8);
                builder.ins().store(flags, z2, a_p, 16);
                builder.ins().return_(&[z2]);
            }

            builder.switch_to_block(blk_destroy);
            {
                let a_p = builder.ins().band(arg0, mask);
                let first = builder.ins().load(types::I64, flags, a_p, 0);
                let loop_blk = builder.create_block();
                let step_blk = builder.create_block();
                let done_blk = builder.create_block();
                builder.append_block_param(loop_blk, types::I64);
                builder.ins().jump(loop_blk, &[first.into()]);

                builder.switch_to_block(loop_blk);
                let cur = builder.block_params(loop_blk)[0];
                let is_null = builder.ins().icmp_imm_s(IntCC::Equal, cur, 0);
                builder.ins().brif(is_null, done_blk, &[], step_blk, &[]);

                builder.switch_to_block(step_blk);
                let prev = builder.ins().load(types::I64, flags, cur, 0);
                let free_ref = self.module.declare_func_in_func(free_fid, builder.func);
                builder.ins().call(free_ref, &[cur]);
                builder.ins().jump(loop_blk, &[prev.into()]);

                builder.switch_to_block(done_blk);
                let z = builder.ins().iconst(types::I64, 0);
                builder.ins().store(flags, z, a_p, 0);
                builder.ins().store(flags, z, a_p, 8);
                builder.ins().store(flags, z, a_p, 16);
                builder.ins().return_(&[z]);
            }

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(fid)
    }

    fn define_ir_raw_fb_op(&mut self) -> anyhow::Result<FuncId> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();
        let mut sig = self.module.make_signature();
        for _ in 0..4 {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let fid = self
            .module
            .declare_function("er_raw_fb_op", Linkage::Export, &sig)?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            let blk_init_slice = builder.create_block();
            let blk_check_1 = builder.create_block();
            let blk_init_raw = builder.create_block();
            let blk_check_2 = builder.create_block();
            let blk_alloc = builder.create_block();
            let blk_reset = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let operand = builder.block_params(entry)[0];
            let dst = builder.block_params(entry)[1];
            let arg0 = builder.block_params(entry)[2];
            let arg1 = builder.block_params(entry)[3];
            let flags = MemFlagsData::new();
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);

            let s28 = builder.ins().ushr_imm_u(operand, 28);
            let subop = builder.ins().band_imm_u(s28, 0xf);
            let s20 = builder.ins().ushr_imm_u(operand, 20);
            let raw_align = builder.ins().band_imm_u(s20, 0xff);
            let raw_es = builder.ins().band_imm_u(operand, 0xf_ffff);
            let one = builder.ins().iconst(types::I64, 1);
            let is_es_zero = builder.ins().icmp_imm_s(IntCC::SignedLessThan, raw_es, 1);
            let elem_size = builder.ins().select(is_es_zero, one, raw_es);

            let is0 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 0);
            builder.ins().brif(is0, blk_init_slice, &[], blk_check_1, &[]);
            builder.switch_to_block(blk_check_1);
            let is1 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 1);
            builder.ins().brif(is1, blk_init_raw, &[], blk_check_2, &[]);
            builder.switch_to_block(blk_check_2);
            let is2 = builder.ins().icmp_imm_s(IntCC::Equal, subop, 2);
            builder.ins().brif(is2, blk_alloc, &[], blk_reset, &[]);

            builder.switch_to_block(blk_init_slice);
            {
                let fb_p = builder.ins().band(dst, mask);
                let sp = builder.ins().band(arg0, mask);
                let bp = builder.ins().load(types::I64, flags, sp, 0);
                let len = builder.ins().load(types::I64, flags, sp, 8);
                let z = builder.ins().iconst(types::I64, 0);
                builder.ins().store(flags, bp, fb_p, 0);
                builder.ins().store(flags, len, fb_p, 8);
                builder.ins().store(flags, z, fb_p, 16);
                builder.ins().return_(&[fb_p]);
            }

            builder.switch_to_block(blk_init_raw);
            {
                let fb_p = builder.ins().band(dst, mask);
                let bp = builder.ins().band(arg0, mask);
                let z = builder.ins().iconst(types::I64, 0);
                builder.ins().store(flags, bp, fb_p, 0);
                builder.ins().store(flags, arg1, fb_p, 8);
                builder.ins().store(flags, z, fb_p, 16);
                builder.ins().return_(&[fb_p]);
            }

            builder.switch_to_block(blk_alloc);
            {
                let fb_p = builder.ins().band(arg0, mask);
                let zero = builder.ins().iconst(types::I64, 0);
                let is_null = builder.ins().icmp_imm_s(IntCC::Equal, fb_p, 0);
                let ret_null = builder.create_block();
                let check_bp = builder.create_block();
                builder.ins().brif(is_null, ret_null, &[], check_bp, &[]);

                builder.switch_to_block(check_bp);
                let bp = builder.ins().load(types::I64, flags, fb_p, 0);
                let bp_null = builder.ins().icmp_imm_s(IntCC::Equal, bp, 0);
                let do_alloc = builder.create_block();
                builder.ins().brif(bp_null, ret_null, &[], do_alloc, &[]);

                builder.switch_to_block(do_alloc);
                let len = builder.ins().load(types::I64, flags, fb_p, 8);
                let offset = builder.ins().load(types::I64, flags, fb_p, 16);
                let raw_bytes = builder.ins().imul(arg1, elem_size);
                let is_b0 = builder.ins().icmp_imm_s(IntCC::SignedLessThan, raw_bytes, 1);
                let bytes = builder.ins().select(is_b0, one, raw_bytes);

                let c8 = builder.ins().iconst(types::I64, 8);
                let c4 = builder.ins().iconst(types::I64, 4);
                let c2 = builder.ins().iconst(types::I64, 2);
                let ge8 = builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, bytes, 8);
                let ge4 = builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, bytes, 4);
                let ge2 = builder.ins().icmp_imm_s(IntCC::SignedGreaterThanOrEqual, bytes, 2);
                let a2 = builder.ins().select(ge2, c2, one);
                let a4 = builder.ins().select(ge4, c4, a2);
                let auto_align = builder.ins().select(ge8, c8, a4);
                let has_explicit_align = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, raw_align, 1);
                let eff_align = builder.ins().select(has_explicit_align, raw_align, auto_align);

                let a_m1 = builder.ins().iadd_imm_s(eff_align, -1);
                let not_am1 = builder.ins().bnot(a_m1);
                let off_plus = builder.ins().iadd(offset, a_m1);
                let aligned_off = builder.ins().band(off_plus, not_am1);
                let end_off = builder.ins().iadd(aligned_off, bytes);
                let oom = builder.ins().icmp(IntCC::UnsignedGreaterThan, end_off, len);
                let ok_blk = builder.create_block();
                builder.ins().brif(oom, ret_null, &[], ok_blk, &[]);

                builder.switch_to_block(ok_blk);
                builder.ins().store(flags, end_off, fb_p, 16);
                let out_ptr = builder.ins().iadd(bp, aligned_off);
                builder.ins().return_(&[out_ptr]);

                builder.switch_to_block(ret_null);
                builder.ins().return_(&[zero]);
            }

            builder.switch_to_block(blk_reset);
            {
                let fb_p = builder.ins().band(arg0, mask);
                let z = builder.ins().iconst(types::I64, 0);
                builder.ins().store(flags, z, fb_p, 16);
                builder.ins().return_(&[z]);
            }

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(fid)
    }

    fn define_ir_raw_memcpy(&mut self) -> anyhow::Result<FuncId> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        let fid = self
            .module
            .declare_function("er_raw_memcpy", Linkage::Export, &sig)?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let idx_var = builder.declare_var(types::I64);
            let entry = builder.create_block();
            let check_blk = builder.create_block();
            let loop_hdr = builder.create_block();
            let loop_body = builder.create_block();
            let done = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let dst = builder.block_params(entry)[0];
            let src = builder.block_params(entry)[1];
            let bytes = builder.block_params(entry)[2];
            let dst_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, dst, 0);
            let src_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, src, 0);
            let both_ok = builder.ins().band(dst_ok, src_ok);
            builder.ins().brif(both_ok, check_blk, &[], done, &[]);

            builder.switch_to_block(check_blk);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.def_var(idx_var, zero);
            builder.ins().jump(loop_hdr, &[]);

            builder.switch_to_block(loop_hdr);
            let cur_i = builder.use_var(idx_var);
            let has_more = builder.ins().icmp(IntCC::SignedLessThan, cur_i, bytes);
            builder.ins().brif(has_more, loop_body, &[], done, &[]);

            builder.switch_to_block(loop_body);
            let s_ptr = builder.ins().iadd(src, cur_i);
            let d_ptr = builder.ins().iadd(dst, cur_i);
            let b_val = builder
                .ins()
                .load(types::I8, MemFlagsData::new(), s_ptr, 0);
            builder.ins().store(MemFlagsData::new(), b_val, d_ptr, 0);
            let next_i = builder.ins().iadd_imm_s(cur_i, 1);
            builder.def_var(idx_var, next_i);
            builder.ins().jump(loop_hdr, &[]);

            builder.switch_to_block(done);
            builder.ins().return_(&[]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(fid)
    }

    fn define_ir_raw_memset(&mut self) -> anyhow::Result<FuncId> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        sig.params.push(AbiParam::new(types::I64));
        let fid = self
            .module
            .declare_function("er_raw_memset", Linkage::Export, &sig)?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let idx_var = builder.declare_var(types::I64);
            let entry = builder.create_block();
            let loop_hdr = builder.create_block();
            let loop_body = builder.create_block();
            let done = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let dst = builder.block_params(entry)[0];
            let byte_i64 = builder.block_params(entry)[1];
            let bytes = builder.block_params(entry)[2];
            let byte_val = builder.ins().ireduce(types::I8, byte_i64);
            let zero = builder.ins().iconst(types::I64, 0);
            builder.def_var(idx_var, zero);
            let dst_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, dst, 0);
            builder.ins().brif(dst_ok, loop_hdr, &[], done, &[]);

            builder.switch_to_block(loop_hdr);
            let cur_i = builder.use_var(idx_var);
            let has_more = builder.ins().icmp(IntCC::SignedLessThan, cur_i, bytes);
            builder.ins().brif(has_more, loop_body, &[], done, &[]);

            builder.switch_to_block(loop_body);
            let d_ptr = builder.ins().iadd(dst, cur_i);
            builder.ins().store(MemFlagsData::new(), byte_val, d_ptr, 0);
            let next_i = builder.ins().iadd_imm_s(cur_i, 1);
            builder.def_var(idx_var, next_i);
            builder.ins().jump(loop_hdr, &[]);

            builder.switch_to_block(done);
            builder.ins().return_(&[]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(fid)
    }

    fn define_ir_cstr_len(&mut self) -> anyhow::Result<FuncId> {
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();
        let mut sig = self.module.make_signature();
        sig.params.push(AbiParam::new(types::I64));
        sig.returns.push(AbiParam::new(types::I64));
        let fid = self
            .module
            .declare_function("er_cstr_len", Linkage::Export, &sig)?;
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let idx_var = builder.declare_var(types::I64);
            let entry = builder.create_block();
            let loop_hdr = builder.create_block();
            let loop_inc = builder.create_block();
            let done = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let ptr = builder.block_params(entry)[0];
            let zero = builder.ins().iconst(types::I64, 0);
            builder.def_var(idx_var, zero);
            let is_ok = builder.ins().icmp_imm_s(IntCC::NotEqual, ptr, 0);
            builder.ins().brif(is_ok, loop_hdr, &[], done, &[]);

            builder.switch_to_block(loop_hdr);
            let cur_i = builder.use_var(idx_var);
            let p = builder.ins().iadd(ptr, cur_i);
            let ch = builder.ins().load(types::I8, MemFlagsData::new(), p, 0);
            let is_nul = builder.ins().icmp_imm_s(IntCC::Equal, ch, 0);
            builder.ins().brif(is_nul, done, &[], loop_inc, &[]);

            builder.switch_to_block(loop_inc);
            let next_i = builder.ins().iadd_imm_s(cur_i, 1);
            builder.def_var(idx_var, next_i);
            builder.ins().jump(loop_hdr, &[]);

            builder.switch_to_block(done);
            let res = builder.use_var(idx_var);
            builder.ins().return_(&[res]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(fid)
    }

    pub(crate) fn compute_raw_effective_addr(
        &self,
        builder: &mut FunctionBuilder,
        base_val: cranelift_codegen::ir::Value,
        idx_val: Option<cranelift_codegen::ir::Value>,
        elem_size: usize,
        field_offset: usize,
    ) -> cranelift_codegen::ir::Value {
        let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
        let mut addr = builder.ins().band(base_val, mask);
        if let Some(iv) = idx_val {
            let scaled = if elem_size == 1 {
                iv
            } else {
                let es = builder.ins().iconst(types::I64, elem_size as i64);
                builder.ins().imul(iv, es)
            };
            addr = builder.ins().iadd(addr, scaled);
        }
        if field_offset > 0 {
            addr = builder.ins().iadd_imm_s(addr, field_offset as i64);
        }
        addr
    }

    pub(crate) fn emit_raw_memcpy_call(
        &mut self,
        builder: &mut FunctionBuilder,
        dst: cranelift_codegen::ir::Value,
        src: cranelift_codegen::ir::Value,
        bytes: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<()> {
        if self.uses_gc_stub {
            self.call_aot_rt(
                builder,
                "er_aot_raw_memcpy",
                &[types::I64, types::I64, types::I64],
                None,
                &[dst, src, bytes],
            )?;
        } else if let Some(fid) = self.raw_memcpy_fid {
            let fref = self.module.declare_func_in_func(fid, builder.func);
            builder.ins().call(fref, &[dst, src, bytes]);
        }
        Ok(())
    }

    pub(crate) fn emit_raw_memset_call(
        &mut self,
        builder: &mut FunctionBuilder,
        dst: cranelift_codegen::ir::Value,
        val: cranelift_codegen::ir::Value,
        bytes: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<()> {
        if self.uses_gc_stub {
            self.call_aot_rt(
                builder,
                "er_aot_raw_memset",
                &[types::I64, types::I64, types::I64],
                None,
                &[dst, val, bytes],
            )?;
        } else if let Some(fid) = self.raw_memset_fid {
            let fref = self.module.declare_func_in_func(fid, builder.func);
            builder.ins().call(fref, &[dst, val, bytes]);
        }
        Ok(())
    }

    pub(crate) fn emit_raw_memmove_call(
        &mut self,
        builder: &mut FunctionBuilder,
        dst: cranelift_codegen::ir::Value,
        src: cranelift_codegen::ir::Value,
        bytes: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<()> {
        if self.uses_gc_stub {
            self.call_aot_rt(
                builder,
                "er_aot_raw_memmove",
                &[types::I64, types::I64, types::I64],
                None,
                &[dst, src, bytes],
            )?;
        } else if let Some(fid) = self.raw_memmove_fid {
            let fref = self.module.declare_func_in_func(fid, builder.func);
            builder.ins().call(fref, &[dst, src, bytes]);
        }
        Ok(())
    }

    pub(crate) fn emit_raw_realloc_call(
        &mut self,
        builder: &mut FunctionBuilder,
        old_ptr: cranelift_codegen::ir::Value,
        bytes: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<cranelift_codegen::ir::Value> {
        if self.uses_gc_stub {
            Ok(self
                .call_aot_rt(
                    builder,
                    "er_aot_raw_realloc",
                    &[types::I64, types::I64],
                    Some(types::I64),
                    &[old_ptr, bytes],
                )?
                .unwrap())
        } else if let Some(fid) = self.raw_realloc_fid {
            let fref = self.module.declare_func_in_func(fid, builder.func);
            let c = builder.ins().call(fref, &[old_ptr, bytes]);
            Ok(builder.inst_results(c)[0])
        } else {
            Ok(builder.ins().iconst(types::I64, 0))
        }
    }

    pub(crate) fn emit_raw_str_op_call(
        &mut self,
        builder: &mut FunctionBuilder,
        subop: u32,
        dst: cranelift_codegen::ir::Value,
        arg0: cranelift_codegen::ir::Value,
        arg1: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<cranelift_codegen::ir::Value> {
        let s_v = builder.ins().iconst(types::I64, subop as i64);
        if self.uses_gc_stub {
            Ok(self
                .call_aot_rt(
                    builder,
                    "er_aot_raw_str_op",
                    &[types::I64, types::I64, types::I64, types::I64],
                    Some(types::I64),
                    &[s_v, dst, arg0, arg1],
                )?
                .unwrap())
        } else if let Some(fid) = self.raw_str_op_fid {
            let fref = self.module.declare_func_in_func(fid, builder.func);
            let c = builder.ins().call(fref, &[s_v, dst, arg0, arg1]);
            Ok(builder.inst_results(c)[0])
        } else {
            Ok(builder.ins().iconst(types::I64, 0))
        }
    }

    pub(crate) fn emit_raw_arena_op_call(
        &mut self,
        builder: &mut FunctionBuilder,
        operand: u32,
        dst: cranelift_codegen::ir::Value,
        arg0: cranelift_codegen::ir::Value,
        arg1: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<cranelift_codegen::ir::Value> {
        if self.uses_gc_stub {
            let (subop, align, elem_size) = unpack_raw_pool_op(operand);
            let s_v = builder.ins().iconst(types::I64, subop as i64);
            let al_v = builder.ins().iconst(types::I64, align.max(1) as i64);
            let es_v = builder.ins().iconst(types::I64, elem_size.max(1) as i64);
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
            let ptr_arg = if subop == 0 {
                builder.ins().band(dst, mask)
            } else {
                builder.ins().band(arg0, mask)
            };
            let val_arg = if subop == 0 { arg0 } else { arg1 };
            Ok(self
                .call_aot_rt(
                    builder,
                    "er_aot_raw_arena_op",
                    &[types::I64, types::I64, types::I64, types::I64, types::I64],
                    Some(types::I64),
                    &[s_v, ptr_arg, val_arg, al_v, es_v],
                )?
                .unwrap())
        } else if let Some(fid) = self.raw_arena_op_fid {
            let op_v = builder.ins().iconst(types::I64, operand as i64);
            let fref = self.module.declare_func_in_func(fid, builder.func);
            let c = builder.ins().call(fref, &[op_v, dst, arg0, arg1]);
            Ok(builder.inst_results(c)[0])
        } else {
            Ok(builder.ins().iconst(types::I64, 0))
        }
    }

    pub(crate) fn emit_raw_fb_op_call(
        &mut self,
        builder: &mut FunctionBuilder,
        operand: u32,
        dst: cranelift_codegen::ir::Value,
        arg0: cranelift_codegen::ir::Value,
        arg1: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<cranelift_codegen::ir::Value> {
        if self.uses_gc_stub {
            let (subop, align, elem_size) = unpack_raw_pool_op(operand);
            let s_v = builder.ins().iconst(types::I64, subop as i64);
            let al_v = builder.ins().iconst(types::I64, align as i64);
            let es_v = builder.ins().iconst(types::I64, elem_size.max(1) as i64);
            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
            let (fb_arg, a0_arg, a1_arg) = if subop <= 1 {
                (builder.ins().band(dst, mask), arg0, arg1)
            } else {
                (builder.ins().band(arg0, mask), arg1, builder.ins().iconst(types::I64, 0))
            };
            Ok(self
                .call_aot_rt(
                    builder,
                    "er_aot_raw_fb_op",
                    &[
                        types::I64,
                        types::I64,
                        types::I64,
                        types::I64,
                        types::I64,
                        types::I64,
                    ],
                    Some(types::I64),
                    &[s_v, fb_arg, a0_arg, a1_arg, al_v, es_v],
                )?
                .unwrap())
        } else if let Some(fid) = self.raw_fb_op_fid {
            let op_v = builder.ins().iconst(types::I64, operand as i64);
            let fref = self.module.declare_func_in_func(fid, builder.func);
            let c = builder.ins().call(fref, &[op_v, dst, arg0, arg1]);
            Ok(builder.inst_results(c)[0])
        } else {
            Ok(builder.ins().iconst(types::I64, 0))
        }
    }

    pub(crate) fn emit_raw_load_inst(
        &mut self,
        builder: &mut FunctionBuilder,
        int_vars: &[Variable],
        float_vars: &[Variable],
        promoted_cells: &std::collections::HashMap<usize, Variable>,
        shadow_slot: Option<cranelift_codegen::ir::StackSlot>,
        dest: usize,
        base: usize,
        index: Option<usize>,
        elem_size: usize,
        field_offset: usize,
        kind: RawScalarKind,
    ) -> anyhow::Result<()> {
        let base_val = self.read_int_reg(builder, int_vars, promoted_cells, base)?;
        let idx_val = match index {
            Some(ir) => Some(self.read_int_reg(builder, int_vars, promoted_cells, ir)?),
            None => None,
        };
        let addr =
            self.compute_raw_effective_addr(builder, base_val, idx_val, elem_size, field_offset);
        let flags = MemFlagsData::new();

        match kind {
            RawScalarKind::I8 => {
                let raw = builder.ins().load(types::I8, flags, addr, 0);
                let ext = builder.ins().sextend(types::I64, raw);
                self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, ext, false)?;
            }
            RawScalarKind::U8 | RawScalarKind::Bool => {
                let raw = builder.ins().load(types::I8, flags, addr, 0);
                let ext = builder.ins().uextend(types::I64, raw);
                let val = if kind == RawScalarKind::Bool {
                    let nz = builder.ins().icmp_imm_s(IntCC::NotEqual, ext, 0);
                    builder.ins().uextend(types::I64, nz)
                } else {
                    ext
                };
                self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, val, false)?;
            }
            RawScalarKind::I16 => {
                let raw = builder.ins().load(types::I16, flags, addr, 0);
                let ext = builder.ins().sextend(types::I64, raw);
                self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, ext, false)?;
            }
            RawScalarKind::U16 => {
                let raw = builder.ins().load(types::I16, flags, addr, 0);
                let ext = builder.ins().uextend(types::I64, raw);
                self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, ext, false)?;
            }
            RawScalarKind::I32 => {
                let raw = builder.ins().load(types::I32, flags, addr, 0);
                let ext = builder.ins().sextend(types::I64, raw);
                self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, ext, false)?;
            }
            RawScalarKind::U32 => {
                let raw = builder.ins().load(types::I32, flags, addr, 0);
                let ext = builder.ins().uextend(types::I64, raw);
                self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, ext, false)?;
            }
            RawScalarKind::I64 | RawScalarKind::U64 | RawScalarKind::Ptr => {
                let raw = builder.ins().load(types::I64, flags, addr, 0);
                self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, raw, false)?;
            }
            RawScalarKind::F32 => {
                let raw = builder.ins().load(types::F32, flags, addr, 0);
                let promoted = builder.ins().fpromote(types::F64, raw);
                builder.def_var(float_vars[dest], promoted);
            }
            RawScalarKind::F64 => {
                let raw = builder.ins().load(types::F64, flags, addr, 0);
                builder.def_var(float_vars[dest], raw);
            }
            RawScalarKind::StrSlice => {
                if self.uses_gc_stub {
                    let v = self
                        .call_aot_rt(
                            builder,
                            "er_aot_raw_load_str",
                            &[types::I64],
                            Some(types::I64),
                            &[addr],
                        )?
                        .unwrap();
                    self.write_int_reg(builder, int_vars, promoted_cells, shadow_slot, dest, v, true)?;
                } else {
                    let raw_ptr = builder.ins().load(types::I64, flags, addr, 0);
                    let str_tag = builder.ins().iconst(types::I64, TAG_STRING as i64);
                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                    let masked = builder.ins().band(raw_ptr, mask);
                    let tagged = builder.ins().bor(masked, str_tag);
                    let is_null = builder.ins().icmp_imm_s(IntCC::Equal, masked, 0);
                    let zero = builder.ins().iconst(types::I64, 0);
                    let final_v = builder.ins().select(is_null, zero, tagged);
                    self.write_int_reg(
                        builder,
                        int_vars,
                        promoted_cells,
                        shadow_slot,
                        dest,
                        final_v,
                        false,
                    )?;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn emit_raw_store_inst(
        &mut self,
        builder: &mut FunctionBuilder,
        int_vars: &[Variable],
        float_vars: &[Variable],
        promoted_cells: &std::collections::HashMap<usize, Variable>,
        base: usize,
        val: usize,
        index: Option<usize>,
        elem_size: usize,
        field_offset: usize,
        kind: RawScalarKind,
    ) -> anyhow::Result<()> {
        let base_val = self.read_int_reg(builder, int_vars, promoted_cells, base)?;
        let idx_val = match index {
            Some(ir) => Some(self.read_int_reg(builder, int_vars, promoted_cells, ir)?),
            None => None,
        };
        let addr =
            self.compute_raw_effective_addr(builder, base_val, idx_val, elem_size, field_offset);
        let flags = MemFlagsData::new();

        match kind {
            RawScalarKind::I8 | RawScalarKind::U8 | RawScalarKind::Bool => {
                let v = self.read_int_reg(builder, int_vars, promoted_cells, val)?;
                let trunc = builder.ins().ireduce(types::I8, v);
                builder.ins().store(flags, trunc, addr, 0);
            }
            RawScalarKind::I16 | RawScalarKind::U16 => {
                let v = self.read_int_reg(builder, int_vars, promoted_cells, val)?;
                let trunc = builder.ins().ireduce(types::I16, v);
                builder.ins().store(flags, trunc, addr, 0);
            }
            RawScalarKind::I32 | RawScalarKind::U32 => {
                let v = self.read_int_reg(builder, int_vars, promoted_cells, val)?;
                let trunc = builder.ins().ireduce(types::I32, v);
                builder.ins().store(flags, trunc, addr, 0);
            }
            RawScalarKind::I64 | RawScalarKind::U64 => {
                let v = self.read_int_reg(builder, int_vars, promoted_cells, val)?;
                builder.ins().store(flags, v, addr, 0);
            }
            RawScalarKind::Ptr => {
                let v = self.read_int_reg(builder, int_vars, promoted_cells, val)?;
                let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                let masked = builder.ins().band(v, mask);
                builder.ins().store(flags, masked, addr, 0);
            }
            RawScalarKind::F32 => {
                let fv = builder.use_var(float_vars[val]);
                let f32_v = builder.ins().fdemote(types::F32, fv);
                builder.ins().store(flags, f32_v, addr, 0);
            }
            RawScalarKind::F64 => {
                let fv = builder.use_var(float_vars[val]);
                builder.ins().store(flags, fv, addr, 0);
            }
            RawScalarKind::StrSlice => {
                let v = self.read_int_reg(builder, int_vars, promoted_cells, val)?;
                if self.uses_gc_stub {
                    self.call_aot_rt(
                        builder,
                        "er_aot_raw_store_str",
                        &[types::I64, types::I64],
                        None,
                        &[addr, v],
                    )?;
                } else {
                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                    let raw_ptr = builder.ins().band(v, mask);
                    let len = if let Some(len_fid) = self.cstr_len_fid {
                        let len_ref = self.module.declare_func_in_func(len_fid, builder.func);
                        let c = builder.ins().call(len_ref, &[raw_ptr]);
                        builder.inst_results(c)[0]
                    } else {
                        builder.ins().iconst(types::I64, 0)
                    };
                    builder.ins().store(flags, raw_ptr, addr, 0);
                    builder.ins().store(flags, len, addr, 8);
                }
            }
        }
        Ok(())
    }
}
