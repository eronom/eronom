use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::str::FromStr;

use cranelift_codegen::ir::{
    condcodes::IntCC, types, AbiParam, Block, InstBuilder, MemFlagsData, Signature,
    StackSlotData, StackSlotKind, UserExternalName, UserFuncName,
};
use cranelift_codegen::isa;
use cranelift_codegen::settings::{self, Configurable, Flags};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Variable};
use cranelift_module::{default_libcall_names, DataDescription, DataId, FuncId, Linkage, Module};
use cranelift_object::{ObjectBuilder, ObjectModule};
use target_lexicon::Triple;

use eronom::jit::aot::ir::{
    EirBinaryOp, EirExceptionHandler, EirFunction, EirInst, EirModule, EirType, EirUnaryOp,
};
use eronom::frontend::parse_and_resolve_imports;
use eronom::vm::Compiler;

pub mod jit;
pub mod payload;
pub mod prune;
mod raw_mem;

fn find_eir_handler<'a>(
    handlers: &'a [EirExceptionHandler],
    eir_idx: usize,
) -> Option<&'a EirExceptionHandler> {
    handlers
        .iter()
        .filter(|h| eir_idx >= h.try_start && eir_idx < h.try_end)
        .min_by_key(|h| h.try_end - h.try_start)
}

pub fn map_eir_type_to_clif(ty: EirType) -> types::Type {
    match ty {
        EirType::F64 => types::F64,
        _ => types::I64,
    }
}

const X86_64_SYS_EXIT_BYTES: &[u8] = &[
    0x48, 0xc7, 0xc0, 0x3c, 0x00, 0x00, 0x00, // mov $60, %rax
    0x0f, 0x05,                               // syscall
    0xc3,                                     // ret
];

const X86_64_PRINT_I64_BYTES: &[u8] = &[
    0x53, 0x41, 0x54, 0x41, 0x55, 0x48, 0x83, 0xec, 0x20, 0x48, 0x8d, 0x74, 0x24, 0x1f, 0xc6, 0x06,
    0x0a, 0x49, 0xc7, 0xc5, 0x01, 0x00, 0x00, 0x00, 0x48, 0x89, 0xf8, 0x48, 0x85, 0xc0, 0x79, 0x0c,
    0x48, 0xf7, 0xd8, 0x49, 0xc7, 0xc4, 0x01, 0x00, 0x00, 0x00, 0xeb, 0x03, 0x4d, 0x31, 0xe4, 0x48,
    0x85, 0xc0, 0x75, 0x0b, 0x48, 0xff, 0xce, 0xc6, 0x06, 0x30, 0x49, 0xff, 0xc5, 0xeb, 0x1f, 0x48,
    0x85, 0xc0, 0x74, 0x1a, 0x48, 0x31, 0xd2, 0x48, 0xc7, 0xc3, 0x0a, 0x00, 0x00, 0x00, 0x48, 0xf7,
    0xf3, 0x80, 0xc2, 0x30, 0x48, 0xff, 0xce, 0x88, 0x16, 0x49, 0xff, 0xc5, 0xeb, 0xe1, 0x4d, 0x85,
    0xe4, 0x74, 0x09, 0x48, 0xff, 0xce, 0xc6, 0x06, 0x2d, 0x49, 0xff, 0xc5, 0x48, 0xc7, 0xc0, 0x01,
    0x00, 0x00, 0x00, 0x48, 0xc7, 0xc7, 0x01, 0x00, 0x00, 0x00, 0x4c, 0x89, 0xea, 0x0f, 0x05, 0x48,
    0x83, 0xc4, 0x20, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0xc3,
];

const X86_64_PRINT_STR_BYTES: &[u8] = &[
    0x53, 0x41, 0x54, 0x48, 0x89, 0xfe, 0x48, 0x31, 0xd2, 0x80, 0x3c, 0x16, 0x00, 0x74, 0x05, 0x48,
    0xff, 0xc2, 0xeb, 0xf5, 0x48, 0x85, 0xd2, 0x74, 0x10, 0x48, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00,
    0x48, 0xc7, 0xc7, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x48, 0x83, 0xec, 0x10, 0xc6, 0x04, 0x24,
    0x0a, 0x48, 0x89, 0xe6, 0x48, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00, 0x48, 0xc7, 0xc7, 0x01, 0x00,
    0x00, 0x00, 0x48, 0xc7, 0xc2, 0x01, 0x00, 0x00, 0x00, 0x0f, 0x05, 0x48, 0x83, 0xc4, 0x10, 0x41,
    0x5c, 0x5b, 0xc3,
];

const X86_64_WIN_SYS_EXIT_BYTES: &[u8] = &[
    0x55,                         // push rbp
    0x48, 0x89, 0xe5,             // mov rbp, rsp
    0x48, 0x83, 0xec, 0x20,       // sub rsp, 32
    0xe8, 0x00, 0x00, 0x00, 0x00, // call thunk_ExitProcess (patched by pe_writer)
];

const X86_64_WIN_PRINT_I64_BYTES: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x48, 0x83, 0xec, 0x50, 0x48,
    0x8d, 0x74, 0x24, 0x4f, 0xc6, 0x06, 0x0a, 0x49, 0xc7, 0xc5, 0x01, 0x00, 0x00, 0x00, 0x48, 0x89,
    0xc8, 0x48, 0x85, 0xc0, 0x79, 0x0c, 0x48, 0xf7, 0xd8, 0x49, 0xc7, 0xc4, 0x01, 0x00, 0x00, 0x00,
    0xeb, 0x03, 0x4d, 0x31, 0xe4, 0x48, 0x85, 0xc0, 0x75, 0x0b, 0x48, 0xff, 0xce, 0xc6, 0x06, 0x30,
    0x49, 0xff, 0xc5, 0xeb, 0x1f, 0x48, 0x85, 0xc0, 0x74, 0x1a, 0x48, 0x31, 0xd2, 0x48, 0xc7, 0xc3,
    0x0a, 0x00, 0x00, 0x00, 0x48, 0xf7, 0xf3, 0x80, 0xc2, 0x30, 0x48, 0xff, 0xce, 0x88, 0x16, 0x49,
    0xff, 0xc5, 0xeb, 0xe1, 0x4d, 0x85, 0xe4, 0x74, 0x09, 0x48, 0xff, 0xce, 0xc6, 0x06, 0x2d, 0x49,
    0xff, 0xc5, 0x48, 0xc7, 0xc1, 0xf5, 0xff, 0xff, 0xff, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89,
    0xc1, 0x48, 0x89, 0xf2, 0x4d, 0x89, 0xe8, 0x4c, 0x8d, 0x4c, 0x24, 0x28, 0x48, 0xc7, 0x44, 0x24,
    0x20, 0x00, 0x00, 0x00, 0x00, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x83, 0xc4, 0x50, 0x41, 0x5e,
    0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, 0xc3,
];

const X86_64_WIN_PRINT_STR_BYTES: &[u8] = &[
    0x55, 0x48, 0x89, 0xe5, 0x53, 0x41, 0x54, 0x41, 0x55, 0x41, 0x56, 0x48, 0x83, 0xec, 0x50, 0x48,
    0x89, 0xce, 0x48, 0x85, 0xf6, 0x74, 0x7c, 0x48, 0x31, 0xd2, 0x80, 0x3c, 0x16, 0x00, 0x74, 0x05,
    0x48, 0xff, 0xc2, 0xeb, 0xf5, 0x48, 0x85, 0xd2, 0x74, 0x2e, 0x49, 0x89, 0xd5, 0x48, 0xc7, 0xc1,
    0xf5, 0xff, 0xff, 0xff, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc3, 0x48, 0x89, 0xd9, 0x48,
    0x89, 0xf2, 0x4d, 0x89, 0xe8, 0x4c, 0x8d, 0x4c, 0x24, 0x28, 0x48, 0xc7, 0x44, 0x24, 0x20, 0x00,
    0x00, 0x00, 0x00, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x85, 0xdb, 0x75, 0x0f, 0x48, 0xc7, 0xc1,
    0xf5, 0xff, 0xff, 0xff, 0xe8, 0x00, 0x00, 0x00, 0x00, 0x48, 0x89, 0xc3, 0xc6, 0x44, 0x24, 0x4f,
    0x0a, 0x48, 0x89, 0xd9, 0x48, 0x8d, 0x54, 0x24, 0x4f, 0x49, 0xc7, 0xc0, 0x01, 0x00, 0x00, 0x00,
    0x4c, 0x8d, 0x4c, 0x24, 0x28, 0x48, 0xc7, 0x44, 0x24, 0x20, 0x00, 0x00, 0x00, 0x00, 0xe8, 0x00,
    0x00, 0x00, 0x00, 0x48, 0x83, 0xc4, 0x50, 0x41, 0x5e, 0x41, 0x5d, 0x41, 0x5c, 0x5b, 0x5d, 0xc3,
];

pub struct CraneliftBackend {
    pub module: ObjectModule,
    pub target_triple: Triple,
    pub is_server: bool,
    pub uses_gc_stub: bool,
    declared_funcs: HashMap<String, (FuncId, Signature)>,
    declared_thunks: HashMap<String, (FuncId, usize, bool)>,
    #[allow(dead_code)]
    runtime_funcs: HashMap<String, FuncId>,
    aot_rt_funcs: HashMap<String, FuncId>,
    sys_exit_fid: Option<FuncId>,
    print_i64_fid: Option<FuncId>,
    print_str_fid: Option<FuncId>,
    serve_config_fid: Option<FuncId>,
    alloc_object_fid: Option<FuncId>,
    object_set_fid: Option<FuncId>,
    object_get_fid: Option<FuncId>,
    str_eq_fid: Option<FuncId>,
    json_stringify_fid: Option<FuncId>,
    str_concat_fid: Option<FuncId>,
    raw_alloc_fid: Option<FuncId>,
    raw_realloc_fid: Option<FuncId>,
    raw_free_fid: Option<FuncId>,
    raw_memcpy_fid: Option<FuncId>,
    raw_memmove_fid: Option<FuncId>,
    raw_memset_fid: Option<FuncId>,
    cstr_len_fid: Option<FuncId>,
    raw_str_op_fid: Option<FuncId>,
    raw_arena_op_fid: Option<FuncId>,
    raw_fb_op_fid: Option<FuncId>,
    sret_funcs: HashMap<String, (usize, usize)>,
    global_data_ids: HashMap<String, DataId>,
    struct_shape_data_ids: HashMap<String, DataId>,
    string_literals: HashMap<String, DataId>,
}

impl CraneliftBackend {
    pub fn new(module_name: &str, target_triple_str: Option<&str>) -> anyhow::Result<Self> {
        let mut flag_builder = settings::builder();
        flag_builder.set("opt_level", "speed").unwrap();
        flag_builder.set("is_pic", "true").unwrap();
        let flags = Flags::new(flag_builder);

        let target_triple = if let Some(t_str) = target_triple_str {
            match t_str.to_lowercase().as_str() {
                "windows" | "win" | "win64" => Triple::from_str("x86_64-pc-windows-msvc").unwrap(),
                "macos" | "mac" | "darwin" | "apple" => {
                    #[cfg(target_os = "macos")]
                    {
                        #[cfg(target_arch = "aarch64")]
                        { Triple::from_str("aarch64-apple-darwin").unwrap() }
                        #[cfg(not(target_arch = "aarch64"))]
                        { Triple::from_str("x86_64-apple-darwin").unwrap() }
                    }
                    #[cfg(not(target_os = "macos"))]
                    { Triple::from_str("aarch64-apple-darwin").unwrap() }
                }
                "macos-arm64" | "mac-arm64" | "darwin-arm64" | "aarch64-macos" => {
                    Triple::from_str("aarch64-apple-darwin").unwrap()
                }
                "macos-x86_64" | "macos-intel" | "x86_64-macos" => {
                    Triple::from_str("x86_64-apple-darwin").unwrap()
                }
                "linux" | "linux64" | "linux-x86_64" | "x86_64-linux" => {
                    Triple::from_str("x86_64-unknown-linux-gnu").unwrap()
                }
                "linux-arm" | "linux-arm64" | "linux-aarch64" | "aarch64-linux" | "arm64" => {
                    Triple::from_str("aarch64-unknown-linux-gnu").unwrap()
                }
                "riscv" | "riscv64" => Triple::from_str("riscv64gc-unknown-linux-gnu").unwrap(),
                other => Triple::from_str(other)
                    .map_err(|e| anyhow::anyhow!("Invalid target triple '{}': {}", other, e))?,
            }
        } else {
            Triple::host()
        };

        let isa = isa::lookup(target_triple.clone())
            .map_err(|e| anyhow::anyhow!("Unsupported target architecture '{}': {}", target_triple, e))?
            .finish(flags)?;

        let obj_builder = ObjectBuilder::new(isa, module_name.to_string(), default_libcall_names())
            .map_err(|e| anyhow::anyhow!("Failed to create Cranelift ObjectBuilder: {}", e))?;
        let clif_module = ObjectModule::new(obj_builder);

        Ok(Self {
            module: clif_module,
            target_triple,
            is_server: false,
            uses_gc_stub: false,
            declared_funcs: HashMap::new(),
            declared_thunks: HashMap::new(),
            runtime_funcs: HashMap::new(),
            aot_rt_funcs: HashMap::new(),
            sys_exit_fid: None,
            print_i64_fid: None,
            print_str_fid: None,
            serve_config_fid: None,
            alloc_object_fid: None,
            object_set_fid: None,
            object_get_fid: None,
            str_eq_fid: None,
            json_stringify_fid: None,
            str_concat_fid: None,
            raw_alloc_fid: None,
            raw_realloc_fid: None,
            raw_free_fid: None,
            raw_memcpy_fid: None,
            raw_memmove_fid: None,
            raw_memset_fid: None,
            cstr_len_fid: None,
            raw_str_op_fid: None,
            raw_arena_op_fid: None,
            raw_fb_op_fid: None,
            sret_funcs: HashMap::new(),
            global_data_ids: HashMap::new(),
            struct_shape_data_ids: HashMap::new(),
            string_literals: HashMap::new(),
        })
    }

    fn declare_aot_rt_fn(
        &mut self,
        name: &str,
        params: &[types::Type],
        ret: Option<types::Type>,
    ) -> anyhow::Result<FuncId> {
        if let Some(&fid) = self.aot_rt_funcs.get(name) {
            return Ok(fid);
        }
        let fid = self.declare_runtime_fn(name, params, ret)?;
        self.aot_rt_funcs.insert(name.to_string(), fid);
        Ok(fid)
    }

    fn call_aot_rt(
        &mut self,
        builder: &mut FunctionBuilder,
        name: &str,
        params: &[types::Type],
        ret: Option<types::Type>,
        args: &[cranelift_codegen::ir::Value],
    ) -> anyhow::Result<Option<cranelift_codegen::ir::Value>> {
        let fid = self.declare_aot_rt_fn(name, params, ret)?;
        let f_ref = self.module.declare_func_in_func(fid, builder.func);
        let call_inst = builder.ins().call(f_ref, args);
        let res = builder.inst_results(call_inst);
        Ok(res.first().copied())
    }

    fn read_int_reg(
        &mut self,
        builder: &mut FunctionBuilder,
        int_vars: &[Variable],
        promoted_cells: &HashMap<usize, Variable>,
        reg: usize,
    ) -> anyhow::Result<cranelift_codegen::ir::Value> {
        if let Some(&cell_var) = promoted_cells.get(&reg) {
            let cell = builder.use_var(cell_var);
            let fresh = self
                .call_aot_rt(
                    builder,
                    "er_aot_get_upvalue_cell",
                    &[types::I64],
                    Some(types::I64),
                    &[cell],
                )?
                .unwrap();
            builder.def_var(int_vars[reg], fresh);
            Ok(fresh)
        } else {
            Ok(builder.use_var(int_vars[reg]))
        }
    }

