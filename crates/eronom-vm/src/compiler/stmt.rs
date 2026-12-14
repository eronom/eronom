use super::{Compiler, Local};
use super::types::check_type;
use crate::frontend::{Expr, LiteralValue, Stmt};
use crate::vm::bytecode::{OpCode, RawOpMeta};
use crate::vm::value::Value;

impl Compiler {
    pub(crate) fn compile_stmt(&mut self, stmt: &Stmt) -> Result<(), String> {
        self.next_reg = self.locals.len();
        match stmt {
            Stmt::Expr(expr) => {
                if self.concurrent_scopes.last().is_some() {
                    match expr {
                        Expr::Call(_, _) => {
                            let spawn_expr = Expr::Spawn(Box::new(expr.clone()));
                            self.compile_expr(&spawn_expr, self.next_reg)?;
                        }
                        _ => {
                            self.compile_expr(expr, self.next_reg)?;
                        }
                    }
                } else {
                    self.compile_expr(expr, self.next_reg)?;
                }
            }
            Stmt::Print(expr) => {
                let callee_reg = self.next_reg;
                let name_idx = self
                    .current_chunk()
                    .add_constant(Value::string_from_str("print"));
                self.current_chunk().write_instruction(
                    OpCode::GetGlobal,
                    callee_reg as u8,
                    0,
                    0,
                    name_idx as u32,
                );
                self.compile_print_arg_expr(expr, callee_reg + 1)?;
                self.current_chunk().write_instruction(
                    OpCode::Call,
                    callee_reg as u8,
                    callee_reg as u8,
                    0,
                    1,
                );
            }
            Stmt::VarDecl(name, type_annotation, is_const, expr, loc) => {
                let mut expr = expr.clone();
                let t_name_str = type_annotation.as_ref().map(|t| t.to_string());
                if let Some(ref t_name) = t_name_str {
                    if self.structs.contains_key(t_name) {
                        match &expr {
                            Expr::Array(items) => {
                                if items.is_empty() {
                                    expr = Expr::Call(
                                        Box::new(Expr::Variable(t_name.clone(), loc.clone())),
                                        Vec::new(),
                                    );
                                } else {
                                    let mut new_items = Vec::new();
                                    for item in items {
                                        let call_expr = Expr::Call(
                                            Box::new(Expr::Variable(t_name.clone(), loc.clone())),
                                            vec![item.clone()],
                                        );
                                        new_items.push(call_expr);
                                    }
                                    expr = Expr::Array(new_items);
                                }
                            }
                            _ => {}
                        }
                    }
                    check_type(&expr, t_name, &self.structs, &self.interfaces, &self.type_aliases, &self.locals, &self.global_types, loc)?;
                }
                let effective_ty_str = t_name_str
                    .clone()
                    .or_else(|| self.infer_type_node(&expr).map(|t| t.to_string()));
                if self.scope_depth > 0 {
                    let local_reg = self.locals.len();
                    self.current_binding_name = Some(name.clone());
                    let expected_struct = effective_ty_str
                        .as_deref()
                        .filter(|t| self.structs.contains_key(*t));
                    let needs_addr_slot = self.addr_taken_locals.contains(name)
                        && !effective_ty_str
                            .as_deref()
                            .is_some_and(|t| self.raw_structs.contains(t));
                    let fixed_array_init = match (&type_annotation, &expr) {
                        (Some(crate::frontend::TypeNode::FixedArray(elem_ty, count)), Expr::Array(items)) => {
                            Some((elem_ty.as_ref().clone(), *count, items.clone()))
                        }
                        _ => None,
                    };
                    if let Some((elem_ty, count, items)) = fixed_array_init {
                        self.compile_fixed_array_init(local_reg, &elem_ty, count, &items)?;
                    } else if needs_addr_slot {
                        let val_tmp = std::cmp::max(self.next_reg, local_reg + 1);
                        self.compile_expr_with_expected_struct(&expr, val_tmp, expected_struct)?;
                        let (size, align, kind) =
                            self.addr_taken_scalar_size_align(effective_ty_str.as_deref());
                        self.current_chunk().write_instruction(
                            OpCode::StackAlloc,
                            local_reg as u8,
                            align.min(128) as u8,
                            0,
                            size.max(1) as u32,
                        );
                        let meta_idx = self.current_chunk().raw_ops.len() as u32;
                        self.current_chunk().raw_ops.push(RawOpMeta {
                            elem_size: 0,
                            field_offset: 0,
                            kind,
                            has_index: false,
                        });
                        self.current_chunk().write_instruction(
                            OpCode::RawStore,
                            local_reg as u8,
                            val_tmp as u8,
                            0,
                            meta_idx,
                        );
                        self.addr_taken_slots.insert(local_reg);
                    } else {
                        self.compile_expr_with_expected_struct(&expr, local_reg, expected_struct)?;
                    }
                    self.current_binding_name = None;
                    self.locals.push(Local {
                        name: name.clone(),
                        depth: self.scope_depth,
                        is_const: *is_const,
                        loc: loc.clone(),
                        ty: effective_ty_str.clone(),
                    });
                } else {
                    let temp_reg = self.next_reg;
                    self.current_binding_name = Some(name.clone());
                    let expected_struct = effective_ty_str
                        .as_deref()
                        .filter(|t| self.structs.contains_key(*t));
                    let needs_global_addr_slot = self.addr_taken_globals.contains(name)
                        && !effective_ty_str
                            .as_deref()
                            .is_some_and(|t| self.raw_structs.contains(t))
                        && !matches!(expr, Expr::Function(..));
                    let fixed_array_init = match (&type_annotation, &expr) {
                        (Some(crate::frontend::TypeNode::FixedArray(elem_ty, count)), Expr::Array(items)) => {
                            Some((elem_ty.as_ref().clone(), *count, items.clone()))
                        }
                        _ => None,
                    };
                    if let Some((elem_ty, count, items)) = fixed_array_init {
                        self.compile_fixed_array_init(temp_reg, &elem_ty, count, &items)?;
                    } else if needs_global_addr_slot {
                        let val_tmp = temp_reg + 1;
                        self.compile_expr_with_expected_struct(&expr, val_tmp, expected_struct)?;
                        let (size, align, kind) =
                            self.addr_taken_scalar_size_align(effective_ty_str.as_deref());
                        self.current_chunk().write_instruction(
                            OpCode::StackAlloc,
                            temp_reg as u8,
                            align.min(128) as u8,
                            0,
                            size.max(1) as u32,
                        );
                        let meta_idx = self.current_chunk().raw_ops.len() as u32;
                        self.current_chunk().raw_ops.push(RawOpMeta {
                            elem_size: 0,
                            field_offset: 0,
                            kind,
                            has_index: false,
                        });
                        self.current_chunk().write_instruction(
                            OpCode::RawStore,
                            temp_reg as u8,
                            val_tmp as u8,
                            0,
                            meta_idx,
                        );
                    } else {
                        self.compile_expr_with_expected_struct(&expr, temp_reg, expected_struct)?;
                    }
                    self.current_binding_name = None;
                    let name_idx = self
                        .current_chunk()
                        .add_constant(Value::string_from_str(name.as_str()));
                    self.current_chunk().write_instruction(
                        OpCode::DefineGlobal,
                        temp_reg as u8,
                        0,
                        0,
                        name_idx as u32,
                    );
                    if let Some(ref t_name) = effective_ty_str {
                        self.global_types.insert(name.clone(), t_name.clone());
                    }
                    if let Expr::Function(_, Some(ref ret_ty), _, _, _) = expr {
                        let ret_str = ret_ty.to_string();
                        if ret_str != "void" && ret_str != "null" {
                            self.aot_func_returns.insert(name.clone(), ret_str);
                        }
                    }
                    if *is_const {
                        self.const_globals.borrow_mut().insert(name.clone(), loc.clone());
                    }
                }
            }
            Stmt::Block(stmts) => {
                self.compile_block_stmts(stmts)?;
            }
            Stmt::If(cond, then_b, else_b) => {
                let cond_reg = self.next_reg;
                self.compile_expr(cond, cond_reg)?;
                let then_jump = self.emit_jump(OpCode::JumpIfFalse, cond_reg);
                self.compile_stmt(then_b)?;

                if let Some(else_b) = else_b {
                    let else_jump = self.emit_jump(OpCode::Jump, 0);
                    self.patch_jump(then_jump);
                    self.compile_stmt(else_b)?;
                    self.patch_jump(else_jump);
                } else {
                    self.patch_jump(then_jump);
                }
            }
            Stmt::While(cond, body) => {
                self.compile_while(cond, body)?;
            }
            Stmt::For(var_name, start, end, body) => {
                self.compile_for(var_name, start, end, body)?;
            }
            Stmt::ForIn(var_name, iterable, body) => {
                self.compile_for_in(var_name, iterable, body)?;
            }
            Stmt::Break => {
                let outer_depth = match self.loop_stack.last() {
                    Some(ctx) => ctx.outer_depth,
                    None => return Err("Cannot use 'break' outside of a loop or switch statement".to_string()),
                };
                self.emit_active_defers(outer_depth + 1, false)?;
                let jmp = self.emit_jump(OpCode::Jump, 0);
                self.loop_stack.last_mut().unwrap().break_jumps.push(jmp);
            }
            Stmt::Continue => {
                let target_idx = self.loop_stack.iter().rposition(|c| !c.is_switch);
                if let Some(idx) = target_idx {
                    let body_base_depth = self.loop_stack[idx].body_base_depth;
                    self.emit_active_defers(body_base_depth + 1, false)?;
                    let jmp = self.emit_jump(OpCode::Jump, 0);
                    self.loop_stack[idx].continue_jumps.push(jmp);
                } else {
                    return Err("Cannot use 'continue' outside of a loop".to_string());
                }
            }
            Stmt::Throw(expr) => {
                let reg = self.next_reg;
                self.compile_expr(expr, reg)?;
                let min_depth = self.try_unwind_depth + 1;
                self.locals.push(Local {
                    name: format!("*throw_tmp_{}", reg),
                    depth: self.scope_depth,
                    is_const: false,
                    loc: crate::frontend::SourceLocation::default(),
                    ty: None,
                });
                self.emit_active_defers(min_depth, true)?;
                self.locals.pop();
                self.current_chunk().write_instruction(OpCode::Throw, reg as u8, 0, 0, 0);
            }
            Stmt::Try(try_body, catch_clause, finally_body) => {
                self.compile_try(try_body, catch_clause, finally_body)?;
            }
            Stmt::Switch(target_expr, cases, default_body) => {
                self.compile_switch(target_expr, cases, default_body)?;
            }
            Stmt::Return(expr, loc) => {
                let reg = self.next_reg;
                if let Some(e) = expr {
                    if let Some(ref ret_ty) = self.current_return_type {
                        check_type(e, ret_ty, &self.structs, &self.interfaces, &self.type_aliases, &self.locals, &self.global_types, loc)?;
                    }
                    let expected_struct = self
                        .current_return_type
                        .clone()
                        .filter(|t| self.structs.contains_key(t));
                    self.compile_expr_with_expected_struct(e, reg, expected_struct.as_deref())?;
                } else {
                    if let Some(ref ret_ty) = self.current_return_type {
                        if ret_ty != "void" && ret_ty != "null" {
                            return Err(format!("error: Expected return type \"{}\" but got void/null\n    at {}:{}:{}", ret_ty, loc.file_path, loc.line, loc.col));
                        }
                    }
                    self.current_chunk().write_instruction(OpCode::LoadNull, reg as u8, 0, 0, 0);
                }
                if !self.defer_stack.is_empty() {
                    // Protect evaluated return register from being overwritten by deferred statements
                    self.locals.push(Local {
                        name: format!("*ret_tmp_{}", reg),
                        depth: self.scope_depth,
                        is_const: false,
                        loc: loc.clone(),
                        ty: None,
                    });
                    self.emit_active_defers(0, false)?;
                    self.locals.pop();
                }
                self.current_chunk().write_instruction(OpCode::Return, reg as u8, 0, 0, 0);
            }
            Stmt::Import(_, path) => {
                if path.starts_with("erm/") || path.starts_with("/modules/erm/") {
                    return Err(format!(
                        "Browser client module '{}' cannot be executed directly on the server VM; use it inside an .erm component or compile to JavaScript with `eronom transpile`",
                        path
                    ));
                }
                return Err("Import statement should be resolved before compilation".to_string());
            }
            Stmt::Export(inner) => {
                self.compile_stmt(inner)?;
            }
            Stmt::Struct(name, composed, fields, methods, _) => {
                self.compile_struct_decl(name, composed, fields, methods)?;
            }
            Stmt::Interface(_, _, _, _) => {}
            Stmt::TypeAlias(name, _, ty, _) => {
                self.type_aliases.insert(name.clone(), ty.clone());
            }
            Stmt::Enum(name, variants, loc) => {
                let mut pairs = Vec::new();
                let mut next_auto_val: f64 = 0.0;
                for (v_name, v_val) in variants {
                    let val_expr = match v_val {
                        Some(LiteralValue::Number(n)) => {
                            next_auto_val = n + 1.0;
                            Expr::Literal(LiteralValue::Number(*n))
                        }
                        Some(LiteralValue::String(s)) => {
                            Expr::Literal(LiteralValue::String(s.clone()))
                        }
                        Some(other) => Expr::Literal(other.clone()),
                        None => {
                            let n = next_auto_val;
                            next_auto_val += 1.0;
                            Expr::Literal(LiteralValue::Number(n))
                        }
                    };
                    pairs.push((v_name.clone(), val_expr));
                }
                let obj_expr = Expr::Object(pairs);
                self.compile_stmt(&Stmt::VarDecl(name.clone(), None, true, obj_expr, loc.clone()))?;
            }
            Stmt::Concurrent(body) => {
                self.begin_scope();
                let handles_reg = self.locals.len();
                self.locals.push(Local {
                    name: format!("*concurrent_handles_{}", self.locals.len()),
                    depth: self.scope_depth,
                    is_const: false,
                    loc: crate::frontend::SourceLocation::default(),
                    ty: None,
                });
                self.current_chunk().write_instruction(
                    OpCode::MakeArray,
                    handles_reg as u8,
                    handles_reg as u8,
                    0,
                    0,
                );
                self.concurrent_scopes.push(handles_reg);
                self.compile_stmt(body)?;
                self.concurrent_scopes.pop();

                self.compile_await_handles(handles_reg)?;
                self.end_scope()?;
            }
            Stmt::Sync(body) => {
                self.compile_stmt(body)?;
            }
            Stmt::RawBlock(body, _) => {
                let prev_raw = self.in_raw_block;
                self.in_raw_block = true;
                let res = self.compile_stmt(body);
                self.in_raw_block = prev_raw;
                res?;
            }
            Stmt::Defer(body, _) => {
                self.defer_stack.push(super::DeferEntry {
                    depth: self.scope_depth,
                    kind: super::DeferKind::Always,
                    stmt: body.as_ref().clone(),
                });
            }
            Stmt::ErrDefer(body, _) => {
                self.defer_stack.push(super::DeferEntry {
                    depth: self.scope_depth,
                    kind: super::DeferKind::OnError,
                    stmt: body.as_ref().clone(),
                });
            }
        }
        Ok(())
    }

