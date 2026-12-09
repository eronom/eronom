use super::{Compiler, Local};
use super::structs::FlattenedStructInfo;
use crate::frontend::Stmt;
use crate::vm::bytecode::OpCode;
use crate::vm::gc::{gc_allocate, GcData};
use crate::vm::value::Value;

impl Compiler {
    pub(crate) fn compile_struct_decl(
        &mut self,
        name: &str,
        composed: &[String],
        fields: &[(String, String)],
        methods: &[(String, Vec<String>, Stmt)],
    ) -> Result<(), String> {
        let flat = self.structs.get(name).cloned().unwrap_or_else(|| FlattenedStructInfo {
            composed: composed.to_vec(),
            fields: fields.to_vec(),
            methods: methods.to_vec(),
        });
        let name_val = Value::string_from_str(name);
        let name_idx = self.current_chunk().add_constant(name_val);
        
        let mut field_names_vals = crate::vm::gc::gc_vec_with_capacity(flat.fields.len());
        for (field_name, _) in &flat.fields {
            field_names_vals.push(Value::string_from_str(field_name.as_str()));
        }
        let array_ptr = gc_allocate(GcData::Array(field_names_vals));
        let fields_val = Value::array(array_ptr);
        let fields_idx = self.current_chunk().add_constant(fields_val);

        let mut methods_map = crate::vm::gc::get_pooled_map(flat.methods.len());
        for (m_name, m_params, m_body) in &flat.methods {
            let mut method_params = vec!["this".to_string()];
            method_params.extend(m_params.clone());

            let mut compiler = Compiler::new();
            compiler.const_globals = self.const_globals.clone();
            compiler.structs = self.structs.clone();
            compiler.interfaces = self.interfaces.clone();
            compiler.type_aliases = self.type_aliases.clone();
            compiler.global_types = self.global_types.clone();
            compiler.aot_func_returns = self.aot_func_returns.clone();
            compiler.effects = self.effects.clone();
            compiler.raw_structs = self.raw_structs.clone();
            compiler.raw_struct_methods = self.raw_struct_methods.clone();
            compiler.addr_taken_globals = self.addr_taken_globals.clone();
            compiler.addr_taken_locals = super::raw_mem::collect_addr_taken_stmt_set(m_body);
            compiler.current_struct = Some(name.to_string());
            compiler.function.arity = method_params.len();
            compiler.function.is_async = false;
            compiler.function.param_types = std::iter::once(Some(name.to_string()))
                .chain(m_params.iter().map(|_| None))
                .collect();

            let m_key = format!("{}.{}", name, m_name);
            let rung = self.effects.borrow().methods.get(&m_key).copied().unwrap_or_else(|| {
                crate::frontend::infer_stmt_effect(m_body, &self.effects.borrow())
            });
            compiler.function.is_pure = rung == crate::frontend::EffectRung::Pure;
            compiler.function.can_suspend = rung == crate::frontend::EffectRung::Suspends;

            compiler.next_reg = method_params.len();
            compiler.begin_scope();
            for (idx, param) in method_params.iter().enumerate() {
                compiler.locals.push(Local {
                    name: param.clone(),
                    depth: compiler.scope_depth,
                    is_const: false,
                    loc: crate::frontend::SourceLocation::default(),
                    ty: if idx == 0 { Some(name.to_string()) } else { None },
                });
            }
            compiler.compile_stmt(m_body)?;
            compiler.end_scope()?;
            compiler.current_chunk().write_instruction(OpCode::LoadNull, 0, 0, 0, 0);
            compiler.current_chunk().write_instruction(OpCode::Return, 0, 0, 0, 0);

            let func = compiler.function;
            if self.raw_structs.contains(name) {
                self.raw_struct_methods
                    .borrow_mut()
                    .insert((name.to_string(), m_name.clone()), func);
                continue;
            }
            let func_ptr = gc_allocate(GcData::Function(Box::new(func)));
            let func_val = Value::function(func_ptr);

            methods_map.insert(crate::vm::value::MapKey(Value::string_from_str(m_name.as_str())), func_val);
        }
        if self.raw_structs.contains(name) {
            return Ok(());
        }
        let methods_ptr = gc_allocate(GcData::Object(methods_map));
        let methods_val = Value::object(methods_ptr);
        let methods_idx = self.current_chunk().add_constant(methods_val);

        self.current_chunk().write_instruction(
            OpCode::DefineStruct,
            fields_idx as u8,
            methods_idx as u8,
            0,
            name_idx as u32,
        );
        Ok(())
    }
}