    fn write_int_reg(
        &mut self,
        builder: &mut FunctionBuilder,
        int_vars: &[Variable],
        promoted_cells: &HashMap<usize, Variable>,
        shadow_slot: Option<cranelift_codegen::ir::StackSlot>,
        reg: usize,
        val: cranelift_codegen::ir::Value,
        store_shadow: bool,
    ) -> anyhow::Result<()> {
        builder.def_var(int_vars[reg], val);
        let is_promoted = promoted_cells.contains_key(&reg);
        if store_shadow || is_promoted {
            if let Some(slot) = shadow_slot {
                builder
                    .ins()
                    .stack_store(types::I64, val, slot, (reg * 8) as i32);
            }
        }
        if let Some(&cell_var) = promoted_cells.get(&reg) {
            let cell = builder.use_var(cell_var);
            self.call_aot_rt(
                builder,
                "er_aot_set_upvalue_cell",
                &[types::I64, types::I64],
                None,
                &[cell, val],
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_throw_dispatch(
        &mut self,
        builder: &mut FunctionBuilder,
        func: &EirFunction,
        eir_idx: usize,
        block_map: &HashMap<usize, Block>,
        int_vars: &[Variable],
        promoted_cells: &HashMap<usize, Variable>,
        shadow_slot: Option<cranelift_codegen::ir::StackSlot>,
    ) -> anyhow::Result<()> {
        if let Some(handler) = find_eir_handler(&func.handlers, eir_idx) {
            let caught = self
                .call_aot_rt(builder, "er_aot_take_exc", &[], Some(types::I64), &[])?
                .unwrap();
            self.write_int_reg(
                builder,
                int_vars,
                promoted_cells,
                shadow_slot,
                handler.err_reg,
                caught,
                true,
            )?;
            let catch_blk = block_map[&handler.catch_ip];
            builder.ins().jump(catch_blk, &[]);
        } else {
            if shadow_slot.is_some() {
                self.call_aot_rt(builder, "er_aot_pop_roots", &[], None, &[])?;
            }
            if func.name == "main" {
                self.call_aot_rt(builder, "er_aot_report_uncaught", &[], None, &[])?;
                let err_code = builder.ins().iconst(types::I64, 1);
                builder.ins().return_(&[err_code]);
            } else {
                let null_ret = builder.ins().iconst(types::I64, eronom_core::value::TAG_NULL as i64);
                builder.ins().return_(&[null_ret]);
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_exc_check(
        &mut self,
        builder: &mut FunctionBuilder,
        func: &EirFunction,
        eir_idx: usize,
        block_map: &HashMap<usize, Block>,
        int_vars: &[Variable],
        promoted_cells: &HashMap<usize, Variable>,
        shadow_slot: Option<cranelift_codegen::ir::StackSlot>,
    ) -> anyhow::Result<()> {
        if !self.uses_gc_stub {
            return Ok(());
        }
        let has_exc = self
            .call_aot_rt(builder, "er_aot_has_exc", &[], Some(types::I64), &[])?
            .unwrap();
        let is_exc = builder.ins().icmp_imm_s(IntCC::NotEqual, has_exc, 0);
        let exc_blk = builder.create_block();
        let ok_blk = builder.create_block();
        builder.ins().brif(is_exc, exc_blk, &[], ok_blk, &[]);

        builder.switch_to_block(exc_blk);
        self.emit_throw_dispatch(
            builder,
            func,
            eir_idx,
            block_map,
            int_vars,
            promoted_cells,
            shadow_slot,
        )?;

        builder.switch_to_block(ok_blk);
        Ok(())
    }

    fn intern_literal_data(&mut self, text: &str) -> anyhow::Result<DataId> {
        if let Some(&id) = self.string_literals.get(text) {
            return Ok(id);
        }
        let mut desc = DataDescription::new();
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        desc.define(bytes.into_boxed_slice());
        let id = self.module.declare_data(
            &format!("__er_str_{}", self.string_literals.len()),
            Linkage::Local,
            false,
            false,
        )?;
        self.module.define_data(id, &desc)?;
        self.string_literals.insert(text.to_string(), id);
        Ok(id)
    }

    fn ensure_struct_shape_slot(&mut self, name: &str) -> anyhow::Result<DataId> {
        if let Some(&id) = self.struct_shape_data_ids.get(name) {
            return Ok(id);
        }
        let idx = self.struct_shape_data_ids.len();
        let data_id = self
            .module
            .declare_data(&format!("__er_shape_{}", idx), Linkage::Local, true, false)?;
        let mut desc = DataDescription::new();
        desc.define_zeroinit(8);
        self.module.define_data(data_id, &desc)?;
        self.struct_shape_data_ids.insert(name.to_string(), data_id);
        Ok(data_id)
    }

    fn emit_struct_field_load(
        &self,
        builder: &mut FunctionBuilder,
        obj_ptr: cranelift_codegen::ir::Value,
        use_heap: bool,
        offset: usize,
    ) -> cranelift_codegen::ir::Value {
        use eronom_core::gc::{GC_STRUCT_FIELDS_INLINE_OFFSET, GC_STRUCT_FIELDS_PTR_OFFSET};
        if use_heap {
            let heap_ptr = builder.ins().load(
                types::I64,
                MemFlagsData::new(),
                obj_ptr,
                GC_STRUCT_FIELDS_PTR_OFFSET,
            );
            builder.ins().load(
                types::I64,
                MemFlagsData::new(),
                heap_ptr,
                (offset * 8) as i32,
            )
        } else {
            builder.ins().load(
                types::I64,
                MemFlagsData::new(),
                obj_ptr,
                GC_STRUCT_FIELDS_INLINE_OFFSET + (offset * 8) as i32,
            )
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn emit_struct_field_store(
        &mut self,
        builder: &mut FunctionBuilder,
        obj_val: cranelift_codegen::ir::Value,
        obj_ptr: cranelift_codegen::ir::Value,
        use_heap: bool,
        offset: usize,
        new_val: cranelift_codegen::ir::Value,
    ) -> anyhow::Result<()> {
        use eronom_core::gc::{
            GC_COLOR_BLACK_U8, GC_OBJECT_COLOR_OFFSET, GC_STRUCT_FIELDS_INLINE_OFFSET,
            GC_STRUCT_FIELDS_PTR_OFFSET,
        };
        if use_heap {
            let heap_ptr = builder.ins().load(
                types::I64,
                MemFlagsData::new(),
                obj_ptr,
                GC_STRUCT_FIELDS_PTR_OFFSET,
            );
            builder.ins().store(
                MemFlagsData::new(),
                new_val,
                heap_ptr,
                (offset * 8) as i32,
            );
        } else {
            builder.ins().store(
                MemFlagsData::new(),
                new_val,
                obj_ptr,
                GC_STRUCT_FIELDS_INLINE_OFFSET + (offset * 8) as i32,
            );
        }

        let color = builder.ins().load(
            types::I8,
            MemFlagsData::new(),
            obj_ptr,
            GC_OBJECT_COLOR_OFFSET,
        );
        let black_c = builder.ins().iconst(types::I8, GC_COLOR_BLACK_U8 as i64);
        let is_black = builder.ins().icmp(IntCC::Equal, color, black_c);
        let wb_slow = builder.create_block();
        let wb_done = builder.create_block();
        builder.ins().brif(is_black, wb_slow, &[], wb_done, &[]);

        builder.switch_to_block(wb_slow);
        self.call_aot_rt(
            builder,
            "er_aot_gc_write_barrier",
            &[types::I64, types::I64],
            None,
            &[obj_val, new_val],
        )?;
        builder.ins().jump(wb_done, &[]);

        builder.switch_to_block(wb_done);
        Ok(())
    }

    fn emit_struct_shape_guard(
        &mut self,
        builder: &mut FunctionBuilder,
        obj_val: cranelift_codegen::ir::Value,
        shape_data_id: DataId,
        fast_blk: Block,
        slow_blk: Block,
    ) -> cranelift_codegen::ir::Value {
        use eronom_core::gc::{
            GC_DATA_TAG_STRUCT, GC_OBJECT_DATA_TAG_OFFSET, GC_STRUCT_DESC_OFFSET,
        };
        use eronom_core::value::{PTR_MASK, TAG_OBJECT};

        let tag_mask = builder.ins().iconst(types::I64, (!PTR_MASK) as i64);
        let obj_tag = builder.ins().iconst(types::I64, TAG_OBJECT as i64);
        let masked_tag = builder.ins().band(obj_val, tag_mask);
        let is_obj = builder.ins().icmp(IntCC::Equal, masked_tag, obj_tag);

        let chk_ptr_blk = builder.create_block();
        builder.ins().brif(is_obj, chk_ptr_blk, &[], slow_blk, &[]);

        builder.switch_to_block(chk_ptr_blk);
        let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
        let obj_ptr = builder.ins().band(obj_val, ptr_mask);
        let zero = builder.ins().iconst(types::I64, 0);
        let non_null = builder.ins().icmp(IntCC::NotEqual, obj_ptr, zero);

        let chk_tag_blk = builder.create_block();
        builder.ins().brif(non_null, chk_tag_blk, &[], slow_blk, &[]);

        builder.switch_to_block(chk_tag_blk);
        let data_tag = builder.ins().load(
            types::I8,
            MemFlagsData::new(),
            obj_ptr,
            GC_OBJECT_DATA_TAG_OFFSET,
        );
        let expected_tag = builder.ins().iconst(types::I8, GC_DATA_TAG_STRUCT as i64);
        let is_struct = builder.ins().icmp(IntCC::Equal, data_tag, expected_tag);

        let chk_desc_blk = builder.create_block();
        builder.ins().brif(is_struct, chk_desc_blk, &[], slow_blk, &[]);

        builder.switch_to_block(chk_desc_blk);
        let data_ref = self.module.declare_data_in_func(shape_data_id, builder.func);
        let slot_ptr = builder.ins().symbol_value(types::I64, data_ref);
        let expected_shape = builder.ins().load(types::I64, MemFlagsData::new(), slot_ptr, 0);
        let actual_shape = builder.ins().load(
            types::I64,
            MemFlagsData::new(),
            obj_ptr,
            GC_STRUCT_DESC_OFFSET,
        );
        let shape_match = builder.ins().icmp(IntCC::Equal, actual_shape, expected_shape);
        builder.ins().brif(shape_match, fast_blk, &[], slow_blk, &[]);

        obj_ptr
    }

    fn emit_interned_string_val(
        &mut self,
        builder: &mut FunctionBuilder,
        text: &str,
    ) -> anyhow::Result<cranelift_codegen::ir::Value> {
        let id = self.intern_literal_data(text)?;
        let data_ref = self.module.declare_data_in_func(id, builder.func);
        let ptr = builder.ins().symbol_value(types::I64, data_ref);
        let len = builder.ins().iconst(types::I64, text.len() as i64);
        let res = self.call_aot_rt(
            builder,
            "er_aot_intern_str",
            &[types::I64, types::I64],
            Some(types::I64),
            &[ptr, len],
        )?;
        Ok(res.unwrap())
    }

    fn emit_literal_ptr_and_len(
        &mut self,
        builder: &mut FunctionBuilder,
        text: &str,
    ) -> anyhow::Result<(cranelift_codegen::ir::Value, cranelift_codegen::ir::Value)> {
        let id = self.intern_literal_data(text)?;
        let data_ref = self.module.declare_data_in_func(id, builder.func);
        let ptr = builder.ins().symbol_value(types::I64, data_ref);
        let len = builder.ins().iconst(types::I64, text.len() as i64);
        Ok((ptr, len))
    }

    #[allow(dead_code)]
    fn declare_runtime_fn(&mut self, name: &str, params: &[types::Type], ret: Option<types::Type>) -> anyhow::Result<FuncId> {
        if let Some(&fid) = self.runtime_funcs.get(name) {
            return Ok(fid);
        }
        let mut sig = self.module.make_signature();
        for &p in params {
            sig.params.push(AbiParam::new(p));
        }
        if let Some(r) = ret {
            sig.returns.push(AbiParam::new(r));
        }
        let fid = self.module.declare_function(name, Linkage::Import, &sig)?;
        self.runtime_funcs.insert(name.to_string(), fid);
        Ok(fid)
    }

    fn define_macos_runtime_stubs(&mut self) -> anyhow::Result<()> {
        let exit_import = self.declare_runtime_fn("exit", &[types::I32], None)?;
        let write_import =
            self.declare_runtime_fn("write", &[types::I32, types::I64, types::I64], Some(types::I64))?;

        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();

        // 1. er_sys_exit(code: i64)
        let mut exit_sig = self.module.make_signature();
        exit_sig.params.push(AbiParam::new(types::I64));
        let exit_fid = self.module.declare_function("er_sys_exit", Linkage::Export, &exit_sig)?;
        ctx.func.signature = exit_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(exit_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let code = builder.block_params(entry)[0];
            let exit_ref = self.module.declare_func_in_func(exit_import, builder.func);
            let code32 = builder.ins().ireduce(types::I32, code);
            builder.ins().call(exit_ref, &[code32]);
            builder.ins().return_(&[]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(exit_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        self.sys_exit_fid = Some(exit_fid);

        // 2. er_print_str(ptr: i64)
        let mut print_str_sig = self.module.make_signature();
        print_str_sig.params.push(AbiParam::new(types::I64));
        let print_str_fid =
            self.module.declare_function("er_print_str", Linkage::Export, &print_str_sig)?;
        ctx.func.signature = print_str_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(print_str_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let len_var = builder.declare_var(types::I64);
            let nl_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                8,
                3,
            ));

            let entry = builder.create_block();
            let loop_hdr = builder.create_block();
            let loop_inc = builder.create_block();
            let loop_done = builder.create_block();
            let write_str_block = builder.create_block();
            let write_nl_block = builder.create_block();

            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let ptr = builder.block_params(entry)[0];
            let zero64 = builder.ins().iconst(types::I64, 0);
            builder.def_var(len_var, zero64);
            let is_null = builder.ins().icmp_imm_s(IntCC::Equal, ptr, 0);
            builder.ins().brif(is_null, write_nl_block, &[], loop_hdr, &[]);

            builder.switch_to_block(loop_hdr);
            let cur_len = builder.use_var(len_var);
            let ch_addr = builder.ins().iadd(ptr, cur_len);
            let ch = builder.ins().load(types::I8, MemFlagsData::new(), ch_addr, 0);
            let zero8 = builder.ins().iconst(types::I8, 0);
            let is_nul = builder.ins().icmp(IntCC::Equal, ch, zero8);
            builder.ins().brif(is_nul, loop_done, &[], loop_inc, &[]);

            builder.switch_to_block(loop_inc);
            let cur_len = builder.use_var(len_var);
            let next_len = builder.ins().iadd_imm_s(cur_len, 1);
            builder.def_var(len_var, next_len);
            builder.ins().jump(loop_hdr, &[]);

            builder.switch_to_block(loop_done);
            let total_len = builder.use_var(len_var);
            let has_bytes = builder.ins().icmp_imm_s(IntCC::SignedGreaterThan, total_len, 0);
            builder.ins().brif(has_bytes, write_str_block, &[], write_nl_block, &[]);

            builder.switch_to_block(write_str_block);
            let write_ref = self.module.declare_func_in_func(write_import, builder.func);
            let fd = builder.ins().iconst(types::I32, 1);
            let total_len = builder.use_var(len_var);
            builder.ins().call(write_ref, &[fd, ptr, total_len]);
            builder.ins().jump(write_nl_block, &[]);

            builder.switch_to_block(write_nl_block);
            let write_ref = self.module.declare_func_in_func(write_import, builder.func);
            let nl_ptr = builder.ins().stack_addr(types::I64, nl_slot, 0);
            let nl_byte = builder.ins().iconst(types::I8, 0x0a);
            builder.ins().store(MemFlagsData::new(), nl_byte, nl_ptr, 0);
            let fd = builder.ins().iconst(types::I32, 1);
            let one64 = builder.ins().iconst(types::I64, 1);
            builder.ins().call(write_ref, &[fd, nl_ptr, one64]);
            builder.ins().return_(&[]);

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(print_str_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        self.print_str_fid = Some(print_str_fid);

        // 3. er_print_i64(val: i64)
        let mut print_i64_sig = self.module.make_signature();
        print_i64_sig.params.push(AbiParam::new(types::I64));
        let print_i64_fid =
            self.module.declare_function("er_print_i64", Linkage::Export, &print_i64_sig)?;
        ctx.func.signature = print_i64_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(print_i64_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let buf_slot = builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                32,
                3,
            ));
            let n_var = builder.declare_var(types::I64);
            let pos_var = builder.declare_var(types::I64);
            let is_neg_var = builder.declare_var(types::I64);

            let entry = builder.create_block();
            let zero_block = builder.create_block();
            let loop_hdr = builder.create_block();
            let loop_body = builder.create_block();
            let sign_block = builder.create_block();
            let minus_block = builder.create_block();
            let emit_block = builder.create_block();

            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let val = builder.block_params(entry)[0];
            let base = builder.ins().stack_addr(types::I64, buf_slot, 0);
            let nl_addr = builder.ins().iadd_imm_s(base, 31);
            let nl_byte = builder.ins().iconst(types::I8, 0x0a);
            builder.ins().store(MemFlagsData::new(), nl_byte, nl_addr, 0);
            let pos_init = builder.ins().iconst(types::I64, 31);
            builder.def_var(pos_var, pos_init);

            let is_neg = builder.ins().icmp_imm_s(IntCC::SignedLessThan, val, 0);
            let is_neg_i64 = builder.ins().uextend(types::I64, is_neg);
            builder.def_var(is_neg_var, is_neg_i64);
            let neg_val = builder.ins().ineg(val);
            let abs_val = builder.ins().select(is_neg, neg_val, val);
            builder.def_var(n_var, abs_val);

            let is_zero = builder.ins().icmp_imm_s(IntCC::Equal, abs_val, 0);
            builder.ins().brif(is_zero, zero_block, &[], loop_hdr, &[]);

            builder.switch_to_block(zero_block);
            let pos0 = builder.ins().iconst(types::I64, 30);
            let addr0 = builder.ins().iadd(base, pos0);
            let ch0 = builder.ins().iconst(types::I8, 0x30);
            builder.ins().store(MemFlagsData::new(), ch0, addr0, 0);
            builder.def_var(pos_var, pos0);
            builder.ins().jump(emit_block, &[]);

            builder.switch_to_block(loop_hdr);
            let cur_n = builder.use_var(n_var);
            let done = builder.ins().icmp_imm_s(IntCC::Equal, cur_n, 0);
            builder.ins().brif(done, sign_block, &[], loop_body, &[]);

            builder.switch_to_block(loop_body);
            let cur_n = builder.use_var(n_var);
            let ten = builder.ins().iconst(types::I64, 10);
            let q = builder.ins().udiv(cur_n, ten);
            let qt = builder.ins().imul(q, ten);
            let rem = builder.ins().isub(cur_n, qt);
            let digit64 = builder.ins().iadd_imm_s(rem, 0x30);
            let digit8 = builder.ins().ireduce(types::I8, digit64);
            let pos = builder.use_var(pos_var);
            let new_pos = builder.ins().iadd_imm_s(pos, -1);
            builder.def_var(pos_var, new_pos);
            let digit_addr = builder.ins().iadd(base, new_pos);
            builder.ins().store(MemFlagsData::new(), digit8, digit_addr, 0);
            builder.def_var(n_var, q);
            builder.ins().jump(loop_hdr, &[]);

            builder.switch_to_block(sign_block);
            let neg_flag = builder.use_var(is_neg_var);
            let need_minus = builder.ins().icmp_imm_s(IntCC::NotEqual, neg_flag, 0);
            builder.ins().brif(need_minus, minus_block, &[], emit_block, &[]);

            builder.switch_to_block(minus_block);
            let pos = builder.use_var(pos_var);
            let new_pos = builder.ins().iadd_imm_s(pos, -1);
            builder.def_var(pos_var, new_pos);
            let minus_addr = builder.ins().iadd(base, new_pos);
            let minus_ch = builder.ins().iconst(types::I8, 0x2d);
            builder.ins().store(MemFlagsData::new(), minus_ch, minus_addr, 0);
            builder.ins().jump(emit_block, &[]);

            builder.switch_to_block(emit_block);
            let write_ref = self.module.declare_func_in_func(write_import, builder.func);
            let pos = builder.use_var(pos_var);
            let start_ptr = builder.ins().iadd(base, pos);
            let end_len = builder.ins().iconst(types::I64, 32);
            let total_len = builder.ins().isub(end_len, pos);
            let fd = builder.ins().iconst(types::I32, 1);
            builder.ins().call(write_ref, &[fd, start_ptr, total_len]);
            builder.ins().return_(&[]);

            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(print_i64_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        self.print_i64_fid = Some(print_i64_fid);

        Ok(())
    }

    fn emit_aot_thunk(
        &mut self,
        func_name: &str,
        fid: FuncId,
        arity: usize,
        uses_upvalues: bool,
    ) -> anyhow::Result<FuncId> {
        let mut thunk_sig = self.module.make_signature();
        thunk_sig.params.push(AbiParam::new(types::I64)); // closure/env ptr
        thunk_sig.params.push(AbiParam::new(types::I64)); // args ptr
        thunk_sig.params.push(AbiParam::new(types::I64)); // arg_count
        thunk_sig.returns.push(AbiParam::new(types::I64));

        let thunk_fid = self.module.declare_function(
            &format!("er_thunk_{}", func_name),
            Linkage::Local,
            &thunk_sig,
        )?;

        let mut ctx = self.module.make_context();
        let mut fb_ctx = FunctionBuilderContext::new();
        ctx.func.signature = thunk_sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(thunk_fid.as_u32(), 0));
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);

            let params = builder.block_params(entry).to_vec();
            let closure_self = params[0];
            let args_ptr = params[1];
            let arg_count = params[2];

            let mut call_args = Vec::with_capacity(arity + usize::from(uses_upvalues));
            if uses_upvalues {
                call_args.push(closure_self);
            }
            for i in 0..arity {
                let idx_c = builder.ins().iconst(types::I64, i as i64);
                let has_arg = builder.ins().icmp(IntCC::UnsignedLessThan, idx_c, arg_count);
                let then_blk = builder.create_block();
                let else_blk = builder.create_block();
                let join_blk = builder.create_block();
                builder.append_block_param(join_blk, types::I64);

                builder.ins().brif(has_arg, then_blk, &[], else_blk, &[]);

                builder.switch_to_block(then_blk);
                let loaded = builder.ins().load(types::I64, MemFlagsData::new(), args_ptr, (i * 8) as i32);
                builder.ins().jump(join_blk, &[loaded.into()]);

                builder.switch_to_block(else_blk);
                let null_v = builder.ins().iconst(types::I64, eronom_core::value::TAG_NULL as i64);
                builder.ins().jump(join_blk, &[null_v.into()]);

                builder.switch_to_block(join_blk);
                call_args.push(builder.block_params(join_blk)[0]);
            }

            let target_ref = self.module.declare_func_in_func(fid, builder.func);
            let call_inst = builder.ins().call(target_ref, &call_args);
            let results = builder.inst_results(call_inst);
            let ret_v = if !results.is_empty() {
                results[0]
            } else {
                builder.ins().iconst(types::I64, eronom_core::value::TAG_NULL as i64)
            };
            builder.ins().return_(&[ret_v]);
            builder.seal_all_blocks();
            builder.finalize(self.module.isa().frontend_config());
        }
        self.module.define_function(thunk_fid, &mut ctx)?;
        self.module.clear_context(&mut ctx);
        Ok(thunk_fid)
    }

    pub fn compile_module(mut self, eir: &EirModule) -> anyhow::Result<Vec<u8>> {
        // 1. Define platform runtime routines when targeting bare standalone micro-binaries (non-GC-stub)
        let is_windows = self.target_triple.operating_system == target_lexicon::OperatingSystem::Windows;
        let is_macos = matches!(
            self.target_triple.operating_system,
            target_lexicon::OperatingSystem::Darwin(_) | target_lexicon::OperatingSystem::MacOSX { .. }
        );
        if !self.uses_gc_stub {
            if is_macos {
                self.define_macos_runtime_stubs()?;
            } else if self.target_triple.architecture == target_lexicon::Architecture::X86_64 {
                let (exit_bytes, print_i64_bytes, print_str_bytes) = if is_windows {
                    (
                        X86_64_WIN_SYS_EXIT_BYTES,
                        X86_64_WIN_PRINT_I64_BYTES,
                        X86_64_WIN_PRINT_STR_BYTES,
                    )
                } else {
                    (
                        X86_64_SYS_EXIT_BYTES,
                        X86_64_PRINT_I64_BYTES,
                        X86_64_PRINT_STR_BYTES,
                    )
                };

                let mut exit_sig = self.module.make_signature();
                exit_sig.params.push(AbiParam::new(types::I64));
                let exit_fid = self.module.declare_function("er_sys_exit", Linkage::Export, &exit_sig)?;
                self.module.define_function_bytes(exit_fid, 16, exit_bytes, &[])?;
                self.sys_exit_fid = Some(exit_fid);

                let mut print_i64_sig = self.module.make_signature();
                print_i64_sig.params.push(AbiParam::new(types::I64));
                let print_i64_fid = self.module.declare_function("er_print_i64", Linkage::Export, &print_i64_sig)?;
                self.module.define_function_bytes(print_i64_fid, 16, print_i64_bytes, &[])?;
                self.print_i64_fid = Some(print_i64_fid);

                let mut print_str_sig = self.module.make_signature();
                print_str_sig.params.push(AbiParam::new(types::I64));
                let print_str_fid = self.module.declare_function("er_print_str", Linkage::Export, &print_str_sig)?;
                self.module.define_function_bytes(print_str_fid, 16, print_str_bytes, &[])?;
                self.print_str_fid = Some(print_str_fid);
            }
        }
        self.declare_non_gc_raw_helpers(eir)?;

        // Declare native runtime imports only for legacy non-stub server builds
        if self.is_server && !self.uses_gc_stub {
            let serve_config_fid = self.declare_runtime_fn("er_clif_serve_config", &[types::I64], None)?;
            self.serve_config_fid = Some(serve_config_fid);

            let alloc_object_fid = self.declare_runtime_fn("er_clif_alloc_object", &[], Some(types::I64))?;
            self.alloc_object_fid = Some(alloc_object_fid);

            let object_set_fid = self.declare_runtime_fn("er_clif_object_set", &[types::I64, types::I64, types::I64], None)?;
            self.object_set_fid = Some(object_set_fid);

            let object_get_fid = self.declare_runtime_fn("er_clif_object_get", &[types::I64, types::I64], Some(types::I64))?;
            self.object_get_fid = Some(object_get_fid);

            let str_eq_fid = self.declare_runtime_fn("er_clif_str_eq", &[types::I64, types::I64], Some(types::I64))?;
            self.str_eq_fid = Some(str_eq_fid);

            let json_stringify_fid = self.declare_runtime_fn("er_clif_json_stringify", &[types::I64], Some(types::I64))?;
            self.json_stringify_fid = Some(json_stringify_fid);

            let str_concat_fid = self.declare_runtime_fn("er_clif_str_concat", &[types::I64, types::I64], Some(types::I64))?;
            self.str_concat_fid = Some(str_concat_fid);
        }

        // 2. Pre-scan and declare global variables and string literals
        let layout_names: Vec<String> = eir.struct_layouts.keys().cloned().collect();
        for s_name in layout_names {
            self.ensure_struct_shape_slot(&s_name)?;
        }
        for func in &eir.functions {
            for inst in &func.instructions {
                match inst {
                    EirInst::DefineGlobal { name, .. } | EirInst::GetGlobal { name, .. } => {
                        if self.uses_gc_stub {
                            if name != "print"
                                && name != "println"
                                && name != "serve"
                                && name != "JSON"
                                && name != "gc"
                            {
                                self.intern_literal_data(name)?;
                            }
                        } else if name != "print"
                            && name != "println"
                            && name != "serve"
                            && name != "JSON"
                            && !self.global_data_ids.contains_key(name)
                        {
                            let data_id = self.module.declare_data(&format!("__er_g_{}", name), Linkage::Local, true, false)?;
                            let mut desc = DataDescription::new();
                            desc.define_zeroinit(8);
                            self.module.define_data(data_id, &desc)?;
                            self.global_data_ids.insert(name.clone(), data_id);
                        }
                    }
                    EirInst::ConstString { val, .. } | EirInst::GetProperty { key: val, .. } | EirInst::SetProperty { key: val, .. } => {
                        self.intern_literal_data(val)?;
                    }
                    EirInst::DefineStruct { name, fields, methods } => {
                        self.intern_literal_data(name)?;
                        self.ensure_struct_shape_slot(name)?;
                        for f in fields {
                            self.intern_literal_data(f)?;
                        }
                        for (m_name, _, _) in methods {
                            self.intern_literal_data(m_name)?;
                        }
                    }
                    EirInst::AllocStruct { name, .. } => {
                        self.intern_literal_data(name)?;
                        self.ensure_struct_shape_slot(name)?;
                    }
                    EirInst::StructGetField {
                        struct_name,
                        field_name,
                        trusted,
                        ..
                    }
                    | EirInst::StructSetField {
                        struct_name,
                        field_name,
                        trusted,
                        ..
                    } => {
                        self.ensure_struct_shape_slot(struct_name)?;
                        if !*trusted {
                            self.intern_literal_data(field_name)?;
                        }
                    }
                    _ => {}
                }
            }
        }

        // 3. Declare all E-IR functions (and companion AOT thunks when targeting GC stubs)
        for func in &eir.functions {
            if func.name != "main" && func.name != "er_main" {
                if let Some(ref ret_struct_name) = func.return_struct {
                    if let Some(layout) = eir.struct_layouts.get(ret_struct_name) {
                        if layout.size_bytes > 0 {
                            self.sret_funcs.insert(
                                func.name.clone(),
                                (layout.size_bytes, layout.align_bytes.max(8)),
                            );
                        }
                    }
                }
            }
            let mut sig = self.module.make_signature();
            if self.uses_gc_stub && func.uses_upvalues {
                sig.params.push(AbiParam::new(types::I64)); // closure_self *mut GcObject
            }
            for pty in &func.param_types {
                sig.params.push(AbiParam::new(map_eir_type_to_clif(*pty)));
            }
            if self.sret_funcs.contains_key(&func.name) {
                sig.params.push(AbiParam::new(types::I64)); // hidden sret buffer ptr
            }
            if func.name == "main" {
                sig.returns.push(AbiParam::new(types::I64));
            } else {
                match func.return_type {
                    EirType::Void => {}
                    rty => sig.returns.push(AbiParam::new(map_eir_type_to_clif(rty))),
                }
            }
            let fid = self.module.declare_function(&func.name, Linkage::Export, &sig)?;
            self.declared_funcs.insert(func.name.clone(), (fid, sig));
        }

        if self.uses_gc_stub {
            let to_thunk: Vec<(String, FuncId, usize, bool)> = eir
                .functions
                .iter()
                .filter(|f| f.name != "main")
                .filter_map(|f| {
                    self.declared_funcs
                        .get(&f.name)
                        .map(|&(fid, _)| (f.name.clone(), fid, f.arity, f.uses_upvalues))
                })
                .collect();
            for (fname, fid, arity, uses_upvalues) in to_thunk {
                let thunk_fid = self.emit_aot_thunk(&fname, fid, arity, uses_upvalues)?;
                self.declared_thunks.insert(fname, (thunk_fid, arity, uses_upvalues));
            }
        }

        // 4. Compile each function body
        let mut ctx = self.module.make_context();
        let mut fn_builder_ctx = FunctionBuilderContext::new();

        for func in &eir.functions {
            let (fid, ref sig) = self.declared_funcs[&func.name];
            ctx.func.signature = sig.clone();
            ctx.func.name = UserFuncName::User(UserExternalName::new(fid.as_u32(), 0));

            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            self.compile_function_body(&mut builder, func, eir)?;
            builder.finalize(self.module.isa().frontend_config());

            self.module.define_function(fid, &mut ctx)?;
            self.module.clear_context(&mut ctx);
        }

        // 5. Emit standard standalone _start entrypoint only for non-stub micro-binaries
        if !self.is_server && !self.uses_gc_stub {
            let start_sig = self.module.make_signature();
            let start_fid = self.module.declare_function("_start", Linkage::Export, &start_sig)?;
            ctx.func.signature = start_sig;
            ctx.func.name = UserFuncName::User(UserExternalName::new(start_fid.as_u32(), 0));

            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fn_builder_ctx);
            let entry_block = builder.create_block();
            builder.append_block_params_for_function_params(entry_block);
            builder.switch_to_block(entry_block);
            builder.seal_block(entry_block);

            if let Some(&(main_fid, _)) = self.declared_funcs.get("main") {
                let main_ref = self.module.declare_func_in_func(main_fid, builder.func);
                let call_inst = builder.ins().call(main_ref, &[]);
                let ret_val = builder.inst_results(call_inst)[0];

                if let Some(exit_fid) = self.sys_exit_fid {
                    let exit_ref = self.module.declare_func_in_func(exit_fid, builder.func);
                    builder.ins().call(exit_ref, &[ret_val]);
                }
            } else if let Some(exit_fid) = self.sys_exit_fid {
                let exit_ref = self.module.declare_func_in_func(exit_fid, builder.func);
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().call(exit_ref, &[zero]);
            }
            builder.ins().return_(&[]);
            builder.finalize(self.module.isa().frontend_config());
            self.module.define_function(start_fid, &mut ctx)?;
            self.module.clear_context(&mut ctx);
        }

        // 6. Emit finalized native object code
        let product = self.module.finish();
        let bytes = product.emit()
            .map_err(|e| anyhow::anyhow!("Failed to serialize Cranelift object: {}", e))?;
        Ok(bytes)
    }

    fn compile_function_body(
        &mut self,
        builder: &mut FunctionBuilder,
        func: &EirFunction,
        eir: &EirModule,
    ) -> anyhow::Result<()> {
        use std::collections::BTreeSet;
        use eronom_core::value::{PTR_MASK, TAG_FALSE, TAG_FUNCTION, TAG_NULL, TAG_RAW_PTR, TAG_STRING, TAG_TRUE};

        #[inline]
        fn store_shadow_slot(
            builder: &mut FunctionBuilder,
            shadow_slot: Option<cranelift_codegen::ir::StackSlot>,
            reg: usize,
            val: cranelift_codegen::ir::Value,
        ) {
            if let Some(slot) = shadow_slot {
                builder
                    .ins()
                    .stack_store(types::I64, val, slot, (reg * 8) as i32);
            }
        }

        let mut int_vars = Vec::with_capacity(func.reg_count);
        let mut float_vars = Vec::with_capacity(func.reg_count);

        for _ in 0..func.reg_count {
            int_vars.push(builder.declare_var(types::I64));
            float_vars.push(builder.declare_var(types::F64));
        }

        let mut captured_set = BTreeSet::new();
        let mut max_upvals = 0usize;
        if self.uses_gc_stub {
            for inst in &func.instructions {
                if let EirInst::MakeClosure { upvalues, .. } = inst {
                    max_upvals = max_upvals.max(upvalues.len());
                    for &(is_local, slot) in upvalues {
                        if is_local {
                            captured_set.insert(slot);
                        }
                    }
                }
            }
        }
        let captured_local_slots: Vec<usize> = captured_set.into_iter().collect();

        let has_self_root = self.uses_gc_stub && func.uses_upvalues;
        let param_offset = usize::from(has_self_root);
        let extra_self_slot = usize::from(has_self_root);
        let shadow_promoted_base = func.reg_count + extra_self_slot;
        let total_shadow_slots = shadow_promoted_base + captured_local_slots.len();

        let closure_self_var = if has_self_root {
            Some(builder.declare_var(types::I64))
        } else {
            None
        };
        let mut promoted_cells: HashMap<usize, Variable> = HashMap::new();
        let mut promoted_shadow_slots: HashMap<usize, usize> = HashMap::new();
        for (idx, &reg) in captured_local_slots.iter().enumerate() {
            promoted_cells.insert(reg, builder.declare_var(types::I64));
            promoted_shadow_slots.insert(reg, shadow_promoted_base + idx);
        }

        // Allocate shadow-stack GC root frame and scratch dynamic call / upvalue buffers
        let shadow_slot = if self.uses_gc_stub && total_shadow_slots > 0 {
            Some(builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (total_shadow_slots * 8) as u32,
                3,
            )))
        } else {
            None
        };

        let upval_array_slot = if self.uses_gc_stub && max_upvals > 0 {
            Some(builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (max_upvals * 8) as u32,
                3,
            )))
        } else {
            None
        };

        let max_dyn_args = func
            .instructions
            .iter()
            .filter_map(|inst| match inst {
                EirInst::CallDynamic { args, .. } => Some(args.len()),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let dyn_args_slot = if self.uses_gc_stub && max_dyn_args > 0 {
            Some(builder.create_sized_stack_slot(StackSlotData::new(
                StackSlotKind::ExplicitSlot,
                (max_dyn_args * 8) as u32,
                3,
            )))
        } else {
            None
        };

        // Identify branch and exception-handler catch targets to create Cranelift basic blocks
        let mut block_map: HashMap<usize, Block> = HashMap::new();
        for inst in &func.instructions {
            match inst {
                EirInst::Jump { target } => {
                    block_map.entry(*target).or_insert_with(|| builder.create_block());
                }
                EirInst::BranchIfFalse { target, .. } => {
                    block_map.entry(*target).or_insert_with(|| builder.create_block());
                }
                _ => {}
            }
        }
        for handler in &func.handlers {
            block_map
                .entry(handler.catch_ip)
                .or_insert_with(|| builder.create_block());
        }

        let entry_block = builder.create_block();
        builder.append_block_params_for_function_params(entry_block);
        builder.switch_to_block(entry_block);

        // Bind incoming closure_self and user arguments to initial register variables
        let params = builder.block_params(entry_block).to_vec();
        let sret_ptr_val = self
            .sret_funcs
            .get(&func.name)
            .and_then(|_| params.get(param_offset + func.arity).copied());
        if let Some(self_var) = closure_self_var {
            builder.def_var(self_var, params[0]);
        }
        for i in 0..func.arity {
            if let Some(&param_val) = params.get(param_offset + i) {
                if i < func.param_types.len() && func.param_types[i] == EirType::F64 {
                    builder.def_var(float_vars[i], param_val);
                } else {
                    builder.def_var(int_vars[i], param_val);
                }
            }
        }

        if let Some(slot) = shadow_slot {
            let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
            for i in 0..func.reg_count {
                let init_val = if i < func.arity {
                    params.get(param_offset + i).copied().unwrap_or(null_val)
                } else {
                    null_val
                };
                builder.ins().stack_store(types::I64, init_val, slot, (i * 8) as i32);
            }
            if has_self_root {
                let fn_tag = builder.ins().iconst(types::I64, TAG_FUNCTION as i64);
                let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                let masked = builder.ins().band(params[0], ptr_mask);
                let tagged_self = builder.ins().bor(masked, fn_tag);
                builder.ins().stack_store(types::I64, tagged_self, slot, (func.reg_count * 8) as i32);
            }
            for idx in shadow_promoted_base..total_shadow_slots {
                builder.ins().stack_store(types::I64, null_val, slot, (idx * 8) as i32);
            }
            let slot_addr = builder.ins().stack_addr(types::I64, slot, 0);
            let slot_cnt = builder.ins().iconst(types::I64, total_shadow_slots as i64);
            self.call_aot_rt(
                builder,
                "er_aot_push_roots",
                &[types::I64, types::I64],
                None,
                &[slot_addr, slot_cnt],
            )?;

            if !captured_local_slots.is_empty() {
                let fn_tag = builder.ins().iconst(types::I64, TAG_FUNCTION as i64);
                let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                for (idx, &reg) in captured_local_slots.iter().enumerate() {
                    let init_val = if reg < func.arity {
                        params.get(param_offset + reg).copied().unwrap_or(null_val)
                    } else {
                        null_val
                    };
                    let cell_ptr = self
                        .call_aot_rt(
                            builder,
                            "er_aot_alloc_upvalue",
                            &[types::I64],
                            Some(types::I64),
                            &[init_val],
                        )?
                        .unwrap();
                    builder.def_var(promoted_cells[&reg], cell_ptr);
                    let masked = builder.ins().band(cell_ptr, ptr_mask);
                    let tagged = builder.ins().bor(masked, fn_tag);
                    store_shadow_slot(builder, shadow_slot, shadow_promoted_base + idx, tagged);
                }
            }
        }

        let mut terminated = false;

        for (idx, inst) in func.instructions.iter().enumerate() {
            if let Some(&target_block) = block_map.get(&idx) {
                if !terminated {
                    builder.ins().jump(target_block, &[]);
                }
                builder.switch_to_block(target_block);
                terminated = false;
            }

            if terminated {
                continue;
            }

            match inst {
                EirInst::ConstI64 { dest, val } => {
                    let v = builder.ins().iconst(types::I64, *val);
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, v, false)?;
                }
                EirInst::ConstF64 { dest, val } => {
                    let v = builder.ins().f64const(*val);
                    builder.def_var(float_vars[*dest], v);
                }
                EirInst::ConstBool { dest, val } => {
                    let v = builder.ins().iconst(types::I64, if *val { 1 } else { 0 });
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, v, false)?;
                }
                EirInst::ConstNull { dest } => {
                    let raw = if self.uses_gc_stub { TAG_NULL as i64 } else { 0 };
                    let v = builder.ins().iconst(types::I64, raw);
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, v, true)?;
                }
                EirInst::Move { dest, src, ty } => {
                    if *ty == EirType::F64 {
                        let v = builder.use_var(float_vars[*src]);
                        builder.def_var(float_vars[*dest], v);
                    } else {
                        let v = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                        self.write_int_reg(
                            builder,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                            *dest,
                            v,
                            *ty == EirType::Dynamic,
                        )?;
                    }
                }
                EirInst::IntToFloat { dest, src } => {
                    let iv = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                    let fv = builder.ins().fcvt_from_sint(types::F64, iv);
                    builder.def_var(float_vars[*dest], fv);
                }
                EirInst::Box { dest, src, from_ty } => {
                    let boxed = if self.uses_gc_stub {
                        match *from_ty {
                            EirType::I64 => {
                                let iv = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let fv = builder.ins().fcvt_from_sint(types::F64, iv);
                                builder.ins().bitcast(types::I64, MemFlagsData::new(), fv)
                            }
                            EirType::F64 => {
                                let fv = builder.use_var(float_vars[*src]);
                                builder.ins().bitcast(types::I64, MemFlagsData::new(), fv)
                            }
                            EirType::Bool => {
                                let bv = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let is_t = builder.ins().icmp_imm_s(IntCC::NotEqual, bv, 0);
                                let t_val = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                                let f_val = builder.ins().iconst(types::I64, TAG_FALSE as i64);
                                builder.ins().select(is_t, t_val, f_val)
                            }
                            EirType::Ptr => {
                                let pv = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let is_null = builder.ins().icmp_imm_s(IntCC::Equal, pv, 0);
                                let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
                                let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                                let masked = builder.ins().band(pv, ptr_mask);
                                let raw_tag = builder.ins().iconst(types::I64, TAG_RAW_PTR as i64);
                                let tagged = builder.ins().bor(masked, raw_tag);
                                builder.ins().select(is_null, null_val, tagged)
                            }
                            _ => self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?,
                        }
                    } else if *from_ty == EirType::F64 {
                        let fv = builder.use_var(float_vars[*src]);
                        builder.ins().bitcast(types::I64, MemFlagsData::new(), fv)
                    } else {
                        self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?
                    };
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, boxed, true)?;
                }
                EirInst::Binary { dest, op, ty, left, right } => {
                    if *ty == EirType::F64 {
                        let l = builder.use_var(float_vars[*left]);
                        let r = builder.use_var(float_vars[*right]);
                        if matches!(op, EirBinaryOp::Mod) && self.uses_gc_stub {
                            let lb = builder.ins().bitcast(types::I64, MemFlagsData::new(), l);
                            let rb = builder.ins().bitcast(types::I64, MemFlagsData::new(), r);
                            let m_bits = self
                                .call_aot_rt(
                                    builder,
                                    "er_aot_val_mod",
                                    &[types::I64, types::I64],
                                    Some(types::I64),
                                    &[lb, rb],
                                )?
                                .unwrap();
                            let mf = builder.ins().bitcast(types::F64, MemFlagsData::new(), m_bits);
                            builder.def_var(float_vars[*dest], mf);
                        } else {
                            let res = match op {
                                EirBinaryOp::Add => builder.ins().fadd(l, r),
                                EirBinaryOp::Sub => builder.ins().fsub(l, r),
                                EirBinaryOp::Mul => builder.ins().fmul(l, r),
                                EirBinaryOp::Div => builder.ins().fdiv(l, r),
                                EirBinaryOp::Lt => {
                                    let c = builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::LessThan, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                                EirBinaryOp::Le => {
                                    let c = builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::LessThanOrEqual, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                                EirBinaryOp::Gt => {
                                    let c = builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::GreaterThan, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                                EirBinaryOp::Ge => {
                                    let c = builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::GreaterThanOrEqual, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                                EirBinaryOp::Eq => {
                                    let c = builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::Equal, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                                EirBinaryOp::Ne => {
                                    let c = builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::NotEqual, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                                _ => builder.ins().fadd(l, r),
                            };
                            if matches!(op, EirBinaryOp::Lt | EirBinaryOp::Le | EirBinaryOp::Gt | EirBinaryOp::Ge | EirBinaryOp::Eq | EirBinaryOp::Ne) {
                                self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                            } else {
                                builder.def_var(float_vars[*dest], res);
                            }
                        }
                    } else if self.uses_gc_stub && *ty == EirType::Dynamic {
                        let l = self.read_int_reg(builder, &int_vars, &promoted_cells, *left)?;
                        let r = self.read_int_reg(builder, &int_vars, &promoted_cells, *right)?;
                        let (is_cmp, val_res) = match op {
                            EirBinaryOp::Add => (
                                false,
                                self.call_aot_rt(builder, "er_aot_val_add", &[types::I64, types::I64], Some(types::I64), &[l, r])?.unwrap(),
                            ),
                            EirBinaryOp::Sub => (
                                false,
                                self.call_aot_rt(builder, "er_aot_val_sub", &[types::I64, types::I64], Some(types::I64), &[l, r])?.unwrap(),
                            ),
                            EirBinaryOp::Mul => (
                                false,
                                self.call_aot_rt(builder, "er_aot_val_mul", &[types::I64, types::I64], Some(types::I64), &[l, r])?.unwrap(),
                            ),
                            EirBinaryOp::Div => (
                                false,
                                self.call_aot_rt(builder, "er_aot_val_div", &[types::I64, types::I64], Some(types::I64), &[l, r])?.unwrap(),
                            ),
                            EirBinaryOp::Mod => (
                                false,
                                self.call_aot_rt(builder, "er_aot_val_mod", &[types::I64, types::I64], Some(types::I64), &[l, r])?.unwrap(),
                            ),
                            EirBinaryOp::BitAnd | EirBinaryOp::BitOr | EirBinaryOp::BitXor | EirBinaryOp::Shl | EirBinaryOp::Shr => {
                                let code = match op {
                                    EirBinaryOp::BitAnd => 0,
                                    EirBinaryOp::BitOr => 1,
                                    EirBinaryOp::BitXor => 2,
                                    EirBinaryOp::Shl => 3,
                                    _ => 4,
                                };
                                let op_c = builder.ins().iconst(types::I32, code);
                                (
                                    false,
                                    self.call_aot_rt(builder, "er_aot_val_bitop", &[types::I64, types::I64, types::I32], Some(types::I64), &[l, r, op_c])?.unwrap(),
                                )
                            }
                            EirBinaryOp::Eq => (
                                true,
                                self.call_aot_rt(builder, "er_aot_val_eq", &[types::I64, types::I64], Some(types::I64), &[l, r])?.unwrap(),
                            ),
                            EirBinaryOp::Ne => (
                                true,
                                self.call_aot_rt(builder, "er_aot_val_neq", &[types::I64, types::I64], Some(types::I64), &[l, r])?.unwrap(),
                            ),
                            EirBinaryOp::Lt | EirBinaryOp::Le | EirBinaryOp::Gt | EirBinaryOp::Ge => {
                                let code = match op {
                                    EirBinaryOp::Lt => 0,
                                    EirBinaryOp::Le => 1,
                                    EirBinaryOp::Gt => 2,
                                    _ => 3,
                                };
                                let op_c = builder.ins().iconst(types::I32, code);
                                (
                                    true,
                                    self.call_aot_rt(builder, "er_aot_val_cmp", &[types::I64, types::I64, types::I32], Some(types::I64), &[l, r, op_c])?.unwrap(),
                                )
                            }
                        };
                        if is_cmp {
                            let t_val = builder.ins().iconst(types::I64, TAG_TRUE as i64);
                            let is_true = builder.ins().icmp(IntCC::Equal, val_res, t_val);
                            let b = builder.ins().uextend(types::I64, is_true);
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, b, false)?;
                        } else {
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, val_res, true)?;
                        }
                    } else {
                        let l = self.read_int_reg(builder, &int_vars, &promoted_cells, *left)?;
                        let r = self.read_int_reg(builder, &int_vars, &promoted_cells, *right)?;
                        let res = match op {
                            EirBinaryOp::Add => {
                                if let Some(concat_fid) = self.str_concat_fid {
                                    let str_tag = builder.ins().iconst(types::I64, 0xfff4_0000_0000_0000_u64 as i64);
                                    let mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000_u64 as i64);
                                    let l_tag = builder.ins().band(l, mask);
                                    let r_tag = builder.ins().band(r, mask);
                                    let l_is_str = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::Equal, l_tag, str_tag);
                                    let r_is_str = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::Equal, r_tag, str_tag);
                                    let either_str = builder.ins().bor(l_is_str, r_is_str);

                                    let concat_block = builder.create_block();
                                    let add_block = builder.create_block();
                                    let merge_add_block = builder.create_block();

                                    builder.ins().brif(either_str, concat_block, &[], add_block, &[]);

                                    builder.switch_to_block(concat_block);
                                    let concat_ref = self.module.declare_func_in_func(concat_fid, builder.func);
                                    let call_inst = builder.ins().call(concat_ref, &[l, r]);
                                    let c_res = builder.inst_results(call_inst)[0];
                                    builder.def_var(int_vars[*dest], c_res);
                                    builder.ins().jump(merge_add_block, &[]);

                                    builder.switch_to_block(add_block);
                                    let i_res = builder.ins().iadd(l, r);
                                    builder.def_var(int_vars[*dest], i_res);
                                    builder.ins().jump(merge_add_block, &[]);

                                    builder.switch_to_block(merge_add_block);
                                    builder.use_var(int_vars[*dest])
                                } else {
                                    builder.ins().iadd(l, r)
                                }
                            }
                            EirBinaryOp::Sub => builder.ins().isub(l, r),
                            EirBinaryOp::Mul => builder.ins().imul(l, r),
                            EirBinaryOp::Div => builder.ins().sdiv(l, r),
                            EirBinaryOp::Mod => builder.ins().srem(l, r),
                            EirBinaryOp::BitAnd => builder.ins().band(l, r),
                            EirBinaryOp::BitOr => builder.ins().bor(l, r),
                            EirBinaryOp::BitXor => builder.ins().bxor(l, r),
                            EirBinaryOp::Shl => builder.ins().ishl(l, r),
                            EirBinaryOp::Shr => builder.ins().sshr(l, r),
                            EirBinaryOp::Lt => {
                                let c = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::SignedLessThan, l, r);
                                builder.ins().uextend(types::I64, c)
                            }
                            EirBinaryOp::Le => {
                                let c = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::SignedLessThanOrEqual, l, r);
                                builder.ins().uextend(types::I64, c)
                            }
                            EirBinaryOp::Gt => {
                                let c = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::SignedGreaterThan, l, r);
                                builder.ins().uextend(types::I64, c)
                            }
                            EirBinaryOp::Ge => {
                                let c = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::SignedGreaterThanOrEqual, l, r);
                                builder.ins().uextend(types::I64, c)
                            }
                            EirBinaryOp::Eq => {
                                if *ty == EirType::Ptr {
                                    let c = if self.uses_gc_stub {
                                        let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                                        let lp = builder.ins().band(l, mask);
                                        let rp = builder.ins().band(r, mask);
                                        builder.ins().icmp(IntCC::Equal, lp, rp)
                                    } else {
                                        builder.ins().icmp(IntCC::Equal, l, r)
                                    };
                                    builder.ins().uextend(types::I64, c)
                                } else if let Some(streq_fid) = self.str_eq_fid {
                                    let streq_ref = self.module.declare_func_in_func(streq_fid, builder.func);
                                    let call_inst = builder.ins().call(streq_ref, &[l, r]);
                                    builder.inst_results(call_inst)[0]
                                } else {
                                    let c = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::Equal, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                            }
                            EirBinaryOp::Ne => {
                                if *ty == EirType::Ptr && self.uses_gc_stub {
                                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                                    let lp = builder.ins().band(l, mask);
                                    let rp = builder.ins().band(r, mask);
                                    let c = builder.ins().icmp(IntCC::NotEqual, lp, rp);
                                    builder.ins().uextend(types::I64, c)
                                } else {
                                    let c = builder.ins().icmp(cranelift_codegen::ir::condcodes::IntCC::NotEqual, l, r);
                                    builder.ins().uextend(types::I64, c)
                                }
                            }
                        };
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                    }
                }
                EirInst::Unary { dest, op, ty, src } => {
                    match op {
                        EirUnaryOp::Neg => {
                            if *ty == EirType::F64 {
                                let s = builder.use_var(float_vars[*src]);
                                let res = builder.ins().fneg(s);
                                builder.def_var(float_vars[*dest], res);
                            } else if self.uses_gc_stub && *ty == EirType::Dynamic {
                                let s = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let res = self
                                    .call_aot_rt(builder, "er_aot_val_neg", &[types::I64], Some(types::I64), &[s])?
                                    .unwrap();
                                self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                            } else {
                                let s = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let res = builder.ins().ineg(s);
                                self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                            }
                        }
                        EirUnaryOp::BitNot => {
                            if self.uses_gc_stub && *ty == EirType::Dynamic {
                                let s = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let op_c = builder.ins().iconst(types::I32, 5);
                                let res = self
                                    .call_aot_rt(
                                        builder,
                                        "er_aot_val_bitop",
                                        &[types::I64, types::I64, types::I32],
                                        Some(types::I64),
                                        &[s, s, op_c],
                                    )?
                                    .unwrap();
                                self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                            } else {
                                let s = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let res = builder.ins().bnot(s);
                                self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                            }
                        }
                        EirUnaryOp::Not => {
                            let res = if *ty == EirType::F64 {
                                let s = builder.use_var(float_vars[*src]);
                                let zero_f = builder.ins().f64const(0.0);
                                let c = builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::Equal, s, zero_f);
                                builder.ins().uextend(types::I64, c)
                            } else if self.uses_gc_stub && *ty == EirType::Dynamic {
                                let s = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let truthy = self
                                    .call_aot_rt(builder, "er_aot_is_truthy", &[types::I64], Some(types::I64), &[s])?
                                    .unwrap();
                                let c = builder.ins().icmp_imm_s(IntCC::Equal, truthy, 0);
                                builder.ins().uextend(types::I64, c)
                            } else {
                                let s = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                                let c = builder.ins().icmp_imm_s(IntCC::Equal, s, 0);
                                builder.ins().uextend(types::I64, c)
                            };
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                        }
                    }
                }
                EirInst::Call { dest, func_name, args, ret_ty } => {
                    if let Some(&(target_fid, ref target_sig)) = self.declared_funcs.get(func_name) {
                        let sret_info = self.sret_funcs.get(func_name).copied();
                        let user_arity = if sret_info.is_some() {
                            target_sig.params.len().saturating_sub(1)
                        } else {
                            target_sig.params.len()
                        };
                        let target_ref = self.module.declare_func_in_func(target_fid, builder.func);
                        let mut arg_vals = Vec::with_capacity(target_sig.params.len());
                        for i in 0..user_arity {
                            if let Some(&arg_reg) = args.get(i) {
                                arg_vals.push(self.read_int_reg(builder, &int_vars, &promoted_cells, arg_reg)?);
                            } else {
                                let fill = if self.uses_gc_stub { TAG_NULL as i64 } else { 0 };
                                arg_vals.push(builder.ins().iconst(types::I64, fill));
                            }
                        }
                        if let Some((sret_size, sret_align)) = sret_info {
                            let sret_slot = builder.create_sized_stack_slot(StackSlotData::new(
                                StackSlotKind::ExplicitSlot,
                                sret_size.max(1) as u32,
                                sret_align.max(1).trailing_zeros() as u8,
                            ));
                            let sret_addr = builder.ins().stack_addr(types::I64, sret_slot, 0);
                            arg_vals.push(sret_addr);
                        }
                        let call_inst = builder.ins().call(target_ref, &arg_vals);
                        let results = builder.inst_results(call_inst);
                        if !results.is_empty() {
                            let res_val = results[0];
                            if *ret_ty == EirType::F64 {
                                builder.def_var(float_vars[*dest], res_val);
                            } else {
                                self.write_int_reg(
                                    builder,
                                    &int_vars,
                                    &promoted_cells,
                                    shadow_slot,
                                    *dest,
                                    res_val,
                                    true,
                                )?;
                            }
                        }
                        self.emit_exc_check(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                    }
                }
                EirInst::Jump { target } => {
                    if self.uses_gc_stub && *target <= idx {
                        self.call_aot_rt(builder, "er_aot_gc_safepoint", &[], None, &[])?;
                    }
                    let target_block = block_map[target];
                    builder.ins().jump(target_block, &[]);
                    terminated = true;
                }
                EirInst::BranchIfFalse { cond, cond_ty, target } => {
                    let is_false = if *cond_ty == EirType::F64 {
                        let fv = builder.use_var(float_vars[*cond]);
                        let z = builder.ins().f64const(0.0);
                        builder.ins().fcmp(cranelift_codegen::ir::condcodes::FloatCC::Equal, fv, z)
                    } else if self.uses_gc_stub && *cond_ty == EirType::Dynamic {
                        let dv = self.read_int_reg(builder, &int_vars, &promoted_cells, *cond)?;
                        let truthy = self
                            .call_aot_rt(builder, "er_aot_is_truthy", &[types::I64], Some(types::I64), &[dv])?
                            .unwrap();
                        builder.ins().icmp_imm_s(IntCC::Equal, truthy, 0)
                    } else {
                        let iv = self.read_int_reg(builder, &int_vars, &promoted_cells, *cond)?;
                        builder.ins().icmp_imm_s(IntCC::Equal, iv, 0)
                    };
                    let target_block = block_map[target];
                    let next_block = builder.create_block();
                    builder.ins().brif(is_false, target_block, &[], next_block, &[]);
                    builder.switch_to_block(next_block);
                    terminated = false;
                }
                EirInst::Return { val } => {
                    let sret_size_opt = self.sret_funcs.get(&func.name).map(|(sz, _)| *sz);
                    let ret_vals: Vec<cranelift_codegen::ir::Value> =
                        if let (Some(sret_size), Some(sret_ptr), Some((reg, _))) =
                            (sret_size_opt, sret_ptr_val, val)
                        {
                            let src_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *reg)?;
                            let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                            let src_ptr = builder.ins().band(src_val, mask);
                            let sz_v = builder.ins().iconst(types::I64, sret_size as i64);
                            self.emit_raw_memcpy_call(builder, sret_ptr, src_ptr, sz_v)?;
                            vec![sret_ptr]
                        } else if let Some((reg, ty)) = val {
                            if self.uses_gc_stub && func.name == "main" {
                                if *ty == EirType::I64 {
                                    vec![self.read_int_reg(builder, &int_vars, &promoted_cells, *reg)?]
                                } else {
                                    vec![builder.ins().iconst(types::I64, 0)]
                                }
                            } else if *ty == EirType::F64 {
                                vec![builder.use_var(float_vars[*reg])]
                            } else {
                                vec![self.read_int_reg(builder, &int_vars, &promoted_cells, *reg)?]
                            }
                        } else if func.name == "main" {
                            vec![builder.ins().iconst(types::I64, 0)]
                        } else {
                            Vec::new()
                        };

                    if shadow_slot.is_some() {
                        self.call_aot_rt(builder, "er_aot_pop_roots", &[], None, &[])?;
                    }
                    builder.ins().return_(&ret_vals);
                    terminated = true;
                }
                EirInst::Print { reg, .. } | EirInst::Println { reg, .. } => {
                    if self.uses_gc_stub {
                        let val = self.read_int_reg(builder, &int_vars, &promoted_cells, *reg)?;
                        let sym = if matches!(inst, EirInst::Println { .. }) {
                            "er_aot_println_val"
                        } else {
                            "er_aot_print_val"
                        };
                        self.call_aot_rt(builder, sym, &[types::I64], None, &[val])?;
                    } else if self.print_i64_fid.is_some() {
                        let val = self.read_int_reg(builder, &int_vars, &promoted_cells, *reg)?;
                        if let Some(print_str_fid) = self.print_str_fid {
                            let tag_mask = builder.ins().iconst(types::I64, (!PTR_MASK) as i64);
                            let str_tag = builder.ins().iconst(types::I64, TAG_STRING as i64);
                            let masked_tag = builder.ins().band(val, tag_mask);
                            let is_str = builder.ins().icmp(IntCC::Equal, masked_tag, str_tag);
                            let str_blk = builder.create_block();
                            let int_blk = builder.create_block();
                            let done_blk = builder.create_block();
                            builder.ins().brif(is_str, str_blk, &[], int_blk, &[]);

                            builder.switch_to_block(str_blk);
                            let print_s_ref = self.module.declare_func_in_func(print_str_fid, builder.func);
                            let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                            let raw_ptr = builder.ins().band(val, ptr_mask);
                            builder.ins().call(print_s_ref, &[raw_ptr]);
                            builder.ins().jump(done_blk, &[]);

                            builder.switch_to_block(int_blk);
                            let print_i_ref = self
                                .module
                                .declare_func_in_func(self.print_i64_fid.unwrap(), builder.func);
                            builder.ins().call(print_i_ref, &[val]);
                            builder.ins().jump(done_blk, &[]);

                            builder.switch_to_block(done_blk);
                        } else if let Some(print_i64_fid) = self.print_i64_fid {
                            let print_ref = self.module.declare_func_in_func(print_i64_fid, builder.func);
                            builder.ins().call(print_ref, &[val]);
                        }
                    }
                }
                EirInst::ConstString { dest, val } => {
                    if self.uses_gc_stub {
                        let s_val = self.emit_interned_string_val(builder, val)?;
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, s_val, true)?;
                    } else if let Some(&str_id) = self.string_literals.get(val) {
                        let data_ref = self.module.declare_data_in_func(str_id, builder.func);
                        let ptr = builder.ins().symbol_value(types::I64, data_ref);
                        let tag = builder.ins().iconst(types::I64, 0xfff4_0000_0000_0000_u64 as i64);
                        let tagged = builder.ins().bor(ptr, tag);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, tagged, false)?;
                    }
                }
                EirInst::ConstFuncPtr { dest, symbol } | EirInst::MakeClosure { dest, symbol, .. } => {
                    let upvalues: &[(bool, usize)] = match inst {
                        EirInst::MakeClosure { upvalues, .. } => upvalues.as_slice(),
                        _ => &[],
                    };
                    if self.uses_gc_stub {
                        if let (Some(&(fid, _)), Some(&(thunk_fid, arity, _))) = (
                            self.declared_funcs.get(symbol),
                            self.declared_thunks.get(symbol),
                        ) {
                            let fn_ref = self.module.declare_func_in_func(fid, builder.func);
                            let fn_addr = builder.ins().func_addr(types::I64, fn_ref);
                            let thunk_ref = self.module.declare_func_in_func(thunk_fid, builder.func);
                            let thunk_addr = builder.ins().func_addr(types::I64, thunk_ref);
                            let arity_v = builder.ins().iconst(types::I64, arity as i64);
                            let (upvals_ptr, upvals_cnt) = if !upvalues.is_empty() {
                                let arr_slot = upval_array_slot.expect("upval_array_slot required");
                                for (i, &(is_local, slot_or_idx)) in upvalues.iter().enumerate() {
                                    let cell_ptr = if is_local {
                                        let cv = *promoted_cells.get(&slot_or_idx).ok_or_else(|| {
                                            anyhow::anyhow!(
                                                "Missing promoted cell for local slot {} in {}",
                                                slot_or_idx,
                                                func.name
                                            )
                                        })?;
                                        builder.use_var(cv)
                                    } else {
                                        let self_var = closure_self_var.ok_or_else(|| {
                                            anyhow::anyhow!(
                                                "Parent closure_self missing when forwarding upvalue {} in {}",
                                                slot_or_idx,
                                                func.name
                                            )
                                        })?;
                                        let parent_ptr = builder.use_var(self_var);
                                        let idx_v = builder.ins().iconst(types::I64, slot_or_idx as i64);
                                        self.call_aot_rt(
                                            builder,
                                            "er_aot_closure_get_upvalue",
                                            &[types::I64, types::I64],
                                            Some(types::I64),
                                            &[parent_ptr, idx_v],
                                        )?
                                        .unwrap()
                                    };
                                    builder.ins().stack_store(types::I64, cell_ptr, arr_slot, (i * 8) as i32);
                                }
                                let ptr_v = builder.ins().stack_addr(types::I64, arr_slot, 0);
                                let cnt_v = builder.ins().iconst(types::I64, upvalues.len() as i64);
                                (ptr_v, cnt_v)
                            } else {
                                (
                                    builder.ins().iconst(types::I64, 0),
                                    builder.ins().iconst(types::I64, 0),
                                )
                            };
                            let closure_val = self
                                .call_aot_rt(
                                    builder,
                                    "er_aot_make_closure_raw",
                                    &[types::I64, types::I64, types::I64, types::I64, types::I64],
                                    Some(types::I64),
                                    &[fn_addr, thunk_addr, arity_v, upvals_ptr, upvals_cnt],
                                )?
                                .unwrap();
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, closure_val, true)?;
                        }
                    } else if let Some(&(fid, _)) = self.declared_funcs.get(symbol) {
                        let fn_ref = self.module.declare_func_in_func(fid, builder.func);
                        let fn_addr = builder.ins().func_addr(types::I64, fn_ref);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, fn_addr, false)?;
                    }
                }
                EirInst::GetUpvalue { dest, upval_idx } => {
                    if self.uses_gc_stub {
                        let self_var = closure_self_var.ok_or_else(|| {
                            anyhow::anyhow!("GetUpvalue without closure_self in {}", func.name)
                        })?;
                        let closure_self = builder.use_var(self_var);
                        let idx_v = builder.ins().iconst(types::I64, *upval_idx as i64);
                        let cell_ptr = self
                            .call_aot_rt(
                                builder,
                                "er_aot_closure_get_upvalue",
                                &[types::I64, types::I64],
                                Some(types::I64),
                                &[closure_self, idx_v],
                            )?
                            .unwrap();
                        let val = self
                            .call_aot_rt(
                                builder,
                                "er_aot_get_upvalue_cell",
                                &[types::I64],
                                Some(types::I64),
                                &[cell_ptr],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, val, true)?;
                    }
                }
                EirInst::SetUpvalue { src, upval_idx } => {
                    if self.uses_gc_stub {
                        let val = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                        let self_var = closure_self_var.ok_or_else(|| {
                            anyhow::anyhow!("SetUpvalue without closure_self in {}", func.name)
                        })?;
                        let closure_self = builder.use_var(self_var);
                        let idx_v = builder.ins().iconst(types::I64, *upval_idx as i64);
                        let cell_ptr = self
                            .call_aot_rt(
                                builder,
                                "er_aot_closure_get_upvalue",
                                &[types::I64, types::I64],
                                Some(types::I64),
                                &[closure_self, idx_v],
                            )?
                            .unwrap();
                        self.call_aot_rt(
                            builder,
                            "er_aot_set_upvalue_cell",
                            &[types::I64, types::I64],
                            None,
                            &[cell_ptr, val],
                        )?;
                    }
                }
                EirInst::DefineGlobal { name, src } => {
                    let val = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                    if self.uses_gc_stub {
                        let (ptr, len) = self.emit_literal_ptr_and_len(builder, name)?;
                        self.call_aot_rt(
                            builder,
                            "er_aot_set_global",
                            &[types::I64, types::I64, types::I64],
                            None,
                            &[ptr, len, val],
                        )?;
                    } else if let Some(&data_id) = self.global_data_ids.get(name) {
                        let data_ref = self.module.declare_data_in_func(data_id, builder.func);
                        let ptr = builder.ins().symbol_value(types::I64, data_ref);
                        builder.ins().store(cranelift_codegen::ir::MemFlagsData::new(), val, ptr, 0);
                    }
                }
                EirInst::GetGlobal { dest, name } => {
                    if name == "print" || name == "println" {
                        let print_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0001_u64 as i64);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, print_tag, false)?;
                    } else if name == "serve" {
                        let serve_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0002_u64 as i64);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, serve_tag, false)?;
                    } else if name == "JSON" {
                        let json_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0003_u64 as i64);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, json_tag, false)?;
                    } else if name == "gc" && self.uses_gc_stub {
                        let gc_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0005_u64 as i64);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, gc_tag, false)?;
                    } else if self.uses_gc_stub {
                        let (ptr, len) = self.emit_literal_ptr_and_len(builder, name)?;
                        let val = self
                            .call_aot_rt(
                                builder,
                                "er_aot_get_global",
                                &[types::I64, types::I64],
                                Some(types::I64),
                                &[ptr, len],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, val, true)?;
                    } else if let Some(&data_id) = self.global_data_ids.get(name) {
                        let data_ref = self.module.declare_data_in_func(data_id, builder.func);
                        let ptr = builder.ins().symbol_value(types::I64, data_ref);
                        let val = builder.ins().load(types::I64, cranelift_codegen::ir::MemFlagsData::new(), ptr, 0);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, val, false)?;
                    } else {
                        let zero = builder.ins().iconst(types::I64, 0);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, zero, false)?;
                    }
                }
                EirInst::CallDynamic { dest, callee, args } => {
                    let callee_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *callee)?;
                    let mut preloaded_args = Vec::with_capacity(args.len());
                    for &arg_reg in args {
                        preloaded_args.push(self.read_int_reg(builder, &int_vars, &promoted_cells, arg_reg)?);
                    }
                    let print_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0001_u64 as i64);
                    let is_print = builder.ins().icmp(IntCC::Equal, callee_val, print_tag);

                    let serve_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0002_u64 as i64);
                    let is_serve = builder.ins().icmp(IntCC::Equal, callee_val, serve_tag);

                    let stringify_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0004_u64 as i64);
                    let is_stringify = builder.ins().icmp(IntCC::Equal, callee_val, stringify_tag);

                    let gc_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0005_u64 as i64);
                    let is_gc = builder.ins().icmp(IntCC::Equal, callee_val, gc_tag);

                    let parse_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0006_u64 as i64);
                    let is_parse = builder.ins().icmp(IntCC::Equal, callee_val, parse_tag);

                    let print_block = builder.create_block();
                    let check_serve_block = builder.create_block();
                    let serve_block = builder.create_block();
                    let check_stringify_block = builder.create_block();
                    let stringify_block = builder.create_block();
                    let check_parse_block = builder.create_block();
                    let parse_block = builder.create_block();
                    let check_gc_block = builder.create_block();
                    let gc_block = builder.create_block();
                    let indirect_block = builder.create_block();
                    let merge_block = builder.create_block();

                    builder.ins().brif(is_print, print_block, &[], check_serve_block, &[]);

                    builder.switch_to_block(check_serve_block);
                    builder.ins().brif(is_serve, serve_block, &[], check_stringify_block, &[]);

                    builder.switch_to_block(check_stringify_block);
                    builder.ins().brif(is_stringify, stringify_block, &[], check_parse_block, &[]);

                    builder.switch_to_block(check_parse_block);
                    builder.ins().brif(is_parse, parse_block, &[], check_gc_block, &[]);

                    builder.switch_to_block(check_gc_block);
                    builder.ins().brif(is_gc, gc_block, &[], indirect_block, &[]);

                    // serve_block
                    builder.switch_to_block(serve_block);
                    if self.uses_gc_stub {
                        if self.is_server {
                            let cfg_val = preloaded_args.first().copied().unwrap_or_else(|| {
                                builder.ins().iconst(types::I64, TAG_NULL as i64)
                            });
                            self.call_aot_rt(builder, "er_aot_serve", &[types::I64], None, &[cfg_val])?;
                        }
                    } else if let Some(serve_fid) = self.serve_config_fid {
                        let serve_ref = self.module.declare_func_in_func(serve_fid, builder.func);
                        let cfg_val = preloaded_args.first().copied().unwrap_or_else(|| {
                            builder.ins().iconst(types::I64, 0)
                        });
                        builder.ins().call(serve_ref, &[cfg_val]);
                    }
                    let null_raw = if self.uses_gc_stub { TAG_NULL as i64 } else { 0 };
                    let zero_ret = builder.ins().iconst(types::I64, null_raw);
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, zero_ret, false)?;
                    builder.ins().jump(merge_block, &[]);

                    // stringify_block
                    builder.switch_to_block(stringify_block);
                    if self.uses_gc_stub {
                        let arg_val = preloaded_args.first().copied().unwrap_or_else(|| {
                            builder.ins().iconst(types::I64, TAG_NULL as i64)
                        });
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_json_stringify",
                                &[types::I64],
                                Some(types::I64),
                                &[arg_val],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                    } else if let Some(stringify_fid) = self.json_stringify_fid {
                        let stringify_ref = self.module.declare_func_in_func(stringify_fid, builder.func);
                        let arg_val = preloaded_args.first().copied().unwrap_or_else(|| {
                            builder.ins().iconst(types::I64, 0)
                        });
                        let call_inst = builder.ins().call(stringify_ref, &[arg_val]);
                        let res = builder.inst_results(call_inst)[0];
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                    } else {
                        let zero = builder.ins().iconst(types::I64, 0);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, zero, false)?;
                    }
                    builder.ins().jump(merge_block, &[]);

                    // parse_block
                    builder.switch_to_block(parse_block);
                    if self.uses_gc_stub {
                        let arg_val = preloaded_args.first().copied().unwrap_or_else(|| {
                            builder.ins().iconst(types::I64, TAG_NULL as i64)
                        });
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_json_parse",
                                &[types::I64],
                                Some(types::I64),
                                &[arg_val],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                    } else {
                        let zero = builder.ins().iconst(types::I64, null_raw);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, zero, false)?;
                    }
                    builder.ins().jump(merge_block, &[]);

                    // gc_block
                    builder.switch_to_block(gc_block);
                    if self.uses_gc_stub {
                        self.call_aot_rt(builder, "er_aot_gc_collect", &[], None, &[])?;
                    }
                    let gc_ret = builder.ins().iconst(types::I64, null_raw);
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, gc_ret, true)?;
                    builder.ins().jump(merge_block, &[]);

                    // print_block: print all arguments cleanly matching VM formatting
                    builder.switch_to_block(print_block);
                    if self.uses_gc_stub {
                        if preloaded_args.is_empty() {
                            self.call_aot_rt(builder, "er_aot_print_newline", &[], None, &[])?;
                        } else if preloaded_args.len() == 1 {
                            self.call_aot_rt(builder, "er_aot_println_val", &[types::I64], None, &[preloaded_args[0]])?;
                        } else {
                            for (arg_idx, &arg_val) in preloaded_args.iter().enumerate() {
                                if arg_idx > 0 {
                                    self.call_aot_rt(builder, "er_aot_print_space", &[], None, &[])?;
                                }
                                self.call_aot_rt(builder, "er_aot_print_val", &[types::I64], None, &[arg_val])?;
                            }
                            self.call_aot_rt(builder, "er_aot_print_newline", &[], None, &[])?;
                        }
                        let null_v = builder.ins().iconst(types::I64, TAG_NULL as i64);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, null_v, true)?;
                    } else {
                        for &arg_val in &preloaded_args {
                            let mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000_u64 as i64);
                            let masked = builder.ins().band(arg_val, mask);
                            let str_tag = builder.ins().iconst(types::I64, 0xfff4_0000_0000_0000_u64 as i64);
                            let is_str = builder.ins().icmp(IntCC::Equal, masked, str_tag);

                            let str_block = builder.create_block();
                            let int_block = builder.create_block();
                            let next_arg_block = builder.create_block();

                            builder.ins().brif(is_str, str_block, &[], int_block, &[]);

                            builder.switch_to_block(str_block);
                            if let Some(print_str_fid) = self.print_str_fid {
                                let print_ref = self.module.declare_func_in_func(print_str_fid, builder.func);
                                let ptr_mask = builder.ins().iconst(types::I64, 0x0000_ffff_ffff_ffff_u64 as i64);
                                let raw_ptr = builder.ins().band(arg_val, ptr_mask);
                                builder.ins().call(print_ref, &[raw_ptr]);
                            }
                            builder.ins().jump(next_arg_block, &[]);

                            builder.switch_to_block(int_block);
                            if let Some(print_i64_fid) = self.print_i64_fid {
                                let print_ref = self.module.declare_func_in_func(print_i64_fid, builder.func);
                                builder.ins().call(print_ref, &[arg_val]);
                            }
                            builder.ins().jump(next_arg_block, &[]);

                            builder.switch_to_block(next_arg_block);
                        }
                        let zero_ret = builder.ins().iconst(types::I64, 0);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, zero_ret, false)?;
                    }
                    builder.ins().jump(merge_block, &[]);

                    // indirect_block: dynamic closure/method/function call
                    builder.switch_to_block(indirect_block);
                    if self.uses_gc_stub {
                        let mask = builder.ins().iconst(types::I64, 0xffff_0000_0000_0000_u64 as i64);
                        let masked = builder.ins().band(callee_val, mask);
                        let is_raw_ptr = builder.ins().icmp_imm_s(IntCC::Equal, masked, 0);

                        let raw_call_blk = builder.create_block();
                        let val_call_blk = builder.create_block();

                        builder.ins().brif(is_raw_ptr, raw_call_blk, &[], val_call_blk, &[]);

                        builder.switch_to_block(raw_call_blk);
                        let mut dyn_sig = self.module.make_signature();
                        for _ in args {
                            dyn_sig.params.push(AbiParam::new(types::I64));
                        }
                        dyn_sig.returns.push(AbiParam::new(types::I64));
                        let sig_ref = builder.import_signature(dyn_sig);
                        let call_inst = builder.ins().call_indirect(sig_ref, callee_val, &preloaded_args);
                        let results = builder.inst_results(call_inst);
                        let raw_res = if !results.is_empty() {
                            results[0]
                        } else {
                            builder.ins().iconst(types::I64, null_raw)
                        };
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, raw_res, true)?;
                        builder.ins().jump(merge_block, &[]);

                        builder.switch_to_block(val_call_blk);
                        let args_ptr = if let (Some(slot), false) = (dyn_args_slot, preloaded_args.is_empty()) {
                            for (i, &av) in preloaded_args.iter().enumerate() {
                                builder.ins().stack_store(types::I64, av, slot, (i * 8) as i32);
                            }
                            builder.ins().stack_addr(types::I64, slot, 0)
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        let arg_cnt = builder.ins().iconst(types::I64, preloaded_args.len() as i64);
                        let val_res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_call_value",
                                &[types::I64, types::I64, types::I64],
                                Some(types::I64),
                                &[callee_val, args_ptr, arg_cnt],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, val_res, true)?;
                        builder.ins().jump(merge_block, &[]);
                    } else {
                        let mut dyn_sig = self.module.make_signature();
                        for _ in args {
                            dyn_sig.params.push(AbiParam::new(types::I64));
                        }
                        dyn_sig.returns.push(AbiParam::new(types::I64));
                        let sig_ref = builder.import_signature(dyn_sig);
                        let call_inst = builder.ins().call_indirect(sig_ref, callee_val, &preloaded_args);
                        let results = builder.inst_results(call_inst);
                        let indirect_res = if !results.is_empty() {
                            results[0]
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, indirect_res, false)?;
                        builder.ins().jump(merge_block, &[]);
                    }

                    // merge_block
                    builder.switch_to_block(merge_block);
                    self.emit_exc_check(
                        builder,
                        func,
                        idx,
                        &block_map,
                        &int_vars,
                        &promoted_cells,
                        shadow_slot,
                    )?;
                }
                EirInst::MakeArray { dest, start_reg, count } => {
                    if self.uses_gc_stub {
                        let elems_ptr = if let (Some(slot), true) = (shadow_slot, *count > 0) {
                            for i in 0..*count {
                                let r = start_reg + i;
                                let v = self.read_int_reg(builder, &int_vars, &promoted_cells, r)?;
                                store_shadow_slot(builder, shadow_slot, r, v);
                            }
                            builder.ins().stack_addr(types::I64, slot, (*start_reg * 8) as i32)
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        let cnt_val = builder.ins().iconst(types::I64, *count as i64);
                        let arr_val = self
                            .call_aot_rt(
                                builder,
                                "er_aot_make_array",
                                &[types::I64, types::I64],
                                Some(types::I64),
                                &[elems_ptr, cnt_val],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, arr_val, true)?;
                    }
                }
                EirInst::AllocArray { dest, cap } => {
                    if self.uses_gc_stub {
                        let cap_val = builder.ins().iconst(types::I64, *cap as i64);
                        let arr_val = self
                            .call_aot_rt(
                                builder,
                                "er_aot_array_alloc",
                                &[types::I64],
                                Some(types::I64),
                                &[cap_val],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, arr_val, true)?;
                    }
                }
                EirInst::ArrayPush { arr, val } => {
                    if self.uses_gc_stub {
                        let arr_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arr)?;
                        let val_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *val)?;
                        self.call_aot_rt(
                            builder,
                            "er_aot_array_push",
                            &[types::I64, types::I64],
                            Some(types::I64),
                            &[arr_v, val_v],
                        )?;
                    }
                }
                EirInst::ArrayGet { dest, arr, index } => {
                    if self.uses_gc_stub {
                        let arr_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arr)?;
                        let idx_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *index)?;
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_array_get",
                                &[types::I64, types::I64],
                                Some(types::I64),
                                &[arr_v, idx_v],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                        self.emit_exc_check(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                    }
                }
                EirInst::ArraySet { arr, index, val } => {
                    if self.uses_gc_stub {
                        let arr_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arr)?;
                        let idx_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *index)?;
                        let val_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *val)?;
                        self.call_aot_rt(
                            builder,
                            "er_aot_array_set",
                            &[types::I64, types::I64, types::I64],
                            None,
                            &[arr_v, idx_v, val_v],
                        )?;
                        self.emit_exc_check(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                    }
                }
                EirInst::MakeObject { dest, start_reg, pair_count } => {
                    if self.uses_gc_stub {
                        let kv_ptr = if let (Some(slot), true) = (shadow_slot, *pair_count > 0) {
                            for i in 0..(*pair_count * 2) {
                                let r = start_reg + i;
                                let v = self.read_int_reg(builder, &int_vars, &promoted_cells, r)?;
                                store_shadow_slot(builder, shadow_slot, r, v);
                            }
                            builder.ins().stack_addr(types::I64, slot, (*start_reg * 8) as i32)
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        let cnt_val = builder.ins().iconst(types::I64, *pair_count as i64);
                        let obj_val = self
                            .call_aot_rt(
                                builder,
                                "er_aot_make_object",
                                &[types::I64, types::I64],
                                Some(types::I64),
                                &[kv_ptr, cnt_val],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, obj_val, true)?;
                        self.emit_exc_check(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                    } else if let (Some(alloc_fid), Some(set_fid)) = (self.alloc_object_fid, self.object_set_fid) {
                        let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
                        let set_ref = self.module.declare_func_in_func(set_fid, builder.func);
                        let call_alloc = builder.ins().call(alloc_ref, &[]);
                        let obj_val = builder.inst_results(call_alloc)[0];
                        for i in 0..*pair_count {
                            let k_reg = start_reg + i * 2;
                            let v_reg = start_reg + i * 2 + 1;
                            let k_val = self.read_int_reg(builder, &int_vars, &promoted_cells, k_reg)?;
                            let v_val = self.read_int_reg(builder, &int_vars, &promoted_cells, v_reg)?;
                            builder.ins().call(set_ref, &[obj_val, k_val, v_val]);
                        }
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, obj_val, false)?;
                    }
                }
                EirInst::DefineStruct { name, fields, methods } => {
                    if self.uses_gc_stub {
                        let (name_ptr, name_len) = self.emit_literal_ptr_and_len(builder, name)?;
                        let f_cnt = builder.ins().iconst(types::I64, fields.len() as i64);
                        let m_cnt = builder.ins().iconst(types::I64, methods.len() as i64);
                        let handle = self
                            .call_aot_rt(
                                builder,
                                "er_aot_struct_begin",
                                &[types::I64, types::I64, types::I64, types::I64],
                                Some(types::I64),
                                &[name_ptr, name_len, f_cnt, m_cnt],
                            )?
                            .unwrap();

                        for f in fields {
                            let (fptr, flen) = self.emit_literal_ptr_and_len(builder, f)?;
                            self.call_aot_rt(
                                builder,
                                "er_aot_struct_add_field",
                                &[types::I64, types::I64, types::I64],
                                None,
                                &[handle, fptr, flen],
                            )?;
                        }

                        for (m_name, m_sym, m_arity) in methods {
                            if let (Some(&(fid, _)), Some(&(thunk_fid, _, _))) = (
                                self.declared_funcs.get(m_sym),
                                self.declared_thunks.get(m_sym),
                            ) {
                                let (mptr, mlen) = self.emit_literal_ptr_and_len(builder, m_name)?;
                                let fn_ref = self.module.declare_func_in_func(fid, builder.func);
                                let fn_addr = builder.ins().func_addr(types::I64, fn_ref);
                                let thunk_ref = self.module.declare_func_in_func(thunk_fid, builder.func);
                                let thunk_addr = builder.ins().func_addr(types::I64, thunk_ref);
                                let arity_v = builder.ins().iconst(types::I64, *m_arity as i64);
                                self.call_aot_rt(
                                    builder,
                                    "er_aot_struct_add_method",
                                    &[types::I64, types::I64, types::I64, types::I64, types::I64, types::I64],
                                    None,
                                    &[handle, mptr, mlen, fn_addr, thunk_addr, arity_v],
                                )?;
                            }
                        }

                        let shape_val = self
                            .call_aot_rt(
                                builder,
                                "er_aot_struct_finish",
                                &[types::I64],
                                Some(types::I64),
                                &[handle],
                            )?
                            .unwrap();
                        if let Some(&shape_data_id) = self.struct_shape_data_ids.get(name) {
                            let data_ref = self.module.declare_data_in_func(shape_data_id, builder.func);
                            let slot_ptr = builder.ins().symbol_value(types::I64, data_ref);
                            builder.ins().store(MemFlagsData::new(), shape_val, slot_ptr, 0);
                        }
                    }
                }
                EirInst::StackAlloc { dest, size, align } => {
                    let safe_size = (*size).max(1) as u32;
                    let align_shift = (*align).max(1).trailing_zeros() as u8;
                    let slot = builder.create_sized_stack_slot(StackSlotData::new(
                        StackSlotKind::ExplicitSlot,
                        safe_size,
                        align_shift,
                    ));
                    let addr = builder.ins().stack_addr(types::I64, slot, 0);
                    let zero = builder.ins().iconst(types::I64, 0);
                    if safe_size <= 64 {
                        let mut off = 0u32;
                        while off + 8 <= safe_size {
                            builder.ins().store(MemFlagsData::new(), zero, addr, off as i32);
                            off += 8;
                        }
                        let zero_b = builder.ins().ireduce(types::I8, zero);
                        while off < safe_size {
                            builder.ins().store(MemFlagsData::new(), zero_b, addr, off as i32);
                            off += 1;
                        }
                    } else {
                        let sz_v = builder.ins().iconst(types::I64, safe_size as i64);
                        self.emit_raw_memset_call(builder, addr, zero, sz_v)?;
                    }
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, addr, false)?;
                }
                EirInst::RawAlloc { dest, count, elem_size, zeroed } => {
                    let count_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *count)?;
                    let bytes_v = if *elem_size <= 1 {
                        count_v
                    } else {
                        let es = builder.ins().iconst(types::I64, *elem_size as i64);
                        builder.ins().imul(count_v, es)
                    };
                    let z_v = builder.ins().iconst(types::I64, if *zeroed { 1 } else { 0 });
                    let ptr_val = if self.uses_gc_stub {
                        self.call_aot_rt(
                            builder,
                            "er_aot_raw_alloc",
                            &[types::I64, types::I64],
                            Some(types::I64),
                            &[bytes_v, z_v],
                        )?
                        .unwrap()
                    } else if let Some(alloc_fid) = self.raw_alloc_fid {
                        let alloc_ref = self.module.declare_func_in_func(alloc_fid, builder.func);
                        let call_inst = builder.ins().call(alloc_ref, &[bytes_v, z_v]);
                        builder.inst_results(call_inst)[0]
                    } else {
                        builder.ins().iconst(types::I64, 0)
                    };
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, ptr_val, false)?;
                }
                EirInst::RawFree { ptr } => {
                    let ptr_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *ptr)?;
                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                    let masked = builder.ins().band(ptr_v, mask);
                    if self.uses_gc_stub {
                        self.call_aot_rt(
                            builder,
                            "er_aot_raw_free",
                            &[types::I64],
                            None,
                            &[masked],
                        )?;
                    } else if let Some(free_fid) = self.raw_free_fid {
                        let free_ref = self.module.declare_func_in_func(free_fid, builder.func);
                        builder.ins().call(free_ref, &[masked]);
                    }
                }
                EirInst::RawLoad {
                    dest,
                    base,
                    index,
                    elem_size,
                    field_offset,
                    kind,
                } => {
                    self.emit_raw_load_inst(
                        builder,
                        &int_vars,
                        &float_vars,
                        &promoted_cells,
                        shadow_slot,
                        *dest,
                        *base,
                        *index,
                        *elem_size,
                        *field_offset,
                        *kind,
                    )?;
                }
                EirInst::RawStore {
                    base,
                    val,
                    index,
                    elem_size,
                    field_offset,
                    kind,
                } => {
                    self.emit_raw_store_inst(
                        builder,
                        &int_vars,
                        &float_vars,
                        &promoted_cells,
                        *base,
                        *val,
                        *index,
                        *elem_size,
                        *field_offset,
                        *kind,
                    )?;
                }
                EirInst::PtrAdd {
                    dest,
                    base,
                    index,
                    elem_size,
                } => {
                    let base_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *base)?;
                    let idx_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *index)?;
                    let addr = self.compute_raw_effective_addr(builder, base_v, Some(idx_v), *elem_size, 0);
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, addr, false)?;
                }
                EirInst::MemCopy { dst, src, bytes } => {
                    let dst_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *dst)?;
                    let src_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                    let bytes_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *bytes)?;
                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                    let dst_p = builder.ins().band(dst_v, mask);
                    let src_p = builder.ins().band(src_v, mask);
                    self.emit_raw_memcpy_call(builder, dst_p, src_p, bytes_v)?;
                }
                EirInst::MemMove { dst, src, bytes } => {
                    let dst_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *dst)?;
                    let src_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                    let bytes_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *bytes)?;
                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                    let dst_p = builder.ins().band(dst_v, mask);
                    let src_p = builder.ins().band(src_v, mask);
                    self.emit_raw_memmove_call(builder, dst_p, src_p, bytes_v)?;
                }
                EirInst::MemSet { dst, val, bytes } => {
                    let dst_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *dst)?;
                    let val_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *val)?;
                    let bytes_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *bytes)?;
                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                    let dst_p = builder.ins().band(dst_v, mask);
                    self.emit_raw_memset_call(builder, dst_p, val_v, bytes_v)?;
                }
                EirInst::RawRealloc {
                    dest,
                    old_ptr,
                    count,
                    elem_size,
                } => {
                    let old_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *old_ptr)?;
                    let mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                    let masked_old = builder.ins().band(old_v, mask);
                    let count_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *count)?;
                    let bytes_v = if *elem_size <= 1 {
                        count_v
                    } else {
                        let es = builder.ins().iconst(types::I64, *elem_size as i64);
                        builder.ins().imul(count_v, es)
                    };
                    let res = self.emit_raw_realloc_call(builder, masked_old, bytes_v)?;
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                }
                EirInst::RawStrOp {
                    dest,
                    arg0,
                    arg1,
                    subop,
                } => {
                    let dst_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *dest)?;
                    let a0_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arg0)?;
                    let a1_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arg1)?;
                    let res = self.emit_raw_str_op_call(builder, *subop, dst_v, a0_v, a1_v)?;
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                }
                EirInst::RawArenaOp {
                    dest,
                    arg0,
                    arg1,
                    operand,
                } => {
                    let dst_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *dest)?;
                    let a0_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arg0)?;
                    let a1_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arg1)?;
                    let res = self.emit_raw_arena_op_call(builder, *operand, dst_v, a0_v, a1_v)?;
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                }
                EirInst::RawFixedBufOp {
                    dest,
                    arg0,
                    arg1,
                    operand,
                } => {
                    let dst_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *dest)?;
                    let a0_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arg0)?;
                    let a1_v = self.read_int_reg(builder, &int_vars, &promoted_cells, *arg1)?;
                    let res = self.emit_raw_fb_op_call(builder, *operand, dst_v, a0_v, a1_v)?;
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                }
                EirInst::RawDebugOp { dest, subop } => {
                    let res = if self.uses_gc_stub {
                        let s_v = builder.ins().iconst(types::I64, *subop as i64);
                        self.call_aot_rt(
                            builder,
                            "er_aot_raw_debug_op",
                            &[types::I64],
                            Some(types::I64),
                            &[s_v],
                        )?
                        .unwrap()
                    } else {
                        builder.ins().iconst(types::I64, 0)
                    };
                    self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                }
                EirInst::AllocStruct { dest, name, fields } => {
                    if self.uses_gc_stub {
                        let slot_ptr = if let Some(&shape_data_id) = self.struct_shape_data_ids.get(name) {
                            let data_ref = self.module.declare_data_in_func(shape_data_id, builder.func);
                            builder.ins().symbol_value(types::I64, data_ref)
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        let (name_ptr, name_len) = self.emit_literal_ptr_and_len(builder, name)?;
                        let f_cnt = builder.ins().iconst(types::I64, *fields as i64);
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_alloc_struct",
                                &[types::I64, types::I64, types::I64, types::I64],
                                Some(types::I64),
                                &[slot_ptr, name_ptr, name_len, f_cnt],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                    }
                }
                EirInst::StructGetField {
                    dest,
                    struct_reg,
                    struct_name,
                    field_name,
                    offset,
                    trusted,
                } => {
                    if self.uses_gc_stub {
                        let obj_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *struct_reg)?;
                        let field_count = eir
                            .struct_layouts
                            .get(struct_name)
                            .map(|l| l.field_count)
                            .unwrap_or(*offset + 1);
                        let use_heap = field_count > 4 || *offset >= 4;
                        if *trusted {
                            let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                            let obj_ptr = builder.ins().band(obj_val, ptr_mask);
                            let res = self.emit_struct_field_load(builder, obj_ptr, use_heap, *offset);
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                        } else if let Some(&shape_data_id) = self.struct_shape_data_ids.get(struct_name) {
                            let fast_blk = builder.create_block();
                            let slow_blk = builder.create_block();
                            let merge_blk = builder.create_block();
                            builder.append_block_param(merge_blk, types::I64);

                            let obj_ptr = self.emit_struct_shape_guard(
                                builder,
                                obj_val,
                                shape_data_id,
                                fast_blk,
                                slow_blk,
                            );

                            builder.switch_to_block(fast_blk);
                            let fast_res = self.emit_struct_field_load(builder, obj_ptr, use_heap, *offset);
                            builder.ins().jump(merge_blk, &[fast_res.into()]);

                            builder.switch_to_block(slow_blk);
                            let (key_ptr, key_len) = self.emit_literal_ptr_and_len(builder, field_name)?;
                            let slow_res = self
                                .call_aot_rt(
                                    builder,
                                    "er_aot_get_prop",
                                    &[types::I64, types::I64, types::I64],
                                    Some(types::I64),
                                    &[obj_val, key_ptr, key_len],
                                )?
                                .unwrap();
                            builder.ins().jump(merge_blk, &[slow_res.into()]);

                            builder.switch_to_block(merge_blk);
                            let merged = builder.block_params(merge_blk)[0];
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, merged, true)?;
                        } else {
                            let (key_ptr, key_len) = self.emit_literal_ptr_and_len(builder, field_name)?;
                            let res = self
                                .call_aot_rt(
                                    builder,
                                    "er_aot_get_prop",
                                    &[types::I64, types::I64, types::I64],
                                    Some(types::I64),
                                    &[obj_val, key_ptr, key_len],
                                )?
                                .unwrap();
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                        }
                    }
                }
                EirInst::StructSetField {
                    struct_reg,
                    struct_name,
                    field_name,
                    offset,
                    val,
                    trusted,
                } => {
                    if self.uses_gc_stub {
                        let obj_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *struct_reg)?;
                        let new_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *val)?;
                        let field_count = eir
                            .struct_layouts
                            .get(struct_name)
                            .map(|l| l.field_count)
                            .unwrap_or(*offset + 1);
                        let use_heap = field_count > 4 || *offset >= 4;
                        if *trusted {
                            let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                            let obj_ptr = builder.ins().band(obj_val, ptr_mask);
                            self.emit_struct_field_store(builder, obj_val, obj_ptr, use_heap, *offset, new_val)?;
                        } else if let Some(&shape_data_id) = self.struct_shape_data_ids.get(struct_name) {
                            let fast_blk = builder.create_block();
                            let slow_blk = builder.create_block();
                            let merge_blk = builder.create_block();

                            let obj_ptr = self.emit_struct_shape_guard(
                                builder,
                                obj_val,
                                shape_data_id,
                                fast_blk,
                                slow_blk,
                            );

                            builder.switch_to_block(fast_blk);
                            self.emit_struct_field_store(builder, obj_val, obj_ptr, use_heap, *offset, new_val)?;
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(slow_blk);
                            let (key_ptr, key_len) = self.emit_literal_ptr_and_len(builder, field_name)?;
                            self.call_aot_rt(
                                builder,
                                "er_aot_set_prop",
                                &[types::I64, types::I64, types::I64, types::I64],
                                None,
                                &[obj_val, key_ptr, key_len, new_val],
                            )?;
                            self.emit_exc_check(
                                builder,
                                func,
                                idx,
                                &block_map,
                                &int_vars,
                                &promoted_cells,
                                shadow_slot,
                            )?;
                            builder.ins().jump(merge_blk, &[]);

                            builder.switch_to_block(merge_blk);
                        } else {
                            let (key_ptr, key_len) = self.emit_literal_ptr_and_len(builder, field_name)?;
                            self.call_aot_rt(
                                builder,
                                "er_aot_set_prop",
                                &[types::I64, types::I64, types::I64, types::I64],
                                None,
                                &[obj_val, key_ptr, key_len, new_val],
                            )?;
                            self.emit_exc_check(
                                builder,
                                func,
                                idx,
                                &block_map,
                                &int_vars,
                                &promoted_cells,
                                shadow_slot,
                            )?;
                        }
                    }
                }
                EirInst::GetProperty { dest, obj, key } => {
                    let obj_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *obj)?;
                    if key == "stringify" || (self.uses_gc_stub && key == "parse") {
                        let json_tag = builder.ins().iconst(types::I64, 0xfff8_0000_0000_0003_u64 as i64);
                        let is_json = builder.ins().icmp(IntCC::Equal, obj_val, json_tag);
                        let normal_prop_block = builder.create_block();
                        let json_prop_block = builder.create_block();
                        let merge_prop_block = builder.create_block();

                        builder.ins().brif(is_json, json_prop_block, &[], normal_prop_block, &[]);

                        builder.switch_to_block(json_prop_block);
                        let sentinel = if key == "parse" {
                            0xfff8_0000_0000_0006_u64 as i64
                        } else {
                            0xfff8_0000_0000_0004_u64 as i64
                        };
                        let sentinel_val = builder.ins().iconst(types::I64, sentinel);
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, sentinel_val, false)?;
                        builder.ins().jump(merge_prop_block, &[]);

                        builder.switch_to_block(normal_prop_block);
                        if self.uses_gc_stub {
                            let (key_ptr, key_len) = self.emit_literal_ptr_and_len(builder, key)?;
                            let res = self
                                .call_aot_rt(
                                    builder,
                                    "er_aot_get_prop",
                                    &[types::I64, types::I64, types::I64],
                                    Some(types::I64),
                                    &[obj_val, key_ptr, key_len],
                                )?
                                .unwrap();
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                        } else if let Some(get_fid) = self.object_get_fid {
                            let get_ref = self.module.declare_func_in_func(get_fid, builder.func);
                            let key_ptr = if let Some(&id) = self.string_literals.get(key) {
                                let data_ref = self.module.declare_data_in_func(id, builder.func);
                                builder.ins().symbol_value(types::I64, data_ref)
                            } else {
                                builder.ins().iconst(types::I64, 0)
                            };
                            let call_inst = builder.ins().call(get_ref, &[obj_val, key_ptr]);
                            let res = builder.inst_results(call_inst)[0];
                            self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                        }
                        builder.ins().jump(merge_prop_block, &[]);

                        builder.switch_to_block(merge_prop_block);
                    } else if self.uses_gc_stub {
                        let (key_ptr, key_len) = self.emit_literal_ptr_and_len(builder, key)?;
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_get_prop",
                                &[types::I64, types::I64, types::I64],
                                Some(types::I64),
                                &[obj_val, key_ptr, key_len],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                    } else if let Some(get_fid) = self.object_get_fid {
                        let get_ref = self.module.declare_func_in_func(get_fid, builder.func);
                        let key_ptr = if let Some(&id) = self.string_literals.get(key) {
                            let data_ref = self.module.declare_data_in_func(id, builder.func);
                            builder.ins().symbol_value(types::I64, data_ref)
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        let call_inst = builder.ins().call(get_ref, &[obj_val, key_ptr]);
                        let res = builder.inst_results(call_inst)[0];
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, false)?;
                    }
                }
                EirInst::SetProperty { obj, key, val } => {
                    let obj_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *obj)?;
                    let val_val = self.read_int_reg(builder, &int_vars, &promoted_cells, *val)?;
                    if self.uses_gc_stub {
                        let (key_ptr, key_len) = self.emit_literal_ptr_and_len(builder, key)?;
                        self.call_aot_rt(
                            builder,
                            "er_aot_set_prop",
                            &[types::I64, types::I64, types::I64, types::I64],
                            None,
                            &[obj_val, key_ptr, key_len, val_val],
                        )?;
                        self.emit_exc_check(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                    } else if let Some(set_fid) = self.object_set_fid {
                        let set_ref = self.module.declare_func_in_func(set_fid, builder.func);
                        let key_ptr = if let Some(&id) = self.string_literals.get(key) {
                            let data_ref = self.module.declare_data_in_func(id, builder.func);
                            builder.ins().symbol_value(types::I64, data_ref)
                        } else {
                            builder.ins().iconst(types::I64, 0)
                        };
                        builder.ins().call(set_ref, &[obj_val, key_ptr, val_val]);
                    }
                }
                EirInst::CloseUpvalue { slot } => {
                    if self.uses_gc_stub {
                        if let Some(&cell_var) = promoted_cells.get(slot) {
                            let null_val = builder.ins().iconst(types::I64, TAG_NULL as i64);
                            let fresh_cell = self
                                .call_aot_rt(
                                    builder,
                                    "er_aot_alloc_upvalue",
                                    &[types::I64],
                                    Some(types::I64),
                                    &[null_val],
                                )?
                                .unwrap();
                            builder.def_var(cell_var, fresh_cell);
                            if let Some(&s_idx) = promoted_shadow_slots.get(slot) {
                                let fn_tag = builder.ins().iconst(types::I64, TAG_FUNCTION as i64);
                                let ptr_mask = builder.ins().iconst(types::I64, PTR_MASK as i64);
                                let masked = builder.ins().band(fresh_cell, ptr_mask);
                                let tagged = builder.ins().bor(masked, fn_tag);
                                store_shadow_slot(builder, shadow_slot, s_idx, tagged);
                            }
                        }
                    }
                }
                EirInst::TypeOf { dest, src } => {
                    if self.uses_gc_stub {
                        let v = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_typeof",
                                &[types::I64],
                                Some(types::I64),
                                &[v],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                    }
                }
                EirInst::ToIter { dest, src } => {
                    if self.uses_gc_stub {
                        let v = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_to_iter",
                                &[types::I64],
                                Some(types::I64),
                                &[v],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                        self.emit_exc_check(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                    }
                }
                EirInst::ArrayLen { dest, src } => {
                    if self.uses_gc_stub {
                        let v = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                        let res = self
                            .call_aot_rt(
                                builder,
                                "er_aot_array_len_val",
                                &[types::I64],
                                Some(types::I64),
                                &[v],
                            )?
                            .unwrap();
                        self.write_int_reg(builder, &int_vars, &promoted_cells, shadow_slot, *dest, res, true)?;
                        self.emit_exc_check(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                    }
                }
                EirInst::Await { dest, src } => {
                    let v = self.read_int_reg(builder, &int_vars, &promoted_cells, *src)?;
                    let awaited = if self.uses_gc_stub {
                        self.call_aot_rt(
                            builder,
                            "er_aot_unwrap_promise",
                            &[types::I64],
                            Some(types::I64),
                            &[v],
                        )?
                        .unwrap()
                    } else {
                        v
                    };
                    self.write_int_reg(
                        builder,
                        &int_vars,
                        &promoted_cells,
                        shadow_slot,
                        *dest,
                        awaited,
                        self.uses_gc_stub,
                    )?;
                    self.emit_exc_check(
                        builder,
                        func,
                        idx,
                        &block_map,
                        &int_vars,
                        &promoted_cells,
                        shadow_slot,
                    )?;
                }
                EirInst::Throw { val } => {
                    if self.uses_gc_stub {
                        let v = self.read_int_reg(builder, &int_vars, &promoted_cells, *val)?;
                        self.call_aot_rt(builder, "er_aot_throw", &[types::I64], None, &[v])?;
                        self.emit_throw_dispatch(
                            builder,
                            func,
                            idx,
                            &block_map,
                            &int_vars,
                            &promoted_cells,
                            shadow_slot,
                        )?;
                        terminated = true;
                    }
                }
                EirInst::CallNative { dest, symbol, args, ret_ty } => {
                    let clif_ret = if *ret_ty == EirType::Void {
                        None
                    } else {
                        Some(map_eir_type_to_clif(*ret_ty))
                    };
                    let param_tys = vec![types::I64; args.len()];
                    let mut arg_vals = Vec::with_capacity(args.len());
                    for &arg_reg in args {
                        arg_vals.push(self.read_int_reg(builder, &int_vars, &promoted_cells, arg_reg)?);
                    }
                    if let Some(res) = self.call_aot_rt(builder, symbol, &param_tys, clif_ret, &arg_vals)? {
                        if *ret_ty == EirType::F64 {
                            builder.def_var(float_vars[*dest], res);
                        } else {
                            self.write_int_reg(
                                builder,
                                &int_vars,
                                &promoted_cells,
                                shadow_slot,
                                *dest,
                                res,
                                *ret_ty == EirType::Dynamic,
                            )?;
                        }
                    }
                    self.emit_exc_check(
                        builder,
                        func,
                        idx,
                        &block_map,
                        &int_vars,
                        &promoted_cells,
                        shadow_slot,
                    )?;
                }
            }
        }

        if let Some(&end_blk) = block_map.get(&func.instructions.len()) {
            if !terminated {
                builder.ins().jump(end_blk, &[]);
            }
            builder.switch_to_block(end_blk);
            terminated = false;
        }

        if !terminated {
            if shadow_slot.is_some() {
                self.call_aot_rt(builder, "er_aot_pop_roots", &[], None, &[])?;
            }
            if func.name == "main" {
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().return_(&[zero]);
            } else {
                let raw = if self.uses_gc_stub { eronom_core::value::TAG_NULL as i64 } else { 0 };
                let ret_v = builder.ins().iconst(types::I64, raw);
                builder.ins().return_(&[ret_v]);
            }
        }

        builder.seal_all_blocks();
        Ok(())
    }
}

