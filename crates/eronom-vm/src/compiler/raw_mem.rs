use std::collections::{HashMap, HashSet};

use eronom_frontend::layout::{
    align_up, builtin_type_layout, compute_struct_layout, compute_type_layout, StructByteLayout,
    StructLayoutInput, TypeByteLayout,
};
use eronom_core::bytecode::{pack_raw_pool_op, OpCode, RawOpMeta, RawScalarKind};
use crate::frontend::{Expr, LiteralValue, PrimitiveType, Stmt, TokenType, TypeNode};
use crate::vm::value::Value;

use super::Compiler;

#[derive(Debug, Clone)]
pub(crate) struct RawAccess<'a> {
    pub base_expr: &'a Expr,
    pub index_expr: Option<(&'a Expr, usize)>,
    pub field_offset: usize,
    pub target_type: TypeNode,
}

fn type_node_has_explicit_raw_spec(
    ty: &TypeNode,
    type_aliases: &HashMap<String, TypeNode>,
    seen: &mut HashSet<String>,
) -> bool {
    match ty {
        TypeNode::Primitive(p) => matches!(
            p,
            PrimitiveType::I8
                | PrimitiveType::U8
                | PrimitiveType::I16
                | PrimitiveType::U16
                | PrimitiveType::I32
                | PrimitiveType::U32
                | PrimitiveType::I64
                | PrimitiveType::U64
                | PrimitiveType::Isize
                | PrimitiveType::Usize
                | PrimitiveType::F32
                | PrimitiveType::F64
                | PrimitiveType::Str
        ),
        TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _) => true,
        TypeNode::Nullable(inner) => type_node_has_explicit_raw_spec(inner, type_aliases, seen),
        TypeNode::Named(name, _) => {
            if builtin_type_layout(name).is_some() {
                return true;
            }
            if !seen.insert(name.clone()) {
                return false;
            }
            let res = type_aliases
                .get(name)
                .map(|aliased| type_node_has_explicit_raw_spec(aliased, type_aliases, seen))
                .unwrap_or(false);
            seen.remove(name);
            res
        }
        _ => false,
    }
}

fn collect_type_mentions(ty: &TypeNode, out: &mut HashSet<String>) {
    match ty {
        TypeNode::Named(name, _) => {
            out.insert(name.clone());
        }
        TypeNode::Pointer(inner)
        | TypeNode::Slice(inner)
        | TypeNode::FixedArray(inner, _)
        | TypeNode::Array(inner)
        | TypeNode::Nullable(inner) => collect_type_mentions(inner, out),
        TypeNode::Tuple(items) | TypeNode::Union(items) | TypeNode::Intersection(items) => {
            for item in items {
                collect_type_mentions(item, out);
            }
        }
        TypeNode::Object(props) => {
            for p in props {
                collect_type_mentions(&p.ty, out);
            }
        }
        TypeNode::Function { params, return_type } => {
            for p in params {
                collect_type_mentions(p, out);
            }
            collect_type_mentions(return_type, out);
        }
        TypeNode::Primitive(_) | TypeNode::Literal(_) => {}
    }
}

fn stmt_contains_raw_features(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::RawBlock(_, _) => true,
        Stmt::Block(stmts) => stmts.iter().any(stmt_contains_raw_features),
        Stmt::Concurrent(body) | Stmt::Sync(body) => stmt_contains_raw_features(body),
        Stmt::If(_, then_b, else_b) => {
            stmt_contains_raw_features(then_b)
                || else_b.as_ref().is_some_and(|e| stmt_contains_raw_features(e))
        }
        Stmt::While(_, body) | Stmt::For(_, _, _, body) | Stmt::ForIn(_, _, body) => {
            stmt_contains_raw_features(body)
        }
        Stmt::Switch(_, cases, def) => {
            cases.iter().any(|c| stmt_contains_raw_features(&c.body))
                || def.as_ref().is_some_and(|b| stmt_contains_raw_features(b))
        }
        Stmt::Try(tb, cb, fb) => {
            stmt_contains_raw_features(tb)
                || cb.as_ref().is_some_and(|(_, b)| stmt_contains_raw_features(b))
                || fb.as_ref().is_some_and(|b| stmt_contains_raw_features(b))
        }
        Stmt::Export(inner) => stmt_contains_raw_features(inner),
        Stmt::VarDecl(_, ty_ann, _, expr, _) => {
            ty_ann.as_ref().is_some_and(|t| {
                matches!(
                    t,
                    TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _)
                )
            }) || expr_contains_raw_features(expr)
        }
        Stmt::Expr(e)
        | Stmt::Print(e)
        | Stmt::Throw(e)
        | Stmt::Return(Some(e), _) => expr_contains_raw_features(e),
        _ => false,
    }
}

fn expr_contains_raw_features(expr: &Expr) -> bool {
    match expr {
        Expr::Deref(_, _)
        | Expr::SetDeref(_, _, _)
        | Expr::AddrOf(_, _)
        | Expr::SizeOf(_, _)
        | Expr::AlignOf(_, _)
        | Expr::OffsetOf(_, _, _)
        | Expr::GenericCall(_, _, _) => true,
        Expr::TypeCast(inner, ty, _) => {
            matches!(
                ty,
                TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _)
            ) || expr_contains_raw_features(inner)
        }
        Expr::Unary(_, e)
        | Expr::Prefix(_, e)
        | Expr::Postfix(_, e)
        | Expr::Await(e)
        | Expr::New(e)
        | Expr::Spawn(e) => expr_contains_raw_features(e),
        Expr::Binary(l, _, r) | Expr::Logical(l, _, r) => {
            expr_contains_raw_features(l) || expr_contains_raw_features(r)
        }
        Expr::Ternary(c, t, e) => {
            expr_contains_raw_features(c)
                || expr_contains_raw_features(t)
                || expr_contains_raw_features(e)
        }
        Expr::Call(callee, args) => {
            if let Expr::Get(obj, _) = callee.as_ref() {
                if let Expr::Variable(v, _) = obj.as_ref() {
                    if matches!(v.as_str(), "Memory" | "Arena" | "FixedBuffer" | "RawVec") {
                        return true;
                    }
                }
            }
            expr_contains_raw_features(callee) || args.iter().any(expr_contains_raw_features)
        }
        Expr::Get(obj, _) | Expr::Assign(_, obj, _) => expr_contains_raw_features(obj),
        Expr::Set(obj, _, val) | Expr::GetIndex(obj, val) | Expr::Slice(obj, Some(val), None)
        | Expr::Slice(obj, None, Some(val)) => {
            expr_contains_raw_features(obj) || expr_contains_raw_features(val)
        }
        Expr::Slice(obj, Some(s), Some(e)) => {
            expr_contains_raw_features(obj)
                || expr_contains_raw_features(s)
                || expr_contains_raw_features(e)
        }
        Expr::Slice(obj, None, None) => expr_contains_raw_features(obj),
        Expr::SetIndex(obj, i, v) => {
            expr_contains_raw_features(obj)
                || expr_contains_raw_features(i)
                || expr_contains_raw_features(v)
        }
        Expr::Array(items) => items.iter().any(expr_contains_raw_features),
        Expr::Object(pairs) | Expr::StructInst(_, pairs, _) => {
            pairs.iter().any(|(_, v)| expr_contains_raw_features(v))
        }
        Expr::Function(params, ret, body, _, _) => {
            params.iter().any(|p| {
                p.ty.as_ref().is_some_and(|t| {
                    matches!(
                        t,
                        TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _)
                    )
                })
            }) || ret.as_ref().is_some_and(|t| {
                matches!(
                    t,
                    TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _)
                )
            }) || stmt_contains_raw_features(body)
        }
        _ => false,
    }
}

