//! AST-level dead declaration and pure-object-property pruning for standalone AOT builds.

use std::collections::{HashMap, HashSet, VecDeque};

use eronom::frontend::{Expr, LiteralValue, Stmt};

#[derive(Default)]
struct AstScanInfo {
    mutated_vars: HashSet<String>,
    inner_binders: HashSet<String>,
    whole_ref_or_mutated_obj: HashSet<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct RefSet {
    whole_vars: HashSet<String>,
    prop_gets: HashSet<(String, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PrunableKind {
    Whole,
    SplitObject,
}

fn unwrap_export(stmt: &Stmt) -> (bool, &Stmt) {
    match stmt {
        Stmt::Export(inner) => (true, inner),
        other => (false, other),
    }
}

fn is_pure_initializer(decl_name: &str, expr: &Expr, pure_globals: &HashSet<String>) -> bool {
    match expr {
        Expr::Literal(_) | Expr::Function(_, _, _, _, _) => true,
        Expr::Variable(v, _) => v == decl_name || pure_globals.contains(v),
        Expr::Array(items) => items
            .iter()
            .all(|item| is_pure_initializer(decl_name, item, pure_globals)),
        Expr::Object(pairs) => pairs
            .iter()
            .all(|(_, val)| is_pure_initializer(decl_name, val, pure_globals)),
        _ => false,
    }
}

fn scan_stmt_info(stmt: &Stmt, is_top_level: bool, info: &mut AstScanInfo) {
    match stmt {
        Stmt::Expr(expr) | Stmt::Print(expr) | Stmt::Throw(expr) => {
            scan_expr_info(expr, info);
        }
        Stmt::Return(opt_expr, _) => {
            if let Some(expr) = opt_expr {
                scan_expr_info(expr, info);
            }
        }
        Stmt::VarDecl(name, _, _, init, _) => {
            if !is_top_level {
                info.inner_binders.insert(name.clone());
            }
            scan_expr_info(init, info);
        }
        Stmt::Export(inner) => scan_stmt_info(inner, is_top_level, info),
        Stmt::Block(stmts) => {
            for s in stmts {
                scan_stmt_info(s, false, info);
            }
        }
        Stmt::If(cond, then_b, else_b) => {
            scan_expr_info(cond, info);
            scan_stmt_info(then_b, false, info);
            if let Some(else_stmt) = else_b {
                scan_stmt_info(else_stmt, false, info);
            }
        }
        Stmt::While(cond, body) => {
            scan_expr_info(cond, info);
            scan_stmt_info(body, false, info);
        }
        Stmt::For(var, start, end, body) => {
            info.inner_binders.insert(var.clone());
            info.mutated_vars.insert(var.clone());
            scan_expr_info(start, info);
            scan_expr_info(end, info);
            scan_stmt_info(body, false, info);
        }
        Stmt::ForIn(var, iter, body) => {
            info.inner_binders.insert(var.clone());
            info.mutated_vars.insert(var.clone());
            scan_expr_info(iter, info);
            scan_stmt_info(body, false, info);
        }
        Stmt::Try(try_b, catch_clause, finally_b) => {
            scan_stmt_info(try_b, false, info);
            if let Some((err_var, catch_b)) = catch_clause {
                info.inner_binders.insert(err_var.clone());
                scan_stmt_info(catch_b, false, info);
            }
            if let Some(fin_b) = finally_b {
                scan_stmt_info(fin_b, false, info);
            }
        }
        Stmt::Switch(target, cases, default_b) => {
            scan_expr_info(target, info);
            for case in cases {
                for v in &case.values {
                    scan_expr_info(v, info);
                }
                scan_stmt_info(&case.body, false, info);
            }
            if let Some(def_b) = default_b {
                scan_stmt_info(def_b, false, info);
            }
        }
        Stmt::Concurrent(inner) | Stmt::Sync(inner) | Stmt::RawBlock(inner, _) | Stmt::Defer(inner, _) | Stmt::ErrDefer(inner, _) => {
            scan_stmt_info(inner, false, info);
        }
        Stmt::Struct(_, _, _, methods, _) => {
            for (_, params, body) in methods {
                for p in params {
                    info.inner_binders.insert(p.clone());
                }
                scan_stmt_info(body, false, info);
            }
        }
        Stmt::Break
        | Stmt::Continue
        | Stmt::Import(_, _)
        | Stmt::Interface(_, _, _, _)
        | Stmt::TypeAlias(_, _, _, _)
        | Stmt::Enum(_, _, _) => {}
    }
}

fn scan_expr_info(expr: &Expr, info: &mut AstScanInfo) {
    match expr {
        Expr::Literal(_) => {}
        Expr::Variable(name, _) => {
            info.whole_ref_or_mutated_obj.insert(name.clone());
        }
        Expr::Assign(name, rhs, _) => {
            info.mutated_vars.insert(name.clone());
            info.whole_ref_or_mutated_obj.insert(name.clone());
            scan_expr_info(rhs, info);
        }
        Expr::Get(obj, _) => {
            // Static `Ident.prop` read does not escape the whole object binding.
            if !matches!(&**obj, Expr::Variable(_, _)) {
                scan_expr_info(obj, info);
            }
        }
        Expr::Set(obj, _, val) => {
            if let Expr::Variable(name, _) = &**obj {
                info.mutated_vars.insert(name.clone());
                info.whole_ref_or_mutated_obj.insert(name.clone());
            } else {
                scan_expr_info(obj, info);
            }
            scan_expr_info(val, info);
        }
        Expr::Binary(l, _, r) | Expr::Logical(l, _, r) | Expr::GetIndex(l, r) => {
            scan_expr_info(l, info);
            scan_expr_info(r, info);
        }
        Expr::Unary(_, inner) | Expr::Spawn(inner) | Expr::Await(inner) | Expr::New(inner) | Expr::Deref(inner, _) | Expr::AddrOf(inner, _) => {
            scan_expr_info(inner, info);
        }
        Expr::SetDeref(ptr_expr, val, _) => {
            scan_expr_info(ptr_expr, info);
            scan_expr_info(val, info);
        }
        Expr::Slice(target, start, end) => {
            scan_expr_info(target, info);
            if let Some(s) = start {
                scan_expr_info(s, info);
            }
            if let Some(e) = end {
                scan_expr_info(e, info);
            }
        }
        Expr::SizeOf(_, _) | Expr::AlignOf(_, _) | Expr::OffsetOf(_, _, _) => {}
        Expr::Prefix(_, inner) | Expr::Postfix(_, inner) => {
            if let Expr::Variable(name, _) = &**inner {
                info.mutated_vars.insert(name.clone());
                info.whole_ref_or_mutated_obj.insert(name.clone());
            } else {
                scan_expr_info(inner, info);
            }
        }
        Expr::Ternary(c, t, e) | Expr::SetIndex(c, t, e) => {
            scan_expr_info(c, info);
            scan_expr_info(t, info);
            scan_expr_info(e, info);
        }
        Expr::Call(callee, args) | Expr::GenericCall(callee, _, args) => {
            scan_expr_info(callee, info);
            for arg in args {
                scan_expr_info(arg, info);
            }
        }
        Expr::Array(items) => {
            for item in items {
                scan_expr_info(item, info);
            }
        }
        Expr::Object(pairs) => {
            for (_, val) in pairs {
                scan_expr_info(val, info);
            }
        }
        Expr::Function(params, _, body, _, _) => {
            for p in params {
                info.inner_binders.insert(p.name.clone());
            }
            scan_stmt_info(body, false, info);
        }
        Expr::StructInst(_, fields, _) => {
            for (_, val) in fields {
                scan_expr_info(val, info);
            }
        }
        Expr::TypeCast(inner, _, _) => {
            scan_expr_info(inner, info);
        }
    }
}

fn collect_stmt_refs(stmt: &Stmt, refs: &mut RefSet) {
    match stmt {
        Stmt::Expr(expr) | Stmt::Print(expr) | Stmt::Throw(expr) => collect_expr_refs(expr, refs),
        Stmt::Return(opt_expr, _) => {
            if let Some(expr) = opt_expr {
                collect_expr_refs(expr, refs);
            }
        }
        Stmt::VarDecl(_, _, _, init, _) => collect_expr_refs(init, refs),
        Stmt::Export(inner) | Stmt::Concurrent(inner) | Stmt::Sync(inner) | Stmt::RawBlock(inner, _) | Stmt::Defer(inner, _) | Stmt::ErrDefer(inner, _) => {
            collect_stmt_refs(inner, refs);
        }
        Stmt::Block(stmts) => {
            for s in stmts {
                collect_stmt_refs(s, refs);
            }
        }
        Stmt::If(cond, then_b, else_b) => {
            collect_expr_refs(cond, refs);
            collect_stmt_refs(then_b, refs);
            if let Some(else_stmt) = else_b {
                collect_stmt_refs(else_stmt, refs);
            }
        }
        Stmt::While(cond, body) => {
            collect_expr_refs(cond, refs);
            collect_stmt_refs(body, refs);
        }
        Stmt::For(_, start, end, body) => {
            collect_expr_refs(start, refs);
            collect_expr_refs(end, refs);
            collect_stmt_refs(body, refs);
        }
        Stmt::ForIn(_, iter, body) => {
            collect_expr_refs(iter, refs);
            collect_stmt_refs(body, refs);
        }
        Stmt::Try(try_b, catch_clause, finally_b) => {
            collect_stmt_refs(try_b, refs);
            if let Some((_, catch_b)) = catch_clause {
                collect_stmt_refs(catch_b, refs);
            }
            if let Some(fin_b) = finally_b {
                collect_stmt_refs(fin_b, refs);
            }
        }
        Stmt::Switch(target, cases, default_b) => {
            collect_expr_refs(target, refs);
            for case in cases {
                for v in &case.values {
                    collect_expr_refs(v, refs);
                }
                collect_stmt_refs(&case.body, refs);
            }
            if let Some(def_b) = default_b {
                collect_stmt_refs(def_b, refs);
            }
        }
        Stmt::Struct(_, composed, _, methods, _) => {
            for parent in composed {
                refs.whole_vars.insert(parent.clone());
            }
            for (_, _, body) in methods {
                collect_stmt_refs(body, refs);
            }
        }
        Stmt::Break
        | Stmt::Continue
        | Stmt::Import(_, _)
        | Stmt::Interface(_, _, _, _)
        | Stmt::TypeAlias(_, _, _, _)
        | Stmt::Enum(_, _, _) => {}
    }
}

fn collect_expr_refs(expr: &Expr, refs: &mut RefSet) {
    match expr {
        Expr::Literal(_) => {}
        Expr::Variable(name, _) => {
            refs.whole_vars.insert(name.clone());
        }
        Expr::Assign(name, rhs, _) => {
            refs.whole_vars.insert(name.clone());
            collect_expr_refs(rhs, refs);
        }
        Expr::Get(obj, prop) => {
            if let Expr::Variable(name, _) = &**obj {
                refs.prop_gets.insert((name.clone(), prop.clone()));
            } else {
                collect_expr_refs(obj, refs);
            }
        }
        Expr::Set(obj, _, val) => {
            collect_expr_refs(obj, refs);
            collect_expr_refs(val, refs);
        }
        Expr::Binary(l, _, r) | Expr::Logical(l, _, r) | Expr::GetIndex(l, r) => {
            collect_expr_refs(l, refs);
            collect_expr_refs(r, refs);
        }
        Expr::Unary(_, inner)
        | Expr::Prefix(_, inner)
        | Expr::Postfix(_, inner)
        | Expr::Spawn(inner)
        | Expr::Await(inner)
        | Expr::New(inner)
        | Expr::Deref(inner, _)
        | Expr::AddrOf(inner, _)
        | Expr::TypeCast(inner, _, _) => {
            collect_expr_refs(inner, refs);
        }
        Expr::SetDeref(ptr_expr, val, _) => {
            collect_expr_refs(ptr_expr, refs);
            collect_expr_refs(val, refs);
        }
        Expr::Slice(target, start, end) => {
            collect_expr_refs(target, refs);
            if let Some(s) = start {
                collect_expr_refs(s, refs);
            }
            if let Some(e) = end {
                collect_expr_refs(e, refs);
            }
        }
        Expr::SizeOf(_, _) | Expr::AlignOf(_, _) | Expr::OffsetOf(_, _, _) => {}
        Expr::Ternary(c, t, e) | Expr::SetIndex(c, t, e) => {
            collect_expr_refs(c, refs);
            collect_expr_refs(t, refs);
            collect_expr_refs(e, refs);
        }
        Expr::Call(callee, args) | Expr::GenericCall(callee, _, args) => {
            collect_expr_refs(callee, refs);
            for arg in args {
                collect_expr_refs(arg, refs);
            }
        }
        Expr::Array(items) => {
            for item in items {
                collect_expr_refs(item, refs);
            }
        }
        Expr::Object(pairs) | Expr::StructInst(_, pairs, _) => {
            for (_, val) in pairs {
                collect_expr_refs(val, refs);
            }
        }
        Expr::Function(_, _, body, _, _) => {
            collect_stmt_refs(body, refs);
        }
    }
}

fn has_distinct_keys(pairs: &[(String, Expr)]) -> bool {
    let mut seen = HashSet::with_capacity(pairs.len());
    pairs.iter().all(|(k, _)| seen.insert(k.as_str()))
}

/// Removes unreachable pure top-level declarations (and unreachable properties on pure
/// statically-accessed top-level objects like `std/http.er`'s `Response`) prior to
/// bytecode compilation so dead library functions are excluded from AOT payloads.
pub fn prune_dead_top_level_stmts(stmts: Vec<Stmt>) -> Vec<Stmt> {
    let mut decl_counts: HashMap<String, usize> = HashMap::new();
    let mut scan_info = AstScanInfo::default();

    for stmt in &stmts {
        let (_, inner) = unwrap_export(stmt);
        if let Stmt::VarDecl(name, _, _, _, _) = inner {
            *decl_counts.entry(name.clone()).or_insert(0) += 1;
        }
        scan_stmt_info(stmt, true, &mut scan_info);
    }

    let mut pure_globals = HashSet::new();
    let mut prunable_kind_by_idx: Vec<Option<(String, PrunableKind)>> = Vec::with_capacity(stmts.len());

    for stmt in &stmts {
        let (_, inner) = unwrap_export(stmt);
        let entry = if let Stmt::VarDecl(name, ty, _, init, _) = inner {
            if ty.is_none()
                && decl_counts.get(name).copied().unwrap_or(0) == 1
                && !scan_info.mutated_vars.contains(name)
                && is_pure_initializer(name, init, &pure_globals)
            {
                let is_split_object = matches!(init, Expr::Object(pairs) if !pairs.is_empty() && has_distinct_keys(pairs))
                    && !scan_info.whole_ref_or_mutated_obj.contains(name)
                    && !scan_info.inner_binders.contains(name);
                pure_globals.insert(name.clone());
                Some((
                    name.clone(),
                    if is_split_object {
                        PrunableKind::SplitObject
                    } else {
                        PrunableKind::Whole
                    },
                ))
            } else {
                None
            }
        } else {
            None
        };
        prunable_kind_by_idx.push(entry);
    }

    let mut decl_idx_by_name: HashMap<String, (usize, PrunableKind)> = HashMap::new();
    for (idx, item) in prunable_kind_by_idx.iter().enumerate() {
        if let Some((name, kind)) = item {
            decl_idx_by_name.insert(name.clone(), (idx, *kind));
        }
    }

    let mut live_whole: HashSet<String> = HashSet::new();
    let mut live_props: HashMap<String, HashSet<String>> = HashMap::new();
    let mut queue: VecDeque<(String, Option<String>)> = VecDeque::new();

    let enqueue_refs = |refs: RefSet,
                        decl_idx_by_name: &HashMap<String, (usize, PrunableKind)>,
                        live_whole: &mut HashSet<String>,
                        live_props: &mut HashMap<String, HashSet<String>>,
                        queue: &mut VecDeque<(String, Option<String>)>| {
        for var in refs.whole_vars {
            if let Some((_, kind)) = decl_idx_by_name.get(&var) {
                match kind {
                    PrunableKind::Whole => {
                        if live_whole.insert(var.clone()) {
                            queue.push_back((var, None));
                        }
                    }
                    PrunableKind::SplitObject => {
                        if live_whole.insert(var.clone()) {
                            queue.push_back((var, None));
                        }
                    }
                }
            }
        }
        for (obj, prop) in refs.prop_gets {
            if let Some((_, kind)) = decl_idx_by_name.get(&obj) {
                match kind {
                    PrunableKind::Whole => {
                        if live_whole.insert(obj.clone()) {
                            queue.push_back((obj, None));
                        }
                    }
                    PrunableKind::SplitObject => {
                        if live_props.entry(obj.clone()).or_default().insert(prop.clone()) {
                            queue.push_back((obj, Some(prop)));
                        }
                    }
                }
            }
        }
    };

    for (idx, stmt) in stmts.iter().enumerate() {
        if prunable_kind_by_idx[idx].is_none() {
            let mut refs = RefSet::default();
            collect_stmt_refs(stmt, &mut refs);
            enqueue_refs(
                refs,
                &decl_idx_by_name,
                &mut live_whole,
                &mut live_props,
                &mut queue,
            );
        }
    }

    while let Some((name, opt_prop)) = queue.pop_front() {
        let Some(&(idx, _)) = decl_idx_by_name.get(&name) else {
            continue;
        };
        let (_, inner) = unwrap_export(&stmts[idx]);
        let Stmt::VarDecl(_, _, _, init, _) = inner else {
            continue;
        };

        let mut refs = RefSet::default();
        match opt_prop {
            None => {
                // Skip self-referential alias target on `export const x = x` so it does not keep itself alive.
                if !matches!(init, Expr::Variable(v, _) if v == &name) {
                    collect_expr_refs(init, &mut refs);
                }
            }
            Some(ref prop_name) => {
                if let Expr::Object(pairs) = init {
                    for (k, val_expr) in pairs {
                        if k == prop_name {
                            collect_expr_refs(val_expr, &mut refs);
                            break;
                        }
                    }
                }
            }
        }

        enqueue_refs(
            refs,
            &decl_idx_by_name,
            &mut live_whole,
            &mut live_props,
            &mut queue,
        );
    }

    let mut out = Vec::with_capacity(stmts.len());
    for (idx, stmt) in stmts.into_iter().enumerate() {
        match &prunable_kind_by_idx[idx] {
            None => out.push(stmt),
            Some((name, PrunableKind::Whole)) => {
                if live_whole.contains(name) {
                    out.push(stmt);
                }
            }
            Some((name, PrunableKind::SplitObject)) => {
                if live_whole.contains(name) {
                    out.push(stmt);
                } else if let Some(kept_keys) = live_props.get(name) {
                    if !kept_keys.is_empty() {
                        out.push(filter_object_stmt(stmt, kept_keys));
                    }
                }
            }
        }
    }

    out
}

fn filter_object_stmt(stmt: Stmt, kept_keys: &HashSet<String>) -> Stmt {
    match stmt {
        Stmt::Export(inner) => Stmt::Export(Box::new(filter_object_stmt(*inner, kept_keys))),
        Stmt::VarDecl(name, ty, is_const, Expr::Object(pairs), loc) => {
            let filtered = pairs
                .into_iter()
                .filter(|(k, _)| kept_keys.contains(k))
                .collect();
            Stmt::VarDecl(name, ty, is_const, Expr::Object(filtered), loc)
        }
        other => other,
    }
}

/// Returns `true` if `stmts` explicitly configures TLS on `serve(...)` or invokes SSL server setup.
pub fn ast_uses_serve_tls(stmts: &[Stmt]) -> bool {
    let mut tls_vars = HashSet::new();
    collect_tls_object_vars(stmts, &mut tls_vars);
    stmts.iter().any(|s| stmt_uses_tls(s, &tls_vars))
}

fn collect_tls_object_vars(stmts: &[Stmt], tls_vars: &mut HashSet<String>) {
    for stmt in stmts {
        let (_, inner) = unwrap_export(stmt);
        match inner {
            Stmt::VarDecl(name, _, _, init, _) => {
                if object_has_tls_key(init) {
                    tls_vars.insert(name.clone());
                }
            }
            Stmt::Block(nested) => collect_tls_object_vars(nested, tls_vars),
            Stmt::If(_, t, e) => {
                collect_tls_object_vars(std::slice::from_ref(t.as_ref()), tls_vars);
                if let Some(el) = e {
                    collect_tls_object_vars(std::slice::from_ref(el.as_ref()), tls_vars);
                }
            }
            _ => {}
        }
    }
}

fn stmt_uses_tls(stmt: &Stmt, tls_vars: &HashSet<String>) -> bool {
    match stmt {
        Stmt::Expr(e) | Stmt::Print(e) | Stmt::Throw(e) => expr_uses_tls(e, tls_vars),
        Stmt::Return(Some(e), _) => expr_uses_tls(e, tls_vars),
        Stmt::VarDecl(_, _, _, init, _) => expr_uses_tls(init, tls_vars),
        Stmt::Export(inner) | Stmt::Concurrent(inner) | Stmt::Sync(inner) => {
            stmt_uses_tls(inner, tls_vars)
        }
        Stmt::Block(stmts) => stmts.iter().any(|s| stmt_uses_tls(s, tls_vars)),
        Stmt::If(c, t, e) => {
            expr_uses_tls(c, tls_vars)
                || stmt_uses_tls(t, tls_vars)
                || e.as_deref().map_or(false, |s| stmt_uses_tls(s, tls_vars))
        }
        Stmt::While(c, b) => expr_uses_tls(c, tls_vars) || stmt_uses_tls(b, tls_vars),
        Stmt::For(_, s, e, b) => {
            expr_uses_tls(s, tls_vars) || expr_uses_tls(e, tls_vars) || stmt_uses_tls(b, tls_vars)
        }
        Stmt::ForIn(_, it, b) => expr_uses_tls(it, tls_vars) || stmt_uses_tls(b, tls_vars),
        Stmt::Try(t, c, f) => {
            stmt_uses_tls(t, tls_vars)
                || c.as_ref().map_or(false, |(_, cb)| stmt_uses_tls(cb, tls_vars))
                || f.as_deref().map_or(false, |s| stmt_uses_tls(s, tls_vars))
        }
        Stmt::Switch(t, cases, def) => {
            expr_uses_tls(t, tls_vars)
                || cases.iter().any(|c| {
                    c.values.iter().any(|v| expr_uses_tls(v, tls_vars))
                        || stmt_uses_tls(&c.body, tls_vars)
                })
                || def.as_deref().map_or(false, |s| stmt_uses_tls(s, tls_vars))
        }
        Stmt::Struct(_, _, _, methods, _) => {
            methods.iter().any(|(_, _, b)| stmt_uses_tls(b, tls_vars))
        }
        _ => false,
    }
}

fn object_has_tls_key(expr: &Expr) -> bool {
    match expr {
        Expr::Object(pairs) => pairs.iter().any(|(k, v)| {
            ((k == "tls" || k == "ssl")
                && !matches!(
                    v,
                    Expr::Literal(LiteralValue::Boolean(false)) | Expr::Literal(LiteralValue::Null)
                ))
                || object_has_tls_key(v)
        }),
        _ => false,
    }
}

fn expr_uses_tls(expr: &Expr, tls_vars: &HashSet<String>) -> bool {
    match expr {
        Expr::Variable(name, _) if name == "er_http_create_server_ssl" => true,
        Expr::Call(callee, args) => {
            let is_serve_or_listen = match &**callee {
                Expr::Variable(n, _) => n == "serve",
                Expr::Get(_, prop) => prop == "listen",
                _ => false,
            };
            if is_serve_or_listen
                && args.iter().any(|a| {
                    object_has_tls_key(a)
                        || matches!(a, Expr::Variable(v, _) if tls_vars.contains(v))
                })
            {
                return true;
            }
            expr_uses_tls(callee, tls_vars) || args.iter().any(|a| expr_uses_tls(a, tls_vars))
        }
        Expr::Assign(_, rhs, _) => expr_uses_tls(rhs, tls_vars),
        Expr::Binary(l, _, r) | Expr::Logical(l, _, r) | Expr::GetIndex(l, r) => {
            expr_uses_tls(l, tls_vars) || expr_uses_tls(r, tls_vars)
        }
        Expr::Unary(_, i)
        | Expr::Prefix(_, i)
        | Expr::Postfix(_, i)
        | Expr::Spawn(i)
        | Expr::Await(i)
        | Expr::New(i)
        | Expr::Get(i, _)
        | Expr::TypeCast(i, _, _) => expr_uses_tls(i, tls_vars),
        Expr::Set(o, _, v) => expr_uses_tls(o, tls_vars) || expr_uses_tls(v, tls_vars),
        Expr::Ternary(c, t, e) | Expr::SetIndex(c, t, e) => {
            expr_uses_tls(c, tls_vars) || expr_uses_tls(t, tls_vars) || expr_uses_tls(e, tls_vars)
        }
        Expr::Array(items) => items.iter().any(|i| expr_uses_tls(i, tls_vars)),
        Expr::Object(pairs) | Expr::StructInst(_, pairs, _) => {
            pairs.iter().any(|(_, v)| expr_uses_tls(v, tls_vars))
        }
        Expr::Function(_, _, body, _, _) => stmt_uses_tls(body, tls_vars),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eronom::frontend::parse_and_resolve_imports;
    use std::path::PathBuf;

    fn write_temp_er(name: &str, src: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("eronom_prune_test_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("main.er");
        std::fs::write(&file, src).unwrap();
        (dir, file)
    }

    #[test]
    fn test_prune_drops_unused_std_http_declarations_and_unused_response_methods() {
        let std_http = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../std/http.er");
        let src = format!(
            "import {{ serve, Response }} from \"{}\"\nserve({{ port: 3000, fetch: (req) => Response.text(\"ok\") }})\n",
            std_http.display()
        );
        let (dir, file) = write_temp_er("http_minimal", &src);
        let stmts = parse_and_resolve_imports(&file).unwrap();
        assert!(stmts.len() > 2);

        let pruned = prune_dead_top_level_stmts(stmts);
        let decl_names: Vec<String> = pruned
            .iter()
            .filter_map(|s| match unwrap_export(s).1 {
                Stmt::VarDecl(n, _, _, _, _) => Some(n.clone()),
                _ => None,
            })
            .collect();

        assert!(decl_names.contains(&"serve".to_string()));
        assert!(decl_names.contains(&"Response".to_string()));
        assert!(!decl_names.contains(&"router".to_string()));
        assert!(!decl_names.contains(&"createServer".to_string()));
        assert!(!decl_names.contains(&"matchPath".to_string()));
        assert!(!decl_names.contains(&"status".to_string()));

        let response_decl = pruned
            .iter()
            .find_map(|s| match unwrap_export(s).1 {
                Stmt::VarDecl(n, _, _, Expr::Object(pairs), _) if n == "Response" => Some(pairs),
                _ => None,
            })
            .expect("Response decl should survive");
        let keys: Vec<&str> = response_decl.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, vec!["text"]);
        assert!(!ast_uses_serve_tls(&pruned));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_prune_keeps_whole_object_when_passed_as_value() {
        let src = r#"
const Box = { a: () => 1, b: () => 2 }
fn take(x) { return x.b() }
print(take(Box))
"#;
        let (dir, file) = write_temp_er("whole_obj", src);
        let stmts = parse_and_resolve_imports(&file).unwrap();
        let pruned = prune_dead_top_level_stmts(stmts);
        let box_decl = pruned
            .iter()
            .find_map(|s| match unwrap_export(s).1 {
                Stmt::VarDecl(n, _, _, Expr::Object(pairs), _) if n == "Box" => Some(pairs),
                _ => None,
            })
            .expect("Box decl should survive");
        assert_eq!(box_decl.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn test_ast_uses_serve_tls_detects_tls_option() {
        let src = r#"
const tlsOpts = { tls: { cert: "a.pem", key: "b.pem" } }
serve(tlsOpts)
"#;
        let (dir, file) = write_temp_er("tls_opt", src);
        let stmts = parse_and_resolve_imports(&file).unwrap();
        assert!(ast_uses_serve_tls(&stmts));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