fn find_static_lib(name: &str) -> Option<std::path::PathBuf> {
    let lib_names = [
        format!("lib{}.a", name),
        format!("{}.lib", name),
        format!("lib{}.lib", name),
    ];

    // 1. Environment variable override
    if let Ok(dir) = std::env::var("ERONOM_LIB_DIR") {
        for lib_name in &lib_names {
            let p = Path::new(&dir).join(lib_name);
            if p.exists() {
                return Some(p);
            }
        }
    }

    // 2. Current executable directory (e.g. ~/.eronom/lib or next to binary)
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            for lib_name in &lib_names {
                let candidate1 = parent.join(lib_name);
                if candidate1.exists() {
                    return Some(candidate1);
                }
                let candidate2 = parent.join("lib").join(lib_name);
                if candidate2.exists() {
                    return Some(candidate2);
                }
            }
        }
    }

    // 3. target/er_native/ directory in workspace hierarchy
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut root_candidates = vec![
        manifest_dir.to_path_buf(),
    ];
    if let Some(p1) = manifest_dir.parent() {
        root_candidates.push(p1.to_path_buf());
        if let Some(p2) = p1.parent() {
            root_candidates.push(p2.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        root_candidates.push(cwd.clone());
        if let Some(p) = cwd.parent() {
            root_candidates.push(p.to_path_buf());
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(p1) = exe.parent() {
            root_candidates.push(p1.to_path_buf());
            if let Some(p2) = p1.parent() {
                root_candidates.push(p2.to_path_buf());
                if let Some(p3) = p2.parent() {
                    root_candidates.push(p3.to_path_buf());
                }
            }
        }
    }

    for root in &root_candidates {
        for lib_name in &lib_names {
            let native_dir = root.join("target").join("er_native").join(lib_name);
            if native_dir.exists() {
                return Some(native_dir);
            }
        }
    }

    // 4. Scan all build directories under target/ (including target/<triple>/<profile>/build)
    let target_dir = manifest_dir.parent().and_then(|p| p.parent()).unwrap_or(manifest_dir).join("target");
    let mut search_dirs = Vec::new();
    for profile in &["debug", "release"] {
        search_dirs.push(target_dir.join(profile).join("build"));
    }
    if let Ok(entries) = std::fs::read_dir(&target_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                for profile in &["debug", "release"] {
                    let candidate = p.join(profile).join("build");
                    if candidate.is_dir() {
                        search_dirs.push(candidate);
                    }
                }
            }
        }
    }

    for build_dir in search_dirs {
        if let Ok(entries) = std::fs::read_dir(&build_dir) {
            for entry in entries.flatten() {
                let out_dir = entry.path().join("out");
                if out_dir.is_dir() {
                    for lib_name in &lib_names {
                        let out_lib = out_dir.join(lib_name);
                        if out_lib.exists() {
                            return Some(out_lib);
                        }
                    }
                }
            }
        }
    }

    None
}

