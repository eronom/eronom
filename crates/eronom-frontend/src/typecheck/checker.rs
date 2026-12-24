use std::collections::HashSet;
use crate::frontend::ast::{
    Expr, LiteralValue, PrimitiveType, PropertySignature, SourceLocation, Stmt, TypeNode,
};
use crate::frontend::layout::{compute_struct_layout, compute_type_layout};
use crate::frontend::token::TokenType;
use super::assignability::is_assignable;
use super::env::TypeEnv;
use super::TypeError;

pub struct TypeChecker {
    pub env: TypeEnv,
    pub errors: Vec<TypeError>,
    pub raw_depth: usize,
}

impl Default for TypeChecker {
    fn default() -> Self {
        Self::new()
    }
}

impl TypeChecker {
    pub fn new() -> Self {
        Self {
            env: TypeEnv::new(),
            errors: Vec::new(),
            raw_depth: 0,
        }
    }

    pub fn check_program(&mut self, stmts: &[Stmt]) {
        // Pass 1: Hoist type aliases, structs, interfaces, and enums
        for stmt in stmts {
            match stmt {
                Stmt::TypeAlias(name, params, ty, _) => {
                    self.env.define_type_alias(name.clone(), params.clone(), ty.clone());
                }
                Stmt::Struct(name, composed, fields, methods, _) => {
                    let parsed_fields = fields
                        .iter()
                        .map(|(n, t_str)| (n.clone(), TypeNode::from_type_str(t_str)))
                        .collect();
                    self.env.define_struct_with_composed(name.clone(), composed.clone(), parsed_fields);
                    for (m_name, m_params, _) in methods {
                        let fn_ty = TypeNode::Function {
                            params: vec![TypeNode::Primitive(PrimitiveType::Any); m_params.len()],
                            return_type: Box::new(TypeNode::Primitive(PrimitiveType::Any)),
                        };
                        self.env.define_struct_method(name, m_name.clone(), fn_ty);
                    }
                }
                Stmt::Interface(name, fields, _, _) => {
                    let parsed_fields = fields
                        .iter()
                        .map(|(n, t_str)| (n.clone(), TypeNode::from_type_str(t_str)))
                        .collect();
                    self.env.define_interface(name.clone(), parsed_fields);
                }
                Stmt::Enum(name, variants, _) => {
                    let props = variants
                        .iter()
                        .map(|(v_name, _)| PropertySignature {
                            name: v_name.clone(),
                            ty: TypeNode::Primitive(PrimitiveType::Number),
                            optional: false,
                        })
                        .collect();
                    self.env.define_var(name.clone(), TypeNode::Object(props));
                }
                Stmt::VarDecl(name, type_ann, _, expr, _) => {
                    if let Expr::Function(params, ret_ty, _, _, _) = expr {
                        let param_types = params
                            .iter()
                            .map(|p| p.ty.clone().unwrap_or(TypeNode::Primitive(PrimitiveType::Any)))
                            .collect();
                        let ret = ret_ty.clone().unwrap_or(TypeNode::Primitive(PrimitiveType::Any));
                        let fn_ty = TypeNode::Function {
                            params: param_types,
                            return_type: Box::new(ret),
                        };
                        self.env.define_var(name.clone(), type_ann.clone().unwrap_or(fn_ty));
                    }
                }
                Stmt::Import(names, path) => {
                    if crate::frontend::parser::is_erm_client_module(path) {
                        self.env.register_erm_indexeddb_types(names);
                    }
                }
                _ => {}
            }
        }

        // Validate struct value-containment cycles and ABI layouts
        let layout_inputs = self.env.to_layout_inputs();
        for struct_name in self.env.struct_names() {
            let mut visiting = HashSet::new();
            if let Err(msg) = compute_struct_layout(&struct_name, &layout_inputs, &mut visiting) {
                self.errors.push(TypeError::new("E0403", msg, SourceLocation::default()));
            }
        }

        // Pass 2: Check all statements sequentially
        for stmt in stmts {
            self.check_stmt(stmt);
        }
    }

