use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{types, AbiParam, InstBuilder, MemFlagsData, UserExternalName, UserFuncName};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{FuncId, Linkage, Module};

use eronom::jit::aot::ir::{EirInst, EirModule};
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
                        | EirInst::RawFree { .. }
                        | EirInst::RawLoad { .. }
                        | EirInst::RawStore { .. }
                        | EirInst::PtrAdd { .. }
                        | EirInst::MemCopy { .. }
                        | EirInst::MemSet { .. }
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

        let (alloc_fid, free_fid) = if is_macos {
            self.define_macos_raw_alloc_free()?
        } else if !is_windows
            && self.target_triple.architecture == target_lexicon::Architecture::X86_64
        {
            self.define_linux_mmap_raw_alloc_free()?
        } else {
            self.define_fallback_raw_alloc_free()?
        };

        self.raw_alloc_fid = Some(alloc_fid);
        self.raw_free_fid = Some(free_fid);
        Ok(())
    }

    fn define_linux_mmap_raw_alloc_free(&mut self) -> anyhow::Result<(FuncId, FuncId)> {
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

        Ok((alloc_fid, free_fid))
    }

    fn define_macos_raw_alloc_free(&mut self) -> anyhow::Result<(FuncId, FuncId)> {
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

        Ok((alloc_fid, free_fid))
    }

    fn define_fallback_raw_alloc_free(&mut self) -> anyhow::Result<(FuncId, FuncId)> {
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

        Ok((alloc_fid, free_fid))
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
