use super::{Compiler, Local};
use super::types::check_type;
use crate::frontend::{Expr, LiteralValue, TokenType};
use crate::vm::bytecode::{OpCode, RawOpMeta, RawScalarKind};
use crate::vm::gc::{gc_allocate, GcData};
use crate::vm::value::Value;

impl Compiler {
    pub(crate) fn infer_struct_type_for_aot(&self, expr: &Expr) -> Option<String> {
        match expr {
            Expr::StructInst(struct_name, _, _) if self.structs.contains_key(struct_name) => {
                Some(struct_name.clone())
            }
            Expr::Variable(name, _) => {
                if let Some(local) = self.locals.iter().rev().find(|l| &l.name == name) {
                    return local.ty.clone().filter(|t| self.structs.contains_key(t));
                }
                if let Some((_, _, _, ty_opt)) =
                    self.upvalue_names.iter().find(|(u_name, _, _, _)| u_name == name)
                {
                    if let Some(t) = ty_opt {
                        if self.structs.contains_key(t) {
                            return Some(t.clone());
                        }
                    }
                }
                if let Some(ty) = self.global_types.get(name) {
                    if self.structs.contains_key(ty) {
                        return Some(ty.clone());
                    }
                }
                None
            }
            Expr::TypeCast(_, ty_node, _) => {
                let t = ty_node.to_string();
                self.structs.contains_key(&t).then_some(t)
            }
            Expr::Call(callee, _) => {
                if let Expr::Variable(name, _) = &**callee {
                    if self.structs.contains_key(name) {
                        return Some(name.clone());
                    }
                    if let Some(ret) = self.aot_func_returns.get(name) {
                        return Some(ret.clone());
                    }
                    if let Some(ty) = self.global_types.get(name) {
                        if let Some(ret) = ty.strip_prefix("function:") {
                            if self.structs.contains_key(ret) {
                                return Some(ret.to_string());
                            }
                        }
                    }
                }
                None
            }
            Expr::Get(inner, field) => {
                let parent_struct = self.infer_struct_type_for_aot(inner)?;
                let info = self.structs.get(&parent_struct)?;
                let (_, field_ty) = info.fields.iter().find(|(f_name, _)| f_name == field)?;
                self.structs
                    .contains_key(field_ty)
                    .then(|| field_ty.clone())
            }
            Expr::Assign(_, rhs, _) | Expr::New(rhs) => self.infer_struct_type_for_aot(rhs),
            _ => None,
        }
    }

    pub(crate) fn record_struct_reg_hint(&mut self, obj_expr: &Expr, inst_pc: usize) {
        if let Some(struct_name) = self.infer_struct_type_for_aot(obj_expr) {
            self.current_chunk()
                .struct_reg_hints
                .insert(inst_pc, struct_name);
        }
    }

    pub(crate) fn compile_expr_with_expected_struct(
        &mut self,
        expr: &Expr,
        dest: usize,
        expected_struct: Option<&str>,
    ) -> Result<(), String> {
        if let (Some(struct_name), Expr::Object(pairs)) = (expected_struct, expr) {
            if self.raw_structs.contains(struct_name) {
                return self.compile_unmanaged_struct_init(struct_name, pairs, dest);
            }
            if self.structs.contains_key(struct_name) {
                let start_reg = std::cmp::max(self.next_reg, dest);
                for (i, (key, val)) in pairs.iter().enumerate() {
                    let k_idx = self
                        .current_chunk()
                        .add_constant(Value::string_from_str(key.as_str()));
                    self.current_chunk().write_instruction(
                        OpCode::LoadConst,
                        (start_reg + i * 2) as u8,
                        0,
                        0,
                        k_idx as u32,
                    );
                    self.compile_expr(val, start_reg + i * 2 + 1)?;
                }
                self.current_chunk().write_instruction(
                    OpCode::MakeObject,
                    dest as u8,
                    start_reg as u8,
                    0,
                    pairs.len() as u32,
                );
                let pc = self.current_chunk().code.len() - 1;
                self.current_chunk()
                    .struct_inst_hints
                    .insert(pc, struct_name.to_string());
                return Ok(());
            }
        }
        self.compile_expr(expr, dest)
    }