#[cfg(target_os = "windows")]
fn find_msvc_linker() -> std::path::PathBuf {
    // 1. Direct invocation from PATH
    if Command::new("link.exe").arg("/?").output().is_ok() {
        return std::path::PathBuf::from("link.exe");
    }

    // 2. Environment variables from VS developer prompt
    if let Ok(vc_dir) = std::env::var("VCINSTALLDIR") {
        let msvc_tools = Path::new(&vc_dir).join("Tools").join("MSVC");
        if let Ok(entries) = std::fs::read_dir(&msvc_tools) {
            for entry in entries.flatten() {
                let candidate = entry.path().join("bin").join("Hostx64").join("x64").join("link.exe");
                if candidate.exists() {
                    return candidate;
                }
            }
        }
    }

    // 3. Fallback search in Visual Studio directories
    for vs_base in &[
        r"C:\Program Files\Microsoft Visual Studio",
        r"C:\Program Files (x86)\Microsoft Visual Studio",
    ] {
        let base = Path::new(vs_base);
        if let Ok(years) = std::fs::read_dir(base) {
            for year in years.flatten() {
                if let Ok(editions) = std::fs::read_dir(year.path()) {
                    for edition in editions.flatten() {
                        let msvc_dir = edition.path().join("VC").join("Tools").join("MSVC");
                        if let Ok(versions) = std::fs::read_dir(&msvc_dir) {
                            for version in versions.flatten() {
                                let candidate = version.path().join("bin").join("Hostx64").join("x64").join("link.exe");
                                if candidate.exists() {
                                    return candidate;
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    std::path::PathBuf::from("link.exe")
}

struct StubTargetSpec {
    target_slug: &'static str,
    triple_name: &'static str,
    target_name: String,
    host_name: String,
}

fn stub_target_spec(target: &Triple, stub_base: &str) -> anyhow::Result<StubTargetSpec> {
    use target_lexicon::{Architecture, OperatingSystem};
    let (target_slug, triple_name, ext) = match (target.operating_system, target.architecture) {
        (OperatingSystem::Linux, Architecture::X86_64) => {
            ("linux-x86_64", "x86_64-unknown-linux-gnu", "")
        }
        (OperatingSystem::Linux, Architecture::Aarch64(_)) => {
            ("linux-aarch64", "aarch64-unknown-linux-gnu", "")
        }
        (OperatingSystem::Windows, Architecture::X86_64) => {
            ("windows-x86_64", "x86_64-pc-windows-msvc", ".exe")
        }
        (OperatingSystem::Darwin(_) | OperatingSystem::MacOSX { .. }, Architecture::Aarch64(_)) => {
            ("macos-aarch64", "aarch64-apple-darwin", "")
        }
        (OperatingSystem::Darwin(_) | OperatingSystem::MacOSX { .. }, Architecture::X86_64) => {
            ("macos-x86_64", "x86_64-apple-darwin", "")
        }
        _ => anyhow::bail!("No {} target mapping for '{}'", stub_base, target),
    };
    Ok(StubTargetSpec {
        target_slug,
        triple_name,
        target_name: format!("{}-{}{}", stub_base, target_slug, ext),
        host_name: format!("{}{}", stub_base, ext),
    })
}

/// Returns `(target_specific_stub_name, host_dev_stub_name)` for `stub_base`.
pub fn stub_filenames(target: &Triple, stub_base: &str) -> anyhow::Result<(String, String)> {
    let spec = stub_target_spec(target, stub_base)?;
    Ok((spec.target_name, spec.host_name))
}

/// Returns `(target_specific_stub_name, host_dev_stub_name)` for `eronom-gc-stub`.
pub fn gc_stub_filenames(target: &Triple) -> anyhow::Result<(String, String)> {
    stub_filenames(target, "eronom-gc-stub")
}

fn push_unique_dir(dirs: &mut Vec<std::path::PathBuf>, dir: std::path::PathBuf) {
    if !dirs.iter().any(|existing| existing == &dir) {
        dirs.push(dir);
    }
}

fn is_dir_named(path: &Path, name: &str) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some(name)
}

/// Collects stub search directories partitioned into `(release_dirs, debug_dirs)`
/// so prebuilt `stubs/` and `target/release/` directories always take precedence over `target/debug/`.
#[cfg(test)]
fn collect_stub_search_dirs(
    current_exe: Option<&Path>,
    current_dir: Option<&Path>,
    manifest_dir: Option<&str>,
    home_dir: Option<&Path>,
) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    collect_stub_search_dirs_with_override(current_exe, current_dir, manifest_dir, home_dir, None)
}

fn collect_stub_search_dirs_with_override(
    current_exe: Option<&Path>,
    current_dir: Option<&Path>,
    manifest_dir: Option<&str>,
    home_dir: Option<&Path>,
    stubs_dir_override: Option<&Path>,
) -> (Vec<std::path::PathBuf>, Vec<std::path::PathBuf>) {
    let mut release_dirs: Vec<std::path::PathBuf> = Vec::new();
    let mut debug_dirs: Vec<std::path::PathBuf> = Vec::new();

    if let Some(override_dir) = stubs_dir_override {
        if !override_dir.as_os_str().is_empty() {
            push_unique_dir(&mut release_dirs, override_dir.to_path_buf());
            push_unique_dir(&mut release_dirs, override_dir.join("stubs"));
        }
    }

    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            push_unique_dir(&mut release_dirs, dir.join("stubs"));
            if is_dir_named(dir, "debug") {
                if let Some(parent) = dir.parent() {
                    push_unique_dir(&mut release_dirs, parent.join("stubs"));
                    push_unique_dir(&mut release_dirs, parent.join("release"));
                }
                push_unique_dir(&mut debug_dirs, dir.to_path_buf());
            } else if is_dir_named(dir, "deps")
                && dir.parent().is_some_and(|p| is_dir_named(p, "debug"))
            {
                let debug_parent = dir.parent().unwrap();
                if let Some(target_root) = debug_parent.parent() {
                    push_unique_dir(&mut release_dirs, target_root.join("stubs"));
                    push_unique_dir(&mut release_dirs, target_root.join("release"));
                }
                push_unique_dir(&mut debug_dirs, debug_parent.to_path_buf());
            } else {
                push_unique_dir(&mut release_dirs, dir.to_path_buf());
                if let Some(parent) = dir.parent() {
                    push_unique_dir(&mut release_dirs, parent.join("stubs"));
                    if is_dir_named(dir, "release") {
                        push_unique_dir(&mut debug_dirs, parent.join("debug"));
                    } else if is_dir_named(dir, "deps") && is_dir_named(parent, "release") {
                        push_unique_dir(&mut release_dirs, parent.to_path_buf());
                        if let Some(target_root) = parent.parent() {
                            push_unique_dir(&mut release_dirs, target_root.join("stubs"));
                            push_unique_dir(&mut debug_dirs, target_root.join("debug"));
                        }
                    } else {
                        push_unique_dir(&mut release_dirs, parent.to_path_buf());
                    }
                }
            }
        }
    }

    if let Some(cwd) = current_dir {
        push_unique_dir(&mut release_dirs, cwd.join("stubs"));
        push_unique_dir(&mut release_dirs, cwd.join("target").join("release"));
        push_unique_dir(&mut debug_dirs, cwd.join("target").join("debug"));
        for ancestor in cwd.ancestors().skip(1) {
            push_unique_dir(&mut release_dirs, ancestor.join("stubs"));
        }
    }

    if let Some(manifest) = manifest_dir {
        let manifest_path = Path::new(manifest);
        let root = manifest_path
            .parent()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| manifest_path.join("..").join(".."));
        push_unique_dir(&mut release_dirs, root.join("stubs"));
        push_unique_dir(&mut release_dirs, root.join("target").join("release"));
        push_unique_dir(&mut debug_dirs, root.join("target").join("debug"));
    }

    if let Some(home) = home_dir {
        let base = home.join(".eronom");
        push_unique_dir(&mut release_dirs, base.join("stubs"));
        push_unique_dir(&mut release_dirs, base.join("bin"));
    }

    (release_dirs, debug_dirs)
}

fn find_stub_spec_in_dir_list(
    dirs: &[std::path::PathBuf],
    target_name: &str,
    target_subdirs: &[&str],
    host_name: &str,
    is_host_target: bool,
) -> Option<std::path::PathBuf> {
    for dir in dirs {
        let target_candidate = dir.join(target_name);
        if target_candidate.is_file() {
            return Some(target_candidate);
        }
        for subdir in target_subdirs {
            let nested_candidate = dir.join(subdir).join(host_name);
            if nested_candidate.is_file() {
                return Some(nested_candidate);
            }
        }
    }

    if is_host_target {
        for dir in dirs {
            let host_candidate = dir.join(host_name);
            if host_candidate.is_file() {
                return Some(host_candidate);
            }
        }
    }

    None
}

#[cfg(test)]
fn resolve_stub_in_dirs(
    release_dirs: &[std::path::PathBuf],
    debug_dirs: &[std::path::PathBuf],
    target_name: &str,
    host_name: &str,
    is_host_target: bool,
) -> Option<std::path::PathBuf> {
    find_stub_spec_in_dir_list(release_dirs, target_name, &[], host_name, is_host_target).or_else(
        || find_stub_spec_in_dir_list(debug_dirs, target_name, &[], host_name, is_host_target),
    )
}

fn resolve_stub_spec_in_dirs(
    release_dirs: &[std::path::PathBuf],
    debug_dirs: &[std::path::PathBuf],
    spec: &StubTargetSpec,
    is_host_target: bool,
) -> Option<std::path::PathBuf> {
    let subdirs = [spec.target_slug, spec.triple_name];
    find_stub_spec_in_dir_list(
        release_dirs,
        &spec.target_name,
        &subdirs,
        &spec.host_name,
        is_host_target,
    )
    .or_else(|| {
        find_stub_spec_in_dir_list(
            debug_dirs,
            &spec.target_name,
            &subdirs,
            &spec.host_name,
            is_host_target,
        )
    })
}

fn find_stub_binary(target: &Triple, stub_base: &str, env_override: &str) -> Option<std::path::PathBuf> {
    if let Ok(explicit) = std::env::var(env_override) {
        let p = std::path::PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }

    let spec = stub_target_spec(target, stub_base).ok()?;
    let host = Triple::host();
    let is_host_target = target.operating_system == host.operating_system
        && target.architecture == host.architecture;

    let current_exe = std::env::current_exe().ok();
    let current_dir = std::env::current_dir().ok();
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    let stubs_override = std::env::var_os("ERONOM_STUBS_DIR").map(std::path::PathBuf::from);
    let (release_dirs, debug_dirs) = collect_stub_search_dirs_with_override(
        current_exe.as_deref(),
        current_dir.as_deref(),
        option_env!("CARGO_MANIFEST_DIR"),
        home_dir.as_deref(),
        stubs_override.as_deref(),
    );

    resolve_stub_spec_in_dirs(&release_dirs, &debug_dirs, &spec, is_host_target)
}

/// Locates a prebuilt `eronom-gc-stub` executable matching `target`.
pub fn find_gc_stub(target: &Triple) -> Option<std::path::PathBuf> {
    find_stub_binary(target, "eronom-gc-stub", "ERONOM_GC_STUB_PATH")
}

/// Locates a prebuilt `eronom-http-plain-stub` executable matching `target`.
pub fn find_http_plain_stub(target: &Triple) -> Option<std::path::PathBuf> {
    find_stub_binary(
        target,
        "eronom-http-plain-stub",
        "ERONOM_HTTP_PLAIN_STUB_PATH",
    )
}

/// Locates a prebuilt `eronom-http-gc-stub` executable matching `target`.
pub fn find_http_gc_stub(target: &Triple) -> Option<std::path::PathBuf> {
    find_stub_binary(target, "eronom-http-gc-stub", "ERONOM_HTTP_GC_STUB_PATH")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StubTier {
    None,
    Core,
    HttpPlain,
    HttpTls,
}

fn select_stub_tier_with_net(
    is_server: bool,
    needs_tls_or_crypto: bool,
    needs_net_plain: bool,
    eir_needs_gc: bool,
) -> StubTier {
    if needs_tls_or_crypto {
        StubTier::HttpTls
    } else if is_server || needs_net_plain {
        StubTier::HttpPlain
    } else if eir_needs_gc {
        StubTier::Core
    } else {
        StubTier::None
    }
}

#[cfg_attr(not(test), allow(dead_code))]
fn select_stub_tier(is_server: bool, needs_tls_or_crypto: bool, eir_needs_gc: bool) -> StubTier {
    select_stub_tier_with_net(is_server, needs_tls_or_crypto, false, eir_needs_gc)
}

fn write_executable_with_windows_mirror(
    output_path: &Path,
    bytes: &[u8],
    target: &Triple,
) -> anyhow::Result<()> {
    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    std::fs::write(output_path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(output_path, std::fs::Permissions::from_mode(0o755));
    }

    if matches!(target.operating_system, target_lexicon::OperatingSystem::Windows) {
        let exe_path = if output_path.extension().map(|e| e == "exe").unwrap_or(false) {
            output_path.to_path_buf()
        } else {
            output_path.with_extension("exe")
        };
        if exe_path != output_path {
            std::fs::write(&exe_path, bytes)?;
        }
    }

    Ok(())
}

fn resolve_stub_binary_for_tier(
    stub_tier: StubTier,
    target_triple: &Triple,
) -> anyhow::Result<std::path::PathBuf> {
    match stub_tier {
        StubTier::HttpTls => find_http_gc_stub(target_triple).ok_or_else(|| {
            anyhow::anyhow!(
                "Could not locate prebuilt eronom-http-gc-stub for target '{}'. Run `eronom toolchain add stubs`, build with `cargo build -p eronom-gc-stub --features http --bin eronom-http-gc-stub`, or set ERONOM_STUBS_DIR / ERONOM_HTTP_GC_STUB_PATH.",
                target_triple
            )
        }),
        StubTier::HttpPlain => find_http_plain_stub(target_triple)
            .or_else(|| find_http_gc_stub(target_triple))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "Could not locate prebuilt eronom-http-plain-stub or eronom-http-gc-stub for target '{}'. Run `eronom toolchain add stubs`, build with `cargo build -p eronom-gc-stub --features http-plain --bin eronom-http-plain-stub`, or set ERONOM_STUBS_DIR / ERONOM_HTTP_PLAIN_STUB_PATH.",
                    target_triple
                )
            }),
        StubTier::Core => find_gc_stub(target_triple).ok_or_else(|| {
            anyhow::anyhow!(
                "Could not locate prebuilt eronom-gc-stub for target '{}'. Run `eronom toolchain add stubs`, build with `cargo build -p eronom-gc-stub`, or set ERONOM_STUBS_DIR / ERONOM_GC_STUB_PATH.",
                target_triple
            )
        }),
        StubTier::None => unreachable!(),
    }
}

/// Serializes an AOT object module and attaches it to `stub_path` to produce a standalone executable.
pub fn package_object_with_gc_stub(
    obj_bytes: &[u8],
    target: &Triple,
    stub_path: &Path,
    output_path: &Path,
) -> anyhow::Result<()> {
    let payload = payload::object_bytes_to_aot_payload(obj_bytes, target)?;
    let stub_bytes = std::fs::read(stub_path).map_err(|e| {
        anyhow::anyhow!("Failed to read runtime stub '{}': {}", stub_path.display(), e)
    })?;
    let final_bytes = payload.append_to_stub(&stub_bytes);
    write_executable_with_windows_mirror(output_path, &final_bytes, target)
}

/// Determines whether an E-IR module requires `eronom-gc-stub` (heap GC, dynamic NaN-boxed values, floats, closures, or globals).
pub fn eir_requires_gc_stub(eir: &EirModule) -> bool {
    if std::env::var("ERONOM_FORCE_GC_STUB").as_deref() == Ok("1") {
        return true;
    }

    let mut global_has_str: HashMap<&str, bool> = HashMap::new();
    let mut global_has_non_str: HashMap<&str, bool> = HashMap::new();

    for func in &eir.functions {
        if !func.handlers.is_empty() {
            return true;
        }
        let mut str_regs: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut null_regs: std::collections::HashSet<usize> = std::collections::HashSet::new();
        let mut bool_regs: std::collections::HashSet<usize> = std::collections::HashSet::new();

        for inst in &func.instructions {
            match inst {
                EirInst::MakeArray { .. }
                | EirInst::AllocArray { .. }
                | EirInst::ArrayPush { .. }
                | EirInst::ArrayGet { .. }
                | EirInst::ArraySet { .. }
                | EirInst::MakeObject { .. }
                | EirInst::GetProperty { .. }
                | EirInst::SetProperty { .. }
                | EirInst::GetUpvalue { .. }
                | EirInst::SetUpvalue { .. }
                | EirInst::CloseUpvalue { .. }
                | EirInst::TypeOf { .. }
                | EirInst::ToIter { .. }
                | EirInst::ArrayLen { .. }
                | EirInst::Await { .. }
                | EirInst::Throw { .. }
                | EirInst::DefineStruct { .. }
                | EirInst::AllocStruct { .. }
                | EirInst::StructGetField { .. }
                | EirInst::StructSetField { .. }
                | EirInst::CallNative { .. }
                | EirInst::ConstF64 { .. }
                | EirInst::IntToFloat { .. } => return true,
                EirInst::MakeClosure { upvalues, .. } if !upvalues.is_empty() => return true,
                EirInst::Box { from_ty: EirType::F64, .. } => return true,
                EirInst::Binary { ty: EirType::F64, .. } => return true,
                EirInst::Binary {
                    op: EirBinaryOp::Mod | EirBinaryOp::BitAnd | EirBinaryOp::BitOr | EirBinaryOp::BitXor | EirBinaryOp::Shl | EirBinaryOp::Shr,
                    ..
                } => return true,
                EirInst::Unary { op: EirUnaryOp::BitNot, .. } => return true,
                EirInst::Unary { op: EirUnaryOp::Not | EirUnaryOp::Neg, ty: EirType::Dynamic | EirType::F64, .. } => return true,
                EirInst::ConstString { dest, .. } => {
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                    str_regs.insert(*dest);
                }
                EirInst::ConstNull { dest } => {
                    str_regs.remove(dest);
                    bool_regs.remove(dest);
                    null_regs.insert(*dest);
                }
                EirInst::Move { dest, src, .. } => {
                    if str_regs.contains(src) {
                        str_regs.insert(*dest);
                    } else {
                        str_regs.remove(dest);
                    }
                    if null_regs.contains(src) {
                        null_regs.insert(*dest);
                    } else {
                        null_regs.remove(dest);
                    }
                    if bool_regs.contains(src) {
                        bool_regs.insert(*dest);
                    } else {
                        bool_regs.remove(dest);
                    }
                }
                EirInst::Box { dest, src, from_ty } => {
                    if *from_ty == EirType::Bool {
                        str_regs.remove(dest);
                        null_regs.remove(dest);
                        bool_regs.insert(*dest);
                    } else {
                        if str_regs.contains(src) {
                            str_regs.insert(*dest);
                        } else {
                            str_regs.remove(dest);
                        }
                        if null_regs.contains(src) {
                            null_regs.insert(*dest);
                        } else {
                            null_regs.remove(dest);
                        }
                        if bool_regs.contains(src) {
                            bool_regs.insert(*dest);
                        } else {
                            bool_regs.remove(dest);
                        }
                    }
                }
                EirInst::Binary { dest, op, ty, left, right } => {
                    let is_ptr_or_null_eq = matches!(op, EirBinaryOp::Eq | EirBinaryOp::Ne)
                        && !str_regs.contains(left)
                        && !str_regs.contains(right)
                        && !bool_regs.contains(left)
                        && !bool_regs.contains(right);
                    if !is_ptr_or_null_eq
                        && *ty != EirType::Ptr
                        && (str_regs.contains(left)
                            || str_regs.contains(right)
                            || null_regs.contains(left)
                            || null_regs.contains(right)
                            || bool_regs.contains(left)
                            || bool_regs.contains(right))
                    {
                        return true;
                    }
                    str_regs.remove(dest);
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                EirInst::RawAlloc { dest, .. }
                | EirInst::RawRealloc { dest, .. }
                | EirInst::StackAlloc { dest, .. }
                | EirInst::PtrAdd { dest, .. }
                | EirInst::RawArenaOp { dest, .. }
                | EirInst::RawFixedBufOp { dest, .. }
                | EirInst::RawDebugOp { dest, .. } => {
                    str_regs.remove(dest);
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                EirInst::RawStrOp { dest, subop, .. } => {
                    if *subop == 2 {
                        str_regs.insert(*dest);
                    } else {
                        str_regs.remove(dest);
                    }
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                EirInst::RawFree { .. }
                | EirInst::RawStore { .. }
                | EirInst::MemCopy { .. }
                | EirInst::MemMove { .. }
                | EirInst::MemSet { .. } => {}
                EirInst::RawLoad { dest, kind, .. } => {
                    if matches!(kind, eronom_core::RawScalarKind::StrSlice) {
                        str_regs.insert(*dest);
                    } else {
                        str_regs.remove(dest);
                    }
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                EirInst::Unary { dest, src, .. } => {
                    if str_regs.contains(src) || null_regs.contains(src) || bool_regs.contains(src) {
                        return true;
                    }
                    str_regs.remove(dest);
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                EirInst::BranchIfFalse { cond, .. } => {
                    if str_regs.contains(cond) || null_regs.contains(cond) {
                        return true;
                    }
                }
                EirInst::DefineGlobal { name, src } => {
                    if name == "JSON"
                        || name == "gc"
                        || eronom_core::stdlib::is_core_stdlib_global(name)
                        || eronom::vm::net::natives::is_net_stdlib_global(name)
                        || null_regs.contains(src)
                        || bool_regs.contains(src)
                    {
                        return true;
                    }
                    if str_regs.contains(src) {
                        *global_has_str.entry(name.as_str()).or_default() = true;
                    } else {
                        *global_has_non_str.entry(name.as_str()).or_default() = true;
                    }
                }
                EirInst::GetGlobal { dest, name } => {
                    if name == "JSON"
                        || name == "gc"
                        || eronom_core::stdlib::is_core_stdlib_global(name)
                        || eronom::vm::net::natives::is_net_stdlib_global(name)
                    {
                        return true;
                    }
                    str_regs.remove(dest);
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                    if global_has_str.get(name.as_str()).copied().unwrap_or(false)
                        && global_has_non_str.get(name.as_str()).copied().unwrap_or(false)
                    {
                        return true;
                    }
                }
                EirInst::Call { dest, args, .. } => {
                    if args.iter().any(|r| str_regs.contains(r) || null_regs.contains(r) || bool_regs.contains(r)) {
                        return true;
                    }
                    str_regs.remove(dest);
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                EirInst::CallDynamic { dest, callee, args } => {
                    if args.iter().any(|r| null_regs.contains(r) || bool_regs.contains(r)) {
                        return true;
                    }
                    let _ = callee;
                    str_regs.remove(dest);
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                EirInst::Print { reg, .. } | EirInst::Println { reg, .. } => {
                    if str_regs.contains(reg) || null_regs.contains(reg) || bool_regs.contains(reg) {
                        return true;
                    }
                }
                EirInst::Return { val: Some((reg, _)) } => {
                    if str_regs.contains(reg) || bool_regs.contains(reg) {
                        return true;
                    }
                }
                EirInst::ConstI64 { dest, .. } | EirInst::ConstBool { dest, .. } | EirInst::ConstFuncPtr { dest, .. } | EirInst::MakeClosure { dest, .. } => {
                    str_regs.remove(dest);
                    null_regs.remove(dest);
                    bool_regs.remove(dest);
                }
                _ => {}
            }
        }
    }

    for name in global_has_str.keys() {
        if global_has_non_str.get(name).copied().unwrap_or(false) {
            return true;
        }
    }

    false
}

struct PreparedAotCompilation {
    module_name: String,
    eir_module: EirModule,
    is_server: bool,
    stub_tier: StubTier,
    backend: CraneliftBackend,
}

fn prepare_aot_compilation(
    script_path: &Path,
    target: Option<&str>,
    force_stub: bool,
) -> anyhow::Result<PreparedAotCompilation> {
    let stmts = parse_and_resolve_imports(script_path)
        .map_err(|e| anyhow::anyhow!("Compile error in {}: {}", script_path.display(), e))?;
    let stmts = prune::prune_dead_top_level_stmts(stmts);
    let needs_serve_tls = prune::ast_uses_serve_tls(&stmts);
    let compiler = Compiler::new();
    let function = compiler.compile(&stmts)
        .map_err(|e| anyhow::anyhow!("Bytecode compilation error: {}", e))?;

    let module_name = script_path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "er_module".to_string());

    let eir_module = eronom::jit::aot::lower::lower_program(&function, &module_name);

    let is_server = eir_module.functions.iter().any(|f| {
        f.instructions.iter().any(|i| matches!(i, EirInst::GetGlobal { name, .. } if name == "serve" || name == "er_http_create_server"))
    });
    let needs_tls_or_crypto = needs_serve_tls
        || eir_module.functions.iter().any(|f| {
            f.instructions.iter().any(|i| {
                matches!(i, EirInst::GetGlobal { name, .. } if eronom::vm::net::natives::is_net_stdlib_global(name))
            })
        });
    let needs_compress = eir_module.functions.iter().any(|f| {
        f.instructions.iter().any(|i| {
            matches!(i, EirInst::GetGlobal { name, .. } if eronom::vm::net::natives::is_compress_stdlib_global(name))
        })
    });

    let mut stub_tier = select_stub_tier_with_net(
        is_server,
        needs_tls_or_crypto,
        needs_compress,
        eir_requires_gc_stub(&eir_module),
    );
    if force_stub && stub_tier == StubTier::None {
        stub_tier = StubTier::Core;
    }

    let mut backend = CraneliftBackend::new(&module_name, target)?;
    backend.is_server = is_server;
    backend.uses_gc_stub = stub_tier != StubTier::None;

    Ok(PreparedAotCompilation {
        module_name,
        eir_module,
        is_server,
        stub_tier,
        backend,
    })
}

/// Compiles an Eronom script into a standalone `.eraot` payload and optionally writes a clean
/// un-appended runtime stub executable (`eronom-gc-stub` / `eronom-http-*-stub`) beside it.
pub fn build_cranelift_external_bundle(
    script_path: &Path,
    payload_output_path: &Path,
    stub_output_path: Option<&Path>,
    target: Option<&str>,
) -> anyhow::Result<()> {
    let prep = prepare_aot_compilation(script_path, target, true)?;
    let target_triple = prep.backend.target_triple.clone();
    let stub_path = resolve_stub_binary_for_tier(prep.stub_tier, &target_triple)?;
    let obj_bytes = prep.backend.compile_module(&prep.eir_module)?;
    let payload = payload::object_bytes_to_aot_payload(&obj_bytes, &target_triple)?;
    let encoded_payload = payload.encode();

    if let Some(parent) = payload_output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(payload_output_path, &encoded_payload)?;

    if let Some(out_bin) = stub_output_path {
        let stub_bytes = std::fs::read(&stub_path).map_err(|e| {
            anyhow::anyhow!("Failed to read runtime stub '{}': {}", stub_path.display(), e)
        })?;
        write_executable_with_windows_mirror(out_bin, &stub_bytes, &target_triple)?;
    }

    Ok(())
}

/// Compiles an Eronom source script ahead-of-time directly using Cranelift.
pub fn build_cranelift_binary(
    script_path: &Path,
    output_path: &Path,
    target: Option<&str>,
) -> anyhow::Result<()> {
    let prep = prepare_aot_compilation(script_path, target, false)?;

    if let Some(parent) = output_path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }

    let target_os = prep.backend.target_triple.operating_system;
    let target_arch = prep.backend.target_triple.architecture;
    let target_triple = prep.backend.target_triple.clone();

    if prep.stub_tier != StubTier::None {
        let stub_path = resolve_stub_binary_for_tier(prep.stub_tier, &target_triple)?;
        let obj_bytes = prep.backend.compile_module(&prep.eir_module)?;
        return package_object_with_gc_stub(&obj_bytes, &target_triple, &stub_path, output_path);
    }

    let module_name = prep.module_name;
    let is_server = prep.is_server;
    let obj_bytes = prep.backend.compile_module(&prep.eir_module)?;

    let temp_dir = std::env::temp_dir();
    let temp_obj = temp_dir.join(format!("er_clif_{}_{}.o", module_name, std::process::id()));
    std::fs::write(&temp_obj, &obj_bytes)?;

    // Dual-Mode Linker Step:
    let linked = if is_server {
        match target_os {
            target_lexicon::OperatingSystem::Windows => {
                #[cfg(target_os = "windows")]
                {
                    let liber_http = find_static_lib("er_http").unwrap_or_else(|| std::path::PathBuf::from("er_http.lib"));
                    let libusockets = find_static_lib("usockets").unwrap_or_else(|| std::path::PathBuf::from("usockets.lib"));
                    let libuv = find_static_lib("uv").unwrap_or_else(|| std::path::PathBuf::from("uv.lib"));
                    let libboringssl = find_static_lib("boringssl");
                    let libbrotli = find_static_lib("brotli");
                    let libdeflate = find_static_lib("deflate");
                    let libz = find_static_lib("z");
                    let libzstd = find_static_lib("zstd");
                    let linker_bin = find_msvc_linker();
                    let mut cmd = Command::new(&linker_bin);
                    cmd.arg(&format!("/OUT:{}", output_path.display()))
                        .arg(&temp_obj)
                        .arg(&liber_http)
                        .arg(&libusockets)
                        .arg(&libuv);

                    if let Some(ref boringssl) = libboringssl {
                        cmd.arg(boringssl);
                    } else {
                        cmd.arg("boringssl.lib");
                    }
                    if let Some(ref brotli) = libbrotli {
                        cmd.arg(brotli);
                    } else {
                        cmd.arg("brotli.lib");
                    }
                    if let Some(ref deflate) = libdeflate {
                        cmd.arg(deflate);
                    } else {
                        cmd.arg("deflate.lib");
                    }
                    if let Some(ref zlib) = libz {
                        cmd.arg(zlib);
                    } else {
                        cmd.arg("z.lib");
                    }
                    if let Some(ref zstd) = libzstd {
                        cmd.arg(zstd);
                    } else {
                        cmd.arg("zstd.lib");
                    }

                    cmd.arg("ws2_32.lib")
                        .arg("psapi.lib")
                        .arg("user32.lib")
                        .arg("advapi32.lib")
                        .arg("bcrypt.lib")
                        .arg("iphlpapi.lib")
                        .arg("userenv.lib")
                        .arg("dbghelp.lib")
                        .arg("ole32.lib")
                        .arg("shell32.lib")
                        .arg("kernel32.lib")
                        .arg("msvcrt.lib")
                        .arg("msvcprt.lib")
                        .arg("/SUBSYSTEM:CONSOLE")
                        .arg("/OPT:REF")
                        .arg("/OPT:ICF");

                    if let Some(parent) = liber_http.parent().filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }
                    if let Some(parent) = libusockets.parent().filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }
                    if let Some(parent) = libuv.parent().filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }
                    if let Some(parent) = libboringssl.as_ref().and_then(|p| p.parent()).filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }
                    if let Some(parent) = libbrotli.as_ref().and_then(|p| p.parent()).filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }
                    if let Some(parent) = libdeflate.as_ref().and_then(|p| p.parent()).filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }
                    if let Some(parent) = libz.as_ref().and_then(|p| p.parent()).filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }
                    if let Some(parent) = libzstd.as_ref().and_then(|p| p.parent()).filter(|p| !p.as_os_str().is_empty()) {
                        cmd.arg(format!("/LIBPATH:{}", parent.display()));
                    }

                    let output = cmd.output();
                    match output {
                        Ok(ref out) if out.status.success() => true,
                        Ok(ref out) => {
                            eprintln!("link.exe failed with exit code {:?}:\nSTDOUT:\n{}\nSTDERR:\n{}",
                                out.status.code(),
                                String::from_utf8_lossy(&out.stdout),
                                String::from_utf8_lossy(&out.stderr)
                            );
                            false
                        }
                        Err(ref e) => {
                            eprintln!("Failed to invoke link.exe ({:?}): {:?}", linker_bin, e);
                            false
                        }
                    }
                }
                #[cfg(not(target_os = "windows"))]
                {
                    if let Some(stub_path) = eronom::jit::aot::resolve_target_stub(None, Some("windows")) {
                        eronom::cli::bundle::create_standalone_binary(&stub_path, script_path, None, output_path).is_ok()
                    } else {
                        false
                    }
                }
            }
            target_lexicon::OperatingSystem::Darwin(_) | target_lexicon::OperatingSystem::MacOSX { .. } => {
                let liber_http = find_static_lib("er_http")
                    .ok_or_else(|| anyhow::anyhow!("Could not find liber_http.a for Cranelift server linking"))?;
                let libusockets = find_static_lib("usockets")
                    .ok_or_else(|| anyhow::anyhow!("Could not find libusockets.a for Cranelift server linking"))?;
                let mut cmd = Command::new("clang");
                cmd.arg("-Wl,-dead_strip")
                    .arg(&temp_obj)
                    .arg(&liber_http)
                    .arg(&libusockets);
                if let Some(libboringssl) = find_static_lib("boringssl") {
                    cmd.arg(&libboringssl);
                } else {
                    cmd.arg("-lssl").arg("-lcrypto");
                }
                if let Some(libbrotli) = find_static_lib("brotli") {
                    cmd.arg(&libbrotli);
                }
                if let Some(libdeflate) = find_static_lib("deflate") {
                    cmd.arg(&libdeflate);
                }
                if let Some(libz) = find_static_lib("z") {
                    cmd.arg(&libz);
                }
                if let Some(libzstd) = find_static_lib("zstd") {
                    cmd.arg(&libzstd);
                }
                cmd.arg("-lc++")
                    .arg("-lpthread")
                    .arg("-o")
                    .arg(output_path);
                let status = cmd.status();
                matches!(status, Ok(s) if s.success())
            }
            _ => {
                // Linux / System V ELF: Link with liber_http.a, libusockets.a, libboringssl.a, -lstdc++, -lpthread, -lm
                let liber_http = find_static_lib("er_http")
                    .ok_or_else(|| anyhow::anyhow!("Could not find liber_http.a for Cranelift server linking"))?;
                let libusockets = find_static_lib("usockets")
                    .ok_or_else(|| anyhow::anyhow!("Could not find libusockets.a for Cranelift server linking"))?;
                let cc_bin = std::env::var("CC").unwrap_or_else(|_| "cc".to_string());
                let mut cmd = Command::new(cc_bin);
                cmd.arg("-s")
                    .arg(&temp_obj)
                    .arg(&liber_http)
                    .arg(&libusockets);
                if let Some(libboringssl) = find_static_lib("boringssl") {
                    cmd.arg(&libboringssl);
                } else {
                    cmd.arg("-lssl").arg("-lcrypto");
                }
                if let Some(libbrotli) = find_static_lib("brotli") {
                    cmd.arg(&libbrotli);
                }
                if let Some(libdeflate) = find_static_lib("deflate") {
                    cmd.arg(&libdeflate);
                }
                if let Some(libz) = find_static_lib("z") {
                    cmd.arg(&libz);
                }
                if let Some(libzstd) = find_static_lib("zstd") {
                    cmd.arg(&libzstd);
                }
                cmd.arg("-lstdc++")
                    .arg("-lpthread")
                    .arg("-lm")
                    .arg("-o")
                    .arg(output_path);
                let status = cmd.status();
                matches!(status, Ok(s) if s.success())
            }
        }
    } else {
        // Zero-Toolchain Cross-Platform Linker Step for compute scripts:
        match target_os {
            target_lexicon::OperatingSystem::Windows => {
                // Pure-Rust PE32+ Synthesizer: directly emits standalone Windows PE32+ (.exe) with Win32 IAT thunks
                if eronom::jit::aot::pe_writer::link_object_to_static_pe64(&obj_bytes, output_path).is_ok() {
                    true
                } else if let Some(stub_path) = eronom::jit::aot::resolve_target_stub(None, Some("windows")) {
                    eronom::cli::bundle::create_standalone_binary(&stub_path, script_path, None, output_path).is_ok()
                } else {
                    false
                }
            }
            target_lexicon::OperatingSystem::Darwin(_) | target_lexicon::OperatingSystem::MacOSX { .. } => {
                let is_arm64 = matches!(target_arch, target_lexicon::Architecture::Aarch64(_));
                #[cfg(target_os = "macos")]
                {
                    let arch_str = if is_arm64 { "arm64" } else { "x86_64" };
                    let sdk_path = Command::new("xcrun")
                        .arg("--show-sdk-path")
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                        .filter(|s| !s.is_empty())
                        .or_else(|| {
                            [
                                "/Library/Developer/CommandLineTools/SDKs/MacOSX.sdk",
                                "/Applications/Xcode.app/Contents/Developer/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk",
                            ]
                            .iter()
                            .find(|&&p| Path::new(p).exists())
                            .map(|&s| s.to_string())
                        });

                    let mut ld_cmd = Command::new("ld");
                    ld_cmd
                        .arg("-arch")
                        .arg(arch_str)
                        .arg("-platform_version")
                        .arg("macos")
                        .arg("11.0")
                        .arg("11.0");
                    if let Some(ref sdk) = sdk_path {
                        ld_cmd.arg("-syslibroot").arg(sdk);
                    }
                    ld_cmd
                        .arg("-e")
                        .arg("__start")
                        .arg("-dead_strip")
                        .arg(&temp_obj)
                        .arg("-lSystem")
                        .arg("-o")
                        .arg(output_path);

                    let ld_ok = matches!(ld_cmd.status(), Ok(s) if s.success());
                    if ld_ok {
                        if is_arm64 {
                            let _ = Command::new("codesign")
                                .arg("-s")
                                .arg("-")
                                .arg("-f")
                                .arg(output_path)
                                .status();
                        }
                        true
                    } else {
                        eronom::jit::aot::macho_writer::link_object_to_static_macho64(
                            &obj_bytes,
                            output_path,
                            is_arm64,
                        )
                        .is_ok()
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    // Pure-Rust Mach-O 64-bit Synthesizer: emits standalone macOS binary without ld64 or runner stub
                    eronom::jit::aot::macho_writer::link_object_to_static_macho64(
                        &obj_bytes,
                        output_path,
                        is_arm64,
                    )
                    .is_ok()
                }
            }
            _ => {
                // Linux / System V ELF
                let system_linker = if Command::new("ld").arg("--version").output().map(|o| o.status.success()).unwrap_or(false) {
                    Some("ld".to_string())
                } else {
                    ["/usr/bin/ld", "/bin/ld", "/usr/local/bin/ld", "/usr/bin/mold", "/usr/bin/gold", "/usr/bin/lld"]
                        .iter()
                        .find(|&&p| Path::new(p).exists())
                        .map(|&s| s.to_string())
                };

                if let Some(linker_bin) = system_linker {
                    let status = Command::new(linker_bin)
                        .arg("-s")
                        .arg(&temp_obj)
                        .arg("-o")
                        .arg(output_path)
                        .status();
                    matches!(status, Ok(s) if s.success())
                } else {
                    eronom::jit::aot::elf_writer::link_object_to_static_elf64(&obj_bytes, output_path).is_ok()
                }
            }
        }
    };

    let _ = std::fs::remove_file(&temp_obj);

    if !linked {
        anyhow::bail!("Failed to link binary");
    }

    // On Windows, ensure both output_path and output_path.exe exist
    if matches!(target_os, target_lexicon::OperatingSystem::Windows) {
        let exe_path = if output_path.extension().map(|e| e == "exe").unwrap_or(false) {
            output_path.to_path_buf()
        } else {
            output_path.with_extension("exe")
        };
        if exe_path != output_path {
            if exe_path.exists() && !output_path.exists() {
                let _ = std::fs::copy(&exe_path, output_path);
            } else if output_path.exists() && !exe_path.exists() {
                let _ = std::fs::copy(output_path, &exe_path);
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use eronom::jit::aot::lower;
    use object::{Object, ObjectSection, ObjectSegment, ObjectSymbol};

    #[test]
    fn test_cranelift_build_and_run_fib() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_fib_{}.er", std::process::id()));
        let bin_path = temp_dir.join(format!("test_clif_fib_bin_{}", std::process::id()));

        let script = r#"
fn fib(n) {
    if (n <= 1) {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
let res = fib(15);
print(res);
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &bin_path, None);
        let _ = std::fs::remove_file(&script_path);

        assert!(res.is_ok(), "build_cranelift_binary failed: {:?}", res.err());
        let actual_bin = if bin_path.with_extension("exe").exists() {
            bin_path.with_extension("exe")
        } else {
            bin_path.clone()
        };
        assert!(actual_bin.exists());

        let mut attempts = 0;
        let output = loop {
            match Command::new(&actual_bin).output() {
                Ok(out) => break out,
                Err(_e) if attempts < 15 => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => panic!("Failed to execute binary: {:?}", e),
            }
        };
        let _ = std::fs::remove_file(&bin_path);
        let _ = std::fs::remove_file(bin_path.with_extension("exe"));

        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("610"), "Expected fib(15)=610, got: {}", stdout);
    }

    #[test]
    fn test_cranelift_build_and_run_loop_and_string() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_loop_{}.er", std::process::id()));
        let bin_path = temp_dir.join(format!("test_clif_loop_bin_{}", std::process::id()));

        let script = r#"
let sum = 0;
let i = 1;
while (i <= 100) {
    sum = sum + i;
    i = i + 1;
}
print(sum);
print("Done Cranelift!");
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &bin_path, None);
        let _ = std::fs::remove_file(&script_path);

        assert!(res.is_ok(), "build_cranelift_binary failed: {:?}", res.err());
        let actual_bin = if bin_path.with_extension("exe").exists() {
            bin_path.with_extension("exe")
        } else {
            bin_path.clone()
        };
        assert!(actual_bin.exists());

        let mut attempts = 0;
        let output = loop {
            match Command::new(&actual_bin).output() {
                Ok(out) => break out,
                Err(_e) if attempts < 15 => {
                    attempts += 1;
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                Err(e) => panic!("Failed to execute binary: {:?}", e),
            }
        };
        let _ = std::fs::remove_file(&bin_path);
        let _ = std::fs::remove_file(bin_path.with_extension("exe"));

        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("5050"), "Expected sum=5050, got: {}", stdout);
        assert!(stdout.contains("Done Cranelift!"), "Expected 'Done Cranelift!', got: {}", stdout);
    }

    #[test]
    fn test_cranelift_zero_toolchain_direct_execution() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_zero_{}.er", std::process::id()));
        let bin_path = temp_dir.join(format!("test_clif_zero_bin_{}", std::process::id()));

        let script = r#"
fn fib(n) {
    if (n <= 1) {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
let res = fib(12);
print(res);
print("Zero CC Verified!");
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &bin_path, None);
        let _ = std::fs::remove_file(&script_path);

        assert!(res.is_ok(), "build_cranelift_binary failed: {:?}", res.err());
        let actual_bin = if bin_path.with_extension("exe").exists() {
            bin_path.with_extension("exe")
        } else {
            bin_path.clone()
        };
        assert!(actual_bin.exists());

        let output = Command::new(&actual_bin).output().expect("Failed to execute binary");
        let _ = std::fs::remove_file(&bin_path);
        let _ = std::fs::remove_file(bin_path.with_extension("exe"));

        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("144"), "Expected fib(12)=144, got: {}", stdout);
        assert!(stdout.contains("Zero CC Verified!"), "Expected 'Zero CC Verified!', got: {}", stdout);
    }

    #[test]
    fn test_cranelift_build_with_empty_path() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_empty_{}.er", std::process::id()));
        let bin_path = temp_dir.join(format!("test_clif_empty_bin_{}", std::process::id()));

        let script = r#"