    pub fn check_stmt(&mut self, stmt: &Stmt) {
        match stmt {
            Stmt::VarDecl(name, type_ann, is_const, init, loc) => {
                let init_ty = if let (Some(TypeNode::FixedArray(elem_ty, _)), Expr::Array(items)) =
                    (type_ann, init)
                {
                    for item in items {
                        let item_ty = self.infer_expr(item);
                        if !is_assignable(elem_ty, &item_ty, &self.env) {
                            self.errors.push(TypeError::new(
                                "E0306",
                                format!(
                                    "Fixed array element type mismatch: expected '{}', got '{}'",
                                    elem_ty, item_ty
                                ),
                                loc.clone(),
                            ));
                        }
                    }
                    type_ann.as_ref().unwrap().clone()
                } else {
                    self.infer_expr(init)
                };

                if let Some(expected_ty) = type_ann {
                    if !is_assignable(expected_ty, &init_ty, &self.env) {
                        self.errors.push(
                            TypeError::new(
                                "E0301",
                                format!(
                                    "Type mismatch in variable declaration '{}': expected '{}', found '{}'",
                                    name, expected_ty, init_ty
                                ),
                                loc.clone(),
                            ).with_explanation(format!(
                                "Variable was declared with explicit type '{}', but initialized with incompatible type '{}'",
                                expected_ty, init_ty
                            ))
                        );
                    }
                    self.env.define_var_with_const(name.clone(), expected_ty.clone(), *is_const);
                } else {
                    self.env.define_var_with_const(name.clone(), init_ty, *is_const);
                }
            }
            Stmt::Expr(expr) => {
                self.infer_expr(expr);
            }
            Stmt::Print(expr) => {
                self.infer_expr(expr);
            }
            Stmt::Block(stmts) => {
                self.env.push_scope();
                for s in stmts {
                    self.check_stmt(s);
                }
                self.env.pop_scope();
            }
            Stmt::If(cond, then_branch, else_branch) => {
                let _cond_ty = self.infer_expr(cond);

                // Type narrowing for `then` branch
                self.env.push_scope();
                self.apply_condition_narrowing(cond, true);
                self.check_stmt(then_branch);
                self.env.pop_scope();

                // Type narrowing for `else` branch
                if let Some(else_b) = else_branch {
                    self.env.push_scope();
                    self.apply_condition_narrowing(cond, false);
                    self.check_stmt(else_b);
                    self.env.pop_scope();
                }
            }
            Stmt::While(cond, body) => {
                let _cond_ty = self.infer_expr(cond);
                self.env.push_scope();
                self.apply_condition_narrowing(cond, true);
                self.check_stmt(body);
                self.env.pop_scope();
            }
            Stmt::For(var_name, start, end, body) => {
                let start_ty = self.infer_expr(start);
                let end_ty = self.infer_expr(end);

                let int_ty = TypeNode::Primitive(PrimitiveType::Int);
                if !is_assignable(&int_ty, &start_ty, &self.env) || !is_assignable(&int_ty, &end_ty, &self.env) {
                    self.errors.push(
                        TypeError::new(
                            "E0302",
                            "Range loop boundaries must evaluate to integers",
                            SourceLocation::default(),
                        ).with_explanation("Both start and end expressions of a range loop must be integer numbers")
                    );
                }

                self.env.push_scope();
                self.env.define_var(var_name.clone(), int_ty);
                self.check_stmt(body);
                self.env.pop_scope();
            }
            Stmt::ForIn(var_name, iter_expr, body) => {
                let iter_ty = self.infer_expr(iter_expr);
                let item_ty = match self.env.resolve_type(&iter_ty) {
                    TypeNode::Array(elem) => *elem,
                    _ => TypeNode::Primitive(PrimitiveType::Any),
                };

                self.env.push_scope();
                self.env.define_var(var_name.clone(), item_ty);
                self.check_stmt(body);
                self.env.pop_scope();
            }
            Stmt::Return(expr_opt, loc) => {
                if let Some(Expr::AddrOf(inner, addr_loc)) = expr_opt {
                    if let Some(var_name) = Self::root_var_name(inner) {
                        if self.env.is_local_var(var_name) {
                            self.errors.push(TypeError::new(
                                "E0506",
                                format!("Cannot return address of local stack variable '{}'", var_name),
                                addr_loc.clone(),
                            ));
                        }
                    }
                }
                let ret_ty = if let Some(e) = expr_opt {
                    self.infer_expr(e)
                } else {
                    TypeNode::Primitive(PrimitiveType::Void)
                };

                if let Some(ref expected_ret) = self.env.current_return_type {
                    if !is_assignable(expected_ret, &ret_ty, &self.env) {
                        self.errors.push(
                            TypeError::new(
                                "E0303",
                                format!(
                                    "Return type mismatch: expected '{}', found '{}'",
                                    expected_ret, ret_ty
                                ),
                                loc.clone(),
                            ).with_explanation(format!(
                                "Function specifies return type '{}', but returned expression of type '{}'",
                                expected_ret, ret_ty
                            ))
                        );
                    }
                }
            }
            Stmt::Try(try_body, catch_clause, finally_body) => {
                self.check_stmt(try_body);
                if let Some((param, catch_body)) = catch_clause {
                    self.env.push_scope();
                    self.env.define_var(param.clone(), TypeNode::Primitive(PrimitiveType::Any));
                    self.check_stmt(catch_body);
                    self.env.pop_scope();
                }
                if let Some(finally_b) = finally_body {
                    self.check_stmt(finally_b);
                }
            }
            Stmt::Throw(expr) => {
                self.infer_expr(expr);
            }
            Stmt::Export(inner) => {
                self.check_stmt(inner);
            }
            Stmt::Concurrent(body) | Stmt::Sync(body) | Stmt::Defer(body, _) | Stmt::ErrDefer(body, _) => {
                self.check_stmt(body);
            }
            Stmt::RawBlock(body, _) => {
                self.raw_depth += 1;
                self.check_stmt(body);
                self.raw_depth -= 1;
            }
            Stmt::Struct(name, _, _, methods, _) => {
                for (_, params, body) in methods {
                    self.env.push_scope();
                    let prev_ret = self.env.current_return_type.take();
                    self.env.define_var("this".to_string(), TypeNode::Named(name.clone(), Vec::new()));
                    for p in params {
                        self.env.define_var(p.clone(), TypeNode::Primitive(PrimitiveType::Any));
                    }
                    self.check_stmt(body);
                    self.env.current_return_type = prev_ret;
                    self.env.pop_scope();
                }
            }
            Stmt::Import(names, path) => {
                if crate::frontend::parser::is_erm_client_module(path) {
                    self.env.register_erm_indexeddb_types(names);
                }
            }
            _ => {}
        }
    }