fn scan_raw_struct_mentions_expr(
    expr: &Expr,
    in_raw_context: bool,
    out_structs: &mut HashSet<String>,
) {
    match expr {
        Expr::SizeOf(ty, _) | Expr::AlignOf(ty, _) => {
            collect_type_mentions(ty, out_structs);
        }
        Expr::OffsetOf(s_name, _, _) => {
            out_structs.insert(s_name.clone());
        }
        Expr::GenericCall(callee, type_args, args) => {
            for t in type_args {
                collect_type_mentions(t, out_structs);
            }
            scan_raw_struct_mentions_expr(callee, in_raw_context, out_structs);
            for a in args {
                scan_raw_struct_mentions_expr(a, in_raw_context, out_structs);
            }
        }
        Expr::TypeCast(inner, ty, _) => {
            if matches!(ty, TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _) | TypeNode::Nullable(_)) {
                collect_type_mentions(ty, out_structs);
            }
            scan_raw_struct_mentions_expr(inner, in_raw_context, out_structs);
        }
        Expr::StructInst(name, pairs, _) => {
            if in_raw_context {
                out_structs.insert(name.clone());
            }
            for (_, v) in pairs {
                scan_raw_struct_mentions_expr(v, in_raw_context, out_structs);
            }
        }
        Expr::Function(params, ret, body, _, _) => {
            let fn_raw = in_raw_context || stmt_contains_raw_features(body);
            for p in params {
                if let Some(ref ty) = p.ty {
                    if fn_raw || matches!(ty, TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _) | TypeNode::Nullable(_)) {
                        collect_type_mentions(ty, out_structs);
                    }
                }
            }
            if let Some(r_ty) = ret {
                if fn_raw || matches!(r_ty, TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _) | TypeNode::Nullable(_)) {
                    collect_type_mentions(r_ty, out_structs);
                }
            }
            scan_raw_struct_mentions_stmt(body, fn_raw, out_structs);
        }
        Expr::Binary(l, _, r) | Expr::Logical(l, _, r) => {
            scan_raw_struct_mentions_expr(l, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(r, in_raw_context, out_structs);
        }
        Expr::Ternary(c, t, e) => {
            scan_raw_struct_mentions_expr(c, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(t, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(e, in_raw_context, out_structs);
        }
        Expr::Unary(_, e)
        | Expr::Prefix(_, e)
        | Expr::Postfix(_, e)
        | Expr::Assign(_, e, _)
        | Expr::Get(e, _)
        | Expr::Deref(e, _)
        | Expr::AddrOf(e, _)
        | Expr::Await(e)
        | Expr::New(e)
        | Expr::Spawn(e) => scan_raw_struct_mentions_expr(e, in_raw_context, out_structs),
        Expr::Set(o, _, v) | Expr::GetIndex(o, v) => {
            scan_raw_struct_mentions_expr(o, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(v, in_raw_context, out_structs);
        }
        Expr::SetDeref(p, v, _) => {
            scan_raw_struct_mentions_expr(p, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(v, in_raw_context, out_structs);
        }
        Expr::SetIndex(o, i, v) => {
            scan_raw_struct_mentions_expr(o, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(i, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(v, in_raw_context, out_structs);
        }
        Expr::Call(callee, args) => {
            scan_raw_struct_mentions_expr(callee, in_raw_context, out_structs);
            for a in args {
                scan_raw_struct_mentions_expr(a, in_raw_context, out_structs);
            }
        }
        Expr::Slice(o, s, e) => {
            scan_raw_struct_mentions_expr(o, in_raw_context, out_structs);
            if let Some(se) = s {
                scan_raw_struct_mentions_expr(se, in_raw_context, out_structs);
            }
            if let Some(ee) = e {
                scan_raw_struct_mentions_expr(ee, in_raw_context, out_structs);
            }
        }
        Expr::Array(items) => {
            for item in items {
                scan_raw_struct_mentions_expr(item, in_raw_context, out_structs);
            }
        }
        Expr::Object(pairs) => {
            for (_, v) in pairs {
                scan_raw_struct_mentions_expr(v, in_raw_context, out_structs);
            }
        }
        Expr::Literal(_) | Expr::Variable(_, _) => {}
    }
}

fn scan_raw_struct_mentions_stmt(stmt: &Stmt, in_raw_context: bool, out_structs: &mut HashSet<String>) {
    match stmt {
        Stmt::RawBlock(body, _)
        | Stmt::Concurrent(body)
        | Stmt::Sync(body) => {
            scan_raw_struct_mentions_stmt(body, matches!(stmt, Stmt::RawBlock(_, _)) || in_raw_context, out_structs);
        }
        Stmt::Defer(body, _) | Stmt::ErrDefer(body, _) | Stmt::Export(body) => {
            scan_raw_struct_mentions_stmt(body, in_raw_context, out_structs);
        }
        Stmt::Block(stmts) => {
            for s in stmts {
                scan_raw_struct_mentions_stmt(s, in_raw_context, out_structs);
            }
        }
        Stmt::If(c, t, e) => {
            scan_raw_struct_mentions_expr(c, in_raw_context, out_structs);
            scan_raw_struct_mentions_stmt(t, in_raw_context, out_structs);
            if let Some(eb) = e {
                scan_raw_struct_mentions_stmt(eb, in_raw_context, out_structs);
            }
        }
        Stmt::While(c, b) => {
            scan_raw_struct_mentions_expr(c, in_raw_context, out_structs);
            scan_raw_struct_mentions_stmt(b, in_raw_context, out_structs);
        }
        Stmt::For(_, s, e, b) => {
            scan_raw_struct_mentions_expr(s, in_raw_context, out_structs);
            scan_raw_struct_mentions_expr(e, in_raw_context, out_structs);
            scan_raw_struct_mentions_stmt(b, in_raw_context, out_structs);
        }
        Stmt::ForIn(_, iter, b) => {
            scan_raw_struct_mentions_expr(iter, in_raw_context, out_structs);
            scan_raw_struct_mentions_stmt(b, in_raw_context, out_structs);
        }
        Stmt::Switch(t, cases, def) => {
            scan_raw_struct_mentions_expr(t, in_raw_context, out_structs);
            for c in cases {
                for v in &c.values {
                    scan_raw_struct_mentions_expr(v, in_raw_context, out_structs);
                }
                scan_raw_struct_mentions_stmt(&c.body, in_raw_context, out_structs);
            }
            if let Some(db) = def {
                scan_raw_struct_mentions_stmt(db, in_raw_context, out_structs);
            }
        }
        Stmt::Try(tb, cb, fb) => {
            scan_raw_struct_mentions_stmt(tb, in_raw_context, out_structs);
            if let Some((_, cbody)) = cb {
                scan_raw_struct_mentions_stmt(cbody, in_raw_context, out_structs);
            }
            if let Some(fbody) = fb {
                scan_raw_struct_mentions_stmt(fbody, in_raw_context, out_structs);
            }
        }
        Stmt::VarDecl(_, ty_ann, _, expr, _) => {
            if let Some(ty) = ty_ann {
                if in_raw_context
                    || matches!(
                        ty,
                        TypeNode::Pointer(_)
                            | TypeNode::Slice(_)
                            | TypeNode::FixedArray(_, _)
                            | TypeNode::Nullable(_)
                    )
                {
                    collect_type_mentions(ty, out_structs);
                }
            }
            scan_raw_struct_mentions_expr(expr, in_raw_context, out_structs);
        }
        Stmt::Expr(e) | Stmt::Print(e) | Stmt::Throw(e) | Stmt::Return(Some(e), _) => {
            scan_raw_struct_mentions_expr(e, in_raw_context, out_structs);
        }
        Stmt::Struct(s_name, _, _, methods, _) => {
            for (_, _, body) in methods {
                if stmt_contains_raw_features(body) {
                    out_structs.insert(s_name.clone());
                }
                scan_raw_struct_mentions_stmt(body, in_raw_context, out_structs);
            }
        }
        Stmt::TypeAlias(_, _, ty, _) => {
            if matches!(ty, TypeNode::Pointer(_) | TypeNode::Slice(_) | TypeNode::FixedArray(_, _)) {
                collect_type_mentions(ty, out_structs);
            }
        }
        _ => {}
    }
}

fn collect_addr_taken_expr(expr: &Expr, out: &mut HashSet<String>) {
    match expr {
        Expr::AddrOf(inner, _) => {
            if let Expr::Variable(name, _) = inner.as_ref() {
                out.insert(name.clone());
            } else {
                collect_addr_taken_expr(inner, out);
            }
        }
        Expr::Function(_, _, _, _, _) => {}
        Expr::Binary(l, _, r) | Expr::Logical(l, _, r) => {
            collect_addr_taken_expr(l, out);
            collect_addr_taken_expr(r, out);
        }
        Expr::Ternary(c, t, e) => {
            collect_addr_taken_expr(c, out);
            collect_addr_taken_expr(t, out);
            collect_addr_taken_expr(e, out);
        }
        Expr::Unary(_, e)
        | Expr::Prefix(_, e)
        | Expr::Postfix(_, e)
        | Expr::Assign(_, e, _)
        | Expr::Get(e, _)
        | Expr::Deref(e, _)
        | Expr::TypeCast(e, _, _)
        | Expr::Await(e)
        | Expr::New(e)
        | Expr::Spawn(e) => collect_addr_taken_expr(e, out),
        Expr::Set(o, _, v) | Expr::GetIndex(o, v) => {
            collect_addr_taken_expr(o, out);
            collect_addr_taken_expr(v, out);
        }
        Expr::SetDeref(p, v, _) => {
            collect_addr_taken_expr(p, out);
            collect_addr_taken_expr(v, out);
        }
        Expr::SetIndex(o, i, v) => {
            collect_addr_taken_expr(o, out);
            collect_addr_taken_expr(i, out);
            collect_addr_taken_expr(v, out);
        }
        Expr::Call(callee, args) | Expr::GenericCall(callee, _, args) => {
            collect_addr_taken_expr(callee, out);
            for a in args {
                collect_addr_taken_expr(a, out);
            }
        }
        Expr::Slice(o, s, e) => {
            collect_addr_taken_expr(o, out);
            if let Some(se) = s {
                collect_addr_taken_expr(se, out);
            }
            if let Some(ee) = e {
                collect_addr_taken_expr(ee, out);
            }
        }
        Expr::Array(items) => {
            for item in items {
                collect_addr_taken_expr(item, out);
            }
        }
        Expr::Object(pairs) | Expr::StructInst(_, pairs, _) => {
            for (_, v) in pairs {
                collect_addr_taken_expr(v, out);
            }
        }
        _ => {}
    }
}

pub(crate) fn collect_addr_taken_in_stmt(stmt: &Stmt, out: &mut HashSet<String>) {
    match stmt {
        Stmt::Block(stmts) => {
            for s in stmts {
                collect_addr_taken_in_stmt(s, out);
            }
        }
        Stmt::RawBlock(body, _)
        | Stmt::Concurrent(body)
        | Stmt::Sync(body)
        | Stmt::Defer(body, _)
        | Stmt::ErrDefer(body, _)
        | Stmt::Export(body) => {
            collect_addr_taken_in_stmt(body, out);
        }
        Stmt::If(c, t, e) => {
            collect_addr_taken_expr(c, out);
            collect_addr_taken_in_stmt(t, out);
            if let Some(eb) = e {
                collect_addr_taken_in_stmt(eb, out);
            }
        }
        Stmt::While(c, b) => {
            collect_addr_taken_expr(c, out);
            collect_addr_taken_in_stmt(b, out);
        }
        Stmt::For(_, s, e, b) => {
            collect_addr_taken_expr(s, out);
            collect_addr_taken_expr(e, out);
            collect_addr_taken_in_stmt(b, out);
        }
        Stmt::ForIn(_, iter, b) => {
            collect_addr_taken_expr(iter, out);
            collect_addr_taken_in_stmt(b, out);
        }
        Stmt::Switch(t, cases, def) => {
            collect_addr_taken_expr(t, out);
            for c in cases {
                for v in &c.values {
                    collect_addr_taken_expr(v, out);
                }
                collect_addr_taken_in_stmt(&c.body, out);
            }
            if let Some(db) = def {
                collect_addr_taken_in_stmt(db, out);
            }
        }
        Stmt::Try(tb, cb, fb) => {
            collect_addr_taken_in_stmt(tb, out);
            if let Some((_, cbody)) = cb {
                collect_addr_taken_in_stmt(cbody, out);
            }
            if let Some(fbody) = fb {
                collect_addr_taken_in_stmt(fbody, out);
            }
        }
        Stmt::VarDecl(_, _, _, expr, _) => collect_addr_taken_expr(expr, out),
        Stmt::Expr(e) | Stmt::Print(e) | Stmt::Throw(e) | Stmt::Return(Some(e), _) => {
            collect_addr_taken_expr(e, out);
        }
        _ => {}
    }
}

pub(crate) fn collect_addr_taken_stmt_set(stmt: &Stmt) -> HashSet<String> {
    let mut out = HashSet::new();
    collect_addr_taken_in_stmt(stmt, &mut out);
    out
}

fn collect_addr_taken_all_expr(expr: &Expr, out: &mut HashSet<String>) {
    match expr {
        Expr::AddrOf(inner, _) => {
            if let Expr::Variable(name, _) = inner.as_ref() {
                out.insert(name.clone());
            } else {
                collect_addr_taken_all_expr(inner, out);
            }
        }
        Expr::Function(_, _, body, _, _) => collect_addr_taken_all_stmt(body, out),
        Expr::Binary(l, _, r) | Expr::Logical(l, _, r) => {
            collect_addr_taken_all_expr(l, out);
            collect_addr_taken_all_expr(r, out);
        }
        Expr::Ternary(c, t, e) => {
            collect_addr_taken_all_expr(c, out);
            collect_addr_taken_all_expr(t, out);
            collect_addr_taken_all_expr(e, out);
        }
        Expr::Unary(_, e)
        | Expr::Prefix(_, e)
        | Expr::Postfix(_, e)
        | Expr::Assign(_, e, _)
        | Expr::Get(e, _)
        | Expr::Deref(e, _)
        | Expr::TypeCast(e, _, _)
        | Expr::Await(e)
        | Expr::New(e)
        | Expr::Spawn(e) => collect_addr_taken_all_expr(e, out),
        Expr::Set(o, _, v) | Expr::GetIndex(o, v) => {
            collect_addr_taken_all_expr(o, out);
            collect_addr_taken_all_expr(v, out);
        }
        Expr::SetDeref(p, v, _) => {
            collect_addr_taken_all_expr(p, out);
            collect_addr_taken_all_expr(v, out);
        }
        Expr::SetIndex(o, i, v) => {
            collect_addr_taken_all_expr(o, out);
            collect_addr_taken_all_expr(i, out);
            collect_addr_taken_all_expr(v, out);
        }
        Expr::Call(callee, args) | Expr::GenericCall(callee, _, args) => {
            collect_addr_taken_all_expr(callee, out);
            for a in args {
                collect_addr_taken_all_expr(a, out);
            }
        }
        Expr::Slice(o, s, e) => {
            collect_addr_taken_all_expr(o, out);
            if let Some(se) = s {
                collect_addr_taken_all_expr(se, out);
            }
            if let Some(ee) = e {
                collect_addr_taken_all_expr(ee, out);
            }
        }
        Expr::Array(items) => {
            for item in items {
                collect_addr_taken_all_expr(item, out);
            }
        }
        Expr::Object(pairs) | Expr::StructInst(_, pairs, _) => {
            for (_, v) in pairs {
                collect_addr_taken_all_expr(v, out);
            }
        }
        _ => {}
    }
}

fn collect_addr_taken_all_stmt(stmt: &Stmt, out: &mut HashSet<String>) {
    match stmt {
        Stmt::Block(stmts) => {
            for s in stmts {
                collect_addr_taken_all_stmt(s, out);
            }
        }
        Stmt::RawBlock(body, _)
        | Stmt::Concurrent(body)
        | Stmt::Sync(body)
        | Stmt::Defer(body, _)
        | Stmt::ErrDefer(body, _)
        | Stmt::Export(body) => collect_addr_taken_all_stmt(body, out),
        Stmt::If(c, t, e) => {
            collect_addr_taken_all_expr(c, out);
            collect_addr_taken_all_stmt(t, out);
            if let Some(eb) = e {
                collect_addr_taken_all_stmt(eb, out);
            }
        }
        Stmt::While(c, b) => {
            collect_addr_taken_all_expr(c, out);
            collect_addr_taken_all_stmt(b, out);
        }
        Stmt::For(_, s, e, b) => {
            collect_addr_taken_all_expr(s, out);
            collect_addr_taken_all_expr(e, out);
            collect_addr_taken_all_stmt(b, out);
        }
        Stmt::ForIn(_, iter, b) => {
            collect_addr_taken_all_expr(iter, out);
            collect_addr_taken_all_stmt(b, out);
        }
        Stmt::Switch(t, cases, def) => {
            collect_addr_taken_all_expr(t, out);
            for c in cases {
                for v in &c.values {
                    collect_addr_taken_all_expr(v, out);
                }
                collect_addr_taken_all_stmt(&c.body, out);
            }
            if let Some(db) = def {
                collect_addr_taken_all_stmt(db, out);
            }
        }
        Stmt::Try(tb, cb, fb) => {
            collect_addr_taken_all_stmt(tb, out);
            if let Some((_, cbody)) = cb {
                collect_addr_taken_all_stmt(cbody, out);
            }
            if let Some(fbody) = fb {
                collect_addr_taken_all_stmt(fbody, out);
            }
        }
        Stmt::Struct(_, _, _, methods, _) => {
            for (_, _, m_body) in methods {
                collect_addr_taken_all_stmt(m_body, out);
            }
        }
        Stmt::VarDecl(_, _, _, expr, _) => collect_addr_taken_all_expr(expr, out),
        Stmt::Expr(e) | Stmt::Print(e) | Stmt::Throw(e) | Stmt::Return(Some(e), _) => {
            collect_addr_taken_all_expr(e, out);
        }
        _ => {}
    }
}

pub(crate) fn collect_addr_taken_globals(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    for s in stmts {
        collect_addr_taken_all_stmt(s, &mut out);
    }
    out
}

pub(crate) fn collect_addr_taken_in_stmts(stmts: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    for s in stmts {
        collect_addr_taken_in_stmt(s, &mut out);
    }
    out
}

fn builtin_struct_field_layout(type_name: &str, field: &str) -> Option<(usize, TypeNode)> {
    match (type_name, field) {
        ("RawStr", "ptr") => Some((0, TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::U8))))),
        ("RawStr", "len") => Some((8, TypeNode::Primitive(PrimitiveType::Usize))),
        ("RawStr", "cap") => Some((16, TypeNode::Primitive(PrimitiveType::Usize))),
        ("RawVec", "ptr") => Some((0, TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::Void))))),
        ("RawVec", "len") => Some((8, TypeNode::Primitive(PrimitiveType::Usize))),
        ("RawVec", "cap") => Some((16, TypeNode::Primitive(PrimitiveType::Usize))),
        ("FixedBuffer", "ptr") => Some((0, TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::U8))))),
        ("FixedBuffer", "len") => Some((8, TypeNode::Primitive(PrimitiveType::Usize))),
        ("FixedBuffer", "offset") => Some((16, TypeNode::Primitive(PrimitiveType::Usize))),
        _ => None,
    }
}

impl Compiler {
    pub(crate) fn compute_raw_structs(&self, stmts: &[Stmt]) -> HashSet<String> {
        let mut mentions = HashSet::new();
        for s in stmts {
            scan_raw_struct_mentions_stmt(s, false, &mut mentions);
        }

        let layout_map = self.build_layout_map();
        let mut result = HashSet::new();
        let mut visiting = HashSet::new();

        for (s_name, info) in &self.structs {
            visiting.clear();
            let Ok(layout) = compute_struct_layout(s_name, &layout_map, &mut visiting) else {
                continue;
            };
            if !layout.is_unmanaged {
                continue;
            }
            let has_explicit_raw = info.fields.iter().any(|(_, ty_str)| {
                let ty = TypeNode::from_type_str(ty_str);
                let mut seen = HashSet::new();
                type_node_has_explicit_raw_spec(&ty, &self.type_aliases, &mut seen)
            });
            if has_explicit_raw || mentions.contains(s_name) {
                result.insert(s_name.clone());
            }
        }

        // Transitively mark unmanaged child structs referenced by raw structs.
        loop {
            let mut added = false;
            for (s_name, info) in &self.structs {
                if !result.contains(s_name) {
                    continue;
                }
                for parent in &info.composed {
                    if self.structs.contains_key(parent) && !result.contains(parent) {
                        visiting.clear();
                        if compute_struct_layout(parent, &layout_map, &mut visiting)
                            .is_ok_and(|l| l.is_unmanaged)
                        {
                            result.insert(parent.clone());
                            added = true;
                        }
                    }
                }
                for (_, ty_str) in &info.fields {
                    let mut nested = HashSet::new();
                    collect_type_mentions(&TypeNode::from_type_str(ty_str), &mut nested);
                    for dep in nested {
                        if self.structs.contains_key(&dep) && !result.contains(&dep) {
                            visiting.clear();
                            if compute_struct_layout(&dep, &layout_map, &mut visiting)
                                .is_ok_and(|l| l.is_unmanaged)
                            {
                                result.insert(dep);
                                added = true;
                            }
                        }
                    }
                }
            }
            if !added {
                break;
            }
        }
        result
    }