fn fib(n) {
    if (n <= 1) {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
let res = fib(10);
print(res);
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &bin_path, None);
        let _ = std::fs::remove_file(&script_path);

        assert!(res.is_ok(), "build_cranelift_binary failed: {:?}", res.err());
        let actual_bin = if bin_path.with_extension("exe").exists() {
            bin_path.with_extension("exe")
        } else {
            bin_path.clone()
        };
        assert!(actual_bin.exists());

        let output = Command::new(&actual_bin).output().expect("Failed to execute binary");
        let _ = std::fs::remove_file(&bin_path);
        let _ = std::fs::remove_file(bin_path.with_extension("exe"));
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("55"), "Expected 55, got: {}", stdout);
    }

    #[test]
    fn test_cranelift_cross_windows_obj() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_win_probe_{}.er", std::process::id()));
        std::fs::write(&script_path, "let x = 42;\nprint(x);\n").unwrap();
        let stmts = parse_and_resolve_imports(&script_path).unwrap();
        let compiler = Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir_module = lower::lower_program(&function, "test_win_probe");
        let backend = CraneliftBackend::new("test_win_probe", Some("windows")).unwrap();
        let obj_bytes = backend.compile_module(&eir_module).unwrap();
        let _ = std::fs::remove_file(&script_path);

        assert!(!obj_bytes.is_empty(), "Object bytes should not be empty");
        let parsed = object::File::parse(&obj_bytes[..]).unwrap();
        assert_eq!(parsed.format(), object::BinaryFormat::Coff);
    }

    #[test]
    fn test_cranelift_cross_macos_obj() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_mac_probe_{}.er", std::process::id()));
        std::fs::write(&script_path, "let x = 42;\nprint(x);\nprint(\"hi\");\n").unwrap();
        let stmts = parse_and_resolve_imports(&script_path).unwrap();
        let compiler = Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir_module = lower::lower_program(&function, "test_mac_probe");
        let _ = std::fs::remove_file(&script_path);

        for target_name in ["macos", "macos-x86_64"] {
            let backend = CraneliftBackend::new("test_mac_probe", Some(target_name)).unwrap();
            let obj_bytes = backend.compile_module(&eir_module).unwrap();
            assert!(!obj_bytes.is_empty(), "Object bytes should not be empty");
            let parsed = object::File::parse(&obj_bytes[..]).unwrap();
            println!("macOS ({}) object format: {:?}", target_name, parsed.format());
            assert_eq!(parsed.format(), object::BinaryFormat::MachO);
            for sec in parsed.sections() {
                println!("  Mach-O Section: {} (addr: 0x{:x}, size: {}, data_len: {}, kind: {:?})", sec.name().unwrap_or("?"), sec.address(), sec.size(), sec.data().unwrap().len(), sec.kind());
            }
            for sym in parsed.symbols() {
                if let Ok(name) = sym.name() {
                    println!("  Mach-O Symbol: {} at 0x{:x} (section: {:?})", name, sym.address(), sym.section());
                }
            }
            if let Some(text) = parsed.section_by_name("__text") {
                println!("  Mach-O __text relocations count: {}", text.relocations().count());
                for (offset, reloc) in text.relocations() {
                    println!("    reloc at 0x{:x}: {:?} flags={:?} addend={}", offset, reloc.target(), reloc.flags(), reloc.addend());
                }
            }
        }
    }

    #[test]
    fn test_cranelift_cross_windows_micro_binary() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_win_bin_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_clif_win_bin_{}.exe", std::process::id()));
        std::fs::write(&script_path, "let x = 100;\nprint(x);\n").unwrap();

        let res = build_cranelift_binary(&script_path, &out_path, Some("windows"));
        let _ = std::fs::remove_file(&script_path);

        assert!(res.is_ok(), "Windows micro binary build failed: {:?}", res.err());
        assert!(out_path.exists());
        let meta = std::fs::metadata(&out_path).unwrap();
        println!("Generated Windows .exe size: {} bytes", meta.len());
        // Verify micro-binary size is < 10 KB (no 2.5MB runner stub)
        assert!(meta.len() < 10_000, "Windows executable should be < 10KB, got {}", meta.len());

        let bytes = std::fs::read(&out_path).unwrap();
        let parsed = object::File::parse(&bytes[..]).unwrap();
        assert_eq!(parsed.format(), object::BinaryFormat::Pe);

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let (code, output) = eronom::jit::aot::pe_writer::run_pe64_standalone(&bytes).unwrap();
            assert_eq!(code, 0, "Windows executable exited with non-zero code");
            assert_eq!(output.trim(), "100", "Expected output '100', got '{}'", output);
        }

        let _ = std::fs::remove_file(&out_path);
    }

    #[test]
    fn test_cranelift_cross_windows_fib_execution() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_win_fib_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_clif_win_fib_{}.exe", std::process::id()));
        std::fs::write(&script_path, "fn fib(n) {\n    if (n <= 1) {\n        return n;\n    }\n    return fib(n - 1) + fib(n - 2);\n}\nlet res = fib(10);\nprint(res);\n").unwrap();

        let res = build_cranelift_binary(&script_path, &out_path, Some("windows"));
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Build failed: {:?}", res.err());

        let _bytes = std::fs::read(&out_path).unwrap();
        let _ = std::fs::remove_file(&out_path);

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let (code, output) = eronom::jit::aot::pe_writer::run_pe64_standalone(&_bytes).unwrap();
            assert_eq!(code, 0, "Windows executable exited with non-zero code");
            assert_eq!(output.trim(), "55", "Expected output '55', got '{}'", output);
        }
    }

    #[test]
    fn test_cranelift_cross_windows_strings_and_neg() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_win_str_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_clif_win_str_{}.exe", std::process::id()));
        let script = r#"