    pub(crate) fn compile_expr(&mut self, expr: &Expr, dest: usize) -> Result<(), String> {
        match expr {
            Expr::Literal(val) => {
                match val {
                    LiteralValue::Null => {
                        self.current_chunk().write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                    }
                    LiteralValue::Boolean(b) => {
                        self.current_chunk().write_instruction(
                            OpCode::LoadBool,
                            dest as u8,
                            *b as u8,
                            0,
                            0,
                        );
                    }
                    LiteralValue::Number(n) => {
                        let idx = self.current_chunk().add_constant(Value::number(*n));
                        self.current_chunk().write_instruction(
                            OpCode::LoadConst,
                            dest as u8,
                            0,
                            0,
                            idx as u32,
                        );
                    }
                    LiteralValue::String(s) => {
                        let idx = self
                            .current_chunk()
                            .add_constant(Value::string_from_str(s.as_str()));
                        self.current_chunk().write_instruction(
                            OpCode::LoadConst,
                            dest as u8,
                            0,
                            0,
                            idx as u32,
                        );
                    }
                }
            }
            Expr::Variable(name, _) => {
                if let Some(idx) = self.resolve_local(name) {
                    if self.addr_taken_slots.contains(&idx) {
                        let kind = self.addr_taken_scalar_kind(idx).unwrap_or(RawScalarKind::I64);
                        let meta_idx = self.current_chunk().raw_ops.len() as u32;
                        self.current_chunk().raw_ops.push(RawOpMeta {
                            elem_size: 0,
                            field_offset: 0,
                            kind,
                            has_index: false,
                        });
                        self.current_chunk().write_instruction(
                            OpCode::RawLoad,
                            dest as u8,
                            idx as u8,
                            0,
                            meta_idx,
                        );
                    } else if dest != idx {
                        self.current_chunk().write_instruction(
                            OpCode::Move,
                            dest as u8,
                            idx as u8,
                            0,
                            0,
                        );
                    }
                } else if let Some(upval_idx) = self.resolve_upvalue(name) {
                    self.current_chunk().write_instruction(
                        OpCode::GetUpvalue,
                        dest as u8,
                        0,
                        0,
                        upval_idx as u32,
                    );
                } else {
                    let idx = self
                        .current_chunk()
                        .add_constant(Value::string_from_str(name.as_str()));
                    if self.addr_taken_globals.contains(name)
                        && !self
                            .global_types
                            .get(name)
                            .is_some_and(|t| self.raw_structs.contains(t) || t.starts_with("function:"))
                    {
                        let ptr_reg = std::cmp::max(self.next_reg, dest + 1);
                        self.current_chunk().write_instruction(
                            OpCode::GetGlobal,
                            ptr_reg as u8,
                            0,
                            0,
                            idx as u32,
                        );
                        let kind = self.addr_taken_global_kind(name);
                        let meta_idx = self.current_chunk().raw_ops.len() as u32;
                        self.current_chunk().raw_ops.push(RawOpMeta {
                            elem_size: 0,
                            field_offset: 0,
                            kind,
                            has_index: false,
                        });
                        self.current_chunk().write_instruction(
                            OpCode::RawLoad,
                            dest as u8,
                            ptr_reg as u8,
                            0,
                            meta_idx,
                        );
                    } else {
                        self.current_chunk().write_instruction(
                            OpCode::GetGlobal,
                            dest as u8,
                            0,
                            0,
                            idx as u32,
                        );
                    }
                }
            }
            Expr::Assign(name, val, assign_loc) => {
                if let Some(idx) = self.resolve_local(name) {
                    if self.locals[idx].is_const {
                        return Err(self.format_const_assign_error(name, assign_loc, &self.locals[idx].loc));
                    }
                    let expected_ty = self.locals[idx].ty.clone();
                    if let Some(ref ty) = expected_ty {
                        check_type(val, ty, &self.structs, &self.interfaces, &self.type_aliases, &self.locals, &self.global_types, assign_loc)?;
                    }
                    let expected_struct = expected_ty
                        .as_deref()
                        .filter(|t| self.structs.contains_key(*t));
                    if self.addr_taken_slots.contains(&idx) {
                        let val_tmp = std::cmp::max(self.next_reg, dest + 1);
                        self.compile_expr_with_expected_struct(val, val_tmp, expected_struct)?;
                        let kind = self.addr_taken_scalar_kind(idx).unwrap_or(RawScalarKind::I64);
                        let meta_idx = self.current_chunk().raw_ops.len() as u32;
                        self.current_chunk().raw_ops.push(RawOpMeta {
                            elem_size: 0,
                            field_offset: 0,
                            kind,
                            has_index: false,
                        });
                        self.current_chunk().write_instruction(
                            OpCode::RawStore,
                            idx as u8,
                            val_tmp as u8,
                            0,
                            meta_idx,
                        );
                        if dest != val_tmp {
                            self.current_chunk().write_instruction(
                                OpCode::Move,
                                dest as u8,
                                val_tmp as u8,
                                0,
                                0,
                            );
                        }
                    } else {
                        self.compile_expr_with_expected_struct(val, dest, expected_struct)?;
                        if dest != idx {
                            self.current_chunk().write_instruction(
                                OpCode::Move,
                                idx as u8,
                                dest as u8,
                                0,
                                0,
                            );
                        }
                    }
                } else if let Some(upval_idx) = self.resolve_upvalue(name) {
                    let (_, is_const, ref decl_loc, ref ty_opt) = self.upvalue_names[upval_idx];
                    if is_const {
                        return Err(self.format_const_assign_error(name, assign_loc, decl_loc));
                    }
                    let expected_ty = ty_opt.clone();
                    if let Some(ref ty) = expected_ty {
                        check_type(val, ty, &self.structs, &self.interfaces, &self.type_aliases, &self.locals, &self.global_types, assign_loc)?;
                    }
                    let temp = std::cmp::max(self.next_reg, dest);
                    let expected_struct = expected_ty
                        .as_deref()
                        .filter(|t| self.structs.contains_key(*t));
                    self.compile_expr_with_expected_struct(val, temp, expected_struct)?;
                    self.current_chunk().write_instruction(
                        OpCode::SetUpvalue,
                        temp as u8,
                        0,
                        0,
                        upval_idx as u32,
                    );
                    if dest != temp {
                        self.current_chunk().write_instruction(
                            OpCode::Move,
                            dest as u8,
                            temp as u8,
                            0,
                            0,
                        );
                    }
                } else {
                    if let Some(decl_loc) = self.const_globals.borrow().get(name).cloned() {
                        return Err(self.format_const_assign_error(name, assign_loc, &decl_loc));
                    }
                    let expected_ty = self.global_types.get(name).cloned();
                    if let Some(ref ty) = expected_ty {
                        check_type(val, ty, &self.structs, &self.interfaces, &self.type_aliases, &self.locals, &self.global_types, assign_loc)?;
                    }
                    let expected_struct = expected_ty
                        .as_deref()
                        .filter(|t| self.structs.contains_key(*t));
                    let idx = self
                        .current_chunk()
                        .add_constant(Value::string_from_str(name.as_str()));
                    if self.addr_taken_globals.contains(name)
                        && !expected_struct.is_some()
                    {
                        let ptr_reg = std::cmp::max(self.next_reg, dest + 1);
                        let val_tmp = ptr_reg + 1;
                        self.compile_expr_with_expected_struct(val, val_tmp, expected_struct)?;
                        self.current_chunk().write_instruction(
                            OpCode::GetGlobal,
                            ptr_reg as u8,
                            0,
                            0,
                            idx as u32,
                        );
                        let kind = self.addr_taken_global_kind(name);
                        let meta_idx = self.current_chunk().raw_ops.len() as u32;
                        self.current_chunk().raw_ops.push(RawOpMeta {
                            elem_size: 0,
                            field_offset: 0,
                            kind,
                            has_index: false,
                        });
                        self.current_chunk().write_instruction(
                            OpCode::RawStore,
                            ptr_reg as u8,
                            val_tmp as u8,
                            0,
                            meta_idx,
                        );
                        if dest != val_tmp {
                            self.current_chunk().write_instruction(
                                OpCode::Move,
                                dest as u8,
                                val_tmp as u8,
                                0,
                                0,
                            );
                        }
                    } else {
                        self.compile_expr_with_expected_struct(val, dest, expected_struct)?;
                        self.current_chunk().write_instruction(
                            OpCode::SetGlobal,
                            dest as u8,
                            0,
                            0,
                            idx as u32,
                        );
                    }
                }
            }
            Expr::Unary(op, inner) => {
                self.compile_expr(inner, dest)?;
                match op {
                    TokenType::Bang => {
                        self.current_chunk().write_instruction(
                            OpCode::Not,
                            dest as u8,
                            dest as u8,
                            0,
                            0,
                        );
                    }
                    TokenType::Minus => {
                        self.current_chunk().write_instruction(
                            OpCode::Negate,
                            dest as u8,
                            dest as u8,
                            0,
                            0,
                        );
                    }
                    TokenType::Tilde => {
                        self.current_chunk().write_instruction(
                            OpCode::BitNot,
                            dest as u8,
                            dest as u8,
                            0,
                            0,
                        );
                    }
                    TokenType::Typeof => {
                        self.current_chunk().write_instruction(
                            OpCode::TypeOf,
                            dest as u8,
                            dest as u8,
                            0,
                            0,
                        );
                    }
                    _ => return Err(format!("Unsupported unary operator: {:?}", op)),
                }
            }
            Expr::Prefix(op, inner) => {
                self.compile_prefix(op, inner, dest)?;
            }
            Expr::Postfix(op, inner) => {
                self.compile_postfix(op, inner, dest)?;
            }
            Expr::Ternary(cond, then_b, else_b) => {
                self.compile_expr(cond, dest)?;
                let else_jump = self.emit_jump(OpCode::JumpIfFalse, dest);
                self.compile_expr(then_b, dest)?;
                let end_jump = self.emit_jump(OpCode::Jump, 0);
                self.patch_jump(else_jump);
                self.compile_expr(else_b, dest)?;
                self.patch_jump(end_jump);
            }
            Expr::Binary(left, op, right) => {
                if self.compile_raw_ptr_arith(left, op, right, dest)? {
                    return Ok(());
                }
                self.compile_expr(left, dest)?;
                let temp = std::cmp::max(self.next_reg, dest + 1);
                self.compile_expr(right, temp)?;
                match op {
                    TokenType::Plus => {
                        self.current_chunk().write_instruction(OpCode::Add, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::Minus => {
                        self.current_chunk().write_instruction(OpCode::Sub, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::Star => {
                        self.current_chunk().write_instruction(OpCode::Mul, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::Slash => {
                        self.current_chunk().write_instruction(OpCode::Div, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::Percent => {
                        self.current_chunk().write_instruction(OpCode::Mod, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::Ampersand => {
                        self.current_chunk().write_instruction(OpCode::BitAnd, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::Pipe => {
                        self.current_chunk().write_instruction(OpCode::BitOr, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::Caret => {
                        self.current_chunk().write_instruction(OpCode::BitXor, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::LessLess => {
                        self.current_chunk().write_instruction(OpCode::ShiftLeft, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::GreaterGreater => {
                        self.current_chunk().write_instruction(OpCode::ShiftRight, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::EqualEqual => {
                        self.current_chunk().write_instruction(OpCode::Equal, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::BangEqual => {
                        self.current_chunk().write_instruction(OpCode::Equal, dest as u8, dest as u8, temp as u8, 0);
                        self.current_chunk().write_instruction(OpCode::Not, dest as u8, dest as u8, 0, 0);
                    }
                    TokenType::Greater => {
                        self.current_chunk().write_instruction(OpCode::Greater, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::GreaterEqual => {
                        self.current_chunk().write_instruction(OpCode::Less, dest as u8, dest as u8, temp as u8, 0);
                        self.current_chunk().write_instruction(OpCode::Not, dest as u8, dest as u8, 0, 0);
                    }
                    TokenType::Less => {
                        self.current_chunk().write_instruction(OpCode::Less, dest as u8, dest as u8, temp as u8, 0);
                    }
                    TokenType::LessEqual => {
                        self.current_chunk().write_instruction(OpCode::Greater, dest as u8, dest as u8, temp as u8, 0);
                        self.current_chunk().write_instruction(OpCode::Not, dest as u8, dest as u8, 0, 0);
                    }
                    _ => return Err(format!("Invalid binary operator: {:?}", op)),
                }
            }
            Expr::Logical(left, op, right) => {
                if op == &TokenType::Or {
                    self.compile_expr(left, dest)?;
                    let jump_to_right = self.emit_jump(OpCode::JumpIfFalse, dest);
                    let jump_to_end = self.emit_jump(OpCode::Jump, 0);
                    self.patch_jump(jump_to_right);
                    self.compile_expr(right, dest)?;
                    self.patch_jump(jump_to_end);
                } else if op == &TokenType::And {
                    self.compile_expr(left, dest)?;
                    let jump_to_end = self.emit_jump(OpCode::JumpIfFalse, dest);
                    self.compile_expr(right, dest)?;
                    self.patch_jump(jump_to_end);
                }
            }
            Expr::Call(callee, args) => {
                self.compile_call(callee, &[], args, dest)?;
            }
            Expr::GenericCall(callee, type_args, args) => {
                self.compile_call(callee, type_args, args, dest)?;
            }
            Expr::Get(obj, name) => {
                if self.compile_raw_get(expr, dest)? {
                    return Ok(());
                }
                self.compile_expr(obj, dest)?;
                let name_idx = self
                    .current_chunk()
                    .add_constant(Value::string_from_str(name.as_str()));
                self.current_chunk().write_instruction(
                    OpCode::GetProperty,
                    dest as u8,
                    dest as u8,
                    0,
                    name_idx as u32,
                );
                let pc = self.current_chunk().code.len() - 1;
                self.record_struct_reg_hint(obj, pc);
            }
            Expr::Set(obj, name, val) => {
                if self.compile_raw_field_set(obj, name, val, dest)? {
                    return Ok(());
                }
                self.compile_expr(obj, dest)?;
                let temp = std::cmp::max(self.next_reg, dest + 1);
                let expected_field_struct = self
                    .infer_struct_type_for_aot(obj)
                    .and_then(|s_name| self.structs.get(&s_name))
                    .and_then(|info| info.fields.iter().find(|(f, _)| f == name))
                    .and_then(|(_, f_ty)| self.structs.contains_key(f_ty).then(|| f_ty.clone()));
                self.compile_expr_with_expected_struct(val, temp, expected_field_struct.as_deref())?;
                let name_idx = self
                    .current_chunk()
                    .add_constant(Value::string_from_str(name.as_str()));
                self.current_chunk().write_instruction(
                    OpCode::SetProperty,
                    dest as u8,
                    temp as u8,
                    0,
                    name_idx as u32,
                );
                let pc = self.current_chunk().code.len() - 1;
                self.record_struct_reg_hint(obj, pc);
                if dest != temp {
                    self.current_chunk().write_instruction(
                        OpCode::Move,
                        dest as u8,
                        temp as u8,
                        0,
                        0,
                    );
                }
            }
            Expr::Array(items) => {
                let start_reg = std::cmp::max(self.next_reg, dest);
                for (i, item) in items.iter().enumerate() {
                    self.compile_expr(item, start_reg + i)?;
                }
                self.current_chunk().write_instruction(
                    OpCode::MakeArray,
                    dest as u8,
                    start_reg as u8,
                    0,
                    items.len() as u32,
                );
            }
            Expr::Object(pairs) => {
                let start_reg = std::cmp::max(self.next_reg, dest);
                for (i, (key, val)) in pairs.iter().enumerate() {
                    let k_idx = self
                        .current_chunk()
                        .add_constant(Value::string_from_str(key.as_str()));
                    self.current_chunk().write_instruction(
                        OpCode::LoadConst,
                        (start_reg + i * 2) as u8,
                        0,
                        0,
                        k_idx as u32,
                    );
                    self.compile_expr(val, start_reg + i * 2 + 1)?;
                }
                self.current_chunk().write_instruction(
                    OpCode::MakeObject,
                    dest as u8,
                    start_reg as u8,
                    0,
                    pairs.len() as u32,
                );
            }
            Expr::StructInst(struct_name, pairs, _) => {
                if self.raw_structs.contains(struct_name) {
                    return self.compile_unmanaged_struct_init(struct_name, pairs, dest);
                }
                let start_reg = std::cmp::max(self.next_reg, dest);
                let field_types: std::collections::HashMap<String, String> = self
                    .structs
                    .get(struct_name)
                    .map(|info| {
                        info.fields
                            .iter()
                            .filter(|(_, ty)| self.structs.contains_key(ty))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                for (i, (key, val)) in pairs.iter().enumerate() {
                    let k_idx = self
                        .current_chunk()
                        .add_constant(Value::string_from_str(key.as_str()));
                    self.current_chunk().write_instruction(
                        OpCode::LoadConst,
                        (start_reg + i * 2) as u8,
                        0,
                        0,
                        k_idx as u32,
                    );
                    let expected_field_struct = field_types.get(key).map(|s| s.as_str());
                    self.compile_expr_with_expected_struct(
                        val,
                        start_reg + i * 2 + 1,
                        expected_field_struct,
                    )?;
                }
                self.current_chunk().write_instruction(
                    OpCode::MakeObject,
                    dest as u8,
                    start_reg as u8,
                    0,
                    pairs.len() as u32,
                );
                if self.structs.contains_key(struct_name) {
                    let pc = self.current_chunk().code.len() - 1;
                    self.current_chunk()
                        .struct_inst_hints
                        .insert(pc, struct_name.clone());
                }
            }
            Expr::Function(params, return_type, body, is_async, is_sync) => {
                let mut compiler = Compiler::new();
                compiler.parent = Some(self as *mut Compiler);
                compiler.const_globals = self.const_globals.clone();
                compiler.structs = self.structs.clone();
                compiler.interfaces = self.interfaces.clone();
                compiler.type_aliases = self.type_aliases.clone();
                compiler.global_types = self.global_types.clone();
                compiler.aot_func_returns = self.aot_func_returns.clone();
                compiler.current_struct = self.current_struct.clone();
                compiler.current_return_type = return_type.as_ref().map(|t| t.to_string());
                compiler.effects = self.effects.clone();
                compiler.raw_structs = self.raw_structs.clone();
                compiler.raw_struct_methods = self.raw_struct_methods.clone();
                compiler.addr_taken_globals = self.addr_taken_globals.clone();
                compiler.addr_taken_locals = super::raw_mem::collect_addr_taken_stmt_set(body);
                if let Some(ret_s) = compiler.current_return_type.clone() {
                    if compiler.raw_structs.contains(&ret_s) {
                        compiler.current_chunk().return_struct = Some(ret_s.clone());
                        compiler.current_chunk().return_struct_size =
                            compiler.struct_byte_layout(&ret_s).map(|l| l.size_bytes).unwrap_or(0);
                    }
                }
                compiler.function.arity = params.len();
                compiler.function.is_async = *is_async;
                compiler.function.name = self.current_binding_name.clone();
                compiler.function.param_types = params
                    .iter()
                    .map(|p| p.ty.as_ref().map(|t| t.to_string()))
                    .collect();
                compiler.function.return_type = compiler.current_return_type.clone();

                let rung = crate::frontend::infer_stmt_effect(body, &self.effects.borrow());
                compiler.function.is_pure = *is_sync || (rung == crate::frontend::EffectRung::Pure);
                compiler.function.can_suspend = !*is_sync && (*is_async || (rung == crate::frontend::EffectRung::Suspends));

                compiler.next_reg = params.len();
                compiler.begin_scope();
                for (p_idx, param) in params.iter().enumerate() {
                    let p_ty = param.ty.as_ref().map(|t| t.to_string());
                    let is_scalar_addr_taken = compiler.addr_taken_locals.contains(&param.name)
                        && !p_ty.as_deref().is_some_and(|t| compiler.raw_structs.contains(t));
                    compiler.locals.push(Local {
                        name: param.name.clone(),
                        depth: compiler.scope_depth,
                        is_const: false,
                        loc: crate::frontend::SourceLocation::default(),
                        ty: p_ty.clone(),
                    });
                    if is_scalar_addr_taken {
                        let tmp_reg = params.len();
                        let (size, align, kind) =
                            compiler.addr_taken_scalar_size_align(p_ty.as_deref());
                        compiler.current_chunk().write_instruction(
                            OpCode::Move,
                            tmp_reg as u8,
                            p_idx as u8,
                            0,
                            0,
                        );
                        compiler.current_chunk().write_instruction(
                            OpCode::StackAlloc,
                            p_idx as u8,
                            align.min(128) as u8,
                            0,
                            size.max(1) as u32,
                        );
                        let meta_idx = compiler.current_chunk().raw_ops.len() as u32;
                        compiler.current_chunk().raw_ops.push(RawOpMeta {
                            elem_size: 0,
                            field_offset: 0,
                            kind,
                            has_index: false,
                        });
                        compiler.current_chunk().write_instruction(
                            OpCode::RawStore,
                            p_idx as u8,
                            tmp_reg as u8,
                            0,
                            meta_idx,
                        );
                        compiler.addr_taken_slots.insert(p_idx);
                    }
                }
                compiler.compile_stmt(body)?;
                compiler.end_scope()?;
                compiler.current_chunk().write_instruction(OpCode::LoadNull, 0, 0, 0, 0);
                compiler.current_chunk().write_instruction(OpCode::Return, 0, 0, 0, 0);

                let mut func = compiler.function;
                func.upvalues = compiler.upvalues;
                let func_ptr = gc_allocate(GcData::Function(Box::new(func)));
                let idx = self
                    .current_chunk()
                    .add_constant(Value::function(func_ptr));
                self.current_chunk().write_instruction(
                    OpCode::Closure,
                    dest as u8,
                    0,
                    0,
                    idx as u32,
                );
            }
            Expr::GetIndex(obj, index) => {
                if self.compile_raw_get(expr, dest)? {
                    return Ok(());
                }
                self.compile_expr(obj, dest)?;
                let temp = std::cmp::max(self.next_reg, dest + 1);
                self.compile_expr(index, temp)?;
                self.current_chunk().write_instruction(
                    OpCode::GetIndex,
                    dest as u8,
                    dest as u8,
                    temp as u8,
                    0,
                );
            }
            Expr::SetIndex(obj, index, val) => {
                if self.compile_raw_index_set(obj, index, val, dest)? {
                    return Ok(());
                }
                self.compile_expr(obj, dest)?;
                let temp1 = std::cmp::max(self.next_reg, dest + 1);
                self.compile_expr(index, temp1)?;
                let temp2 = std::cmp::max(self.next_reg, temp1 + 1);
                self.compile_expr(val, temp2)?;
                self.current_chunk().write_instruction(
                    OpCode::SetIndex,
                    dest as u8,
                    temp1 as u8,
                    temp2 as u8,
                    0,
                );
                if dest != temp2 {
                    self.current_chunk().write_instruction(
                        OpCode::Move,
                        dest as u8,
                        temp2 as u8,
                        0,
                        0,
                    );
                }
            }
            Expr::Spawn(inner) => {
                let (callee, args) = match &**inner {
                    Expr::Call(callee, args) => (callee.as_ref().clone(), args.clone()),
                    _ => return Err("spawn expects a function call expression".to_string()),
                };

                let spawn_call = Expr::Call(
                    Box::new(Expr::Variable("spawnTask".to_string(), crate::frontend::SourceLocation::default())),
                    vec![callee, Expr::Array(args)],
                );

                self.compile_expr(&spawn_call, dest)?;

                if let Some(&handles_reg) = self.concurrent_scopes.last() {
                    let push_fn_reg = std::cmp::max(self.next_reg, dest + 1);
                    let push_name_idx = self
                        .current_chunk()
                        .add_constant(Value::string_from_str("arrayPush"));
                    self.current_chunk().write_instruction(
                        OpCode::GetGlobal,
                        push_fn_reg as u8,
                        0,
                        0,
                        push_name_idx as u32,
                    );
                    self.current_chunk().write_instruction(
                        OpCode::Move,
                        (push_fn_reg + 1) as u8,
                        handles_reg as u8,
                        0,
                        0,
                    );
                    self.current_chunk().write_instruction(
                        OpCode::Move,
                        (push_fn_reg + 2) as u8,
                        dest as u8,
                        0,
                        0,
                    );
                    self.current_chunk().write_instruction(
                        OpCode::Call,
                        push_fn_reg as u8,
                        push_fn_reg as u8,
                        0,
                        2,
                    );
                }
            }
            Expr::TypeCast(inner, _, _) => {
                self.compile_expr(inner, dest)?;
            }
            Expr::Await(inner) => {
                self.compile_expr(inner, dest)?;
                self.current_chunk().write_instruction(
                    OpCode::Await,
                    dest as u8,
                    0,
                    0,
                    0,
                );
            }
            Expr::New(inner) => {
                self.compile_expr(inner, dest)?;
            }
            Expr::Slice(target, start, end) => {
                if !self.compile_raw_slice(target, start.as_deref(), end.as_deref(), dest)? {
                    self.compile_expr(target, dest)?;
                }
            }
            Expr::Deref(target, _) => {
                if !self.compile_raw_get(expr, dest)? {
                    self.compile_expr(target, dest)?;
                }
            }
            Expr::AddrOf(target, _) => {
                if !self.compile_raw_addr_of(target, dest)? {
                    self.compile_expr(target, dest)?;
                }
            }
            Expr::SetDeref(ptr_expr, val, _) => {
                if !self.compile_raw_deref_set(ptr_expr, val, dest)? {
                    self.compile_expr(ptr_expr, dest)?;
                    self.compile_expr(val, dest)?;
                }
            }
            Expr::SizeOf(_, _) | Expr::AlignOf(_, _) | Expr::OffsetOf(_, _, _) => {
                self.compile_compiletime_layout(expr, dest)?;
            }
        }
        Ok(())
    }
}