    pub(crate) fn build_layout_map(&self) -> HashMap<String, StructLayoutInput> {
        let mut map = HashMap::with_capacity(self.structs.len());
        for (name, info) in &self.structs {
            let fields = info
                .fields
                .iter()
                .map(|(f_name, f_ty)| (f_name.clone(), TypeNode::from_type_str(f_ty)))
                .collect();
            map.insert(
                name.clone(),
                StructLayoutInput {
                    composed: info.composed.clone(),
                    fields,
                },
            );
        }
        map
    }

    pub(crate) fn struct_byte_layout(&self, name: &str) -> Option<StructByteLayout> {
        let map = self.build_layout_map();
        let mut visiting = HashSet::new();
        compute_struct_layout(name, &map, &mut visiting).ok()
    }

    pub(crate) fn type_byte_layout(&self, ty: &TypeNode) -> Option<TypeByteLayout> {
        let resolved = self.resolve_alias_type(ty);
        let map = self.build_layout_map();
        let mut visiting = HashSet::new();
        compute_type_layout(&resolved, &map, &mut visiting).ok()
    }

    pub(crate) fn resolve_alias_type(&self, ty: &TypeNode) -> TypeNode {
        let mut cur = ty.clone();
        let mut guard = 0;
        while let TypeNode::Named(ref name, _) = cur {
            if let Some(aliased) = self.type_aliases.get(name) {
                cur = aliased.clone();
                guard += 1;
                if guard > 16 {
                    break;
                }
            } else {
                break;
            }
        }
        cur
    }

    pub(crate) fn scalar_kind_of_type(&self, ty: &TypeNode) -> Option<RawScalarKind> {
        let resolved = self.resolve_alias_type(ty);
        match resolved {
            TypeNode::Primitive(p) => match p {
                PrimitiveType::I8 => Some(RawScalarKind::I8),
                PrimitiveType::U8 => Some(RawScalarKind::U8),
                PrimitiveType::I16 => Some(RawScalarKind::I16),
                PrimitiveType::U16 => Some(RawScalarKind::U16),
                PrimitiveType::I32 => Some(RawScalarKind::I32),
                PrimitiveType::U32 => Some(RawScalarKind::U32),
                PrimitiveType::I64 | PrimitiveType::Int | PrimitiveType::Isize => {
                    Some(RawScalarKind::I64)
                }
                PrimitiveType::U64 | PrimitiveType::Usize => Some(RawScalarKind::U64),
                PrimitiveType::F32 => Some(RawScalarKind::F32),
                PrimitiveType::F64 | PrimitiveType::Float | PrimitiveType::Number => {
                    Some(RawScalarKind::F64)
                }
                PrimitiveType::Bool => Some(RawScalarKind::Bool),
                PrimitiveType::Str => Some(RawScalarKind::StrSlice),
                PrimitiveType::String
                | PrimitiveType::Void
                | PrimitiveType::Null
                | PrimitiveType::Any
                | PrimitiveType::Unknown
                | PrimitiveType::Never => None,
            },
            TypeNode::Pointer(_) => Some(RawScalarKind::Ptr),
            TypeNode::Nullable(inner) => {
                if matches!(*inner, TypeNode::Pointer(_)) {
                    Some(RawScalarKind::Ptr)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn is_raw_struct(&self, name: &str) -> bool {
        self.raw_structs.contains(name)
    }

    pub(crate) fn unwrap_pointer_target<'a>(&'a self, ty: &'a TypeNode) -> Option<TypeNode> {
        let resolved = self.resolve_alias_type(ty);
        match resolved {
            TypeNode::Pointer(inner) => Some(*inner),
            TypeNode::Nullable(inner) => match *inner {
                TypeNode::Pointer(target) => Some(*target),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn infer_type_node(&self, expr: &Expr) -> Option<TypeNode> {
        match expr {
            Expr::Literal(lit) => match lit {
                LiteralValue::Null => Some(TypeNode::Primitive(PrimitiveType::Null)),
                LiteralValue::Boolean(_) => Some(TypeNode::Primitive(PrimitiveType::Bool)),
                LiteralValue::String(_) if self.in_raw_block => {
                    Some(TypeNode::Primitive(PrimitiveType::Str))
                }
                _ => None,
            },
            Expr::Variable(name, _) => {
                if let Some(local) = self.locals.iter().rev().find(|l| &l.name == name) {
                    return local.ty.as_deref().map(TypeNode::from_type_str);
                }
                if let Some((_, _, _, ty_opt)) =
                    self.upvalue_names.iter().find(|(u, _, _, _)| u == name)
                {
                    return ty_opt.as_deref().map(TypeNode::from_type_str);
                }
                if let Some(ty) = self.global_types.get(name) {
                    if !ty.starts_with("function:") {
                        return Some(TypeNode::from_type_str(ty));
                    }
                }
                None
            }
            Expr::TypeCast(_, ty, _) => Some(self.resolve_alias_type(ty)),
            Expr::StructInst(name, _, _) => Some(TypeNode::Named(name.clone(), Vec::new())),
            Expr::AddrOf(inner, _) => {
                let inner_ty = self.infer_type_node(inner)?;
                Some(TypeNode::Pointer(Box::new(inner_ty)))
            }
            Expr::Deref(inner, _) => {
                let inner_ty = self.infer_type_node(inner)?;
                self.unwrap_pointer_target(&inner_ty)
            }
            Expr::GetIndex(arr, _) => {
                let arr_ty = self.infer_type_node(arr)?;
                let resolved = self.resolve_alias_type(&arr_ty);
                match resolved {
                    TypeNode::Pointer(inner)
                    | TypeNode::Slice(inner)
                    | TypeNode::FixedArray(inner, _)
                    | TypeNode::Array(inner) => Some(*inner),
                    TypeNode::Nullable(inner) => match *inner {
                        TypeNode::Pointer(target) => Some(*target),
                        _ => None,
                    },
                    TypeNode::Primitive(PrimitiveType::Str) => {
                        Some(TypeNode::Primitive(PrimitiveType::U8))
                    }
                    TypeNode::Named(ref s_name, ref type_args) if s_name == "RawVec" => {
                        type_args.first().cloned()
                    }
                    _ => None,
                }
            }
            Expr::Slice(arr, _, _) => {
                let arr_ty = self.infer_type_node(arr)?;
                let resolved = self.resolve_alias_type(&arr_ty);
                match resolved {
                    TypeNode::Primitive(PrimitiveType::Str)
                    | TypeNode::Primitive(PrimitiveType::String) => {
                        Some(TypeNode::Primitive(PrimitiveType::Str))
                    }
                    TypeNode::Pointer(inner)
                    | TypeNode::Slice(inner)
                    | TypeNode::FixedArray(inner, _)
                    | TypeNode::Array(inner) => Some(TypeNode::Slice(inner)),
                    _ => None,
                }
            }
            Expr::Get(obj, field) => {
                let obj_ty = self.infer_type_node(obj)?;
                let target_ty = self.unwrap_pointer_target(&obj_ty).unwrap_or(obj_ty);
                let resolved = self.resolve_alias_type(&target_ty);
                match resolved {
                    TypeNode::Named(ref s_name, ref type_args) => {
                        if s_name == "RawVec" && field == "ptr" {
                            if let Some(elem) = type_args.first() {
                                return Some(TypeNode::Pointer(Box::new(elem.clone())));
                            }
                        }
                        if let Some((_, f_ty)) = builtin_struct_field_layout(s_name, field) {
                            return Some(f_ty);
                        }
                        let info = self.structs.get(s_name)?;
                        let (_, ty_str) = info.fields.iter().find(|(n, _)| n == field)?;
                        Some(TypeNode::from_type_str(ty_str))
                    }
                    TypeNode::Primitive(PrimitiveType::Str) => match field.as_str() {
                        "len" => Some(TypeNode::Primitive(PrimitiveType::Usize)),
                        "ptr" => Some(TypeNode::Pointer(Box::new(TypeNode::Primitive(PrimitiveType::U8)))),
                        _ => None,
                    },
                    TypeNode::Slice(elem) | TypeNode::FixedArray(elem, _) => match field.as_str() {
                        "len" => Some(TypeNode::Primitive(PrimitiveType::Usize)),
                        "ptr" => Some(TypeNode::Pointer(elem)),
                        _ => None,
                    },
                    _ => None,
                }
            }
            Expr::GenericCall(callee, type_args, _) => {
                if let Expr::Get(obj, method) = callee.as_ref() {
                    if let Expr::Variable(v, _) = obj.as_ref() {
                        if v == "Memory"
                            && matches!(method.as_str(), "alloc" | "zeroed" | "realloc")
                            && type_args.len() == 1
                        {
                            return Some(TypeNode::Pointer(Box::new(type_args[0].clone())));
                        }
                        if v_is_raw_vec(obj) && matches!(method.as_str(), "init" | "withCapacity") {
                            return Some(TypeNode::Named("RawVec".to_string(), type_args.clone()));
                        }
                    }
                    if method == "alloc" && type_args.len() == 1 {
                        let ptr_ty = TypeNode::Pointer(Box::new(type_args[0].clone()));
                        if let Some(target_ty) = self.infer_type_node(obj) {
                            if self.is_raw_struct_or_ptr(&target_ty).as_deref() == Some("FixedBuffer") {
                                return Some(TypeNode::Nullable(Box::new(ptr_ty)));
                            }
                        }
                        return Some(ptr_ty);
                    }
                }
                self.infer_call_return_type(callee)
            }
            Expr::Call(callee, _) => {
                if let Expr::Get(obj, method) = callee.as_ref() {
                    if let Expr::Variable(v, _) = obj.as_ref() {
                        match (v.as_str(), method.as_str()) {
                            ("Memory", "alloc" | "zeroed" | "realloc") => {
                                return Some(TypeNode::Pointer(Box::new(TypeNode::Primitive(
                                    PrimitiveType::Void,
                                ))));
                            }
                            ("String", "concat" | "fromSlice") => {
                                return Some(TypeNode::Named("RawStr".to_string(), Vec::new()));
                            }
                            ("Arena", "new") => {
                                return Some(TypeNode::Named("Arena".to_string(), Vec::new()));
                            }
                            ("FixedBuffer", "init") => {
                                return Some(TypeNode::Named("FixedBuffer".to_string(), Vec::new()));
                            }
                            ("DebugAllocator", "leakCount" | "liveBytes") => {
                                return Some(TypeNode::Primitive(PrimitiveType::Usize));
                            }
                            _ => {}
                        }
                    }
                    if let Some(obj_ty) = self.infer_type_node(obj) {
                        let inner_ty = self.unwrap_pointer_target(&obj_ty).unwrap_or(obj_ty);
                        if let TypeNode::Named(ref s_name, ref type_args) = self.resolve_alias_type(&inner_ty) {
                            if s_name == "RawStr" && method == "asStr" {
                                return Some(TypeNode::Primitive(PrimitiveType::Str));
                            }
                            if s_name == "Arena" && method == "alloc" {
                                return Some(TypeNode::Pointer(Box::new(TypeNode::Primitive(
                                    PrimitiveType::Void,
                                ))));
                            }
                            if s_name == "FixedBuffer" && method == "alloc" {
                                return Some(TypeNode::Nullable(Box::new(TypeNode::Pointer(Box::new(
                                    TypeNode::Primitive(PrimitiveType::Void),
                                )))));
                            }
                            if s_name == "RawVec" {
                                let elem_ty = type_args
                                    .first()
                                    .cloned()
                                    .unwrap_or(TypeNode::Primitive(PrimitiveType::Any));
                                if method == "pop" {
                                    return Some(elem_ty);
                                }
                                if method == "asSlice" {
                                    return Some(TypeNode::Slice(Box::new(elem_ty)));
                                }
                            }
                        }
                    }
                }
                self.infer_call_return_type(callee)
            }
            Expr::Binary(left, op, _)
                if matches!(op, TokenType::Plus | TokenType::Minus) =>
            {
                let lty = self.infer_type_node(left)?;
                if self.unwrap_pointer_target(&lty).is_some() {
                    Some(lty)
                } else {
                    None
                }
            }
            Expr::Assign(_, rhs, _) | Expr::New(rhs) => self.infer_type_node(rhs),
            Expr::SizeOf(_, _) | Expr::AlignOf(_, _) | Expr::OffsetOf(_, _, _) => {
                Some(TypeNode::Primitive(PrimitiveType::Usize))
            }
            _ => None,
        }
    }

    fn infer_call_return_type(&self, callee: &Expr) -> Option<TypeNode> {
        if let Expr::Variable(fn_name, _) = callee {
            if self.structs.contains_key(fn_name) {
                return Some(TypeNode::Named(fn_name.clone(), Vec::new()));
            }
            if let Some(ret) = self.aot_func_returns.get(fn_name) {
                return Some(TypeNode::from_type_str(ret));
            }
            if let Some(ty) = self.global_types.get(fn_name) {
                if let Some(ret) = ty.strip_prefix("function:") {
                    return Some(TypeNode::from_type_str(ret));
                }
            }
        }
        None
    }

    fn is_raw_struct_or_ptr(&self, ty: &TypeNode) -> Option<String> {
        let resolved = self.resolve_alias_type(ty);
        match resolved {
            TypeNode::Named(s_name, _) => {
                if self.raw_structs.contains(&s_name) || builtin_type_layout(&s_name).is_some() {
                    Some(s_name)
                } else {
                    None
                }
            }
            TypeNode::Pointer(inner) => self.is_raw_struct_or_ptr(&inner),
            TypeNode::Nullable(inner) => match *inner {
                TypeNode::Pointer(target) => self.is_raw_struct_or_ptr(&target),
                _ => None,
            },
            _ => None,
        }
    }

    pub(crate) fn resolve_raw_access<'a>(&self, expr: &'a Expr) -> Option<RawAccess<'a>> {
        match expr {
            Expr::Deref(inner, _) => {
                let inner_ty = self.infer_type_node(inner)?;
                let target_ty = self.unwrap_pointer_target(&inner_ty)?;
                Some(RawAccess {
                    base_expr: inner,
                    index_expr: None,
                    field_offset: 0,
                    target_type: target_ty,
                })
            }
            Expr::GetIndex(arr_expr, idx_expr) => self.resolve_raw_index_access(arr_expr, idx_expr),
            Expr::Get(obj_expr, field_name) => {
                self.resolve_raw_field_access(obj_expr, field_name)
            }
            _ => None,
        }
    }

    pub(crate) fn resolve_raw_field_access<'a>(
        &self,
        obj_expr: &'a Expr,
        field_name: &str,
    ) -> Option<RawAccess<'a>> {
        if matches!(
            obj_expr,
            Expr::Get(_, _) | Expr::GetIndex(_, _) | Expr::Deref(_, _)
        ) {
            if let Some(parent) = self.resolve_raw_access(obj_expr) {
                let parent_resolved = self.resolve_alias_type(&parent.target_type);
                match parent_resolved {
                    TypeNode::Named(ref s_name, _) => {
                        if let Some((f_off, f_ty)) =
                            builtin_struct_field_layout(s_name, field_name)
                        {
                            return Some(RawAccess {
                                base_expr: parent.base_expr,
                                index_expr: parent.index_expr,
                                field_offset: parent.field_offset + f_off,
                                target_type: f_ty,
                            });
                        }
                        if self.raw_structs.contains(s_name) {
                            let layout = self.struct_byte_layout(s_name)?;
                            let field_layout =
                                layout.fields.iter().find(|f| &f.name == field_name)?;
                            return Some(RawAccess {
                                base_expr: parent.base_expr,
                                index_expr: parent.index_expr,
                                field_offset: parent.field_offset + field_layout.offset,
                                target_type: field_layout.ty.clone(),
                            });
                        }
                    }
                    TypeNode::Primitive(PrimitiveType::Str) => {
                        if field_name == "ptr" {
                            return Some(RawAccess {
                                base_expr: parent.base_expr,
                                index_expr: parent.index_expr,
                                field_offset: parent.field_offset,
                                target_type: TypeNode::Pointer(Box::new(TypeNode::Primitive(
                                    PrimitiveType::U8,
                                ))),
                            });
                        }
                        if field_name == "len" {
                            return Some(RawAccess {
                                base_expr: parent.base_expr,
                                index_expr: parent.index_expr,
                                field_offset: parent.field_offset + 8,
                                target_type: TypeNode::Primitive(PrimitiveType::Usize),
                            });
                        }
                    }
                    TypeNode::Slice(elem) => {
                        if field_name == "ptr" {
                            return Some(RawAccess {
                                base_expr: parent.base_expr,
                                index_expr: parent.index_expr,
                                field_offset: parent.field_offset,
                                target_type: TypeNode::Pointer(elem),
                            });
                        }
                        if field_name == "len" {
                            return Some(RawAccess {
                                base_expr: parent.base_expr,
                                index_expr: parent.index_expr,
                                field_offset: parent.field_offset + 8,
                                target_type: TypeNode::Primitive(PrimitiveType::Usize),
                            });
                        }
                    }
                    _ => {}
                }
                if self.unwrap_pointer_target(&parent.target_type).is_none() {
                    return None;
                }
            }
        }

        let obj_ty = self.infer_type_node(obj_expr)?;
        if let Some(s_name) = self.is_raw_struct_or_ptr(&obj_ty) {
            if let Some((f_off, f_ty)) = builtin_struct_field_layout(&s_name, field_name) {
                return Some(RawAccess {
                    base_expr: obj_expr,
                    index_expr: None,
                    field_offset: f_off,
                    target_type: f_ty,
                });
            }
            let layout = self.struct_byte_layout(&s_name)?;
            let field_layout = layout.fields.iter().find(|f| &f.name == field_name)?;
            return Some(RawAccess {
                base_expr: obj_expr,
                index_expr: None,
                field_offset: field_layout.offset,
                target_type: field_layout.ty.clone(),
            });
        }

        let resolved_obj = self.resolve_alias_type(&obj_ty);
        if let TypeNode::Slice(elem) = resolved_obj {
            if field_name == "ptr" {
                return Some(RawAccess {
                    base_expr: obj_expr,
                    index_expr: None,
                    field_offset: 0,
                    target_type: TypeNode::Pointer(elem),
                });
            }
            if field_name == "len" {
                return Some(RawAccess {
                    base_expr: obj_expr,
                    index_expr: None,
                    field_offset: 8,
                    target_type: TypeNode::Primitive(PrimitiveType::Usize),
                });
            }
        }
        None
    }

    pub(crate) fn resolve_raw_index_access<'a>(
        &self,
        arr_expr: &'a Expr,
        idx_expr: &'a Expr,
    ) -> Option<RawAccess<'a>> {
        let arr_ty = self.infer_type_node(arr_expr)?;
        let resolved = self.resolve_alias_type(&arr_ty);
        if let Some(elem_ty) = match &resolved {
            TypeNode::Pointer(inner) => Some(inner.as_ref().clone()),
            TypeNode::Nullable(inner) => match inner.as_ref() {
                TypeNode::Pointer(t) => Some(t.as_ref().clone()),
                _ => None,
            },
            _ => None,
        } {
            let elem_size = self.type_byte_layout(&elem_ty)?.size.max(1);
            return Some(RawAccess {
                base_expr: arr_expr,
                index_expr: Some((idx_expr, elem_size)),
                field_offset: 0,
                target_type: elem_ty,
            });
        }
        if let TypeNode::FixedArray(elem_ty, _) = resolved {
            if let Some(parent) = self.resolve_raw_access(arr_expr) {
                if parent.index_expr.is_none() {
                    let elem_size = self.type_byte_layout(&elem_ty)?.size.max(1);
                    return Some(RawAccess {
                        base_expr: parent.base_expr,
                        index_expr: Some((idx_expr, elem_size)),
                        field_offset: parent.field_offset,
                        target_type: *elem_ty,
                    });
                }
            } else if matches!(arr_expr, Expr::Variable(_, _)) {
                let elem_size = self.type_byte_layout(&elem_ty)?.size.max(1);
                return Some(RawAccess {
                    base_expr: arr_expr,
                    index_expr: Some((idx_expr, elem_size)),
                    field_offset: 0,
                    target_type: *elem_ty,
                });
            }
        }
        None
    }