    fn compile_block_stmts(&mut self, stmts: &[Stmt]) -> Result<(), String> {
        self.begin_scope();
        let block_depth = self.scope_depth;
        let first_errdefer_idx = stmts.iter().position(|s| matches!(s, Stmt::ErrDefer(_, _)));

        if let Some(err_idx) = first_errdefer_idx {
            for s in &stmts[..err_idx] {
                self.compile_stmt(s)?;
            }
            let prev_try_depth = self.try_unwind_depth;
            self.try_unwind_depth = block_depth;
            let try_start = self.current_chunk().code.len();
            for s in &stmts[err_idx..] {
                self.compile_stmt(s)?;
            }
            self.try_unwind_depth = prev_try_depth;
            let try_end = self.current_chunk().code.len();
            self.emit_end_scope_defers(block_depth, false)?;
            let skip_err_jump = self.emit_jump(OpCode::Jump, 0);

            let catch_start = self.current_chunk().code.len();
            self.begin_scope();
            let err_reg = self.locals.len();
            self.locals.push(Local {
                name: format!("*errdefer_err_{}", err_reg),
                depth: self.scope_depth,
                is_const: false,
                loc: crate::frontend::SourceLocation::default(),
                ty: None,
            });
            self.current_chunk().handlers.push(crate::vm::bytecode::ExceptionHandler {
                try_start,
                try_end,
                catch_ip: catch_start,
                err_reg: err_reg as u8,
                finally_ip: Some(catch_start),
            });
            self.emit_end_scope_defers(block_depth, true)?;
            self.current_chunk().write_instruction(OpCode::Throw, err_reg as u8, 0, 0, 0);
            self.end_scope_no_defer();

            self.patch_jump(skip_err_jump);
            self.pop_defers_for_depth(block_depth);
            self.pop_locals_for_depth(block_depth);
        } else {
            for s in stmts {
                self.compile_stmt(s)?;
            }
            self.end_scope()?;
        }
        Ok(())
    }
}