let greet = "hey"
greet = "Windows Cranelift!"
print(greet)

fn fib(n) {
    if (n <= 1) {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}
let res = fib(10)
print(res)

let neg = -42
print(neg)
"#;
        std::fs::write(&script_path, script).unwrap();

        let res = build_cranelift_binary(&script_path, &out_path, Some("windows"));
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Build failed: {:?}", res.err());

        let bytes = std::fs::read(&out_path).unwrap();
        let _ = std::fs::remove_file(&out_path);

        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let (code, output) = eronom::jit::aot::pe_writer::run_pe64_standalone(&bytes).unwrap();
            assert_eq!(code, 0, "Windows executable exited with non-zero code");
            let normalized = output.replace("\r\n", "\n");
            assert_eq!(
                normalized.trim(),
                "Windows Cranelift!\n55\n-42",
                "Unexpected output: {:?}",
                output
            );
        }
    }

    #[test]
    fn test_cranelift_cross_macos_micro_binary() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_mac_bin_{}.er", std::process::id()));
        let out_arm64 = temp_dir.join(format!("test_clif_mac_arm64_{}", std::process::id()));
        let out_x64 = temp_dir.join(format!("test_clif_mac_x64_{}", std::process::id()));
        let script = r#"
fn fib(n) {
    if (n <= 1) {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}
let res = fib(10);
print(res);
print("macOS Cranelift!");
"#;
        std::fs::write(&script_path, script).unwrap();

        for (target_name, out_path, expected_arch) in [
            ("macos", &out_arm64, object::Architecture::Aarch64),
            ("macos-x86_64", &out_x64, object::Architecture::X86_64),
        ] {
            let res = build_cranelift_binary(&script_path, out_path, Some(target_name));
            assert!(
                res.is_ok(),
                "macOS ({}) micro binary build failed: {:?}",
                target_name,
                res.err()
            );
            assert!(out_path.exists());
            let meta = std::fs::metadata(out_path).unwrap();
            println!("Generated macOS ({}) binary size: {} bytes", target_name, meta.len());
            assert!(
                meta.len() < 100_000,
                "macOS ({}) binary should be < 100KB (no runner stub), got {}",
                target_name,
                meta.len()
            );

            let bytes = std::fs::read(out_path).unwrap();
            let parsed = object::File::parse(&bytes[..]).unwrap();
            assert_eq!(parsed.format(), object::BinaryFormat::MachO);
            assert_eq!(parsed.architecture(), expected_arch);

            let seg_names: Vec<String> = parsed
                .segments()
                .filter_map(|s| s.name().ok().flatten().map(str::to_string))
                .collect();
            assert!(seg_names.iter().any(|s| s == "__PAGEZERO"), "Missing __PAGEZERO: {:?}", seg_names);
            assert!(seg_names.iter().any(|s| s == "__TEXT"), "Missing __TEXT: {:?}", seg_names);
            assert!(seg_names.iter().any(|s| s == "__DATA"), "Missing __DATA: {:?}", seg_names);
            assert!(seg_names.iter().any(|s| s == "__LINKEDIT"), "Missing __LINKEDIT: {:?}", seg_names);

            let _ = std::fs::remove_file(out_path);
        }

        let _ = std::fs::remove_file(&script_path);
    }

    #[test]
    fn test_cranelift_build_server_binary() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_clif_srv_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_clif_srv_bin_{}", std::process::id()));
        let script = r#"
import { serve, Response } from "std/http"

serve({
    port: 3999,
    fetch: (req) => {
        if (req.path == "/health") {
            return Response.text("OK", { status: 200 })
        }
        return Response.json({ status: "running", path: req.path })
    }
})
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);

        assert!(res.is_ok(), "Server build failed: {:?}", res.err());
        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        assert!(actual_bin.exists(), "Server binary should exist on disk");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
    }

    #[test]
    fn test_gc_stub_end_to_end_payload_and_self_contained_exe() {
        let host = Triple::host();
        let mut backend = CraneliftBackend::new("test_gc_stub_e2e", None).unwrap();

        let ptr_t = types::I64;
        let intern_fid = backend
            .declare_runtime_fn("er_aot_intern_str", &[ptr_t, types::I64], Some(types::I64))
            .unwrap();
        let println_fid = backend
            .declare_runtime_fn("er_aot_println_val", &[types::I64], None)
            .unwrap();

        let greeting = b"hello gc stub world";
        let mut data_desc = DataDescription::new();
        data_desc.define(greeting.to_vec().into_boxed_slice());
        let data_id = backend
            .module
            .declare_data("str_greeting", Linkage::Local, false, false)
            .unwrap();
        backend.module.define_data(data_id, &data_desc).unwrap();

        let mut sig = backend.module.make_signature();
        sig.returns.push(AbiParam::new(types::I64));
        let main_fid = backend
            .module
            .declare_function("main", Linkage::Export, &sig)
            .unwrap();

        let mut ctx = backend.module.make_context();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::User(UserExternalName::new(main_fid.as_u32(), 0));
        let mut fb_ctx = FunctionBuilderContext::new();
        {
            let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
            let entry = builder.create_block();
            builder.switch_to_block(entry);
            builder.seal_block(entry);

            let gv = backend.module.declare_data_in_func(data_id, builder.func);
            let str_ptr = builder.ins().symbol_value(types::I64, gv);
            let str_len = builder.ins().iconst(types::I64, greeting.len() as i64);
            let intern_ref = backend.module.declare_func_in_func(intern_fid, builder.func);
            let call_intern = builder.ins().call(intern_ref, &[str_ptr, str_len]);
            let str_val = builder.inst_results(call_intern)[0];

            let println_ref = backend.module.declare_func_in_func(println_fid, builder.func);
            builder.ins().call(println_ref, &[str_val]);

            let num_42_bits = 42.0f64.to_bits() as i64;
            let num_val = builder.ins().iconst(types::I64, num_42_bits);
            builder.ins().call(println_ref, &[num_val]);

            let zero = builder.ins().iconst(types::I64, 0);
            builder.ins().return_(&[zero]);
            builder.finalize(backend.module.isa().frontend_config());
        }
        backend.module.define_function(main_fid, &mut ctx).unwrap();
        let obj_bytes = backend.module.finish().emit().unwrap();

        let stub_path = find_gc_stub(&host)
            .expect("eronom-gc-stub binary must be built (run `cargo build -p eronom-gc-stub`)");

        let payload = payload::object_bytes_to_aot_payload(&obj_bytes, &host).unwrap();
        let payload_bytes = payload.encode();

        let temp_dir = std::env::temp_dir();
        let payload_file = temp_dir.join(format!("test_gc_stub_payload_{}.bin", std::process::id()));
        let exe_file = temp_dir.join(format!("test_gc_stub_exe_{}", std::process::id()));

        std::fs::write(&payload_file, &payload_bytes).unwrap();
        let out_direct = Command::new(&stub_path)
            .arg("--run-payload")
            .arg(&payload_file)
            .output()
            .expect("Failed to run eronom-gc-stub --run-payload");
        let _ = std::fs::remove_file(&payload_file);
        assert!(
            out_direct.status.success(),
            "stub --run-payload failed: {}",
            String::from_utf8_lossy(&out_direct.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out_direct.stdout),
            "hello gc stub world\n42\n"
        );

        package_object_with_gc_stub(&obj_bytes, &host, &stub_path, &exe_file).unwrap();
        let out_exe = Command::new(&exe_file)
            .output()
            .expect("Failed to execute self-contained GC stub binary");
        let _ = std::fs::remove_file(&exe_file);
        assert!(
            out_exe.status.success(),
            "self-contained binary failed: {}",
            String::from_utf8_lossy(&out_exe.stderr)
        );
        assert_eq!(
            String::from_utf8_lossy(&out_exe.stdout),
            "hello gc stub world\n42\n"
        );
    }

    #[test]
    fn test_gc_stub_stage3_dynamic_values_strings_globals_and_gc_stress() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage3_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage3_bin_{}", std::process::id()));

        let script = r#"
let g_keep = "persistent_global_long_string";
let a = 5 / 2;
print("div=" + a);

let s1 = "ab";
let s2 = s1 + "c";
print(s2 == "abc");
print("x=" + 42);

let f_val = false;
let n_val = null;
if (f_val || n_val) {
    print("BAD_TRUTHY");
} else {
    print("GOOD_FALSY");
}

fn mix(flag, v) {
    if (flag) {
        return v + 10;
    }
    return "str:" + v;
}
print(mix(true, 32));
print(mix(false, 99));

let joined = 1;
if (s2 == "abc") {
    joined = "merged_branch";
}
print(joined);