    fn emit_raw_op_meta(&mut self, meta: RawOpMeta) -> u32 {
        let idx = self.current_chunk().raw_ops.len();
        self.current_chunk().raw_ops.push(meta);
        idx as u32
    }

    pub(crate) fn compile_raw_access_parts(
        &mut self,
        access: &RawAccess<'_>,
        base_reg: usize,
        idx_reg: usize,
    ) -> Result<(), String> {
        self.compile_expr(access.base_expr, base_reg)?;
        if let Some((idx_expr, _)) = access.index_expr {
            self.compile_expr(idx_expr, idx_reg)?;
        }
        Ok(())
    }

    fn resolve_indirect_index_elem(&self, arr_expr: &Expr) -> Option<TypeNode> {
        let arr_ty = self.infer_type_node(arr_expr)?;
        let resolved = self.resolve_alias_type(&arr_ty);
        match resolved {
            TypeNode::Slice(elem_ty) => Some(*elem_ty),
            TypeNode::Named(ref s_name, ref type_args) if s_name == "RawVec" => {
                type_args.first().cloned()
            }
            _ => None,
        }
    }

    pub(crate) fn compile_raw_get(&mut self, expr: &Expr, dest: usize) -> Result<bool, String> {
        // Special case: indexing a `[]T` slice or `RawVec<T>` (`container[i]` or `container[i].field`).
        if let Expr::Get(target_obj, field) = expr {
            if let Expr::GetIndex(arr_expr, idx_expr) = target_obj.as_ref() {
                if let Some(elem_ty) = self.resolve_indirect_index_elem(arr_expr) {
                    if let TypeNode::Named(ref elem_struct, _) = self.resolve_alias_type(&elem_ty) {
                        if let Some(elem_layout) = self.struct_byte_layout(elem_struct) {
                            if let Some(field_layout) = elem_layout.fields.iter().find(|f| f.name == *field) {
                                let scratch = std::cmp::max(self.next_reg, dest + 1);
                                let data_ptr_reg = scratch;
                                let idx_reg = scratch + 1;
                                self.compile_expr(arr_expr, data_ptr_reg)?;
                                let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 0,
                                    kind: RawScalarKind::Ptr,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    data_ptr_reg as u8,
                                    data_ptr_reg as u8,
                                    0,
                                    ptr_meta,
                                );
                                self.compile_expr(idx_expr, idx_reg)?;
                                if let Some(kind) = self.scalar_kind_of_type(&field_layout.ty) {
                                    let meta = self.emit_raw_op_meta(RawOpMeta {
                                        elem_size: elem_layout.size_bytes.max(1),
                                        field_offset: field_layout.offset,
                                        kind,
                                        has_index: true,
                                    });
                                    self.current_chunk().write_instruction(
                                        OpCode::RawLoad,
                                        dest as u8,
                                        data_ptr_reg as u8,
                                        idx_reg as u8,
                                        meta,
                                    );
                                    return Ok(true);
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Expr::GetIndex(arr_expr, idx_expr) = expr {
            if let Some(elem_ty) = self.resolve_indirect_index_elem(arr_expr) {
                let elem_size = self.type_byte_layout(&elem_ty).map(|l| l.size).unwrap_or(8).max(1);
                let slice_reg = std::cmp::max(self.next_reg, dest + 1);
                let data_ptr_reg = slice_reg;
                let idx_reg = slice_reg + 1;
                self.compile_expr(arr_expr, slice_reg)?;
                let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                    elem_size: 0,
                    field_offset: 0,
                    kind: RawScalarKind::Ptr,
                    has_index: false,
                });
                self.current_chunk().write_instruction(
                    OpCode::RawLoad,
                    data_ptr_reg as u8,
                    slice_reg as u8,
                    0,
                    ptr_meta,
                );
                self.compile_expr(idx_expr, idx_reg)?;
                if let Some(kind) = self.scalar_kind_of_type(&elem_ty) {
                    let elem_meta = self.emit_raw_op_meta(RawOpMeta {
                        elem_size,
                        field_offset: 0,
                        kind,
                        has_index: true,
                    });
                    self.current_chunk().write_instruction(
                        OpCode::RawLoad,
                        dest as u8,
                        data_ptr_reg as u8,
                        idx_reg as u8,
                        elem_meta,
                    );
                } else {
                    self.current_chunk().write_instruction(
                        OpCode::RawPtrAdd,
                        dest as u8,
                        data_ptr_reg as u8,
                        idx_reg as u8,
                        elem_size as u32,
                    );
                }
                return Ok(true);
            }
        }

        let Some(access) = self.resolve_raw_access(expr) else {
            return Ok(false);
        };
        let base_reg = std::cmp::max(self.next_reg, dest + 1);
        let idx_reg = base_reg + 1;
        self.compile_raw_access_parts(&access, base_reg, idx_reg)?;

        if let Some(kind) = self.scalar_kind_of_type(&access.target_type) {
            let (elem_size, has_index) = match access.index_expr {
                Some((_, es)) => (es, true),
                None => (0, false),
            };
            let meta_idx = self.emit_raw_op_meta(RawOpMeta {
                elem_size,
                field_offset: access.field_offset,
                kind,
                has_index,
            });
            self.current_chunk().write_instruction(
                OpCode::RawLoad,
                dest as u8,
                base_reg as u8,
                if has_index { idx_reg as u8 } else { 0 },
                meta_idx,
            );
            return Ok(true);
        }

        // Non-scalar target (sub-struct or fixed array): compute pointer to element/field.
        let mut cur_reg = base_reg;
        if let Some((_, elem_size)) = access.index_expr {
            let ptr_tmp = idx_reg + 1;
            self.current_chunk().write_instruction(
                OpCode::RawPtrAdd,
                ptr_tmp as u8,
                cur_reg as u8,
                idx_reg as u8,
                elem_size as u32,
            );
            cur_reg = ptr_tmp;
        }
        if access.field_offset > 0 {
            let off_reg = cur_reg + 1;
            let off_const = self
                .current_chunk()
                .add_constant(Value::number(access.field_offset as f64));
            self.current_chunk().write_instruction(
                OpCode::LoadConst,
                off_reg as u8,
                0,
                0,
                off_const as u32,
            );
            self.current_chunk().write_instruction(
                OpCode::RawPtrAdd,
                dest as u8,
                cur_reg as u8,
                off_reg as u8,
                1,
            );
        } else if dest != cur_reg {
            self.current_chunk().write_instruction(
                OpCode::Move,
                dest as u8,
                cur_reg as u8,
                0,
                0,
            );
        }
        Ok(true)
    }

    pub(crate) fn compile_raw_field_set(
        &mut self,
        obj: &Expr,
        field: &str,
        val: &Expr,
        dest: usize,
    ) -> Result<bool, String> {
        if let Expr::GetIndex(arr_expr, idx_expr) = obj {
            if let Some(elem_ty) = self.resolve_indirect_index_elem(arr_expr) {
                if let TypeNode::Named(ref elem_struct, _) = self.resolve_alias_type(&elem_ty) {
                    if let Some(elem_layout) = self.struct_byte_layout(elem_struct) {
                        if let Some(field_layout) = elem_layout.fields.iter().find(|f| f.name == field) {
                            if let Some(kind) = self.scalar_kind_of_type(&field_layout.ty) {
                                let scratch = std::cmp::max(self.next_reg, dest + 1);
                                let data_ptr_reg = scratch;
                                let idx_reg = scratch + 1;
                                let val_reg = scratch + 2;
                                self.compile_expr(arr_expr, data_ptr_reg)?;
                                let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 0,
                                    kind: RawScalarKind::Ptr,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    data_ptr_reg as u8,
                                    data_ptr_reg as u8,
                                    0,
                                    ptr_meta,
                                );
                                self.compile_expr(idx_expr, idx_reg)?;
                                self.compile_expr(val, val_reg)?;
                                let meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: elem_layout.size_bytes.max(1),
                                    field_offset: field_layout.offset,
                                    kind,
                                    has_index: true,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    data_ptr_reg as u8,
                                    val_reg as u8,
                                    idx_reg as u8,
                                    meta,
                                );
                                if dest != val_reg {
                                    self.current_chunk().write_instruction(
                                        OpCode::Move,
                                        dest as u8,
                                        val_reg as u8,
                                        0,
                                        0,
                                    );
                                }
                                return Ok(true);
                            }
                        }
                    }
                }
            }
        }
        let Some(access) = self.resolve_raw_field_access(obj, field) else {
            return Ok(false);
        };
        self.compile_raw_access_store(&access, val, dest)?;
        Ok(true)
    }

    pub(crate) fn compile_raw_index_set(
        &mut self,
        arr_expr: &Expr,
        idx_expr: &Expr,
        val: &Expr,
        dest: usize,
    ) -> Result<bool, String> {
        if let Some(elem_ty) = self.resolve_indirect_index_elem(arr_expr) {
            let elem_size = self.type_byte_layout(&elem_ty).map(|l| l.size).unwrap_or(8).max(1);
            let slice_reg = std::cmp::max(self.next_reg, dest + 1);
            let idx_reg = slice_reg + 1;
            let val_reg = slice_reg + 2;
            self.compile_expr(arr_expr, slice_reg)?;
            let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                elem_size: 0,
                field_offset: 0,
                kind: RawScalarKind::Ptr,
                has_index: false,
            });
            self.current_chunk().write_instruction(
                OpCode::RawLoad,
                slice_reg as u8,
                slice_reg as u8,
                0,
                ptr_meta,
            );
            self.compile_expr(idx_expr, idx_reg)?;
            self.compile_expr(val, val_reg)?;
            if let Some(kind) = self.scalar_kind_of_type(&elem_ty) {
                let elem_meta = self.emit_raw_op_meta(RawOpMeta {
                    elem_size,
                    field_offset: 0,
                    kind,
                    has_index: true,
                });
                self.current_chunk().write_instruction(
                    OpCode::RawStore,
                    slice_reg as u8,
                    val_reg as u8,
                    idx_reg as u8,
                    elem_meta,
                );
            } else {
                let dst_slot = slice_reg + 3;
                let sz_reg = slice_reg + 4;
                self.current_chunk().write_instruction(
                    OpCode::RawPtrAdd,
                    dst_slot as u8,
                    slice_reg as u8,
                    idx_reg as u8,
                    elem_size as u32,
                );
                let sz_const = self.current_chunk().add_constant(Value::number(elem_size as f64));
                self.current_chunk().write_instruction(
                    OpCode::LoadConst,
                    sz_reg as u8,
                    0,
                    0,
                    sz_const as u32,
                );
                self.current_chunk().write_instruction(
                    OpCode::RawMemCopy,
                    dst_slot as u8,
                    val_reg as u8,
                    sz_reg as u8,
                    0,
                );
            }
            if dest != val_reg {
                self.current_chunk().write_instruction(
                    OpCode::Move,
                    dest as u8,
                    val_reg as u8,
                    0,
                    0,
                );
            }
            return Ok(true);
        }

        let Some(access) = self.resolve_raw_index_access(arr_expr, idx_expr) else {
            return Ok(false);
        };
        self.compile_raw_access_store(&access, val, dest)?;
        Ok(true)
    }