    pub fn infer_expr(&mut self, expr: &Expr) -> TypeNode {
        match expr {
            Expr::Literal(val) => match val {
                LiteralValue::Number(n) => {
                    if n.fract() == 0.0 {
                        TypeNode::Primitive(PrimitiveType::Int)
                    } else {
                        TypeNode::Primitive(PrimitiveType::Float)
                    }
                }
                LiteralValue::String(_) => TypeNode::Primitive(PrimitiveType::String),
                LiteralValue::Boolean(_) => TypeNode::Primitive(PrimitiveType::Bool),
                LiteralValue::Null => TypeNode::Primitive(PrimitiveType::Null),
            },
            Expr::Variable(name, loc) => {
                if let Some(ty) = self.env.get_var(name) {
                    ty.clone()
                } else {
                    self.errors.push(
                        TypeError::new(
                            "E0201",
                            format!("Cannot find name '{}' in current scope", name),
                            loc.clone(),
                        ).with_explanation(format!(
                            "Identifier '{}' was referenced before declaration or does not exist in scope",
                            name
                        ))
                    );
                    TypeNode::Primitive(PrimitiveType::Any)
                }
            }
            Expr::Assign(name, val, loc) => {
                let val_ty = self.infer_expr(val);
                if self.env.is_const_var(name) {
                    self.errors.push(TypeError::new(
                        "E0308",
                        format!("Cannot assign to constant variable '{}'", name),
                        loc.clone(),
                    ));
                }
                if let Some(var_ty) = self.env.get_var(name).cloned() {
                    if !is_assignable(&var_ty, &val_ty, &self.env) {
                        self.errors.push(
                            TypeError::new(
                                "E0304",
                                format!(
                                    "Cannot assign type '{}' to variable '{}' of type '{}'",
                                    val_ty, name, var_ty
                                ),
                                loc.clone(),
                            ).with_explanation(format!(
                                "Variable '{}' has type '{}' and cannot receive value of type '{}'",
                                name, var_ty, val_ty
                            ))
                        );
                    }
                } else {
                    self.errors.push(
                        TypeError::new(
                            "E0202",
                            format!("Cannot assign to undeclared variable '{}'", name),
                            loc.clone(),
                        ).with_explanation(format!(
                            "Variable '{}' must be declared with ':=', 'let', or 'const' before assigning a value",
                            name
                        ))
                    );
                }
                val_ty
            }
            Expr::Binary(left, op, right) => {
                let left_ty = self.infer_expr(left);
                let right_ty = self.infer_expr(right);
                let left_res = self.env.resolve_type(&left_ty);
                let right_res = self.env.resolve_type(&right_ty);

                match op {
                    TokenType::Plus => {
                        if matches!(left_res, TypeNode::Primitive(p) if p.is_string_like())
                            || matches!(right_res, TypeNode::Primitive(p) if p.is_string_like())
                        {
                            if self.raw_depth > 0 {
                                self.errors.push(TypeError::new(
                                    "E0505",
                                    "Cannot use '+' for dynamic string concatenation inside 'raw' block; use String.concat(...) returning RawStr",
                                    SourceLocation::default(),
                                ));
                            }
                            TypeNode::Primitive(PrimitiveType::String)
                        } else if let TypeNode::Pointer(_) = left_res {
                            self.require_raw("Pointer arithmetic", SourceLocation::default());
                            left_res
                        } else if let TypeNode::Pointer(_) = right_res {
                            self.require_raw("Pointer arithmetic", SourceLocation::default());
                            right_res
                        } else if matches!(left_res, TypeNode::Primitive(p) if p.is_float())
                            || matches!(right_res, TypeNode::Primitive(p) if p.is_float())
                        {
                            if matches!(left_res, TypeNode::Primitive(PrimitiveType::F32))
                                && matches!(right_res, TypeNode::Primitive(PrimitiveType::F32))
                            {
                                TypeNode::Primitive(PrimitiveType::F32)
                            } else {
                                TypeNode::Primitive(PrimitiveType::Float)
                            }
                        } else if matches!(left_res, TypeNode::Primitive(p) if p.is_integer())
                            && left_res == right_res
                        {
                            left_res
                        } else {
                            TypeNode::Primitive(PrimitiveType::Int)
                        }
                    }
                    TokenType::Minus => {
                        if let (TypeNode::Pointer(_), TypeNode::Pointer(_)) = (&left_res, &right_res) {
                            self.require_raw("Pointer subtraction", SourceLocation::default());
                            TypeNode::Primitive(PrimitiveType::Isize)
                        } else if let TypeNode::Pointer(_) = left_res {
                            self.require_raw("Pointer arithmetic", SourceLocation::default());
                            left_res
                        } else if matches!(left_res, TypeNode::Primitive(p) if p.is_float())
                            || matches!(right_res, TypeNode::Primitive(p) if p.is_float())
                        {
                            TypeNode::Primitive(PrimitiveType::Float)
                        } else if matches!(left_res, TypeNode::Primitive(p) if p.is_integer())
                            && left_res == right_res
                        {
                            left_res
                        } else {
                            TypeNode::Primitive(PrimitiveType::Int)
                        }
                    }
                    TokenType::Star | TokenType::Slash | TokenType::Percent => {
                        if matches!(left_res, TypeNode::Primitive(p) if p.is_float())
                            || matches!(right_res, TypeNode::Primitive(p) if p.is_float())
                        {
                            TypeNode::Primitive(PrimitiveType::Float)
                        } else {
                            TypeNode::Primitive(PrimitiveType::Int)
                        }
                    }
                    TokenType::EqualEqual
                    | TokenType::BangEqual
                    | TokenType::Less
                    | TokenType::LessEqual
                    | TokenType::Greater
                    | TokenType::GreaterEqual => TypeNode::Primitive(PrimitiveType::Bool),
                    TokenType::Ampersand
                    | TokenType::Pipe
                    | TokenType::Caret
                    | TokenType::LessLess
                    | TokenType::GreaterGreater => TypeNode::Primitive(PrimitiveType::Int),
                    _ => TypeNode::Primitive(PrimitiveType::Any),
                }
            }
            Expr::Logical(left, _, right) => {
                self.infer_expr(left);
                self.infer_expr(right);
                TypeNode::Primitive(PrimitiveType::Bool)
            }
            Expr::Unary(op, operand) => {
                let op_ty = self.infer_expr(operand);
                match op {
                    TokenType::Bang => TypeNode::Primitive(PrimitiveType::Bool),
                    TokenType::Minus => op_ty,
                    TokenType::Typeof => TypeNode::Primitive(PrimitiveType::String),
                    _ => op_ty,
                }
            }
            Expr::Prefix(_, operand) | Expr::Postfix(_, operand) => {
                self.infer_expr(operand);
                TypeNode::Primitive(PrimitiveType::Int)
            }
            Expr::Ternary(_, then_branch, else_branch) => {
                let then_ty = self.infer_expr(then_branch);
                let else_ty = self.infer_expr(else_branch);
                if then_ty == else_ty {
                    then_ty
                } else {
                    TypeNode::Union(vec![then_ty, else_ty])
                }
            }
            Expr::Array(items) => {
                if self.raw_depth > 0 {
                    self.errors.push(TypeError::new(
                        "E0505",
                        "Cannot allocate GC array inside 'raw' block; use a fixed array or manual buffer",
                        SourceLocation::default(),
                    ));
                }
                if items.is_empty() {
                    TypeNode::Array(Box::new(TypeNode::Primitive(PrimitiveType::Any)))
                } else {
                    let first_ty = self.infer_expr(&items[0]);
                    if self.contains_raw_pointer(&first_ty) {
                        self.errors.push(TypeError::new(
                            "E0507",
                            "Cannot store raw pointer inside GC-managed array",
                            SourceLocation::default(),
                        ));
                    }
                    let mut mixed = false;
                    for item in items.iter().skip(1) {
                        let item_ty = self.infer_expr(item);
                        if self.contains_raw_pointer(&item_ty) {
                            self.errors.push(TypeError::new(
                                "E0507",
                                "Cannot store raw pointer inside GC-managed array",
                                SourceLocation::default(),
                            ));
                        }
                        if !is_assignable(&first_ty, &item_ty, &self.env) {
                            mixed = true;
                        }
                    }
                    if mixed {
                        TypeNode::Array(Box::new(TypeNode::Primitive(PrimitiveType::Any)))
                    } else {
                        TypeNode::Array(Box::new(first_ty))
                    }
                }
            }
            Expr::Object(pairs) => {
                if self.raw_depth > 0 {
                    self.errors.push(TypeError::new(
                        "E0505",
                        "Cannot allocate GC object inside 'raw' block; use a 'struct' instead",
                        SourceLocation::default(),
                    ));
                }
                let mut props = Vec::new();
                for (k, v) in pairs {
                    let v_ty = self.infer_expr(v);
                    if self.contains_raw_pointer(&v_ty) {
                        self.errors.push(TypeError::new(
                            "E0507",
                            format!("Cannot store raw pointer in GC-managed object property '{}'", k),
                            SourceLocation::default(),
                        ));
                    }
                    props.push(PropertySignature {
                        name: k.clone(),
                        ty: v_ty,
                        optional: false,
                    });
                }
                TypeNode::Object(props)
            }
            Expr::Function(params, return_type, body, _, _) => {
                self.env.push_scope();
                let prev_ret = self.env.current_return_type.take();
                self.env.current_return_type = return_type.clone();

                let mut param_types = Vec::new();
                for p in params {
                    let ty = p.ty.clone().unwrap_or(TypeNode::Primitive(PrimitiveType::Any));
                    self.env.define_var(p.name.clone(), ty.clone());
                    param_types.push(ty);
                }

                self.check_stmt(body);

                self.env.current_return_type = prev_ret;
                self.env.pop_scope();

                TypeNode::Function {
                    params: param_types,
                    return_type: Box::new(
                        return_type
                            .clone()
                            .unwrap_or(TypeNode::Primitive(PrimitiveType::Any)),
                    ),
                }
            }
            Expr::Call(callee, args) => {
                if let Expr::Get(target, method) = callee.as_ref() {
                    if let Expr::Variable(var_name, loc) = target.as_ref() {
                        if var_name == "Memory"
                            && matches!(
                                method.as_str(),
                                "alloc" | "zeroed" | "realloc" | "free" | "copy" | "move" | "set"
                            )
                        {
                            self.require_raw("Memory allocator operation", loc.clone());
                        }
                        if var_name == "FixedBuffer" && method == "init" && args.len() == 2 {
                            let p_ty = self.infer_expr(&args[0]);
                            let l_ty = self.infer_expr(&args[1]);
                            let _ = (p_ty, l_ty);
                            return TypeNode::Named("FixedBuffer".to_string(), vec![]);
                        }
                    }
                }
                let callee_ty = self.infer_expr(callee);
                let arg_types: Vec<TypeNode> = args.iter().map(|a| self.infer_expr(a)).collect();

                match self.env.resolve_type(&callee_ty) {
                    TypeNode::Function {
                        params,
                        return_type,
                    } => {
                        for (idx, (param_ty, arg_ty)) in params.iter().zip(arg_types.iter()).enumerate() {
                            if !is_assignable(param_ty, arg_ty, &self.env) {
                                self.errors.push(
                                    TypeError::new(
                                        "E0305",
                                        format!(
                                            "Argument {} type mismatch: expected '{}', got '{}'",
                                            idx + 1,
                                            param_ty,
                                            arg_ty
                                        ),
                                        SourceLocation::default(),
                                    ).with_explanation(format!(
                                        "Parameter {} expects argument of type '{}'",
                                        idx + 1, param_ty
                                    ))
                                );
                            }
                        }
                        *return_type
                    }
                    _ => TypeNode::Primitive(PrimitiveType::Any),
                }
            }
            Expr::GenericCall(callee, type_args, args) => {
                if let Expr::Get(target, method) = callee.as_ref() {
                    if let Expr::Variable(var_name, loc) = target.as_ref() {
                        if var_name == "Memory" {
                            self.require_raw("Memory allocator operation", loc.clone());
                        }
                        if var_name == "RawVec"
                            && matches!(method.as_str(), "init" | "withCapacity")
                        {
                            for a in args {
                                self.infer_expr(a);
                            }
                            return TypeNode::Named("RawVec".to_string(), type_args.clone());
                        }
                    }
                    let target_ty = self.infer_expr(target);
                    let target_resolved = self.env.resolve_type(&target_ty);
                    let callee_ty = self.infer_expr(callee);
                    let _arg_types: Vec<TypeNode> = args.iter().map(|a| self.infer_expr(a)).collect();
                    if let Some(elem_ty) = type_args.first() {
                        if matches!(method.as_str(), "alloc" | "zeroed" | "realloc") {
                            let ptr_ty = TypeNode::Pointer(Box::new(elem_ty.clone()));
                            if matches!(&target_resolved, TypeNode::Named(n, _) if n == "FixedBuffer") {
                                return TypeNode::Nullable(Box::new(ptr_ty));
                            }
                            return ptr_ty;
                        }
                    }
                    match self.env.resolve_type(&callee_ty) {
                        TypeNode::Function { return_type, .. } => *return_type,
                        _ => TypeNode::Primitive(PrimitiveType::Any),
                    }
                } else {
                    let callee_ty = self.infer_expr(callee);
                    for a in args {
                        self.infer_expr(a);
                    }
                    match self.env.resolve_type(&callee_ty) {
                        TypeNode::Function { return_type, .. } => *return_type,
                        _ => TypeNode::Primitive(PrimitiveType::Any),
                    }
                }
            }
            Expr::Get(obj, prop) => {
                let obj_ty = self.infer_expr(obj);
                let resolved = self.env.resolve_type(&obj_ty);
                if Self::is_nullable_pointer(&resolved) {
                    self.errors.push(TypeError::new(
                        "E0502",
                        format!("Cannot access field '{}' on nullable pointer '{}' without checking for null", prop, obj_ty),
                        SourceLocation::default(),
                    ));
                    return TypeNode::Primitive(PrimitiveType::Any);
                }
                match resolved {
                    TypeNode::Object(props) => {
                        for p in props {
                            if &p.name == prop {
                                return p.ty;
                            }
                        }
                        TypeNode::Primitive(PrimitiveType::Any)
                    }
                    TypeNode::Named(ref struct_name, ref type_args) => {
                        if struct_name == "RawVec" {
                            let elem_ty = type_args
                                .first()
                                .cloned()
                                .unwrap_or(TypeNode::Primitive(PrimitiveType::Any));
                            match prop.as_str() {
                                "ptr" => return TypeNode::Pointer(Box::new(elem_ty)),
                                "push" => {
                                    return TypeNode::Function {
                                        params: vec![elem_ty],
                                        return_type: Box::new(TypeNode::Primitive(PrimitiveType::Void)),
                                    };
                                }
                                "pop" => {
                                    return TypeNode::Function {
                                        params: vec![],
                                        return_type: Box::new(elem_ty),
                                    };
                                }
                                "asSlice" => {
                                    return TypeNode::Function {
                                        params: vec![],
                                        return_type: Box::new(TypeNode::Slice(Box::new(elem_ty))),
                                    };
                                }
                                _ => {}
                            }
                        }
                        if let Some(fields) = self.env.get_flattened_struct_fields(struct_name) {
                            for (f_name, f_ty) in fields {
                                if &f_name == prop {
                                    return f_ty;
                                }
                            }
                        }
                        if let Some(m_ty) = self.env.get_struct_method(struct_name, prop) {
                            return m_ty.clone();
                        }
                        TypeNode::Primitive(PrimitiveType::Any)
                    }
                    TypeNode::Pointer(inner) => {
                        self.require_raw("Pointer field access", SourceLocation::default());
                        match self.env.resolve_type(&inner) {
                            TypeNode::Named(ref struct_name, _) => {
                                if let Some(fields) = self.env.get_flattened_struct_fields(struct_name) {
                                    for (f_name, f_ty) in fields {
                                        if &f_name == prop {
                                            return f_ty;
                                        }
                                    }
                                }
                                if let Some(m_ty) = self.env.get_struct_method(struct_name, prop) {
                                    return m_ty.clone();
                                }
                                TypeNode::Primitive(PrimitiveType::Any)
                            }
                            TypeNode::Primitive(PrimitiveType::Str) => match prop.as_str() {
                                "len" => TypeNode::Primitive(PrimitiveType::Usize),
                                "ptr" => TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::U8))),
                                _ => TypeNode::Primitive(PrimitiveType::Any),
                            },
                            _ => TypeNode::Primitive(PrimitiveType::Any),
                        }
                    }
                    TypeNode::Primitive(PrimitiveType::Str) => match prop.as_str() {
                        "len" => TypeNode::Primitive(PrimitiveType::Usize),
                        "ptr" => TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::U8))),
                        _ => TypeNode::Primitive(PrimitiveType::Any),
                    },
                    TypeNode::Slice(elem) => match prop.as_str() {
                        "len" => TypeNode::Primitive(PrimitiveType::Usize),
                        "ptr" => TypeNode::Pointer(elem),
                        _ => TypeNode::Primitive(PrimitiveType::Any),
                    },
                    _ => TypeNode::Primitive(PrimitiveType::Any),
                }
            }
            Expr::Set(obj, prop, val) => {
                let obj_ty = self.infer_expr(obj);
                let val_ty = self.infer_expr(val);
                let resolved = self.env.resolve_type(&obj_ty);
                if Self::is_nullable_pointer(&resolved) {
                    self.errors.push(TypeError::new(
                        "E0502",
                        format!("Cannot mutate field '{}' on nullable pointer '{}' without checking for null", prop, obj_ty),
                        SourceLocation::default(),
                    ));
                    return val_ty;
                }

                match resolved {
                    TypeNode::Object(props) => {
                        for p in props {
                            if &p.name == prop && !is_assignable(&p.ty, &val_ty, &self.env) {
                                self.errors.push(
                                    TypeError::new(
                                        "E0306",
                                        format!(
                                            "Cannot assign type '{}' to property '{}' of type '{}'",
                                            val_ty, prop, p.ty
                                        ),
                                        SourceLocation::default(),
                                    ).with_explanation(format!(
                                        "Object property '{}' is typed as '{}'",
                                        prop, p.ty
                                    ))
                                );
                            }
                        }
                    }
                    TypeNode::Named(ref struct_name, ref type_args) => {
                        if struct_name == "RawVec" {
                            let elem_ty = type_args
                                .first()
                                .cloned()
                                .unwrap_or(TypeNode::Primitive(PrimitiveType::Any));
                            match prop.as_str() {
                                "ptr" => return TypeNode::Pointer(Box::new(elem_ty)),
                                "push" => {
                                    return TypeNode::Function {
                                        params: vec![elem_ty],
                                        return_type: Box::new(TypeNode::Primitive(PrimitiveType::Void)),
                                    };
                                }
                                "pop" => {
                                    return TypeNode::Function {
                                        params: vec![],
                                        return_type: Box::new(elem_ty),
                                    };
                                }
                                "asSlice" => {
                                    return TypeNode::Function {
                                        params: vec![],
                                        return_type: Box::new(TypeNode::Slice(Box::new(elem_ty))),
                                    };
                                }
                                _ => {}
                            }
                        }
                        if let Some(fields) = self.env.get_flattened_struct_fields(struct_name) {
                            for (f_name, f_ty) in fields {
                                if &f_name == prop && !is_assignable(&f_ty, &val_ty, &self.env) {
                                    self.errors.push(TypeError::new(
                                        "E0306",
                                        format!(
                                            "Cannot assign type '{}' to field '{}.{}' of type '{}'",
                                            val_ty, struct_name, prop, f_ty
                                        ),
                                        SourceLocation::default(),
                                    ));
                                }
                            }
                        }
                    }
                    TypeNode::Pointer(inner) => {
                        self.require_raw("Pointer field assignment", SourceLocation::default());
                        if let TypeNode::Named(ref struct_name, _) = self.env.resolve_type(&inner) {
                            if let Some(fields) = self.env.get_flattened_struct_fields(struct_name) {
                                for (f_name, f_ty) in fields {
                                    if &f_name == prop && !is_assignable(&f_ty, &val_ty, &self.env) {
                                        self.errors.push(TypeError::new(
                                            "E0306",
                                            format!(
                                                "Cannot assign type '{}' to field '{}.{}' of type '{}'",
                                                val_ty, struct_name, prop, f_ty
                                            ),
                                            SourceLocation::default(),
                                        ));
                                    }
                                }
                            }
                        }
                    }
                    _ => {}
                }
                val_ty
            }
            Expr::GetIndex(obj, idx) => {
                let obj_ty = self.infer_expr(obj);
                let _idx_ty = self.infer_expr(idx);
                let resolved = self.env.resolve_type(&obj_ty);
                if Self::is_nullable_pointer(&resolved) {
                    self.errors.push(TypeError::new(
                        "E0502",
                        format!("Cannot index nullable pointer '{}' without checking for null", obj_ty),
                        SourceLocation::default(),
                    ));
                    return TypeNode::Primitive(PrimitiveType::Any);
                }
                match resolved {
                    TypeNode::Array(elem) | TypeNode::Slice(elem) | TypeNode::FixedArray(elem, _) => *elem,
                    TypeNode::Named(ref struct_name, ref type_args) if struct_name == "RawVec" => {
                        type_args
                            .first()
                            .cloned()
                            .unwrap_or(TypeNode::Primitive(PrimitiveType::Any))
                    }
                    TypeNode::Pointer(elem) => {
                        self.require_raw("Pointer indexing", SourceLocation::default());
                        *elem
                    }
                    TypeNode::Primitive(PrimitiveType::Str) => TypeNode::Primitive(PrimitiveType::U8),
                    _ => TypeNode::Primitive(PrimitiveType::Any),
                }
            }
            Expr::SetIndex(obj, idx, val) => {
                let obj_ty = self.infer_expr(obj);
                let _idx_ty = self.infer_expr(idx);
                let val_ty = self.infer_expr(val);
                let resolved = self.env.resolve_type(&obj_ty);
                if Self::is_nullable_pointer(&resolved) {
                    self.errors.push(TypeError::new(
                        "E0502",
                        format!("Cannot write index on nullable pointer '{}' without checking for null", obj_ty),
                        SourceLocation::default(),
                    ));
                    return val_ty;
                }
                let expected_elem = match resolved {
                    TypeNode::Pointer(elem) => {
                        self.require_raw("Pointer index assignment", SourceLocation::default());
                        Some(*elem)
                    }
                    TypeNode::Array(elem) | TypeNode::Slice(elem) | TypeNode::FixedArray(elem, _) => {
                        Some(*elem)
                    }
                    TypeNode::Named(ref struct_name, ref type_args) if struct_name == "RawVec" => {
                        Some(
                            type_args
                                .first()
                                .cloned()
                                .unwrap_or(TypeNode::Primitive(PrimitiveType::Any)),
                        )
                    }
                    _ => None,
                };
                if let Some(elem_ty) = expected_elem {
                    if !is_assignable(&elem_ty, &val_ty, &self.env) {
                        self.errors.push(TypeError::new(
                            "E0306",
                            format!(
                                "Cannot store value of type '{}' into element of type '{}'",
                                val_ty, elem_ty
                            ),
                            SourceLocation::default(),
                        ));
                    }
                }
                val_ty
            }
            Expr::TypeCast(_, target_type, _) => target_type.clone(),
            Expr::StructInst(name, pairs, loc) => {
                if let Some(fields) = self.env.get_flattened_struct_fields(name) {
                    let field_map: std::collections::HashMap<&str, &TypeNode> =
                        fields.iter().map(|(n, t)| (n.as_str(), t)).collect();

                    for (k, v) in pairs {
                        let v_ty = self.infer_expr(v);
                        if let Some(expected_f_ty) = field_map.get(k.as_str()) {
                            if !is_assignable(expected_f_ty, &v_ty, &self.env) {
                                self.errors.push(
                                    TypeError::new(
                                        "E0401",
                                        format!(
                                            "Field '{}' of struct '{}' expects '{}', got '{}'",
                                            k, name, expected_f_ty, v_ty
                                        ),
                                        loc.clone(),
                                    ).with_explanation(format!(
                                        "Struct '{}' field '{}' has declared type '{}'",
                                        name, k, expected_f_ty
                                    ))
                                );
                            }
                        } else {
                            self.errors.push(
                                TypeError::new(
                                    "E0402",
                                    format!("Unknown field '{}' for struct '{}'", k, name),
                                    loc.clone(),
                                ).with_explanation(format!(
                                    "Field '{}' is not a member of struct definition '{}'",
                                    k, name
                                ))
                            );
                        }
                    }
                }
                TypeNode::Named(name.clone(), Vec::new())
            }
            Expr::Spawn(inner) | Expr::Await(inner) | Expr::New(inner) => self.infer_expr(inner),
            Expr::Slice(target, start, end) => {
                let t_ty = self.infer_expr(target);
                if let Some(s) = start {
                    self.infer_expr(s);
                }
                if let Some(e) = end {
                    self.infer_expr(e);
                }
                match self.env.resolve_type(&t_ty) {
                    TypeNode::Pointer(elem) => {
                        self.require_raw("Pointer slicing", SourceLocation::default());
                        TypeNode::Slice(elem)
                    }
                    TypeNode::Slice(elem) | TypeNode::Array(elem) | TypeNode::FixedArray(elem, _) => {
                        TypeNode::Slice(elem)
                    }
                    _ => t_ty,
                }
            }
            Expr::Deref(inner, loc) => {
                self.require_raw("Pointer dereference", loc.clone());
                let inner_ty = self.infer_expr(inner);
                let resolved = self.env.resolve_type(&inner_ty);
                if Self::is_nullable_pointer(&resolved) {
                    self.errors.push(TypeError::new(
                        "E0502",
                        format!("Cannot dereference nullable pointer '{}' without checking for null", inner_ty),
                        loc.clone(),
                    ));
                    return TypeNode::Primitive(PrimitiveType::Any);
                }
                match resolved {
                    TypeNode::Pointer(elem) => *elem,
                    TypeNode::Primitive(PrimitiveType::Any) => TypeNode::Primitive(PrimitiveType::Any),
                    other => {
                        self.errors.push(TypeError::new(
                            "E0503",
                            format!("Cannot dereference non-pointer type '{}'", other),
                            loc.clone(),
                        ));
                        TypeNode::Primitive(PrimitiveType::Any)
                    }
                }
            }
            Expr::SetDeref(ptr_expr, val, loc) => {
                self.require_raw("Pointer dereference assignment", loc.clone());
                let ptr_ty = self.infer_expr(ptr_expr);
                let val_ty = self.infer_expr(val);
                let resolved = self.env.resolve_type(&ptr_ty);
                if Self::is_nullable_pointer(&resolved) {
                    self.errors.push(TypeError::new(
                        "E0502",
                        format!("Cannot write through nullable pointer '{}' without checking for null", ptr_ty),
                        loc.clone(),
                    ));
                    return val_ty;
                }
                match resolved {
                    TypeNode::Pointer(elem) => {
                        if !is_assignable(&elem, &val_ty, &self.env) {
                            self.errors.push(TypeError::new(
                                "E0306",
                                format!(
                                    "Cannot assign value of type '{}' through pointer of type '*{}'",
                                    val_ty, elem
                                ),
                                loc.clone(),
                            ));
                        }
                    }
                    TypeNode::Primitive(PrimitiveType::Any) => {}
                    other => {
                        self.errors.push(TypeError::new(
                            "E0503",
                            format!("Cannot dereference non-pointer type '{}'", other),
                            loc.clone(),
                        ));
                    }
                }
                val_ty
            }
            Expr::AddrOf(inner, loc) => {
                self.require_raw("Address-of operator '&'", loc.clone());
                if !matches!(
                    inner.as_ref(),
                    Expr::Variable(_, _) | Expr::Get(_, _) | Expr::GetIndex(_, _) | Expr::Deref(_, _)
                ) {
                    self.errors.push(TypeError::new(
                        "E0504",
                        "Cannot take address '&' of a temporary rvalue expression",
                        loc.clone(),
                    ));
                }
                let inner_ty = self.infer_expr(inner);
                TypeNode::Pointer(Box::new(inner_ty))
            }
            Expr::SizeOf(ty, loc) | Expr::AlignOf(ty, loc) => {
                let layout_inputs = self.env.to_layout_inputs();
                let mut visiting = HashSet::new();
                if let Err(msg) = compute_type_layout(&self.env.resolve_type(ty), &layout_inputs, &mut visiting) {
                    self.errors.push(TypeError::new("E0403", msg, loc.clone()));
                }
                TypeNode::Primitive(PrimitiveType::Usize)
            }
            Expr::OffsetOf(struct_name, field_name, loc) => {
                let layout_inputs = self.env.to_layout_inputs();
                let mut visiting = HashSet::new();
                match compute_struct_layout(struct_name, &layout_inputs, &mut visiting) {
                    Ok(layout) => {
                        if !layout.fields.iter().any(|f| &f.name == field_name) {
                            self.errors.push(TypeError::new(
                                "E0402",
                                format!("Unknown field '{}' for struct '{}'", field_name, struct_name),
                                loc.clone(),
                            ));
                        }
                    }
                    Err(msg) => {
                        self.errors.push(TypeError::new("E0403", msg, loc.clone()));
                    }
                }
                TypeNode::Primitive(PrimitiveType::Usize)
            }
        }
    }

    fn apply_condition_narrowing(&mut self, cond: &Expr, is_truthy: bool) {
        match cond {
            // typeof x == "string"
            Expr::Binary(left, op, right) if *op == TokenType::EqualEqual => {
                if let (Expr::Unary(TokenType::Typeof, target), Expr::Literal(LiteralValue::String(type_str))) =
                    (&**left, &**right)
                {
                    if let Expr::Variable(name, _) = &**target {
                        if is_truthy {
                            let narrowed_ty = match type_str.as_str() {
                                "string" => TypeNode::Primitive(PrimitiveType::String),
                                "number" | "int" => TypeNode::Primitive(PrimitiveType::Number),
                                "boolean" => TypeNode::Primitive(PrimitiveType::Bool),
                                other => TypeNode::Named(other.to_string(), Vec::new()),
                            };
                            self.env.set_var(name, narrowed_ty);
                        }
                    }
                } else if let (Expr::Variable(name, _), Expr::Literal(LiteralValue::Null)) = (&**left, &**right) {
                    // x == null
                    if !is_truthy {
                        self.narrow_non_null(name);
                    }
                }
            }
            // x != null
            Expr::Binary(left, op, right) if *op == TokenType::BangEqual => {
                if let (Expr::Variable(name, _), Expr::Literal(LiteralValue::Null)) = (&**left, &**right) {
                    if is_truthy {
                        self.narrow_non_null(name);
                    }
                }
            }
            _ => {}
        }
    }

    fn narrow_non_null(&mut self, name: &str) {
        if let Some(current_ty) = self.env.get_var(name).cloned() {
            let resolved = self.env.resolve_type(&current_ty);
            if let TypeNode::Union(members) = resolved {
                let non_null_members: Vec<TypeNode> = members
                    .into_iter()
                    .filter(|m| !matches!(m, TypeNode::Primitive(PrimitiveType::Null)))
                    .collect();

                if non_null_members.len() == 1 {
                    self.env.set_var(name, non_null_members[0].clone());
                } else if !non_null_members.is_empty() {
                    self.env.set_var(name, TypeNode::Union(non_null_members));
                }
            }
        }
    }

    fn require_raw(&mut self, op_desc: &str, loc: SourceLocation) {
        if self.raw_depth == 0 {
            self.errors.push(TypeError::new(
                "E0501",
                format!("{} requires a 'raw' block", op_desc),
                loc,
            ));
        }
    }

    fn is_nullable_pointer(resolved: &TypeNode) -> bool {
        match resolved {
            TypeNode::Nullable(inner) => matches!(inner.as_ref(), TypeNode::Pointer(_)),
            TypeNode::Union(members) => {
                members.iter().any(|m| matches!(m, TypeNode::Pointer(_)))
                    && members
                        .iter()
                        .any(|m| matches!(m, TypeNode::Primitive(PrimitiveType::Null)))
            }
            _ => false,
        }
    }

    fn contains_raw_pointer(&self, ty: &TypeNode) -> bool {
        let resolved = self.env.resolve_type(ty);
        matches!(resolved, TypeNode::Pointer(_))
            || Self::is_nullable_pointer(&resolved)
            || matches!(&resolved, TypeNode::Named(n, _) if n == "RawStr" || n == "RawVec")
    }

    fn root_var_name(expr: &Expr) -> Option<&str> {
        match expr {
            Expr::Variable(name, _) => Some(name.as_str()),
            Expr::Get(inner, _) | Expr::GetIndex(inner, _) => Self::root_var_name(inner),
            _ => None,
        }
    }
}