print(true);
print(false);
print(null);
print("multi=" + 7 + " " + true + " " + false + " " + null);

let local_keep = "live_local_string_kept_through_gc";
let i = 0;
let last = "";
while (i < 1200) {
    last = "garbage_iter_string_" + i;
    i = i + 1;
}
gc();
print(g_keep);
print(local_keep);
print(last);
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 3 GC stub build failed: {:?}", res.err());

        let out = Command::new(&out_path)
            .output()
            .expect("Failed to execute Stage 3 binary");
        let _ = std::fs::remove_file(&out_path);

        assert!(
            out.status.success(),
            "Stage 3 binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
div=2.5
true
x=42
GOOD_FALSY
42
str:99
merged_branch
true
false
null
multi=7 true false null
persistent_global_long_string
live_local_string_kept_through_gc
garbage_iter_string_1199
";
        assert_eq!(stdout, expected, "Unexpected Stage 3 stdout:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_stage3_cross_target_payload_only_uses_aot_imports() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage3_cross_{}.er", std::process::id()));
        std::fs::write(
            &script_path,
            "let x = \"x=\" + (5 / 2);\nprint(x == \"x=2.5\");\n",
        )
        .unwrap();
        let stmts = parse_and_resolve_imports(&script_path).unwrap();
        let compiler = Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir_module = lower::lower_program(&function, "stage3_cross");
        let _ = std::fs::remove_file(&script_path);

        assert!(eir_requires_gc_stub(&eir_module));

        for target_opt in [None, Some("windows"), Some("macos"), Some("macos-x86_64")] {
            let mut backend = CraneliftBackend::new("stage3_cross", target_opt).unwrap();
            backend.uses_gc_stub = true;
            let triple = backend.target_triple.clone();
            let obj_bytes = backend.compile_module(&eir_module).unwrap();
            let payload = payload::object_bytes_to_aot_payload(&obj_bytes, &triple).unwrap();
            for sym in &payload.imports {
                assert!(
                    sym.starts_with("er_aot_"),
                    "Unexpected non-er_aot import '{}' for target {}",
                    sym,
                    triple
                );
            }
        }
    }

    #[test]
    fn test_gc_stub_stage4_arrays_methods_indexing_and_gc_stress() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage4_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage4_bin_{}", std::process::id()));

        let script = r#"
let arr = [1, 2, 3];
arr.push(4);
arr[1] = 99;
print(arr.length);
print(arr[0]);
print(arr[1]);
print(arr.join("-"));
print(arr.includes(99));
print(arr.indexOf(99));
let popped = arr.pop();
print(popped);
print(arr.shift());
arr.unshift(7);
print(arr.join(","));

let sliced = arr.slice(1, 3);
print(sliced.join(":"));

let nested = [[10, 20], [30, 40]];
nested[1][0] = 77;
print(nested[1][0]);
print(nested.flat().join("|"));

let msg = "hello";
print(msg.length);
print(msg[1]);

let kept = ["anchor_long_string_zero", "anchor_long_string_one"];
let k = 0;
while (k < 1000) {
    let tmp = ["gc_temp_string_alpha_" + k, "gc_temp_string_beta_" + k];
    tmp.push(k);
    k = k + 1;
}
gc();
print(kept.join("/"));
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 4 GC stub build failed: {:?}", res.err());

        let out = Command::new(&out_path)
            .output()
            .expect("Failed to execute Stage 4 binary");
        let _ = std::fs::remove_file(&out_path);
        assert!(
            out.status.success(),
            "Stage 4 binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
4
1
99
1-99-3-4
true
1
4
1
7,99,3
99:3
77
10|20|77|40
5
e
anchor_long_string_zero/anchor_long_string_one
";
        assert_eq!(stdout, expected, "Unexpected Stage 4 stdout:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_stage5_objects_structs_embed_super_and_builtins() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage5_obj_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage5_obj_bin_{}", std::process::id()));

        let script = r#"
let user = { name: "Ada", role: "engineer" };
user.level = 9;
user["tag"] = "core";
print(user.name + ":" + user.role + ":" + user.level + ":" + user["tag"]);
print(user.hasOwnProperty("name"));
print(user.hasOwnProperty("missing"));
print(user.keys().sort().join(","));
print(user.values().length);
print(user.entries().length);

let fnObj = { inc: (v) => v + 1, greet: (who) => "hi:" + who };
print(fnObj.inc(41));
print(fnObj.greet("eronom"));

let items = [{ id: 1, title: "one" }, { id: 2, title: "two" }];
items.push({ id: 3, title: "three" });
print(items.length + ":" + items[2].title);

struct Base {
    x: int,
    y: int,
    fn sum() {
        return this.x + this.y;
    }
    fn label() {
        return "base(" + this.x + "," + this.y + ")";
    }
}

struct Holder {
    origin: Base,
    name: string,
}

struct Child embed Base {
    name: string,
    fn label() {
        return this.name + ":" + super.label();
    }
}

let b = Base { x: 3, y: 4 };
print(b.sum());
print(b.label());

let h = Holder { origin: { x: 5, y: 6 }, name: "comp" };
print(h.origin.sum() + ":" + h.name);

let c = Child { x: 10, y: 20, name: "kid" };
print(c.x + ":" + c.y + ":" + c.sum());
print(c.label());

let anchor = Child { x: 42, y: 58, name: "survivor" };
let i = 0;
while (i < 500) {
    let trash = { idx: i, child: Child { x: i, y: i + 1, name: "tmp_" + i } };
    trash.child.sum();
    i = i + 1;
}
gc();
print(anchor.label() + "=" + anchor.sum());
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 5 GC stub build failed: {:?}", res.err());

        let out = Command::new(&out_path)
            .output()
            .expect("Failed to execute Stage 5 objects binary");
        let _ = std::fs::remove_file(&out_path);
        assert!(
            out.status.success(),
            "Stage 5 objects binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
Ada:engineer:9:core
true
false
level,name,role,tag
4
4
42
hi:eronom
3:three
7
base(3,4)
11:comp
10:20:30
kid:base(10,20)
survivor:base(42,58)=100
";
        assert_eq!(stdout, expected, "Unexpected Stage 5 stdout:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_stage5_http_server_zero_cc_end_to_end() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage5_srv_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage5_srv_bin_{}", std::process::id()));
        let script = format!(
            r#"
import {{ serve, Response }} from "std/http"

serve({{
    port: {port},
    fetch: (req) => {{
        if (req.path == "/health") {{
            return Response.text("OK", {{ status: 200 }})
        }}
        if (req.path == "/echo") {{
            return Response.text("echo:" + req.method + ":" + req.body, {{ status: 201 }})
        }}
        return Response.json({{ status: "running", method: req.method, path: req.path }})
    }}
}})
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 5 server build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        assert!(actual_bin.exists(), "Server binary must exist on disk");

        let mut child = Command::new(&actual_bin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn native HTTP server");

        let send_http = |req_bytes: &[u8]| -> Option<String> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match TcpStream::connect(("127.0.0.1", port)) {
                    Ok(mut stream) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        stream.write_all(req_bytes).ok()?;
                        let mut buf = String::new();
                        let _ = stream.read_to_string(&mut buf);
                        return Some(buf);
                    }
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => return None,
                }
            }
        };

        let health = send_http(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let info = send_http(b"GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let echo = send_http(b"POST /echo HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello");

        let _ = child.kill();
        let output = child.wait_with_output().expect("wait child");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));

        let srv_stdout = String::from_utf8_lossy(&output.stdout);
        let srv_stderr = String::from_utf8_lossy(&output.stderr);
        let health = health.expect("GET /health response");
        let info = info.expect("GET /status response");
        let echo = echo.expect("POST /echo response");

        assert!(
            health.contains("200") && health.contains("OK"),
            "Unexpected /health: {}\nstdout: {}\nstderr: {}",
            health, srv_stdout, srv_stderr
        );
        assert!(
            info.contains("200") && info.contains("\"status\":\"running\"") && info.contains("\"path\":\"/status\""),
            "Unexpected /status: {}\nhealth: {}\necho: {}\nstdout: {}\nstderr: {}",
            info, health, echo, srv_stdout, srv_stderr
        );
        assert!(
            echo.contains("201") && echo.contains("echo:POST:hello"),
            "Unexpected POST /echo: {}\nstdout: {}\nstderr: {}",
            echo, srv_stdout, srv_stderr
        );
    }

    #[test]
    fn test_gc_stub_stage6_closures_and_upvalues() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage6_closures_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage6_closures_bin_{}", std::process::id()));

        let script = r#"
fn makeCounter(initial) {
    let count = initial;
    return fn() {
        count = count + 1;
        return count;
    };
}

let c1 = makeCounter(10);
print("Counter 1 call 1: " + c1());
print("Counter 1 call 2: " + c1());
print("Counter 1 call 3: " + c1());

let c2 = makeCounter(100);
print("Counter 2 call 1: " + c2());
print("Counter 1 call 4: " + c1());

fn makePair(initial) {
    let value = initial;
    let getVal = fn() {
        return value;
    };
    let setVal = fn(newVal) {
        value = newVal;
        return value;
    };
    return {
        get: getVal,
        set: setVal
    };
}

let pair = makePair(42);
print("Pair get initial: " + pair.get());
pair.set(999);
print("Pair get updated: " + pair.get());

fn level1(a) {
    let b = a * 10;
    return fn(c) {
        let d = b + c;
        return fn(e) {
            return a + b + c + d + e;
        };
    };
}

let l2 = level1(2);
let l3 = l2(3);
print("Nested closure result (2 + 20 + 3 + 23 + 5 = 53): " + l3(5));

fn makeIncrementer() {
    let n = 0;
    return fn() {
        n++;
        return n;
    };
}

let inc = makeIncrementer();
print("Inc 1: " + inc());
print("Inc 2: " + inc());
print("Inc 3: " + inc());

fn outerMutateAndBool(flag) {
    let x = 1;
    let active = true;
    let readBoth = fn() {
        return x + ":" + active + ":" + flag;
    };
    x = 7;
    active = false;
    return readBoth;
}
let mutReader = outerMutateAndBool("ok");
print("Outer mutated: " + mutReader());

fn conditionalCapture(branch) {
    let base = 5;
    let getter = fn() { return base; };
    if (branch) {
        getter = fn() { return base * 2; };
    }
    base = 12;
    return getter;
}
print("Cond capture: " + conditionalCapture(true)());

let keptBox = makePair({ label: "survive_long_string_upvalue", hits: 0 });
let k = 0;
while (k < 400) {
    let tmpClosure = makeCounter(k);
    tmpClosure();
    k = k + 1;
}
gc();
let curObj = keptBox.get();
curObj.hits = 88;
print("GC upvalue: " + keptBox.get().label + "=" + keptBox.get().hits);
print("ALL CLOSURE TESTS PASSED!");
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 6 GC stub build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute Stage 6 closure binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Stage 6 closure binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
Counter 1 call 1: 11
Counter 1 call 2: 12
Counter 1 call 3: 13
Counter 2 call 1: 101
Counter 1 call 4: 14
Pair get initial: 42
Pair get updated: 999
Nested closure result (2 + 20 + 3 + 23 + 5 = 53): 53
Inc 1: 1
Inc 2: 2
Inc 3: 3
Outer mutated: 7:false:ok
Cond capture: 24
GC upvalue: survive_long_string_upvalue=88
ALL CLOSURE TESTS PASSED!
";
        assert_eq!(stdout, expected, "Unexpected Stage 6 stdout:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_stage6_stateful_http_closure_server() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage6_srv_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage6_srv_bin_{}", std::process::id()));
        let script = format!(
            r#"
import {{ serve, Response }} from "std/http"

let hits = 0
serve({{
    port: {port},
    fetch: (req) => {{
        hits = hits + 1
        return Response.json({{ hits: hits, path: req.path }})
    }}
}})
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 6 server build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let mut child = Command::new(&actual_bin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn stateful HTTP closure server");

        let send_http = |req_bytes: &[u8]| -> Option<String> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match TcpStream::connect(("127.0.0.1", port)) {
                    Ok(mut stream) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        stream.write_all(req_bytes).ok()?;
                        let mut buf = String::new();
                        let _ = stream.read_to_string(&mut buf);
                        return Some(buf);
                    }
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => return None,
                }
            }
        };

        let r1 = send_http(b"GET /a HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let r2 = send_http(b"GET /b HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let _ = child.kill();
        let _ = child.wait_with_output();
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));

        let r1 = r1.expect("first response");
        let r2 = r2.expect("second response");
        assert!(r1.contains("\"hits\":1") && r1.contains("\"path\":\"/a\""), "r1={}", r1);
        assert!(r2.contains("\"hits\":2") && r2.contains("\"path\":\"/b\""), "r2={}", r2);
    }

    #[test]
    fn test_gc_stub_stage7_callbacks_string_methods_and_opcodes() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage7_ops_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage7_ops_bin_{}", std::process::id()));

        let script = r#"
let nums = [1, 2, 3, 4, 5];
print(nums.map((x) => { gc(); return x * 2; }).join(","));
print(nums.filter((x) => x % 2 == 0).join(","));
print(nums.reduce((acc, x) => acc + x, 0));
print(nums.reduce((acc, x) => acc * x));
print(nums.find((x) => x > 3));
print(nums.findIndex((x) => x == 4));
print(nums.some((x) => x > 4));
print(nums.every((x) => x > 0));
print(nums.flatMap((x) => [x, x * 10]).slice(0, 6).join(","));

let touched = 0;
nums.forEach((v, i) => { touched = touched + v + i; });
print("forEach:" + touched);

let chained = "  apple, banana , cherry , date  "
    .trim()
    .split(",")
    .map((x) => x.trim().toUpperCase())
    .filter((x) => x.length > 4)
    .join(" | ");
print(chained);

let small = "hello";
print(small.toUpperCase() + ":" + small.startsWith("hel") + ":" + small.endsWith("llo"));
print(small.includes("ell") + ":" + small.indexOf("l") + ":" + small.lastIndexOf("l"));
print(small.replace("l", "r") + ":" + small.replaceAll("l", "r"));
print("Eronom".slice(-3) + ":" + "Eronom".substring(4, 1));
print("ha".repeat(3) + ":" + "42".padStart(5, "0") + ":" + "42".padEnd(4, "!"));
print("A".charAt(0) + ":" + "A".charCodeAt(0) + ":" + "a".concat("b", "c"));

print(typeof 42 + ":" + typeof 3.14 + ":" + typeof "hi" + ":" + typeof true + ":" + typeof null + ":" + typeof nums + ":" + typeof { a: 1 } + ":" + typeof (() => 1));
print(~12);

let iterSum = 0;
for n in [10, 20, 30, 40] {
    if (n == 20) { continue; }
    if (n == 40) { break; }
    iterSum = iterSum + n;
}
let person = { a: 1, b: 2 };
let keyCount = 0;
for k in person {
    keyCount = keyCount + person[k];
}
let charsJoined = "";
for ch in "ab" {
    charsJoined = charsJoined + ch + "-";
}
print(iterSum + ":" + keyCount + ":" + charsJoined);