    pub(crate) fn compile_raw_deref_set(
        &mut self,
        ptr_expr: &Expr,
        val: &Expr,
        dest: usize,
    ) -> Result<bool, String> {
        let Some(inner_ty) = self.infer_type_node(ptr_expr) else {
            return Ok(false);
        };
        let Some(target_ty) = self.unwrap_pointer_target(&inner_ty) else {
            return Ok(false);
        };
        let access = RawAccess {
            base_expr: ptr_expr,
            index_expr: None,
            field_offset: 0,
            target_type: target_ty,
        };
        self.compile_raw_access_store(&access, val, dest)?;
        Ok(true)
    }

    fn compile_raw_access_store(
        &mut self,
        access: &RawAccess<'_>,
        val: &Expr,
        dest: usize,
    ) -> Result<(), String> {
        let base_reg = std::cmp::max(self.next_reg, dest + 1);
        let idx_reg = base_reg + 1;
        let val_reg = base_reg + 2;
        self.compile_raw_access_parts(access, base_reg, idx_reg)?;

        let expected_struct = match self.resolve_alias_type(&access.target_type) {
            TypeNode::Named(ref s, _) if self.structs.contains_key(s) => Some(s.clone()),
            _ => None,
        };
        self.compile_expr_with_expected_struct(val, val_reg, expected_struct.as_deref())?;

        if let Some(kind) = self.scalar_kind_of_type(&access.target_type) {
            let (elem_size, has_index) = match access.index_expr {
                Some((_, es)) => (es, true),
                None => (0, false),
            };
            let meta_idx = self.emit_raw_op_meta(RawOpMeta {
                elem_size,
                field_offset: access.field_offset,
                kind,
                has_index,
            });
            self.current_chunk().write_instruction(
                OpCode::RawStore,
                base_reg as u8,
                val_reg as u8,
                if has_index { idx_reg as u8 } else { 0 },
                meta_idx,
            );
        } else {
            // Copy composite value into struct/array slot.
            let size_bytes = self
                .type_byte_layout(&access.target_type)
                .map(|l| l.size)
                .unwrap_or(0);
            let mut dst_reg = base_reg;
            if let Some((_, elem_size)) = access.index_expr {
                let ptr_tmp = val_reg + 1;
                self.current_chunk().write_instruction(
                    OpCode::RawPtrAdd,
                    ptr_tmp as u8,
                    dst_reg as u8,
                    idx_reg as u8,
                    elem_size as u32,
                );
                dst_reg = ptr_tmp;
            }
            if access.field_offset > 0 {
                let off_reg = val_reg + 2;
                let off_const = self
                    .current_chunk()
                    .add_constant(Value::number(access.field_offset as f64));
                self.current_chunk().write_instruction(
                    OpCode::LoadConst,
                    off_reg as u8,
                    0,
                    0,
                    off_const as u32,
                );
                let ptr_tmp = val_reg + 3;
                self.current_chunk().write_instruction(
                    OpCode::RawPtrAdd,
                    ptr_tmp as u8,
                    dst_reg as u8,
                    off_reg as u8,
                    1,
                );
                dst_reg = ptr_tmp;
            }
            let sz_reg = val_reg + 4;
            let sz_const = self
                .current_chunk()
                .add_constant(Value::number(size_bytes as f64));
            self.current_chunk().write_instruction(
                OpCode::LoadConst,
                sz_reg as u8,
                0,
                0,
                sz_const as u32,
            );
            self.current_chunk().write_instruction(
                OpCode::RawMemCopy,
                dst_reg as u8,
                val_reg as u8,
                sz_reg as u8,
                0,
            );
        }

        if dest != val_reg {
            self.current_chunk().write_instruction(
                OpCode::Move,
                dest as u8,
                val_reg as u8,
                0,
                0,
            );
        }
        Ok(())
    }

    pub(crate) fn compile_unmanaged_struct_init(
        &mut self,
        struct_name: &str,
        pairs: &[(String, Expr)],
        dest: usize,
    ) -> Result<(), String> {
        let layout = self
            .struct_byte_layout(struct_name)
            .ok_or_else(|| format!("Failed to compute layout for struct '{}'", struct_name))?;
        let slot_size = layout.size_bytes.max(1) as u32;
        let slot_align = layout.align_bytes.max(1).min(128) as u8;

        self.current_chunk().write_instruction(
            OpCode::StackAlloc,
            dest as u8,
            slot_align,
            0,
            slot_size,
        );

        let scratch_base = std::cmp::max(self.next_reg, dest + 1);
        for (key, val_expr) in pairs {
            let Some(field_layout) = layout.fields.iter().find(|f| &f.name == key) else {
                continue;
            };
            let val_reg = scratch_base;
            let nested_struct = match self.resolve_alias_type(&field_layout.ty) {
                TypeNode::Named(ref nested, _) if self.structs.contains_key(nested) => {
                    Some(nested.clone())
                }
                _ => None,
            };
            self.compile_expr_with_expected_struct(
                val_expr,
                val_reg,
                nested_struct.as_deref(),
            )?;

            if let Some(kind) = self.scalar_kind_of_type(&field_layout.ty) {
                let meta_idx = self.emit_raw_op_meta(RawOpMeta {
                    elem_size: 0,
                    field_offset: field_layout.offset,
                    kind,
                    has_index: false,
                });
                self.current_chunk().write_instruction(
                    OpCode::RawStore,
                    dest as u8,
                    val_reg as u8,
                    0,
                    meta_idx,
                );
            } else if field_layout.size > 0 {
                let mut dst_ptr = dest;
                if field_layout.offset > 0 {
                    let off_reg = val_reg + 1;
                    let off_const = self
                        .current_chunk()
                        .add_constant(Value::number(field_layout.offset as f64));
                    self.current_chunk().write_instruction(
                        OpCode::LoadConst,
                        off_reg as u8,
                        0,
                        0,
                        off_const as u32,
                    );
                    let ptr_tmp = val_reg + 2;
                    self.current_chunk().write_instruction(
                        OpCode::RawPtrAdd,
                        ptr_tmp as u8,
                        dest as u8,
                        off_reg as u8,
                        1,
                    );
                    dst_ptr = ptr_tmp;
                }
                let sz_reg = val_reg + 3;
                let sz_const = self
                    .current_chunk()
                    .add_constant(Value::number(field_layout.size as f64));
                self.current_chunk().write_instruction(
                    OpCode::LoadConst,
                    sz_reg as u8,
                    0,
                    0,
                    sz_const as u32,
                );
                self.current_chunk().write_instruction(
                    OpCode::RawMemCopy,
                    dst_ptr as u8,
                    val_reg as u8,
                    sz_reg as u8,
                    0,
                );
            }
        }
        Ok(())
    }

    pub(crate) fn compile_raw_addr_of(
        &mut self,
        target: &Expr,
        dest: usize,
    ) -> Result<bool, String> {
        if let Expr::Variable(name, _) = target {
            if let Some(idx) = self.resolve_local(name) {
                if self.addr_taken_slots.contains(&idx)
                    || self
                        .locals
                        .get(idx)
                        .and_then(|l| l.ty.as_deref())
                        .is_some_and(|t| self.raw_structs.contains(t))
                {
                    if dest != idx {
                        self.current_chunk()
                            .write_instruction(OpCode::Move, dest as u8, idx as u8, 0, 0);
                    }
                    return Ok(true);
                }
            } else if self.addr_taken_globals.contains(name)
                && !self
                    .global_types
                    .get(name)
                    .is_some_and(|t| self.raw_structs.contains(t) || t.starts_with("function:"))
            {
                let idx = self
                    .current_chunk()
                    .add_constant(Value::string_from_str(name.as_str()));
                self.current_chunk().write_instruction(
                    OpCode::GetGlobal,
                    dest as u8,
                    0,
                    0,
                    idx as u32,
                );
                return Ok(true);
            }
        }
        if let Some(access) = self.resolve_raw_access(target) {
            let base_reg = std::cmp::max(self.next_reg, dest + 1);
            let idx_reg = base_reg + 1;
            self.compile_raw_access_parts(&access, base_reg, idx_reg)?;
            let mut cur_reg = base_reg;
            if let Some((_, elem_size)) = access.index_expr {
                let ptr_tmp = idx_reg + 1;
                self.current_chunk().write_instruction(
                    OpCode::RawPtrAdd,
                    ptr_tmp as u8,
                    cur_reg as u8,
                    idx_reg as u8,
                    elem_size as u32,
                );
                cur_reg = ptr_tmp;
            }
            if access.field_offset > 0 {
                let off_reg = cur_reg + 1;
                let off_const = self
                    .current_chunk()
                    .add_constant(Value::number(access.field_offset as f64));
                self.current_chunk().write_instruction(
                    OpCode::LoadConst,
                    off_reg as u8,
                    0,
                    0,
                    off_const as u32,
                );
                self.current_chunk().write_instruction(
                    OpCode::RawPtrAdd,
                    dest as u8,
                    cur_reg as u8,
                    off_reg as u8,
                    1,
                );
            } else if dest != cur_reg {
                self.current_chunk()
                    .write_instruction(OpCode::Move, dest as u8, cur_reg as u8, 0, 0);
            }
            return Ok(true);
        }
        Ok(false)
    }