fn getSync(v) { return v + 5; }
let aw1 = await 42;
let aw2 = await getSync(10);
print("await:" + aw1 + ":" + aw2);
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 7 ops binary build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute Stage 7 ops binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Stage 7 ops binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
2,4,6,8,10
2,4
15
120
4
3
true
true
1,10,2,20,3,30
forEach:25
APPLE | BANANA | CHERRY
HELLO:true:true
true:2:3
herlo:herro
nom:ron
hahaha:00042:42!!
A:65:abc
number:number:string:boolean:null:array:object:function
-13
40:3:a-b-
await:42:15
";
        assert_eq!(stdout, expected, "Unexpected Stage 7 ops stdout:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_stage7_exceptions_and_unwinding() {
        let temp_dir = std::env::temp_dir();
        let script_path = temp_dir.join(format!("test_gc_stage7_exc_{}.er", std::process::id()));
        let out_path = temp_dir.join(format!("test_gc_stage7_exc_bin_{}", std::process::id()));

        let script = r#"
let caught_msg = "";
try {
    throw "An intentional error!";
} catch (err) {
    caught_msg = err;
}
print("Catch1:" + caught_msg);

let finally_ran = false;
let result = "";
try {
    throw "Fatal";
} catch (e) {
    result = "Handled:" + e;
} finally {
    finally_ran = true;
}
print("Catch2:" + result + ":" + finally_ran);

let clean_finally = false;
try {
    let x = 10 + 20;
} catch (e) {
    print("UNEXPECTED");
} finally {
    clean_finally = true;
}
print("CleanFinally:" + clean_finally);

fn dangerous(level) {
    if (level > 0) {
        throw "Depth:" + level;
    }
    return 42;
}
fn wrapper(level) {
    return dangerous(level);
}
let unwound = "";
try {
    wrapper(3);
} catch (err) {
    unwound = err;
}
print("Unwound:" + unwound);

let obj_code = 0;
try {
    throw { code: 404, msg: "Not Found" };
} catch (err) {
    obj_code = err.code;
}
print("ObjErr:" + obj_code);

let outer_caught = "";
let inner_finally = false;
try {
    try {
        throw "Inner";
    } finally {
        inner_finally = true;
    }
} catch (e) {
    outer_caught = e;
}
print("NestedFinally:" + inner_finally + ":" + outer_caught);

let cb_caught = "";
try {
    [1, 2, 3].map((v) => {
        if (v == 2) { throw "cb-boom"; }
        return v;
    });
} catch (e) {
    cb_caught = e;
}
print("CallbackErr:" + cb_caught);

let oob_caught = false;
try {
    let a = [1, 2];
    a[10] = 99;
} catch (e) {
    oob_caught = true;
}
print("RuntimeErr:" + oob_caught);
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Stage 7 exceptions binary build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute Stage 7 exceptions binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Stage 7 exceptions binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
Catch1:An intentional error!
Catch2:Handled:Fatal:true
CleanFinally:true
Unwound:Depth:3
ObjErr:404
NestedFinally:true:Inner
CallbackErr:cb-boom
RuntimeErr:true
";
        assert_eq!(stdout, expected, "Unexpected Stage 7 exc stdout:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_shared_core_stdlib_and_test_suite_e2e() {
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_shared_stdlib_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_shared_stdlib_bin_{}", pid));
        let io_file = temp_dir.join(format!("er_aot_io_file_{}.txt", pid)).to_string_lossy().replace('\\', "/");
        let copy_file = temp_dir.join(format!("er_aot_io_copy_{}.txt", pid)).to_string_lossy().replace('\\', "/");
        let fs_file = temp_dir.join(format!("er_aot_fs_file_{}.txt", pid)).to_string_lossy().replace('\\', "/");

        let std_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("std");
        let io_import = std_dir.join("io.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");
        let fs_import = std_dir.join("fs.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");
        let path_import = std_dir.join("path.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");
        let json_import = std_dir.join("json.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");
        let env_import = std_dir.join("env.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");
        let proc_import = std_dir.join("process.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");
        let test_import = std_dir.join("test.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");

        let script = format!(
            r#"
import {{ Io, file, write }} from "{io_import}"
import {{ writeText, readText, exists, removeFile }} from "{fs_import}"
import {{ join, basename, extname }} from "{path_import}"
import {{ parse, stringify }} from "{json_import}"
import {{ env }} from "{env_import}"
import {{ process }} from "{proc_import}"
import {{ describe, test, assertEqual, assertTrue, runTests }} from "{test_import}"

let list = [10, 20]
arrayPush(list, 30)
print("arr:" + arrayLen(list) + ":" + stringIncludes("eronom-aot", "aot") + ":" + stringSplit("a,b,c", ",").join("-"))
print("time_ok:" + (now() > 0) + ":local=" + (localTimeString().length > 0))
print("mode:" + Io.getMode())

let ioBytes = write("{io_file}", "hello-io")
let f = file("{io_file}")
print("io:" + ioBytes + ":" + f.exists() + ":" + f.text())
let cpBytes = write("{copy_file}", f)
print("copy:" + cpBytes + ":" + file("{copy_file}").text())
let fut = Io.spawn(() => "spawn-ok:" + f.text(), [])
print("spawn:" + Io.wait(fut))

writeText("{fs_file}", stringify({{ v: 99 }}))
let parsed = parse(readText("{fs_file}"))
print("fs_json:" + exists("{fs_file}") + ":" + parsed.v + ":" + stringify({{ k: 1 }}))
removeFile("{fs_file}")
removeFile("{io_file}")
removeFile("{copy_file}")

print("path:" + join("alpha", "beta", "../gamma.er") + ":" + basename("/tmp/app.er") + ":" + extname("app.er"))
env.set("ER_AOT_SHARED_VAR", "val123")
print("sys:" + env.get("ER_AOT_SHARED_VAR") + ":" + (process.pid > 0) + ":" + process.platform)

describe("Core Stdlib AOT", () => {{
  test("passes assertions", () => {{
    assertEqual([1, 2, 3].map(x => x * 2), [2, 4, 6])
    assertTrue(true)
  }})
}})
let summary = runTests()
print("tests_summary:" + summary.total + ":" + summary.passed + ":" + summary.failed + ":" + summary.success)
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Shared stdlib AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute shared stdlib binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        let _ = std::fs::remove_file(&io_file);
        let _ = std::fs::remove_file(&copy_file);
        let _ = std::fs::remove_file(&fs_file);

        assert!(
            out.status.success(),
            "Shared stdlib binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        for expected_line in [
            "arr:3:true:a-b-c",
            "time_ok:true:local=true",
            "mode:threaded",
            "io:8:true:hello-io",
            "copy:8:hello-io",
            "spawn:spawn-ok:hello-io",
            "fs_json:true:99:{\"k\":1}",
            "path:alpha/gamma.er:app.er:.er",
            "tests_summary:1:1:0:true",
        ] {
            assert!(
                stdout.contains(expected_line),
                "Missing expected line '{}' in stdout:\n{}",
                expected_line,
                stdout
            );
        }
        assert!(stdout.contains("sys:val123:true:"), "Unexpected sys line in:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_crypto_selects_http_stub_e2e() {
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_crypto_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_crypto_bin_{}", pid));
        let std_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("std");
        let crypto_import = std_dir.join("crypto.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");

        let script = format!(
            r#"
import {{ sha256, hmacSha256, timingSafeEqual, randomUUID }} from "{crypto_import}"

print("sha:" + sha256("hello"))
print("hmac:" + hmacSha256("key", "The quick brown fox jumps over the lazy dog"))
print("eq:" + timingSafeEqual("abc", "abc") + ":" + timingSafeEqual("abc", "abd"))
let id = randomUUID()
print("uuid:" + id.length + ":" + id.charAt(14))
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Crypto AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute crypto binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Crypto binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
sha:2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824
hmac:f7bc83f430538424b13298e6aa6fb143ef4d59a14946175997479dbc2d1a3cd8
eq:true:false
uuid:36:4
";
        assert_eq!(stdout, expected, "Unexpected crypto stdout:\n{}", stdout);
    }

    #[test]
    fn test_gc_stub_router_and_outbound_fetch_e2e() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let mock_listener = TcpListener::bind("127.0.0.1:0").expect("bind mock outbound port");
        let mock_port = mock_listener.local_addr().unwrap().port();
        let mock_handle = std::thread::spawn(move || {
            if let Ok((mut stream, _)) = mock_listener.accept() {
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                let body = r#"{"ok":true,"msg":"healthy"}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
                let _ = stream.flush();
            }
        });

        let std_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("std");
        let http_import = std_dir.join("http.er").canonicalize().unwrap().to_string_lossy().replace('\\', "/");

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_router_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_router_bin_{}", pid));
        let script = format!(
            r#"
import {{ router }} from "{http_import}"

let app = router()

app.use((c) => {{
    c.header("X-Framework", "eronom-aot")
}})

app.get("/health", (c) => {{
    return c.text("healthy")
}})

app.get("/users/:id", (c) => {{
    let tag = c.req.queryParam("tag")
    let agent = c.req.header("x-test-hdr")
    c.status(201)
    return c.json({{ id: c.req.params.id, tag: tag, hdr: agent }})
}})

app.get("/loopback", (c) => {{
    let res = fetch("http://127.0.0.1:{mock_port}/remote")
    let raw = res.text()
    let parsed = res.json()
    return c.json({{ raw: raw, ok: parsed.ok, msg: parsed.msg }})
}})

app.listen({port})
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Router AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let mut child = Command::new(&actual_bin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn router HTTP server");

        let send_http = |req_bytes: &[u8]| -> Option<String> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match TcpStream::connect(("127.0.0.1", port)) {
                    Ok(mut stream) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        stream.write_all(req_bytes).ok()?;
                        let mut buf = String::new();
                        let _ = stream.read_to_string(&mut buf);
                        return Some(buf);
                    }
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => return None,
                }
            }
        };

        let r_user = send_http(
            b"GET /users/42?tag=alpha HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Test-Hdr: eronom-client\r\nConnection: close\r\n\r\n",
        );
        let r_loopback = send_http(
            b"GET /loopback HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let r_404 = send_http(
            b"GET /missing HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );

        let _ = child.kill();
        let _ = child.wait_with_output();
        let _ = mock_handle.join();
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));

        let r_user = r_user.expect("GET /users/:id response");
        let r_loopback = r_loopback.expect("GET /loopback response");
        let r_404 = r_404.expect("GET /missing response");

        assert!(
            r_user.contains("201")
                && r_user.to_ascii_lowercase().contains("x-framework: eronom-aot")
                && r_user.contains("\"id\":\"42\"")
                && r_user.contains("\"tag\":\"alpha\"")
                && r_user.contains("\"hdr\":\"eronom-client\""),
            "Unexpected /users/:id response:\n{}",
            r_user
        );
        assert!(
            r_loopback.contains("200")
                && r_loopback.contains("\"ok\":true")
                && r_loopback.contains("\"msg\":\"healthy\""),
            "Unexpected /loopback response:\n{}",
            r_loopback
        );
        assert!(
            r_404.contains("404") && r_404.contains("Not Found"),
            "Unexpected /missing response:\n{}",
            r_404
        );
    }

    #[test]
    fn test_find_stub_prefers_stubs_and_release_over_debug() {
        let base = std::env::temp_dir().join(format!("er_stub_prio_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let stubs_dir = base.join("stubs");
        let release_dir = base.join("target").join("release");
        let debug_dir = base.join("target").join("debug");
        std::fs::create_dir_all(&stubs_dir).unwrap();
        std::fs::create_dir_all(&release_dir).unwrap();
        std::fs::create_dir_all(&debug_dir).unwrap();

        let target_name = "eronom-gc-stub-linux-x86_64";
        let host_name = "eronom-gc-stub";

        let dbg_target = debug_dir.join(target_name);
        let dbg_host = debug_dir.join(host_name);
        let rel_host = release_dir.join(host_name);
        let stubs_target = stubs_dir.join(target_name);

        std::fs::write(&dbg_target, b"dbg-target").unwrap();
        std::fs::write(&dbg_host, b"dbg-host").unwrap();
        std::fs::write(&rel_host, b"rel-host").unwrap();
        std::fs::write(&stubs_target, b"stubs-target").unwrap();

        let release_dirs = vec![stubs_dir.clone(), release_dir.clone()];
        let debug_dirs = vec![debug_dir.clone()];

        // Prebuilt stubs/<target_name> wins over everything.
        assert_eq!(
            resolve_stub_in_dirs(&release_dirs, &debug_dirs, target_name, host_name, true),
            Some(stubs_target.clone())
        );

        // Without stubs/<target_name>, target/release/<host_name> still beats target/debug/<target_name>.
        std::fs::remove_file(&stubs_target).unwrap();
        assert_eq!(
            resolve_stub_in_dirs(&release_dirs, &debug_dirs, target_name, host_name, true),
            Some(rel_host)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_find_stub_falls_back_to_debug_when_no_release_exists() {
        let base = std::env::temp_dir().join(format!("er_stub_fallback_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let stubs_dir = base.join("stubs");
        let release_dir = base.join("target").join("release");
        let debug_dir = base.join("target").join("debug");
        std::fs::create_dir_all(&stubs_dir).unwrap();
        std::fs::create_dir_all(&release_dir).unwrap();
        std::fs::create_dir_all(&debug_dir).unwrap();

        let target_name = "eronom-gc-stub-linux-x86_64";
        let host_name = "eronom-gc-stub";
        let dbg_host = debug_dir.join(host_name);
        std::fs::write(&dbg_host, b"dbg-host").unwrap();

        let release_dirs = vec![stubs_dir, release_dir];
        let debug_dirs = vec![debug_dir];

        assert_eq!(
            resolve_stub_in_dirs(&release_dirs, &debug_dirs, target_name, host_name, true),
            Some(dbg_host)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_find_stub_cross_target_requires_target_name() {
        let base = std::env::temp_dir().join(format!("er_stub_cross_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let stubs_dir = base.join("stubs");
        let release_dir = base.join("target").join("release");
        let debug_dir = base.join("target").join("debug");
        std::fs::create_dir_all(&stubs_dir).unwrap();
        std::fs::create_dir_all(&release_dir).unwrap();
        std::fs::create_dir_all(&debug_dir).unwrap();

        let target_name = "eronom-gc-stub-windows-x86_64.exe";
        let host_name = "eronom-gc-stub.exe";

        // Host-named files must be ignored when cross-compiling (is_host_target = false).
        std::fs::write(release_dir.join(host_name), b"wrong-host").unwrap();
        let dbg_target = debug_dir.join(target_name);
        std::fs::write(&dbg_target, b"dbg-target").unwrap();

        let release_dirs = vec![stubs_dir.clone(), release_dir];
        let debug_dirs = vec![debug_dir];

        assert_eq!(
            resolve_stub_in_dirs(&release_dirs, &debug_dirs, target_name, host_name, false),
            Some(dbg_target)
        );

        let stubs_target = stubs_dir.join(target_name);
        std::fs::write(&stubs_target, b"stubs-target").unwrap();
        assert_eq!(
            resolve_stub_in_dirs(&release_dirs, &debug_dirs, target_name, host_name, false),
            Some(stubs_target)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_collect_stub_search_dirs_places_release_before_debug_for_debug_exe() {
        let repo = Path::new("/tmp/eronom_repo_sim");
        let exe = repo.join("target").join("debug").join("eronom-cranelift");
        let cwd = repo.join("example-er").join("testnew");
        let manifest = repo.join("crates").join("eronom-cranelift");
        let home = Path::new("/tmp/eronom_home_sim");

        let (release_dirs, debug_dirs) = collect_stub_search_dirs(
            Some(&exe),
            Some(&cwd),
            manifest.to_str(),
            Some(home),
        );

        let expected_rel = repo.join("target").join("release");
        let expected_dbg = repo.join("target").join("debug");
        let expected_stubs = repo.join("stubs");
        let expected_home_stubs = home.join(".eronom").join("stubs");

        assert!(release_dirs.contains(&expected_rel), "release_dirs={:?}", release_dirs);
        assert!(release_dirs.contains(&expected_stubs), "release_dirs={:?}", release_dirs);
        assert!(release_dirs.contains(&expected_home_stubs), "release_dirs={:?}", release_dirs);
        assert!(!release_dirs.contains(&expected_dbg), "debug dir must not be in release_dirs: {:?}", release_dirs);
        assert!(debug_dirs.contains(&expected_dbg), "debug_dirs={:?}", debug_dirs);
    }

    #[test]
    fn test_find_stub_nested_target_directory_layouts_and_override() {
        let base = std::env::temp_dir().join(format!("er_stub_nested_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let override_root = base.join("custom_pack");
        let stubs_dir = override_root.join("stubs");
        let release_dir = base.join("target").join("release");
        let debug_dir = base.join("target").join("debug");

        let mac_arm_dir = stubs_dir.join("macos-aarch64");
        let mac_x64_triple_dir = stubs_dir.join("x86_64-apple-darwin");
        let win_dir = stubs_dir.join("windows-x86_64");
        let linux_dir = stubs_dir.join("linux-x86_64");
        std::fs::create_dir_all(&mac_arm_dir).unwrap();
        std::fs::create_dir_all(&mac_x64_triple_dir).unwrap();
        std::fs::create_dir_all(&win_dir).unwrap();
        std::fs::create_dir_all(&linux_dir).unwrap();
        std::fs::create_dir_all(&release_dir).unwrap();
        std::fs::create_dir_all(&debug_dir).unwrap();

        // Put bare host binary in release/debug so we also prove cross-target rejects it.
        std::fs::write(release_dir.join("eronom-gc-stub"), b"rel-host").unwrap();
        std::fs::write(debug_dir.join("eronom-gc-stub.exe"), b"dbg-win-host").unwrap();

        let mac_arm_stub = mac_arm_dir.join("eronom-gc-stub");
        let mac_x64_plain = mac_x64_triple_dir.join("eronom-http-plain-stub");
        let win_http_stub = win_dir.join("eronom-http-gc-stub.exe");
        let linux_stub = linux_dir.join("eronom-gc-stub");
        std::fs::write(&mac_arm_stub, b"mac-arm").unwrap();
        std::fs::write(&mac_x64_plain, b"mac-x64-plain").unwrap();
        std::fs::write(&win_http_stub, b"win-http").unwrap();
        std::fs::write(&linux_stub, b"linux-nested").unwrap();

        let (release_dirs, debug_dirs) = collect_stub_search_dirs_with_override(
            None,
            None,
            None,
            None,
            Some(&override_root),
        );
        assert!(release_dirs.contains(&stubs_dir));

        let mac_arm_spec =
            stub_target_spec(&"aarch64-apple-darwin".parse::<Triple>().unwrap(), "eronom-gc-stub")
                .unwrap();
        assert_eq!(
            resolve_stub_spec_in_dirs(&release_dirs, &debug_dirs, &mac_arm_spec, false),
            Some(mac_arm_stub)
        );

        let mac_x64_plain_spec = stub_target_spec(
            &"x86_64-apple-darwin".parse::<Triple>().unwrap(),
            "eronom-http-plain-stub",
        )
        .unwrap();
        assert_eq!(
            resolve_stub_spec_in_dirs(&release_dirs, &debug_dirs, &mac_x64_plain_spec, false),
            Some(mac_x64_plain)
        );

        let win_http_spec = stub_target_spec(
            &"x86_64-pc-windows-msvc".parse::<Triple>().unwrap(),
            "eronom-http-gc-stub",
        )
        .unwrap();
        assert_eq!(
            resolve_stub_spec_in_dirs(&release_dirs, &debug_dirs, &win_http_spec, false),
            Some(win_http_stub)
        );

        // Missing windows core stub must NOT pick debug host exe or linux nested stub.
        let win_core_spec = stub_target_spec(
            &"x86_64-pc-windows-msvc".parse::<Triple>().unwrap(),
            "eronom-gc-stub",
        )
        .unwrap();
        assert_eq!(
            resolve_stub_spec_in_dirs(&release_dirs, &debug_dirs, &win_core_spec, false),
            None
        );

        // Nested stubs/<target>/eronom-gc-stub beats bare target/release/eronom-gc-stub even for host.
        let linux_spec = stub_target_spec(
            &"x86_64-unknown-linux-gnu".parse::<Triple>().unwrap(),
            "eronom-gc-stub",
        )
        .unwrap();
        assert_eq!(
            resolve_stub_spec_in_dirs(&[stubs_dir, release_dir], &[debug_dir], &linux_spec, true),
            Some(linux_stub)
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_select_stub_tier_routes_plain_http_vs_tls_crypto() {
        assert_eq!(select_stub_tier(false, false, false), StubTier::None);
        assert_eq!(select_stub_tier(false, false, true), StubTier::Core);
        assert_eq!(select_stub_tier(true, false, true), StubTier::HttpPlain);
        assert_eq!(select_stub_tier(true, false, false), StubTier::HttpPlain);
        assert_eq!(select_stub_tier_with_net(false, false, true, false), StubTier::HttpPlain);
        assert_eq!(select_stub_tier_with_net(false, true, true, false), StubTier::HttpTls);
        assert_eq!(select_stub_tier(true, true, true), StubTier::HttpTls);
        assert_eq!(select_stub_tier(false, true, false), StubTier::HttpTls);
    }

    #[test]
    fn test_gc_stub_timers_set_clear_timeout_and_sleep_e2e() {
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_timers_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_timers_bin_{}", pid));

        let script = r#"
let order = []
let cancelledHit = false

let tCancel = setTimeout(() => {
    cancelledHit = true
}, 5)
clearTimeout(tCancel)

setTimeout((msg) => {
    arrayPush(order, msg)
}, 30, "third")

setTimeout(() => {
    arrayPush(order, "first")
    setTimeout(() => {
        arrayPush(order, "nested")
    }, 10)
}, 10)

let pair = createPromisePair()
setTimeout((resolve, val) => {
    gc()
    resolve(val)
}, 15, pair.resolve, 99)

let awaitedPair = futureAwait(pair.promise)
await sleep(5)
setTimeout(() => {
    print("order:" + order.join(",") + ":cancelled=" + cancelledHit + ":pair=" + awaitedPair)
}, 60)
"#;
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Timers AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute timers binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Timers binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        assert!(
            stdout.contains("order:first,nested,third:cancelled=false:pair=99"),
            "Unexpected timers stdout:\n{}",
            stdout
        );
    }

    #[test]
    fn test_gc_stub_fibers_task_and_concurrent_e2e() {
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_fibers_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_fibers_bin_{}", pid));
        let std_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("std");
        let task_import = std_dir
            .join("task.er")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let schedule_import = std_dir
            .join("schedule.er")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");

        let script = format!(
            r#"
import {{ Task }} from "{task_import}"
import {{ Schedule }} from "{schedule_import}"

let trace = []
let f1 = () => {{
    arrayPush(trace, "a1")
    Task.yield()
    arrayPush(trace, "a2")
    return 10
}}
let f2 = () => {{
    arrayPush(trace, "b1")
    Task.yield()
    arrayPush(trace, "b2")
    return 20
}}

let allRes = Task.all([f1, f2])
print("interleave:" + trace.join(",") + ":sum=" + (allRes[0] + allRes[1]))

let loserCleaned = 0
let slow = () => {{
    Task.addFinalizer(() => {{
        loserCleaned = 1
    }})
    while (true) {{
        Task.yield()
    }}
    return "slow"
}}
let fast = () => {{
    Task.yield()
    return "fast"
}}
let winner = Task.race([slow, fast])
print("race:" + winner + ":cleaned=" + loserCleaned)

let bracketLog = []
let bRes = Task.bracket(
    () => {{
        arrayPush(bracketLog, "acq")
        return 7
    }},
    (r) => {{
        arrayPush(bracketLog, "use:" + r)
        return r * 6
    }},
    (r) => {{
        arrayPush(bracketLog, "rel:" + r)
    }}
)
print("bracket:" + bRes + ":" + bracketLog.join(","))

let concSum = 0
const addA = (n) => {{
    Task.yield()
    concSum = concSum + n
}}
const addB = (n) => {{
    Task.yield()
    concSum = concSum + n
}}
concurrent {{
    addA(15)
    addB(27)
}}
print("concurrent:" + concSum)

let doubled = Task.forEach([1, 2, 3, 4], 2, (item, idx) => {{
    Task.yield()
    return item * 2 + idx
}})
print("foreach:" + doubled.join(","))

let scopeCleaned = 0
try {{
    Task.scope((scope) => {{
        scope.spawn(() => {{
            Task.addFinalizer(() => {{
                scopeCleaned = 1
            }})
            while (true) {{
                Task.yield()
            }}
        }})
        Task.yield()
        throw "ScopeAbort"
    }})
}} catch (err) {{
    print("scope:" + err + ":cleaned=" + scopeCleaned)
}}

let timedOutCaught = false
let timeoutCleaned = 0
try {{
    Task.timeout(15, () => {{
        Task.addFinalizer(() => {{
            timeoutCleaned = 1
        }})
        while (true) {{
            Task.yield()
        }}
    }})
}} catch (err) {{
    timedOutCaught = true
}}
print("timeout:" + timedOutCaught + ":cleaned=" + timeoutCleaned)

let attempts = 0
let retryRes = Schedule.exponential(1, 2.0).maxRetries(4).retry(() => {{
    attempts = attempts + 1
    if (attempts < 3) {{
        throw "RetryLater"
    }}
    return 777
}})
print("retry:" + retryRes + ":attempts=" + attempts)
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Fibers AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute fibers binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Fibers binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        for expected_line in [
            "interleave:a1,b1,a2,b2:sum=30",
            "race:fast:cleaned=1",
            "bracket:42:acq,use:7,rel:7",
            "concurrent:42",
            "foreach:2,5,8,11",
            "scope:ScopeAbort:cleaned=1",
            "timeout:true:cleaned=1",
            "retry:777:attempts=3",
        ] {
            assert!(
                stdout.contains(expected_line),
                "Missing expected line '{}' in fibers stdout:\n{}",
                expected_line,
                stdout
            );
        }
    }

    #[test]
    fn test_gc_stub_evented_io_file_and_fetch_evented_e2e() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::thread;
        use std::time::Duration;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock fetch server");
        let fetch_port = listener.local_addr().unwrap().port();
        let mock_handle = thread::spawn(move || {
            let mut handlers = Vec::new();
            for idx in 0..4 {
                if let Ok((mut stream, _)) = listener.accept() {
                    handlers.push(thread::spawn(move || {
                        let mut req_buf = [0u8; 512];
                        let _ = stream.read(&mut req_buf);
                        if idx == 0 {
                            std::thread::sleep(Duration::from_millis(45));
                        }
                        let body = format!("{{\"ok\":true,\"seq\":{}}}", idx + 1);
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                    }));
                }
            }
            for h in handlers {
                let _ = h.join();
            }
        });

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_evented_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_evented_bin_{}", pid));
        let io_file = temp_dir.join(format!("test_gc_evented_io_{}.txt", pid));
        let copy_file = temp_dir.join(format!("test_gc_evented_copy_{}.txt", pid));
        let json_file = temp_dir.join(format!("test_gc_evented_json_{}.json", pid));
        std::fs::write(&json_file, "{\"hello\":\"eronom\",\"count\":7}").unwrap();

        let std_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("std");
        let io_import = std_dir
            .join("io.er")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");

        let io_p = io_file.to_string_lossy().replace('\\', "/");
        let cp_p = copy_file.to_string_lossy().replace('\\', "/");
        let js_p = json_file.to_string_lossy().replace('\\', "/");

        let script = format!(
            r#"
import {{ Io, file, write }} from "{io_import}"

Io.setMode("evented")
print("mode:" + Io.getMode())

let timerDuringFetch = false
setTimeout(() => {{
    timerDuringFetch = true
}}, 10)

let r1 = fetchEvented("http://127.0.0.1:{fetch_port}/one")
let j1 = r1.json()
print("fetch1:" + j1.ok + ":" + j1.seq + ":timer=" + timerDuringFetch)

let r2 = fetch("http://127.0.0.1:{fetch_port}/two")
let j2 = r2.json()
print("fetch2:" + j2.ok + ":" + j2.seq)

let written = write("{io_p}", "evented-file-payload")
let f = file("{io_p}")
let cpBytes = write("{cp_p}", f)
let cpFile = file("{cp_p}")
let jf = file("{js_p}").json()
print("file:" + written + ":" + cpBytes + ":" + cpFile.exists() + ":" + cpFile.text() + ":" + jf.hello + ":" + jf.count)

let fut = Io.spawn(() => {{
    return file("{cp_p}").text()
}}, [])
print("iospawn:" + Io.wait(fut))

let concCount = 0
const bgFetch = (path) => {{
    let res = fetchEvented("http://127.0.0.1:{fetch_port}" + path)
    if (res.json().ok) {{
        concCount = concCount + 1
    }}
}}
concurrent {{
    bgFetch("/three")
    bgFetch("/four")
}}
print("concfetch:" + concCount)
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Evented I/O AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute evented I/O binary");
        let _ = mock_handle.join();
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        let _ = std::fs::remove_file(&io_file);
        let _ = std::fs::remove_file(&copy_file);
        let _ = std::fs::remove_file(&json_file);

        assert!(
            out.status.success(),
            "Evented I/O binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        for expected_line in [
            "mode:evented",
            "fetch1:true:1:timer=true",
            "fetch2:true:2",
            "file:20:20:true:evented-file-payload:eronom:7",
            "iospawn:evented-file-payload",
            "concfetch:2",
        ] {
            assert!(
                stdout.contains(expected_line),
                "Missing expected line '{}' in evented I/O stdout:\n{}",
                expected_line,
                stdout
            );
        }
    }

    #[test]
    fn test_gc_stub_http_server_with_fetch_evented_and_timers_e2e() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::process::{Command, Stdio};
        use std::thread;
        use std::time::{Duration, Instant};

        let upstream = TcpListener::bind("127.0.0.1:0").expect("bind mock upstream");
        let upstream_port = upstream.local_addr().unwrap().port();
        let upstream_handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = upstream.accept() {
                let mut req_buf = [0u8; 512];
                let _ = stream.read(&mut req_buf);
                let body = "{\"upstream\":\"ok\"}";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let port_probe = TcpListener::bind("127.0.0.1:0").expect("bind server port probe");
        let srv_port = port_probe.local_addr().unwrap().port();
        drop(port_probe);

        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_srv_evented_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_srv_evented_bin_{}", pid));
        let std_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("std");
        let http_import = std_dir
            .join("http.er")
            .canonicalize()
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");

        let script = format!(
            r#"
import {{ Response }} from "{http_import}"

let timerFired = 0
setTimeout(() => {{
    timerFired = timerFired + 1
}}, 5)

serve({{
    port: {srv_port},
    fetch: (req) => {{
        if (req.path == "/proxy") {{
            let res = fetchEvented("http://127.0.0.1:{upstream_port}/data")
            return Response.json({{ upstream: res.json().upstream, timers: timerFired }})
        }}
        return Response.text("ok")
    }}
}})
"#
        );
        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "HTTP evented AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let mut child = Command::new(&actual_bin)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn evented HTTP server");

        let send_http = |req_bytes: &[u8]| -> Option<String> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match std::net::TcpStream::connect(("127.0.0.1", srv_port)) {
                    Ok(mut stream) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        stream.write_all(req_bytes).ok()?;
                        let mut buf = String::new();
                        let _ = stream.read_to_string(&mut buf);
                        return Some(buf);
                    }
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => return None,
                }
            }
        };

        // Wait until timer has definitely ticked on uWebSockets loop.
        std::thread::sleep(Duration::from_millis(60));
        let resp = send_http(b"GET /proxy HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");

        let _ = child.kill();
        let _ = child.wait_with_output();
        let _ = upstream_handle.join();
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));

        let resp = resp.expect("GET /proxy response");
        assert!(
            resp.contains("200")
                && resp.contains("\"upstream\":\"ok\"")
                && resp.contains("\"timers\":1"),
            "Unexpected /proxy response:\n{}",
            resp
        );
    }

    #[test]
    fn test_gc_stub_static_struct_ops_heap_fields_ctor_and_guard_fallbacks_e2e() {
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_gc_static_structs_{}.er", pid));
        let out_path = temp_dir.join(format!("test_gc_static_structs_bin_{}", pid));

        let script = r#"
struct Vec2 {
    x: int,
    y: int,
    fn magSq() {
        return this.x * this.x + this.y * this.y
    }
}

struct BigRecord {
    a: int,
    b: int,
    c: int,
    d: int,
    e: string,
    f: Vec2,
    fn summary() {
        return this.e + ":" + (this.a + this.b + this.c + this.d + this.f.x + this.f.y)
    }
}

struct Left {
    lval: int,
}

struct Right {
    rval: int,
    fn getR() {
        return this.rval
    }
}

struct Both embed Left, Right {
    extra: int,
    fn getBoth() {
        return this.lval + super.getR() + this.extra
    }
}

// 1. Out-of-order and omitted-field StructInst
let v1 = Vec2 { y: 4, x: 3 }
let vOmit = Vec2 { x: 9 }
print("v1:" + v1.x + "," + v1.y + ":" + v1.magSq() + ":omit=" + vOmit.y)

// 2. Mutations including compound prefix/postfix
v1.x = 5
v1.x++
let _incY = ++v1.y
print("mut:" + v1.x + "," + v1.y)

// 3. Positional constructors: 0 args, 2 args, and array mapping fallback
let vZero = Vec2()
let vPos = Vec2(7, 8)
let vArr = Vec2([{ x: 1, y: 2 }, { x: 3, y: 4 }])
print("ctor:" + vZero.x + ":" + vPos.x + "," + vPos.y + ":" + vArr[1].x + "," + vArr[1].y)

// 4. Typed parameter shape guard fast-path AND dynamic fallback (JSON.parse + null)
fn readVec(p: Vec2): int {
    if (p == null) {
        return -1
    }
    return p.x * 10 + p.y
}
fn mutateVec(p: Vec2, nx: int) {
    p.x = nx
}
mutateVec(vPos, 11)
let parsed = JSON.parse("\{\"x\":2,\"y\":5\}")
print("guard:" + readVec(vPos) + ":" + readVec(parsed) + ":" + readVec(null))

// 5. Typed function return + composition + >4 heap-backed struct fields
fn makeBig(tag: string, n: int): BigRecord {
    return {
        f: { x: n, y: n + 1 },
        e: tag,
        d: 4,
        c: 3,
        b: 2,
        a: 1
    }
}
let big = makeBig("heap_struct_long_tag_value", 10)
big.f.x = 20
big.e = "updated_long_heap_string_for_wb"
print("big:" + big.summary() + ":" + big.a + ":" + big.f.x)

// 6. Multi-embed super + shifted Right offset check
let both = Both { lval: 100, rval: 200, extra: 300 }
fn takeRight(r: Right): int {
    return r.rval
}
print("both:" + both.getBoth() + ":right=" + takeRight(both))

// 7. JSON.stringify + GC stress across StructFields + write barrier
let survivor = BigRecord { a: 1, b: 2, c: 3, d: 4, e: "kept_across_gc_cycle", f: Vec2(5, 6) }
let i = 0
while (i < 1500) {
    let tmp = BigRecord {
        a: i,
        b: i + 1,
        c: i + 2,
        d: i + 3,
        e: "ephemeral_long_string_" + i,
        f: Vec2(i, i + 1)
    }
    tmp.f = Vec2(i + 2, i + 3)
    if (i == 750) {
        gc()
        survivor.e = "wb_assigned_long_string_value"
        survivor.f = Vec2(50, 60)
    }
    i = i + 1
}
gc()
print("gc:" + survivor.summary() + ":" + JSON.stringify(Vec2(12, 34)))
"#;

        std::fs::write(&script_path, script).unwrap();
        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Static struct ops AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute static struct ops binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Static struct ops binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "\
v1:3,4:25:omit=null
mut:6,5
ctor:null:7,8:3,4
guard:118:25:-1
big:updated_long_heap_string_for_wb:41:1:20
both:600:right=200
gc:wb_assigned_long_string_value:120:{\"x\":12,\"y\":34}
";
        assert_eq!(stdout, expected, "Unexpected static struct ops stdout:\n{}", stdout);
    }

    #[test]
    fn test_zero_gc_manual_memory_raw_pointers_e2e() {
        let temp_dir = std::env::temp_dir();
        let pid = std::process::id();
        let script_path = temp_dir.join(format!("test_zero_gc_raw_{}.er", pid));
        let out_path = temp_dir.join(format!("test_zero_gc_raw_bin_{}", pid));

        let script = r#"
struct Stats {
    packets_processed: int,
}

struct Person {
    name: str,
    age: i32,
}

fn processNetworkPacket(buffer_size: int): Stats {
    let mut stats: Stats = Stats { packets_processed: 0 };

    raw {
        let ptr: *i32 = Memory.alloc(buffer_size);
        defer Memory.free(ptr);

        ptr[0] = 0x12345678;
        ptr[1] = 100;

        let magic: i32 = ptr[0];
        let val2: i32 = *(ptr + 1);
        if (magic == 0x12345678 && val2 == 100) {
            stats.packets_processed += 1;
        }
    }

    return stats;
}

let s = processNetworkPacket(64);
print(s.packets_processed);

raw {
    let people: *Person = Memory.alloc(2 * sizeof(Person));
    defer Memory.free(people);

    people.name = "vishnu";
    people.age = 25;
    people[1].name = "arjun";
    people[1].age = 30;

    print(people.name);
    print(people.age);
    print(people[1].name);
    print(people[1].age);
    print(offsetof(Person, age));
    print(sizeof(Person));
    print(alignof(Person));

    let typed_buf: *i32 = Memory.alloc<i32>(4);
    defer Memory.free(typed_buf);
    typed_buf[2] = 777;
    print(typed_buf[2]);

    let opt: ?*i32 = null;
    if (opt == null) {
        print(111);
    }
}

let local_p = Person { name: "stack_ok", age: 9 };
print(local_p.name);
print(local_p.age);

let mut counter: i32 = 10;
raw {
    let cp: *i32 = &counter;
    *cp = 42;
}
print(counter);
"#;

        std::fs::write(&script_path, script).unwrap();
        let stmts = parse_and_resolve_imports(&script_path).unwrap();
        let compiler = Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir_module = lower::lower_program(&function, "zero_gc_raw");
        assert!(
            !eir_requires_gc_stub(&eir_module),
            "Pure manual-memory program must use StubTier::None (no GC stub), E-IR:\n{:#?}",
            eir_module
        );

        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Zero-GC manual memory AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute zero-GC manual memory binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Zero-GC manual memory binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "1\nvishnu\n25\narjun\n30\n16\n24\n8\n777\n111\nstack_ok\n9\n42\n";
        assert_eq!(stdout, expected, "Unexpected zero-GC stdout:\n{}", stdout);
    }

    #[test]
    fn test_zero_gc_allocators_and_containers_e2e() {
        let tmp_dir = std::env::temp_dir();
        let script_path = tmp_dir.join("eronom_zero_gc_allocators_e2e.er");
        let out_path = tmp_dir.join("eronom_zero_gc_allocators_e2e_bin");

        let script = r#"
raw {
    let greeting: RawStr = String.concat("hello ", "vishnu");
    defer greeting.free();
    print(greeting);

    let rbuf: *u8 = Memory.alloc(5);
    defer Memory.free(rbuf);
    rbuf[0] = 65;
    rbuf[1] = 66;
    rbuf[2] = 67;
    rbuf[3] = 68;
    rbuf[4] = 69;
    Memory.move(rbuf + 1, rbuf, 3);
    let sliced: RawStr = String.fromSlice(rbuf[0..4]);
    defer sliced.free();
    print(sliced);

    let mut grew: *i32 = Memory.alloc<i32>(2);
    defer Memory.free(grew);
    grew[0] = 11;
    grew[1] = 22;
    grew = Memory.realloc<i32>(grew, 4);
    grew[2] = 33;
    grew[3] = 44;
    print(grew[0] + grew[1] + grew[2] + grew[3]);

    let mut arena: Arena = Arena.new(64);
    defer arena.destroy();
    let a1: *i64 = arena.alloc<i64>(6);
    a1[0] = 100;
    let a2: *i64 = arena.alloc<i64>(6);
    a2[0] = 200;
    print(a1[0] + a2[0]);
    arena.reset();
    let a3: *i64 = arena.alloc<i64>(2);
    a3[0] = 777;
    print(a3[0]);

    let mut backing: [16]u8 = [];
    let mut fb: FixedBuffer = FixedBuffer.init(backing);
    let f1: ?*i64 = fb.alloc<i64>(1);
    let f2: ?*i64 = fb.alloc<i64>(1);
    let f3: ?*i64 = fb.alloc<i64>(1);
    if (f3 == null) {
        print(888);
    }
    fb.reset();
    let f4: ?*i64 = fb.alloc<i64>(1);
    if (f4 != null) {
        *f4 = 909;
        print(*f4);
    }

    let mut vec: RawVec<i32> = RawVec.withCapacity<i32>(2);
    defer vec.free();
    vec.push(10);
    vec.push(20);
    vec.push(30);
    vec.push(40);
    vec[1] = 25;
    print(vec.len);
    print(vec[0] + vec[1] + vec[2]);
    let popped: i32 = vec.pop();
    print(popped);
}
"#;

        std::fs::write(&script_path, script).unwrap();
        let stmts = parse_and_resolve_imports(&script_path).unwrap();
        let compiler = Compiler::new();
        let function = compiler.compile(&stmts).unwrap();
        let eir_module = lower::lower_program(&function, "zero_gc_allocators");
        assert!(
            !eir_requires_gc_stub(&eir_module),
            "Zero-GC allocators/containers must use StubTier::None (no GC stub), E-IR:\n{:#?}",
            eir_module
        );

        let res = build_cranelift_binary(&script_path, &out_path, None);
        let _ = std::fs::remove_file(&script_path);
        assert!(res.is_ok(), "Zero-GC allocators AOT build failed: {:?}", res.err());

        let actual_bin = if out_path.exists() {
            out_path.clone()
        } else {
            out_path.with_extension("exe")
        };
        let out = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute zero-GC allocators binary");
        let _ = std::fs::remove_file(&out_path);
        let _ = std::fs::remove_file(out_path.with_extension("exe"));
        assert!(
            out.status.success(),
            "Zero-GC allocators binary failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );

        let stdout = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
        let expected = "hello vishnu\nAABC\n110\n300\n777\n888\n909\n4\n65\n40\n";
        assert_eq!(stdout, expected, "Unexpected zero-GC allocators stdout:\n{}", stdout);
    }

    #[test]
    fn test_external_eraot_sidecar_and_safe_static_serving_e2e() {
        use std::io::{Read, Write};
        use std::net::{TcpListener, TcpStream};
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        let port = listener.local_addr().unwrap().port();
        drop(listener);

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root_dir = std::env::temp_dir().join(format!("eronom_ext_eraot_e2e_{}", unique));
        let dist_dir = root_dir.join("dist");
        let other_cwd = root_dir.join("other_cwd");
        std::fs::create_dir_all(dist_dir.join("assets")).unwrap();
        std::fs::create_dir_all(&other_cwd).unwrap();

        std::fs::write(dist_dir.join("assets").join("hello.txt"), "hello from dist asset").unwrap();
        std::fs::write(root_dir.join("secret.txt"), "top-secret-file").unwrap();

        let script_path = root_dir.join("server.er");
        let script = format!(
            r#"
import {{ router }} from "std/http"

let app = router()
app.get("/", (c) => {{
    return c.html("<h1>External Eraot Works</h1>")
}})
app.get("/api/ping", (c) => {{
    return c.json({{ ok: true, mode: "external" }})
}})
app.static("/assets", "assets")
app.listen({port}, () => {{}})
"#
        );
        std::fs::write(&script_path, script).unwrap();

        let stub_bin = dist_dir.join("ermproject");
        let payload_bin = dist_dir.join("app.eraot");
        let build_res = build_cranelift_external_bundle(
            &script_path,
            &payload_bin,
            Some(&stub_bin),
            None,
        );
        assert!(build_res.is_ok(), "External bundle build failed: {:?}", build_res.err());

        let actual_bin = if stub_bin.exists() {
            stub_bin.clone()
        } else {
            stub_bin.with_extension("exe")
        };
        assert!(actual_bin.exists(), "Generic stub executable missing");
        assert!(payload_bin.is_file(), "External app.eraot payload missing");

        // Generic stub must NOT contain an embedded footer payload
        let exe_bytes = std::fs::read(&actual_bin).unwrap();
        assert!(
            eronom_core::aot_payload::AotNativePayload::extract_from_executable_bytes(&exe_bytes)
                .unwrap()
                .is_none(),
            "Generic external executable must not contain an embedded AOT payload footer"
        );

        let mut child = Command::new(&actual_bin)
            .current_dir(&other_cwd)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn external eraot server");

        let send_http = |req_bytes: &[u8]| -> Option<String> {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match TcpStream::connect(("127.0.0.1", port)) {
                    Ok(mut stream) => {
                        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                        stream.write_all(req_bytes).ok()?;
                        let mut buf = String::new();
                        let _ = stream.read_to_string(&mut buf);
                        return Some(buf);
                    }
                    Err(_) if Instant::now() < deadline => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => return None,
                }
            }
        };

        let home_resp = send_http(b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let ping_resp = send_http(b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let asset_resp = send_http(b"GET /assets/hello.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let traversal_resp = send_http(b"GET /assets/../secret.txt HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");

        let _ = child.kill();
        let output = child.wait_with_output().expect("wait child");
        let _ = std::fs::remove_dir_all(&root_dir);

        let srv_stderr = String::from_utf8_lossy(&output.stderr);
        let home_resp = home_resp.expect("GET / response");
        let ping_resp = ping_resp.expect("GET /api/ping response");
        let asset_resp = asset_resp.expect("GET /assets/hello.txt response");
        let traversal_resp = traversal_resp.expect("GET /assets/../secret.txt response");

        assert!(
            home_resp.contains("200") && home_resp.contains("<h1>External Eraot Works</h1>"),
            "Unexpected GET /: {}\nstderr: {}",
            home_resp, srv_stderr
        );
        assert!(
            ping_resp.contains("200") && ping_resp.contains("\"mode\":\"external\""),
            "Unexpected GET /api/ping: {}\nstderr: {}",
            ping_resp, srv_stderr
        );
        assert!(
            asset_resp.contains("200") && asset_resp.contains("hello from dist asset"),
            "Unexpected GET /assets/hello.txt: {}\nstderr: {}",
            asset_resp, srv_stderr
        );
        assert!(
            traversal_resp.contains("404") && !traversal_resp.contains("top-secret-file"),
            "Path traversal must return 404: {}",
            traversal_resp
        );
    }
}