    pub(crate) fn compile_raw_slice(
        &mut self,
        target: &Expr,
        start: Option<&Expr>,
        end: Option<&Expr>,
        dest: usize,
    ) -> Result<bool, String> {
        let Some(target_ty) = self.infer_type_node(target) else {
            return Ok(false);
        };
        let resolved = self.resolve_alias_type(&target_ty);
        let elem_ty = match &resolved {
            TypeNode::Pointer(inner)
            | TypeNode::Slice(inner)
            | TypeNode::FixedArray(inner, _) => inner.as_ref().clone(),
            TypeNode::Nullable(inner) => match inner.as_ref() {
                TypeNode::Pointer(t) => t.as_ref().clone(),
                _ => return Ok(false),
            },
            _ => return Ok(false),
        };
        let elem_size = self.type_byte_layout(&elem_ty).map(|l| l.size).unwrap_or(1).max(1);

        let scratch = std::cmp::max(self.next_reg, dest + 1);
        let base_reg = scratch;
        self.compile_expr(target, base_reg)?;
        if matches!(target_ty, TypeNode::Slice(_)) {
            let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                elem_size: 0,
                field_offset: 0,
                kind: RawScalarKind::Ptr,
                has_index: false,
            });
            self.current_chunk().write_instruction(
                OpCode::RawLoad,
                base_reg as u8,
                base_reg as u8,
                0,
                ptr_meta,
            );
        }

        let start_reg = scratch + 1;
        if let Some(s_expr) = start {
            self.compile_expr(s_expr, start_reg)?;
        } else {
            let zero = self.current_chunk().add_constant(Value::number(0.0));
            self.current_chunk()
                .write_instruction(OpCode::LoadConst, start_reg as u8, 0, 0, zero as u32);
        }

        let end_reg = scratch + 2;
        if let Some(e_expr) = end {
            self.compile_expr(e_expr, end_reg)?;
        } else if let TypeNode::FixedArray(_, fixed_len) = resolved {
            let len_c = self
                .current_chunk()
                .add_constant(Value::number(fixed_len as f64));
            self.current_chunk()
                .write_instruction(OpCode::LoadConst, end_reg as u8, 0, 0, len_c as u32);
        } else {
            let zero = self.current_chunk().add_constant(Value::number(0.0));
            self.current_chunk()
                .write_instruction(OpCode::LoadConst, end_reg as u8, 0, 0, zero as u32);
        }

        let new_ptr_reg = scratch + 3;
        self.current_chunk().write_instruction(
            OpCode::RawPtrAdd,
            new_ptr_reg as u8,
            base_reg as u8,
            start_reg as u8,
            elem_size as u32,
        );
        let slice_len_reg = scratch + 4;
        self.current_chunk().write_instruction(
            OpCode::Sub,
            slice_len_reg as u8,
            end_reg as u8,
            start_reg as u8,
            0,
        );

        // Slice fat pointer { ptr: *T (0), len: usize (8) }
        self.current_chunk()
            .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 16);
        let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
            elem_size: 0,
            field_offset: 0,
            kind: RawScalarKind::Ptr,
            has_index: false,
        });
        self.current_chunk().write_instruction(
            OpCode::RawStore,
            dest as u8,
            new_ptr_reg as u8,
            0,
            ptr_meta,
        );
        let len_meta = self.emit_raw_op_meta(RawOpMeta {
            elem_size: 0,
            field_offset: 8,
            kind: RawScalarKind::U64,
            has_index: false,
        });
        self.current_chunk().write_instruction(
            OpCode::RawStore,
            dest as u8,
            slice_len_reg as u8,
            0,
            len_meta,
        );
        Ok(true)
    }

    pub(crate) fn compile_raw_ptr_arith(
        &mut self,
        left: &Expr,
        op: &TokenType,
        right: &Expr,
        dest: usize,
    ) -> Result<bool, String> {
        if !matches!(op, TokenType::Plus | TokenType::Minus) {
            return Ok(false);
        }
        let Some(lty) = self.infer_type_node(left) else {
            return Ok(false);
        };
        let Some(elem_ty) = self.unwrap_pointer_target(&lty) else {
            return Ok(false);
        };
        let elem_size = self.type_byte_layout(&elem_ty).map(|l| l.size).unwrap_or(1).max(1);

        let base_reg = std::cmp::max(self.next_reg, dest + 1);
        let idx_reg = base_reg + 1;
        self.compile_expr(left, base_reg)?;
        self.compile_expr(right, idx_reg)?;
        if *op == TokenType::Minus {
            // Check pointer subtraction `ptr1 - ptr2` vs `ptr - n`.
            if self
                .infer_type_node(right)
                .and_then(|rty| self.unwrap_pointer_target(&rty))
                .is_some()
            {
                self.current_chunk()
                    .write_instruction(OpCode::Sub, dest as u8, base_reg as u8, idx_reg as u8, 0);
                if elem_size > 1 {
                    let sz_reg = idx_reg + 1;
                    let sz_c = self
                        .current_chunk()
                        .add_constant(Value::number(elem_size as f64));
                    self.current_chunk()
                        .write_instruction(OpCode::LoadConst, sz_reg as u8, 0, 0, sz_c as u32);
                    self.current_chunk()
                        .write_instruction(OpCode::Div, dest as u8, dest as u8, sz_reg as u8, 0);
                }
                return Ok(true);
            }
            self.current_chunk()
                .write_instruction(OpCode::Negate, idx_reg as u8, idx_reg as u8, 0, 0);
        }
        self.current_chunk().write_instruction(
            OpCode::RawPtrAdd,
            dest as u8,
            base_reg as u8,
            idx_reg as u8,
            elem_size as u32,
        );
        Ok(true)
    }

    pub(crate) fn compile_raw_inc_dec(
        &mut self,
        target: &Expr,
        is_plus: bool,
        is_prefix: bool,
        dest: usize,
    ) -> Result<bool, String> {
        // Handle address-taken scalar variable first.
        if let Expr::Variable(name, _) = target {
            if let Some(idx) = self.resolve_local(name) {
                if self.addr_taken_slots.contains(&idx) {
                    let ty = self
                        .locals
                        .get(idx)
                        .and_then(|l| l.ty.as_deref())
                        .map(TypeNode::from_type_str)
                        .unwrap_or(TypeNode::Primitive(PrimitiveType::I64));
                    let kind = self.scalar_kind_of_type(&ty).unwrap_or(RawScalarKind::I64);
                    let scratch = std::cmp::max(self.next_reg, dest + 1);
                    let cur_reg = scratch;
                    let one_reg = scratch + 1;
                    let next_reg = scratch + 2;
                    let meta = self.emit_raw_op_meta(RawOpMeta {
                        elem_size: 0,
                        field_offset: 0,
                        kind,
                        has_index: false,
                    });
                    self.current_chunk()
                        .write_instruction(OpCode::RawLoad, cur_reg as u8, idx as u8, 0, meta);
                    let one_c = self.current_chunk().add_constant(Value::number(1.0));
                    self.current_chunk()
                        .write_instruction(OpCode::LoadConst, one_reg as u8, 0, 0, one_c as u32);
                    let arith_op = if is_plus { OpCode::Add } else { OpCode::Sub };
                    self.current_chunk()
                        .write_instruction(arith_op, next_reg as u8, cur_reg as u8, one_reg as u8, 0);
                    self.current_chunk()
                        .write_instruction(OpCode::RawStore, idx as u8, next_reg as u8, 0, meta);
                    let src = if is_prefix { next_reg } else { cur_reg };
                    if dest != src {
                        self.current_chunk()
                            .write_instruction(OpCode::Move, dest as u8, src as u8, 0, 0);
                    }
                    return Ok(true);
                }
            } else if self.addr_taken_globals.contains(name)
                && !self
                    .global_types
                    .get(name)
                    .is_some_and(|t| self.raw_structs.contains(t) || t.starts_with("function:"))
            {
                let name_idx = self
                    .current_chunk()
                    .add_constant(Value::string_from_str(name.as_str()));
                let kind = self.addr_taken_global_kind(name);
                let scratch = std::cmp::max(self.next_reg, dest + 1);
                let ptr_reg = scratch;
                let cur_reg = scratch + 1;
                let one_reg = scratch + 2;
                let next_reg = scratch + 3;
                self.current_chunk().write_instruction(
                    OpCode::GetGlobal,
                    ptr_reg as u8,
                    0,
                    0,
                    name_idx as u32,
                );
                let meta = self.emit_raw_op_meta(RawOpMeta {
                    elem_size: 0,
                    field_offset: 0,
                    kind,
                    has_index: false,
                });
                self.current_chunk().write_instruction(
                    OpCode::RawLoad,
                    cur_reg as u8,
                    ptr_reg as u8,
                    0,
                    meta,
                );
                let one_c = self.current_chunk().add_constant(Value::number(1.0));
                self.current_chunk()
                    .write_instruction(OpCode::LoadConst, one_reg as u8, 0, 0, one_c as u32);
                let arith_op = if is_plus { OpCode::Add } else { OpCode::Sub };
                self.current_chunk()
                    .write_instruction(arith_op, next_reg as u8, cur_reg as u8, one_reg as u8, 0);
                self.current_chunk().write_instruction(
                    OpCode::RawStore,
                    ptr_reg as u8,
                    next_reg as u8,
                    0,
                    meta,
                );
                let src = if is_prefix { next_reg } else { cur_reg };
                if dest != src {
                    self.current_chunk()
                        .write_instruction(OpCode::Move, dest as u8, src as u8, 0, 0);
                }
                return Ok(true);
            }
        }

        let Some(access) = self.resolve_raw_access(target) else {
            return Ok(false);
        };
        let Some(kind) = self.scalar_kind_of_type(&access.target_type) else {
            return Ok(false);
        };
        let base_reg = std::cmp::max(self.next_reg, dest + 1);
        let idx_reg = base_reg + 1;
        let cur_reg = base_reg + 2;
        let one_reg = base_reg + 3;
        let updated_reg = base_reg + 4;
        self.compile_raw_access_parts(&access, base_reg, idx_reg)?;
        let (elem_size, has_index) = match access.index_expr {
            Some((_, es)) => (es, true),
            None => (0, false),
        };
        let meta = self.emit_raw_op_meta(RawOpMeta {
            elem_size,
            field_offset: access.field_offset,
            kind,
            has_index,
        });
        let idx_operand = if has_index { idx_reg as u8 } else { 0 };
        self.current_chunk().write_instruction(
            OpCode::RawLoad,
            cur_reg as u8,
            base_reg as u8,
            idx_operand,
            meta,
        );
        let one_c = self.current_chunk().add_constant(Value::number(1.0));
        self.current_chunk()
            .write_instruction(OpCode::LoadConst, one_reg as u8, 0, 0, one_c as u32);
        let arith_op = if is_plus { OpCode::Add } else { OpCode::Sub };
        self.current_chunk().write_instruction(
            arith_op,
            updated_reg as u8,
            cur_reg as u8,
            one_reg as u8,
            0,
        );
        self.current_chunk().write_instruction(
            OpCode::RawStore,
            base_reg as u8,
            updated_reg as u8,
            idx_operand,
            meta,
        );
        let src = if is_prefix { updated_reg } else { cur_reg };
        if dest != src {
            self.current_chunk()
                .write_instruction(OpCode::Move, dest as u8, src as u8, 0, 0);
        }
        Ok(true)
    }

    pub(crate) fn compile_compiletime_layout(
        &mut self,
        expr: &Expr,
        dest: usize,
    ) -> Result<(), String> {
        let val_usize = match expr {
            Expr::SizeOf(ty, _) => self
                .type_byte_layout(ty)
                .map(|l| l.size)
                .ok_or_else(|| format!("Cannot compute sizeof for type '{}'", ty))?,
            Expr::AlignOf(ty, _) => self
                .type_byte_layout(ty)
                .map(|l| l.align)
                .ok_or_else(|| format!("Cannot compute alignof for type '{}'", ty))?,
            Expr::OffsetOf(s_name, field, _) => {
                if let Some((off, _)) = builtin_struct_field_layout(s_name, field) {
                    off
                } else {
                    let layout = self
                        .struct_byte_layout(s_name)
                        .ok_or_else(|| format!("Unknown struct '{}' in offsetof", s_name))?;
                    layout
                        .fields
                        .iter()
                        .find(|f| &f.name == field)
                        .map(|f| f.offset)
                        .ok_or_else(|| {
                            format!("Unknown field '{}.{}' in offsetof", s_name, field)
                        })?
                }
            }
            _ => return Err("Expected compile-time layout expression".to_string()),
        };
        let const_idx = self
            .current_chunk()
            .add_constant(Value::number(val_usize as f64));
        self.current_chunk()
            .write_instruction(OpCode::LoadConst, dest as u8, 0, 0, const_idx as u32);
        Ok(())
    }

    pub(crate) fn compile_print_arg_expr(&mut self, expr: &Expr, dest: usize) -> Result<(), String> {
        if let Some(ty) = self.infer_type_node(expr) {
            if self.is_raw_struct_or_ptr(&ty).as_deref() == Some("RawStr") {
                self.compile_expr(expr, dest)?;
                self.current_chunk()
                    .write_instruction(OpCode::RawStrOp, dest as u8, dest as u8, 0, 2);
                return Ok(());
            }
        }
        self.compile_expr(expr, dest)
    }

    pub(crate) fn compile_fixed_array_init(
        &mut self,
        dest: usize,
        elem_ty: &TypeNode,
        count: usize,
        items: &[Expr],
    ) -> Result<(), String> {
        let layout = self.type_byte_layout(elem_ty);
        let elem_size = layout.as_ref().map(|l| l.size).unwrap_or(1).max(1);
        let elem_align = layout.as_ref().map(|l| l.align).unwrap_or(1).clamp(1, 128);
        let total_bytes = count.saturating_mul(elem_size).max(1);
        self.current_chunk().write_instruction(
            OpCode::StackAlloc,
            dest as u8,
            elem_align as u8,
            0,
            total_bytes as u32,
        );
        let scratch = std::cmp::max(self.next_reg, dest + 1);
        if items.len() < count {
            let zero_reg = scratch;
            let len_reg = scratch + 1;
            let zc = self.current_chunk().add_constant(Value::number(0.0));
            let lc = self.current_chunk().add_constant(Value::number(total_bytes as f64));
            self.current_chunk()
                .write_instruction(OpCode::LoadConst, zero_reg as u8, 0, 0, zc as u32);
            self.current_chunk()
                .write_instruction(OpCode::LoadConst, len_reg as u8, 0, 0, lc as u32);
            self.current_chunk().write_instruction(
                OpCode::RawMemCopy,
                dest as u8,
                zero_reg as u8,
                len_reg as u8,
                1,
            );
        }
        let kind_opt = self.scalar_kind_of_type(elem_ty);
        for (i, item) in items.iter().take(count).enumerate() {
            let idx_reg = scratch;
            let val_reg = scratch + 1;
            let ic = self.current_chunk().add_constant(Value::number(i as f64));
            self.current_chunk()
                .write_instruction(OpCode::LoadConst, idx_reg as u8, 0, 0, ic as u32);
            self.compile_expr(item, val_reg)?;
            if let Some(kind) = kind_opt {
                let meta = self.emit_raw_op_meta(RawOpMeta {
                    elem_size,
                    field_offset: 0,
                    kind,
                    has_index: true,
                });
                self.current_chunk().write_instruction(
                    OpCode::RawStore,
                    dest as u8,
                    val_reg as u8,
                    idx_reg as u8,
                    meta,
                );
            } else {
                let dst_slot = scratch + 2;
                let sz_reg = scratch + 3;
                self.current_chunk().write_instruction(
                    OpCode::RawPtrAdd,
                    dst_slot as u8,
                    dest as u8,
                    idx_reg as u8,
                    elem_size as u32,
                );
                let sz_c = self.current_chunk().add_constant(Value::number(elem_size as f64));
                self.current_chunk()
                    .write_instruction(OpCode::LoadConst, sz_reg as u8, 0, 0, sz_c as u32);
                self.current_chunk().write_instruction(
                    OpCode::RawMemCopy,
                    dst_slot as u8,
                    val_reg as u8,
                    sz_reg as u8,
                    0,
                );
            }
        }
        Ok(())
    }

    pub(crate) fn try_compile_raw_call(
        &mut self,
        callee: &Expr,
        type_args: &[TypeNode],
        args: &[Expr],
        dest: usize,
    ) -> Result<bool, String> {
        let Expr::Get(obj, method) = callee else {
            return Ok(false);
        };

        if let Expr::Variable(ns, _) = obj.as_ref() {
            match ns.as_str() {
                "Memory" => match method.as_str() {
                    "alloc" | "zeroed" => {
                        let zeroed_flag = if method == "zeroed" { 1u8 } else { 0u8 };
                        let elem_size = if let Some(t) = type_args.first() {
                            self.type_byte_layout(t).map(|l| l.size).unwrap_or(1).max(1)
                        } else {
                            1usize
                        };
                        let count_reg = std::cmp::max(self.next_reg, dest + 1);
                        if let Some(arg0) = args.first() {
                            self.compile_expr(arg0, count_reg)?;
                        } else {
                            let one = self.current_chunk().add_constant(Value::number(1.0));
                            self.current_chunk().write_instruction(
                                OpCode::LoadConst,
                                count_reg as u8,
                                0,
                                0,
                                one as u32,
                            );
                        }
                        self.current_chunk().write_instruction(
                            OpCode::RawAlloc,
                            dest as u8,
                            count_reg as u8,
                            zeroed_flag,
                            elem_size as u32,
                        );
                        return Ok(true);
                    }
                    "realloc" => {
                        if args.len() >= 2 {
                            let elem_size = if let Some(t) = type_args.first() {
                                self.type_byte_layout(t).map(|l| l.size).unwrap_or(1).max(1)
                            } else {
                                1usize
                            };
                            let scratch = std::cmp::max(self.next_reg, dest + 1);
                            let old_ptr_reg = scratch;
                            let count_reg = scratch + 1;
                            self.compile_expr(&args[0], old_ptr_reg)?;
                            self.compile_expr(&args[1], count_reg)?;
                            self.current_chunk().write_instruction(
                                OpCode::RawRealloc,
                                dest as u8,
                                old_ptr_reg as u8,
                                count_reg as u8,
                                elem_size as u32,
                            );
                        } else {
                            self.current_chunk()
                                .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                        }
                        return Ok(true);
                    }
                    "free" => {
                        let ptr_reg = std::cmp::max(self.next_reg, dest + 1);
                        if let Some(arg0) = args.first() {
                            self.compile_expr(arg0, ptr_reg)?;
                            self.current_chunk()
                                .write_instruction(OpCode::RawFree, ptr_reg as u8, 0, 0, 0);
                        }
                        self.current_chunk()
                            .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                        return Ok(true);
                    }
                    "copy" | "set" | "move" => {
                        if args.len() >= 3 {
                            let r0 = std::cmp::max(self.next_reg, dest + 1);
                            let r1 = r0 + 1;
                            let r2 = r0 + 2;
                            self.compile_expr(&args[0], r0)?;
                            self.compile_expr(&args[1], r1)?;
                            self.compile_expr(&args[2], r2)?;
                            let opnd = match method.as_str() {
                                "set" => 1u32,
                                "move" => 2u32,
                                _ => 0u32,
                            };
                            self.current_chunk().write_instruction(
                                OpCode::RawMemCopy,
                                r0 as u8,
                                r1 as u8,
                                r2 as u8,
                                opnd,
                            );
                        }
                        self.current_chunk()
                            .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                        return Ok(true);
                    }
                    _ => {}
                },
                "String" => match method.as_str() {
                    "concat" if args.len() >= 2 => {
                        let scratch = std::cmp::max(self.next_reg, dest + 1);
                        let r0 = scratch;
                        let r1 = scratch + 1;
                        self.compile_print_arg_expr(&args[0], r0)?;
                        self.compile_print_arg_expr(&args[1], r1)?;
                        self.current_chunk()
                            .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 24);
                        self.current_chunk().write_instruction(
                            OpCode::RawStrOp,
                            dest as u8,
                            r0 as u8,
                            r1 as u8,
                            0,
                        );
                        return Ok(true);
                    }
                    "fromSlice" if !args.is_empty() => {
                        let scratch = std::cmp::max(self.next_reg, dest + 1);
                        let r0 = scratch;
                        let is_byte_slice = self
                            .infer_type_node(&args[0])
                            .is_some_and(|t| matches!(self.resolve_alias_type(&t), TypeNode::Slice(_)));
                        if is_byte_slice {
                            self.compile_expr(&args[0], r0)?;
                            self.current_chunk()
                                .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 24);
                            self.current_chunk().write_instruction(
                                OpCode::RawStrOp,
                                dest as u8,
                                r0 as u8,
                                0,
                                4,
                            );
                        } else {
                            self.compile_print_arg_expr(&args[0], r0)?;
                            self.current_chunk()
                                .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 24);
                            self.current_chunk().write_instruction(
                                OpCode::RawStrOp,
                                dest as u8,
                                r0 as u8,
                                0,
                                1,
                            );
                        }
                        return Ok(true);
                    }
                    _ => {}
                },
                "Arena" if method == "new" => {
                    let scratch = std::cmp::max(self.next_reg, dest + 1);
                    let slab_reg = scratch;
                    if let Some(arg0) = args.first() {
                        self.compile_expr(arg0, slab_reg)?;
                    } else {
                        let c = self.current_chunk().add_constant(Value::number(4096.0));
                        self.current_chunk()
                            .write_instruction(OpCode::LoadConst, slab_reg as u8, 0, 0, c as u32);
                    }
                    self.current_chunk()
                        .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 32);
                    self.current_chunk().write_instruction(
                        OpCode::RawArenaOp,
                        dest as u8,
                        slab_reg as u8,
                        0,
                        pack_raw_pool_op(0, 8, 1),
                    );
                    return Ok(true);
                }
                "FixedBuffer" if method == "init" => {
                    let scratch = std::cmp::max(self.next_reg, dest + 1);
                    if args.len() >= 2 {
                        let ptr_reg = scratch;
                        let len_reg = scratch + 1;
                        self.compile_expr(&args[0], ptr_reg)?;
                        self.compile_expr(&args[1], len_reg)?;
                        self.current_chunk()
                            .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 24);
                        self.current_chunk().write_instruction(
                            OpCode::RawFixedBufOp,
                            dest as u8,
                            ptr_reg as u8,
                            len_reg as u8,
                            pack_raw_pool_op(1, 1, 1),
                        );
                    } else if let Some(arg0) = args.first() {
                        let arg_ty = self.infer_type_node(arg0).map(|t| self.resolve_alias_type(&t));
                        if let Some(TypeNode::FixedArray(elem_ty, fixed_len)) = arg_ty {
                            let elem_sz = self.type_byte_layout(&elem_ty).map(|l| l.size).unwrap_or(1).max(1);
                            let total = fixed_len.saturating_mul(elem_sz);
                            let ptr_reg = scratch;
                            let len_reg = scratch + 1;
                            self.compile_expr(arg0, ptr_reg)?;
                            let lc = self.current_chunk().add_constant(Value::number(total as f64));
                            self.current_chunk()
                                .write_instruction(OpCode::LoadConst, len_reg as u8, 0, 0, lc as u32);
                            self.current_chunk()
                                .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 24);
                            self.current_chunk().write_instruction(
                                OpCode::RawFixedBufOp,
                                dest as u8,
                                ptr_reg as u8,
                                len_reg as u8,
                                pack_raw_pool_op(1, 1, 1),
                            );
                        } else {
                            let slice_reg = scratch;
                            self.compile_expr(arg0, slice_reg)?;
                            self.current_chunk()
                                .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 24);
                            self.current_chunk().write_instruction(
                                OpCode::RawFixedBufOp,
                                dest as u8,
                                slice_reg as u8,
                                0,
                                pack_raw_pool_op(0, 1, 1),
                            );
                        }
                    }
                    return Ok(true);
                }
                "RawVec" => match method.as_str() {
                    "init" | "withCapacity" => {
                        let scratch = std::cmp::max(self.next_reg, dest + 1);
                        let elem_size = type_args
                            .first()
                            .and_then(|t| self.type_byte_layout(t))
                            .map(|l| l.size)
                            .unwrap_or(8)
                            .max(1);
                        self.current_chunk()
                            .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 24);
                        let z_reg = scratch;
                        let sz_reg = scratch + 1;
                        let zc = self.current_chunk().add_constant(Value::number(0.0));
                        let szc = self.current_chunk().add_constant(Value::number(24.0));
                        self.current_chunk()
                            .write_instruction(OpCode::LoadConst, z_reg as u8, 0, 0, zc as u32);
                        self.current_chunk()
                            .write_instruction(OpCode::LoadConst, sz_reg as u8, 0, 0, szc as u32);
                        self.current_chunk().write_instruction(
                            OpCode::RawMemCopy,
                            dest as u8,
                            z_reg as u8,
                            sz_reg as u8,
                            1,
                        );
                        if method == "withCapacity" {
                            if let Some(arg0) = args.first() {
                                let cap_reg = scratch;
                                let ptr_reg = scratch + 1;
                                let z2_reg = scratch + 2;
                                let eq_reg = scratch + 3;
                                self.compile_expr(arg0, cap_reg)?;
                                let z2c = self.current_chunk().add_constant(Value::number(0.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    z2_reg as u8,
                                    0,
                                    0,
                                    z2c as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::Greater,
                                    eq_reg as u8,
                                    cap_reg as u8,
                                    z2_reg as u8,
                                    0,
                                );
                                let j_skip = self.emit_jump(OpCode::JumpIfFalse, eq_reg);
                                self.current_chunk().write_instruction(
                                    OpCode::RawAlloc,
                                    ptr_reg as u8,
                                    cap_reg as u8,
                                    0,
                                    elem_size as u32,
                                );
                                let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 0,
                                    kind: RawScalarKind::Ptr,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    dest as u8,
                                    ptr_reg as u8,
                                    0,
                                    ptr_meta,
                                );
                                let cap_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 16,
                                    kind: RawScalarKind::U64,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    dest as u8,
                                    cap_reg as u8,
                                    0,
                                    cap_meta,
                                );
                                self.patch_jump(j_skip);
                            }
                        }
                        return Ok(true);
                    }
                    _ => {}
                },
                "DebugAllocator" => {
                    let subop = match method.as_str() {
                        "leakCount" => Some(0u32),
                        "liveBytes" => Some(1u32),
                        "reset" => Some(2u32),
                        _ => None,
                    };
                    if let Some(op) = subop {
                        self.current_chunk()
                            .write_instruction(OpCode::RawDebugOp, dest as u8, 0, 0, op);
                        return Ok(true);
                    }
                }
                _ => {}
            }
        }

        // Instance method lowering for built-in manual containers/allocators & unmanaged structs.
        if let Some(obj_ty) = self.infer_type_node(obj) {
            if let Some(s_name) = self.is_raw_struct_or_ptr(&obj_ty) {
                match s_name.as_str() {
                    "RawStr" => match method.as_str() {
                        "asStr" => {
                            let recv_reg = std::cmp::max(self.next_reg, dest + 1);
                            self.compile_expr(obj, recv_reg)?;
                            self.current_chunk().write_instruction(
                                OpCode::RawStrOp,
                                dest as u8,
                                recv_reg as u8,
                                0,
                                2,
                            );
                            return Ok(true);
                        }
                        "free" => {
                            let recv_reg = std::cmp::max(self.next_reg, dest + 1);
                            self.compile_expr(obj, recv_reg)?;
                            self.current_chunk().write_instruction(
                                OpCode::RawStrOp,
                                dest as u8,
                                recv_reg as u8,
                                0,
                                3,
                            );
                            self.current_chunk()
                                .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                            return Ok(true);
                        }
                        _ => {}
                    },
                    "Arena" => match method.as_str() {
                        "alloc" => {
                            let (elem_size, elem_align) = if let Some(t) = type_args.first() {
                                let l = self.type_byte_layout(t);
                                (
                                    l.as_ref().map(|v| v.size).unwrap_or(1).max(1),
                                    l.as_ref().map(|v| v.align).unwrap_or(8).clamp(1, 16),
                                )
                            } else {
                                (1usize, 8usize)
                            };
                            let scratch = std::cmp::max(self.next_reg, dest + 1);
                            let arena_reg = scratch;
                            let count_reg = scratch + 1;
                            self.compile_expr(obj, arena_reg)?;
                            if let Some(arg0) = args.first() {
                                self.compile_expr(arg0, count_reg)?;
                            } else {
                                let c = self.current_chunk().add_constant(Value::number(1.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    count_reg as u8,
                                    0,
                                    0,
                                    c as u32,
                                );
                            }
                            self.current_chunk().write_instruction(
                                OpCode::RawArenaOp,
                                dest as u8,
                                arena_reg as u8,
                                count_reg as u8,
                                pack_raw_pool_op(1, elem_align as u8, elem_size as u32),
                            );
                            return Ok(true);
                        }
                        "reset" | "destroy" => {
                            let subop = if method == "reset" { 2u8 } else { 3u8 };
                            let arena_reg = std::cmp::max(self.next_reg, dest + 1);
                            self.compile_expr(obj, arena_reg)?;
                            self.current_chunk().write_instruction(
                                OpCode::RawArenaOp,
                                dest as u8,
                                arena_reg as u8,
                                0,
                                pack_raw_pool_op(subop, 8, 1),
                            );
                            self.current_chunk()
                                .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                            return Ok(true);
                        }
                        _ => {}
                    },
                    "FixedBuffer" => match method.as_str() {
                        "alloc" => {
                            let (elem_size, elem_align) = if let Some(t) = type_args.first() {
                                let l = self.type_byte_layout(t);
                                (
                                    l.as_ref().map(|v| v.size).unwrap_or(1).max(1),
                                    l.as_ref().map(|v| v.align).unwrap_or(1).clamp(1, 16),
                                )
                            } else {
                                (1usize, 0usize)
                            };
                            let scratch = std::cmp::max(self.next_reg, dest + 1);
                            let fb_reg = scratch;
                            let count_reg = scratch + 1;
                            self.compile_expr(obj, fb_reg)?;
                            if let Some(arg0) = args.first() {
                                self.compile_expr(arg0, count_reg)?;
                            } else {
                                let c = self.current_chunk().add_constant(Value::number(1.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    count_reg as u8,
                                    0,
                                    0,
                                    c as u32,
                                );
                            }
                            self.current_chunk().write_instruction(
                                OpCode::RawFixedBufOp,
                                dest as u8,
                                fb_reg as u8,
                                count_reg as u8,
                                pack_raw_pool_op(2, elem_align as u8, elem_size as u32),
                            );
                            return Ok(true);
                        }
                        "reset" => {
                            let fb_reg = std::cmp::max(self.next_reg, dest + 1);
                            self.compile_expr(obj, fb_reg)?;
                            self.current_chunk().write_instruction(
                                OpCode::RawFixedBufOp,
                                dest as u8,
                                fb_reg as u8,
                                0,
                                pack_raw_pool_op(3, 1, 1),
                            );
                            self.current_chunk()
                                .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                            return Ok(true);
                        }
                        _ => {}
                    },
                    "RawVec" => {
                        let inner_ty = self.unwrap_pointer_target(&obj_ty).unwrap_or(obj_ty.clone());
                        let elem_ty = match self.resolve_alias_type(&inner_ty) {
                            TypeNode::Named(_, targs) => targs
                                .first()
                                .cloned()
                                .unwrap_or(TypeNode::Primitive(PrimitiveType::I64)),
                            _ => TypeNode::Primitive(PrimitiveType::I64),
                        };
                        let elem_layout = self.type_byte_layout(&elem_ty);
                        let elem_size = elem_layout.as_ref().map(|l| l.size).unwrap_or(8).max(1);
                        let elem_align = elem_layout.as_ref().map(|l| l.align).unwrap_or(8).clamp(1, 128);
                        let elem_kind = self.scalar_kind_of_type(&elem_ty);
                        let scratch = std::cmp::max(self.next_reg, dest + 1);

                        match method.as_str() {
                            "push" if !args.is_empty() => {
                                let v_reg = scratch;
                                let item_reg = scratch + 1;
                                let r_ptr = scratch + 2;
                                let r_len = scratch + 3;
                                let r_cap = scratch + 4;
                                let r_tmp = scratch + 5;
                                let r_cond = scratch + 6;
                                self.compile_expr(obj, v_reg)?;
                                self.compile_expr(&args[0], item_reg)?;

                                let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 0,
                                    kind: RawScalarKind::Ptr,
                                    has_index: false,
                                });
                                let len_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 8,
                                    kind: RawScalarKind::U64,
                                    has_index: false,
                                });
                                let cap_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 16,
                                    kind: RawScalarKind::U64,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_ptr as u8,
                                    v_reg as u8,
                                    0,
                                    ptr_meta,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_len as u8,
                                    v_reg as u8,
                                    0,
                                    len_meta,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_cap as u8,
                                    v_reg as u8,
                                    0,
                                    cap_meta,
                                );

                                self.current_chunk().write_instruction(
                                    OpCode::Equal,
                                    r_cond as u8,
                                    r_len as u8,
                                    r_cap as u8,
                                    0,
                                );
                                let j_no_grow = self.emit_jump(OpCode::JumpIfFalse, r_cond);

                                // Compute new_cap = cap == 0 ? 8 : cap * 2
                                let c0 = self.current_chunk().add_constant(Value::number(0.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    r_tmp as u8,
                                    0,
                                    0,
                                    c0 as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::Equal,
                                    r_cond as u8,
                                    r_cap as u8,
                                    r_tmp as u8,
                                    0,
                                );
                                let j_not_empty = self.emit_jump(OpCode::JumpIfFalse, r_cond);
                                let c8 = self.current_chunk().add_constant(Value::number(8.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    r_cap as u8,
                                    0,
                                    0,
                                    c8 as u32,
                                );
                                let j_after_cap = self.emit_jump(OpCode::Jump, 0);
                                self.patch_jump(j_not_empty);
                                let c2 = self.current_chunk().add_constant(Value::number(2.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    r_tmp as u8,
                                    0,
                                    0,
                                    c2 as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::Mul,
                                    r_cap as u8,
                                    r_cap as u8,
                                    r_tmp as u8,
                                    0,
                                );
                                self.patch_jump(j_after_cap);

                                self.current_chunk().write_instruction(
                                    OpCode::RawRealloc,
                                    r_ptr as u8,
                                    r_ptr as u8,
                                    r_cap as u8,
                                    elem_size as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    v_reg as u8,
                                    r_ptr as u8,
                                    0,
                                    ptr_meta,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    v_reg as u8,
                                    r_cap as u8,
                                    0,
                                    cap_meta,
                                );
                                self.patch_jump(j_no_grow);

                                if let Some(kind) = elem_kind {
                                    let slot_meta = self.emit_raw_op_meta(RawOpMeta {
                                        elem_size,
                                        field_offset: 0,
                                        kind,
                                        has_index: true,
                                    });
                                    self.current_chunk().write_instruction(
                                        OpCode::RawStore,
                                        r_ptr as u8,
                                        item_reg as u8,
                                        r_len as u8,
                                        slot_meta,
                                    );
                                } else {
                                    self.current_chunk().write_instruction(
                                        OpCode::RawPtrAdd,
                                        r_tmp as u8,
                                        r_ptr as u8,
                                        r_len as u8,
                                        elem_size as u32,
                                    );
                                    let sz_c = self
                                        .current_chunk()
                                        .add_constant(Value::number(elem_size as f64));
                                    self.current_chunk().write_instruction(
                                        OpCode::LoadConst,
                                        r_cap as u8,
                                        0,
                                        0,
                                        sz_c as u32,
                                    );
                                    self.current_chunk().write_instruction(
                                        OpCode::RawMemCopy,
                                        r_tmp as u8,
                                        item_reg as u8,
                                        r_cap as u8,
                                        0,
                                    );
                                }

                                let c1 = self.current_chunk().add_constant(Value::number(1.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    r_tmp as u8,
                                    0,
                                    0,
                                    c1 as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::Add,
                                    r_len as u8,
                                    r_len as u8,
                                    r_tmp as u8,
                                    0,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    v_reg as u8,
                                    r_len as u8,
                                    0,
                                    len_meta,
                                );
                                self.current_chunk()
                                    .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                                return Ok(true);
                            }
                            "pop" => {
                                let v_reg = scratch;
                                let r_ptr = scratch + 1;
                                let r_len = scratch + 2;
                                let r_one = scratch + 3;
                                self.compile_expr(obj, v_reg)?;
                                let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 0,
                                    kind: RawScalarKind::Ptr,
                                    has_index: false,
                                });
                                let len_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 8,
                                    kind: RawScalarKind::U64,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_len as u8,
                                    v_reg as u8,
                                    0,
                                    len_meta,
                                );
                                let c0 = self.current_chunk().add_constant(Value::number(0.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    r_one as u8,
                                    0,
                                    0,
                                    c0 as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::Greater,
                                    r_ptr as u8,
                                    r_len as u8,
                                    r_one as u8,
                                    0,
                                );
                                let j_non_empty = self.emit_jump(OpCode::JumpIfFalse, r_ptr);
                                let j_do_pop = self.emit_jump(OpCode::Jump, 0);

                                self.patch_jump(j_non_empty);
                                self.current_chunk()
                                    .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                                let j_done = self.emit_jump(OpCode::Jump, 0);

                                self.patch_jump(j_do_pop);
                                let c1 = self.current_chunk().add_constant(Value::number(1.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    r_one as u8,
                                    0,
                                    0,
                                    c1 as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::Sub,
                                    r_len as u8,
                                    r_len as u8,
                                    r_one as u8,
                                    0,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    v_reg as u8,
                                    r_len as u8,
                                    0,
                                    len_meta,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_ptr as u8,
                                    v_reg as u8,
                                    0,
                                    ptr_meta,
                                );
                                if let Some(kind) = elem_kind {
                                    let slot_meta = self.emit_raw_op_meta(RawOpMeta {
                                        elem_size,
                                        field_offset: 0,
                                        kind,
                                        has_index: true,
                                    });
                                    self.current_chunk().write_instruction(
                                        OpCode::RawLoad,
                                        dest as u8,
                                        r_ptr as u8,
                                        r_len as u8,
                                        slot_meta,
                                    );
                                } else {
                                    self.current_chunk().write_instruction(
                                        OpCode::StackAlloc,
                                        dest as u8,
                                        elem_align as u8,
                                        0,
                                        elem_size as u32,
                                    );
                                    let src_slot = scratch + 4;
                                    self.current_chunk().write_instruction(
                                        OpCode::RawPtrAdd,
                                        src_slot as u8,
                                        r_ptr as u8,
                                        r_len as u8,
                                        elem_size as u32,
                                    );
                                    let sz_c = self
                                        .current_chunk()
                                        .add_constant(Value::number(elem_size as f64));
                                    self.current_chunk().write_instruction(
                                        OpCode::LoadConst,
                                        r_one as u8,
                                        0,
                                        0,
                                        sz_c as u32,
                                    );
                                    self.current_chunk().write_instruction(
                                        OpCode::RawMemCopy,
                                        dest as u8,
                                        src_slot as u8,
                                        r_one as u8,
                                        0,
                                    );
                                }
                                self.patch_jump(j_done);
                                return Ok(true);
                            }
                            "clear" => {
                                let v_reg = scratch;
                                let z_reg = scratch + 1;
                                self.compile_expr(obj, v_reg)?;
                                let zc = self.current_chunk().add_constant(Value::number(0.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    z_reg as u8,
                                    0,
                                    0,
                                    zc as u32,
                                );
                                let len_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 8,
                                    kind: RawScalarKind::U64,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    v_reg as u8,
                                    z_reg as u8,
                                    0,
                                    len_meta,
                                );
                                self.current_chunk()
                                    .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                                return Ok(true);
                            }
                            "free" => {
                                let v_reg = scratch;
                                let r_ptr = scratch + 1;
                                let z_reg = scratch + 2;
                                let sz_reg = scratch + 3;
                                self.compile_expr(obj, v_reg)?;
                                let ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 0,
                                    kind: RawScalarKind::Ptr,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_ptr as u8,
                                    v_reg as u8,
                                    0,
                                    ptr_meta,
                                );
                                self.current_chunk()
                                    .write_instruction(OpCode::RawFree, r_ptr as u8, 0, 0, 0);
                                let zc = self.current_chunk().add_constant(Value::number(0.0));
                                let szc = self.current_chunk().add_constant(Value::number(24.0));
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    z_reg as u8,
                                    0,
                                    0,
                                    zc as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::LoadConst,
                                    sz_reg as u8,
                                    0,
                                    0,
                                    szc as u32,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawMemCopy,
                                    v_reg as u8,
                                    z_reg as u8,
                                    sz_reg as u8,
                                    1,
                                );
                                self.current_chunk()
                                    .write_instruction(OpCode::LoadNull, dest as u8, 0, 0, 0);
                                return Ok(true);
                            }
                            "asSlice" => {
                                let v_reg = scratch;
                                let r_ptr = scratch + 1;
                                let r_len = scratch + 2;
                                self.compile_expr(obj, v_reg)?;
                                let vec_ptr_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 0,
                                    kind: RawScalarKind::Ptr,
                                    has_index: false,
                                });
                                let vec_len_meta = self.emit_raw_op_meta(RawOpMeta {
                                    elem_size: 0,
                                    field_offset: 8,
                                    kind: RawScalarKind::U64,
                                    has_index: false,
                                });
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_ptr as u8,
                                    v_reg as u8,
                                    0,
                                    vec_ptr_meta,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawLoad,
                                    r_len as u8,
                                    v_reg as u8,
                                    0,
                                    vec_len_meta,
                                );
                                self.current_chunk()
                                    .write_instruction(OpCode::StackAlloc, dest as u8, 8, 0, 16);
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    dest as u8,
                                    r_ptr as u8,
                                    0,
                                    vec_ptr_meta,
                                );
                                self.current_chunk().write_instruction(
                                    OpCode::RawStore,
                                    dest as u8,
                                    r_len as u8,
                                    0,
                                    vec_len_meta,
                                );
                                return Ok(true);
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }

                let found_method = self
                    .raw_struct_methods
                    .borrow()
                    .get(&(s_name.clone(), method.clone()))
                    .cloned();
                if let Some(method_fn) = found_method {
                    let temp_start = std::cmp::max(self.next_reg, dest);
                    let fn_ptr = crate::vm::gc::gc_allocate(crate::vm::gc::GcData::Function(Box::new(method_fn)));
                    let fn_idx = self.current_chunk().add_constant(Value::function(fn_ptr));
                    self.current_chunk().write_instruction(
                        OpCode::Closure,
                        temp_start as u8,
                        0,
                        0,
                        fn_idx as u32,
                    );
                    self.compile_expr(obj, temp_start + 1)?;
                    for (i, arg) in args.iter().enumerate() {
                        self.compile_expr(arg, temp_start + 2 + i)?;
                    }
                    self.current_chunk().write_instruction(
                        OpCode::Call,
                        dest as u8,
                        temp_start as u8,
                        0,
                        (args.len() + 1) as u32,
                    );
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    pub(crate) fn addr_taken_scalar_kind(&self, local_idx: usize) -> Option<RawScalarKind> {
        let local = self.locals.get(local_idx)?;
        let ty = local
            .ty
            .as_deref()
            .map(TypeNode::from_type_str)
            .unwrap_or(TypeNode::Primitive(PrimitiveType::I64));
        self.scalar_kind_of_type(&ty).or(Some(RawScalarKind::I64))
    }

    pub(crate) fn addr_taken_global_kind(&self, name: &str) -> RawScalarKind {
        let ty = self
            .global_types
            .get(name)
            .map(|s| TypeNode::from_type_str(s))
            .unwrap_or(TypeNode::Primitive(PrimitiveType::I64));
        self.scalar_kind_of_type(&ty).unwrap_or(RawScalarKind::I64)
    }

    pub(crate) fn addr_taken_scalar_size_align(&self, ty_str: Option<&str>) -> (usize, usize, RawScalarKind) {
        let ty = ty_str
            .map(TypeNode::from_type_str)
            .unwrap_or(TypeNode::Primitive(PrimitiveType::I64));
        let kind = self.scalar_kind_of_type(&ty).unwrap_or(RawScalarKind::I64);
        if let Some(l) = self.type_byte_layout(&ty) {
            (align_up(l.size.max(1), 1), l.align.max(1), kind)
        } else {
            (8, 8, kind)
        }
    }
}

fn v_is_raw_vec(expr: &Expr) -> bool {
    matches!(expr, Expr::Variable(name, _) if name == "RawVec")
}
