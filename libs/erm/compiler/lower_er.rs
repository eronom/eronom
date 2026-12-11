use std::collections::HashMap;

use super::blocks::{parse_for_block_at, parse_if_block_at, try_parse_for_header, try_parse_if_header, validate_template_directives};
use super::page::{
    apply_prod_manifest_and_env, build_client_script_assets, discover_layout_and_loading_paths,
    format_style_assets, wrap_html_document_shell,
};
use super::template_js::ScriptStyleRanges;
use super::transform::{preprocess_erm_template, strip_template_comments};
use super::tree::{TreeProcessOptions, process_component_tree_with_options};
use super::utils::{
    extract_state_variable_init, find_matching_close_brace, parse_import_default, parse_import_named,
    read_file_or_vfs, scan_state_decls, strip_leading_export,
};

#[derive(Debug, Clone)]
pub struct LoweredErmPage {
    pub fn_name: String,
    pub er_source: String,
    pub is_pure_static: bool,
    pub static_html: Option<String>,
    pub uses_client_runtime: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ErTemplateNode {
    Static(String),
    Expr {
        expr: String,
        escape: bool,
    },
    IfChain {
        branches: Vec<(Option<String>, Vec<ErTemplateNode>)>,
    },
    ForLoop {
        item_var: String,
        index_var: Option<String>,
        iter_expr: String,
        body: Vec<ErTemplateNode>,
        empty_body: Option<Vec<ErTemplateNode>>,
    },
}

/// Returns shared Eronom runtime helper functions needed by lowered `.er` HTML builders.
pub fn shared_er_html_helpers() -> &'static str {
    r#"export fn __erm_escape_html(val) {
  if (val == null) {
    return ""
  }
  let s = "" + val
  s = stringReplace(s, "&", "&amp;")
  s = stringReplace(s, "<", "&lt;")
  s = stringReplace(s, ">", "&gt;")
  s = stringReplace(s, "\"", "&quot;")
  s = stringReplace(s, "'", "&#39;")
  return s
}

export fn __erm_to_str(val) {
  if (val == null) {
    return ""
  }
  return "" + val
}
"#
}

/// Sanitizes an Eronom page relative path into a valid `.er` builder identifier.
pub fn page_fn_name_from_route(route_path: &str) -> String {
    let mut name = String::from("render_page_");
    if route_path == "/" {
        name.push_str("index");
        return name;
    }
    for c in route_path.trim_start_matches('/').chars() {
        if c.is_ascii_alphanumeric() {
            name.push(c.to_ascii_lowercase());
        } else {
            name.push('_');
        }
    }
    name
}

fn script_open_tag_is_server(tag_header: &str) -> bool {
    let lower = tag_header.to_ascii_lowercase();
    if lower.contains("context=\"server\"") || lower.contains("context='server'") {
        return true;
    }
    for token in lower.split_whitespace() {
        let clean = token.trim_end_matches('>');
        if clean == "server" {
            return true;
        }
    }
    false
}

/// Extracts `<script server>` / `<script context="server">` bodies verbatim for server `.er`
/// execution and returns the remaining template markup without those server script tags.
pub(crate) fn extract_server_script_blocks(content: &str) -> (Vec<String>, String) {
    let mut server_blocks = Vec::new();
    let mut cleaned = String::with_capacity(content.len());
    let mut i = 0;

    while i < content.len() {
        if let Some(rel_start) = content[i..].find("<script") {
            let tag_start = i + rel_start;
            cleaned.push_str(&content[i..tag_start]);

            let Some(header_rel_end) = content[tag_start..].find('>') else {
                cleaned.push_str(&content[tag_start..]);
                return (server_blocks, cleaned);
            };
            let header_end = tag_start + header_rel_end + 1;
            let tag_header = &content[tag_start..header_end];

            let Some(close_rel) = content[header_end..].find("</script>") else {
                cleaned.push_str(&content[tag_start..]);
                return (server_blocks, cleaned);
            };
            let close_start = header_end + close_rel;
            let close_end = close_start + "</script>".len();

            if script_open_tag_is_server(tag_header) {
                let body = content[header_end..close_start].trim();
                if !body.is_empty() {
                    server_blocks.push(body.to_string());
                }
            } else {
                cleaned.push_str(&content[tag_start..close_end]);
            }
            i = close_end;
        } else {
            cleaned.push_str(&content[i..]);
            break;
        }
    }

    (server_blocks, cleaned)
}

fn replace_unquoted_keyword_calls(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0usize;
    let mut in_quote: Option<u8> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                out.push(b as char);
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            let ch = input[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
            continue;
        }

        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            out.push(b as char);
            i += 1;
            continue;
        }

        if input[i..].starts_with("===") {
            out.push_str("==");
            i += 3;
            continue;
        }
        if input[i..].starts_with("!==") {
            out.push_str("!=");
            i += 3;
            continue;
        }
        let prev_ident = i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
        if !prev_ident && input[i..].starts_with("useParams()") {
            out.push_str("c.req.params");
            i += "useParams()".len();
            continue;
        }
        if !prev_ident && input[i..].starts_with("useQuery()") {
            out.push_str("c.req.query");
            i += "useQuery()".len();
            continue;
        }

        let ch = input[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

pub(crate) fn sanitize_expr_for_er(raw: &str) -> String {
    replace_unquoted_keyword_calls(raw.trim())
}

fn is_client_only_stmt(line: &str) -> bool {
    let t = line.trim();
    if t.is_empty() || t.starts_with("//") {
        return true;
    }
    if parse_import_default(t).is_some() || parse_import_named(t).is_some() {
        return true;
    }
    const CLIENT_MARKERS: &[&str] = &[
        "useStyle(",
        "useEffect(",
        "useFetch(",
        "createResource(",
        "createSignal(",
        "createEffect(",
        "onMount(",
        "onCleanup(",
        "useProps(",
        "bindText(",
        "bindEvent(",
        "bindAttr(",
        "bindSpread(",
        "bindProvider(",
        "renderIf(",
        "renderFor(",
        "setCurrentPageDispose(",
        "setParams(",
        "document.",
        "window.",
        "erm.init(",
        "erm.get(",
        "erm.set(",
        "erm.update(",
        "useState(",
    ];
    CLIENT_MARKERS.iter().any(|m| t.contains(m))
}

fn collect_server_script_lines(
    server_blocks: &[String],
    client_template: &str,
) -> Vec<String> {
    let mut lines = Vec::new();
    for block in server_blocks {
        let converted = replace_unquoted_keyword_calls(block);
        for line in converted.lines() {
            let trimmed = strip_leading_export(line);
            if !trimmed.trim().is_empty() {
                lines.push(trimmed.trim_end().to_string());
            }
        }
    }

    // Also pull pure initializers (`const x = useState(0)` -> `let x = 0`, `const list = [...]`)
    // from regular `<script>` blocks so server rendering reflects initial component state cleanly.
    let mut search = 0usize;
    while let Some(rel) = client_template[search..].find("<script") {
        let s_start = search + rel;
        let Some(h_end_rel) = client_template[s_start..].find('>') else {
            break;
        };
        let h_end = s_start + h_end_rel + 1;
        let Some(c_rel) = client_template[h_end..].find("</script>") else {
            break;
        };
        let body = &client_template[h_end..h_end + c_rel];

        for decl in scan_state_decls(body) {
            if !decl.is_fetch {
                if let Some(init) = extract_state_variable_init(body, &decl.var_name) {
                    let clean_init = sanitize_expr_for_er(&init);
                    lines.push(format!("let {} = {}", decl.var_name, clean_init));
                }
            }
        }

        // Preserve pure top-level helper declarations (e.g. static arrays/objects/functions)
        let mut brace_depth = 0usize;
        let mut skipping_client_decl = false;
        for raw_line in body.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            if brace_depth == 0 {
                if is_client_only_stmt(trimmed) {
                    skipping_client_decl = trimmed.contains('{') || trimmed.contains('[') || trimmed.contains('(');
                    if skipping_client_decl {
                        brace_depth = delta_depth(trimmed).max(0) as usize;
                    }
                    continue;
                }
                skipping_client_decl = false;
                let line_clean = replace_unquoted_keyword_calls(strip_leading_export(trimmed).as_ref());
                lines.push(line_clean);
                brace_depth = delta_depth(trimmed).max(0) as usize;
            } else {
                let next_depth = (brace_depth as isize) + delta_depth(trimmed);
                brace_depth = next_depth.max(0) as usize;
                if !skipping_client_decl {
                    lines.push(replace_unquoted_keyword_calls(raw_line));
                }
                if brace_depth == 0 {
                    skipping_client_decl = false;
                }
            }
        }

        search = h_end + c_rel + "</script>".len();
    }

    lines
}

fn delta_depth(line: &str) -> isize {
    let mut delta = 0isize;
    let mut in_q: Option<char> = None;
    let mut prev_esc = false;
    for ch in line.chars() {
        if let Some(q) = in_q {
            if prev_esc {
                prev_esc = false;
                continue;
            }
            if ch == '\\' {
                prev_esc = true;
                continue;
            }
            if ch == q {
                in_q = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' | '`' => in_q = Some(ch),
            '{' | '(' | '[' => delta += 1,
            '}' | ')' | ']' => delta -= 1,
            _ => {}
        }
    }
    delta
}

fn has_client_reactivity_usage(scripts: &[String], state_vars: &[String]) -> bool {
    if !state_vars.is_empty() {
        return true;
    }
    const CLIENT_PATTERNS: &[&str] = &[
        "bindText(",
        "bindEvent(",
        "bindAttr(",
        "bindSpread(",
        "bindProvider(",
        "renderIf(",
        "renderFor(",
        "useFetch(",
        "createResource(",
        "useEffect(",
        "onMount(",
        "onCleanup(",
        "document.",
        "window.",
        "bindDialog(",
        "bindPopover(",
        "bindTabs(",
        "bindAccordion(",
        "bindMenu(",
        "bindSelect(",
        "erm.init(",
    ];
    scripts.iter().any(|s| CLIENT_PATTERNS.iter().any(|pat| s.contains(pat)))
}

/// Parses expanded ERM markup into a sequence of static, interpolation, conditional, and loop
/// nodes while ignoring `<script>` and `<style>` blocks cleanly.
pub(crate) fn parse_er_template_nodes(html: &str) -> Vec<ErTemplateNode> {
    let ranges = ScriptStyleRanges::new(html);
    let mut nodes = Vec::new();
    let mut static_buf = String::new();
    let mut i = 0usize;

    let flush_static = |buf: &mut String, out: &mut Vec<ErTemplateNode>| {
        if !buf.is_empty() {
            out.push(ErTemplateNode::Static(std::mem::take(buf)));
        }
    };

    while i < html.len() {
        if let Some(skip_to) = ranges.get_skip_pos(i) {
            static_buf.push_str(&html[i..skip_to]);
            i = skip_to;
            continue;
        }

        if html[i..].starts_with("<!--") {
            let end = html[i + 4..]
                .find("-->")
                .map(|off| i + 4 + off + 3)
                .unwrap_or(html.len());
            static_buf.push_str(&html[i..end]);
            i = end;
            continue;
        }

        if let Some((cond, body_start)) = try_parse_if_header(html, i) {
            flush_static(&mut static_buf, &mut nodes);
            let parsed = parse_if_block_at(html, cond, body_start);
            let branches = parsed
                .branches
                .into_iter()
                .map(|(opt_cond, body)| {
                    (
                        opt_cond.map(|c| sanitize_expr_for_er(&c)),
                        parse_er_template_nodes(&body),
                    )
                })
                .collect();
            nodes.push(ErTemplateNode::IfChain { branches });
            i = parsed.end_idx;
            continue;
        }

        if let Some((header, body_start)) = try_parse_for_header(html, i) {
            if let Some(parsed) = parse_for_block_at(html, &header, body_start) {
                flush_static(&mut static_buf, &mut nodes);
                let body_nodes = parse_er_template_nodes(&parsed.body);
                let empty_nodes = parsed
                    .empty_body
                    .as_deref()
                    .map(parse_er_template_nodes);
                nodes.push(ErTemplateNode::ForLoop {
                    item_var: parsed.item_var,
                    index_var: parsed.index_var,
                    iter_expr: sanitize_expr_for_er(&parsed.collection_expr),
                    body: body_nodes,
                    empty_body: empty_nodes,
                });
                i = parsed.end_idx;
                continue;
            }
        }

        let ch = html[i..].chars().next().unwrap();
        if ch == '{' {
            if let Some(close_rel) = find_matching_close_brace(&html[i + 1..]) {
                let brace_end = i + 1 + close_rel;
                let raw = html[i + 1..brace_end].trim();
                if raw.is_empty() || (raw.starts_with("/*") && raw.ends_with("*/")) {
                    i = brace_end + 1;
                    continue;
                }
                flush_static(&mut static_buf, &mut nodes);
                if let Some(raw_expr) = raw
                    .strip_prefix("@html ")
                    .or_else(|| raw.strip_prefix("@raw "))
                {
                    nodes.push(ErTemplateNode::Expr {
                        expr: sanitize_expr_for_er(raw_expr),
                        escape: false,
                    });
                } else {
                    nodes.push(ErTemplateNode::Expr {
                        expr: sanitize_expr_for_er(raw),
                        escape: true,
                    });
                }
                i = brace_end + 1;
                continue;
            }
        }

        static_buf.push(ch);
        i += ch.len_utf8();
    }

    flush_static(&mut static_buf, &mut nodes);
    coalesce_static_nodes(nodes)
}

fn coalesce_static_nodes(nodes: Vec<ErTemplateNode>) -> Vec<ErTemplateNode> {
    let mut out: Vec<ErTemplateNode> = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            ErTemplateNode::Static(s) => {
                if let Some(ErTemplateNode::Static(prev)) = out.last_mut() {
                    prev.push_str(&s);
                } else if !s.is_empty() {
                    out.push(ErTemplateNode::Static(s));
                }
            }
            ErTemplateNode::IfChain { branches } => {
                let clean_branches = branches
                    .into_iter()
                    .map(|(c, b)| (c, coalesce_static_nodes(b)))
                    .collect();
                out.push(ErTemplateNode::IfChain {
                    branches: clean_branches,
                });
            }
            ErTemplateNode::ForLoop {
                item_var,
                index_var,
                iter_expr,
                body,
                empty_body,
            } => {
                out.push(ErTemplateNode::ForLoop {
                    item_var,
                    index_var,
                    iter_expr,
                    body: coalesce_static_nodes(body),
                    empty_body: empty_body.map(coalesce_static_nodes),
                });
            }
            other => out.push(other),
        }
    }
    out
}

pub(crate) fn escape_er_string_literal(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub(crate) fn emit_nodes_push_statements(
    nodes: &[ErTemplateNode],
    buf_var: &str,
    indent: &str,
    loop_counter: &mut usize,
    out: &mut String,
) {
    for node in nodes {
        match node {
            ErTemplateNode::Static(s) => {
                if !s.is_empty() {
                    out.push_str(&format!(
                        "{}arrayPush({}, {})\n",
                        indent,
                        buf_var,
                        escape_er_string_literal(s)
                    ));
                }
            }
            ErTemplateNode::Expr { expr, escape } => {
                if *escape {
                    out.push_str(&format!(
                        "{}arrayPush({}, __erm_escape_html({}))\n",
                        indent, buf_var, expr
                    ));
                } else {
                    out.push_str(&format!(
                        "{}arrayPush({}, __erm_to_str({}))\n",
                        indent, buf_var, expr
                    ));
                }
            }
            ErTemplateNode::IfChain { branches } => {
                for (idx, (cond_opt, body)) in branches.iter().enumerate() {
                    if idx == 0 {
                        let cond = cond_opt.as_deref().unwrap_or("true");
                        out.push_str(&format!("{}if ({}) {{\n", indent, cond));
                    } else if let Some(cond) = cond_opt {
                        out.push_str(&format!("{}}} else if ({}) {{\n", indent, cond));
                    } else {
                        out.push_str(&format!("{}}} else {{\n", indent));
                    }
                    let child_indent = format!("{}  ", indent);
                    emit_nodes_push_statements(body, buf_var, &child_indent, loop_counter, out);
                }
                if !branches.is_empty() {
                    out.push_str(&format!("{}}}\n", indent));
                }
            }
            ErTemplateNode::ForLoop {
                item_var,
                index_var,
                iter_expr,
                body,
                empty_body,
            } => {
                let id = *loop_counter;
                *loop_counter += 1;
                let list_var = format!("__erm_list_{}", id);
                let idx_track_var = format!("__erm_idx_{}", id);
                let inner_indent = format!("{}    ", indent);

                out.push_str(&format!("{}let {} = ({})\n", indent, list_var, iter_expr));
                out.push_str(&format!(
                    "{}if ({} != null && arrayLen({}) > 0) {{\n",
                    indent, list_var, list_var
                ));
                if index_var.is_some() {
                    out.push_str(&format!("{}  let {} = 0\n", indent, idx_track_var));
                }
                out.push_str(&format!("{}  for ({} in {}) {{\n", indent, item_var, list_var));
                if let Some(idx_name) = index_var {
                    out.push_str(&format!("{}let {} = {}\n", inner_indent, idx_name, idx_track_var));
                    out.push_str(&format!(
                        "{}{} = {} + 1\n",
                        inner_indent, idx_track_var, idx_track_var
                    ));
                }
                emit_nodes_push_statements(body, buf_var, &inner_indent, loop_counter, out);
                out.push_str(&format!("{}  }}\n", indent));
                if let Some(empty_nodes) = empty_body {
                    out.push_str(&format!("{}}} else {{\n", indent));
                    let else_indent = format!("{}  ", indent);
                    emit_nodes_push_statements(
                        empty_nodes,
                        buf_var,
                        &else_indent,
                        loop_counter,
                        out,
                    );
                }
                out.push_str(&format!("{}}}\n", indent));
            }
        }
    }
}

/// Lowers an `.erm` page (with layout, components, scoped CSS, directives, and expressions) into
/// a self-contained Eronom `.er` builder module suitable for Cranelift AOT compilation.
pub fn compile_erm_to_er_builder(
    file_path: &str,
    content: &str,
    fn_name: &str,
    is_prod: bool,
    include_helpers: bool,
) -> anyhow::Result<LoweredErmPage> {
    let cleaned = strip_template_comments(content);
    let (server_blocks, client_template_raw) = extract_server_script_blocks(&cleaned);
    let preprocessed = preprocess_erm_template(&client_template_raw)?;
    validate_template_directives(&preprocessed, file_path)?;

    let server_stmts = collect_server_script_lines(&server_blocks, &preprocessed);

    let path = std::path::Path::new(file_path);
    let base_dir = if path.is_file() {
        path.parent()
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
    } else if file_path.ends_with(".erm") {
        path.parent()
            .and_then(|p| p.to_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(".")
    } else {
        file_path
    };

    let (layout_path, loading_path) = discover_layout_and_loading_paths(base_dir);
    let mut visited = HashMap::new();
    let mut state_var_sources = HashMap::new();
    let params = HashMap::new();
    let mut if_counter = 0usize;
    let mut for_counter = 0usize;
    let opts = TreeProcessOptions {
        preserve_server_directives: true,
    };

    let loading_res = if let Some(ref l_path) = loading_path {
        let loading_content = read_file_or_vfs(l_path)?;
        let res = process_component_tree_with_options(
            &l_path.to_string_lossy(),
            &loading_content,
            &mut visited,
            None,
            &params,
            &mut if_counter,
            &mut for_counter,
            &mut state_var_sources,
            None,
            opts,
        )?;
        Some(res)
    } else {
        None
    };

    let mut result = if let Some(lp) = layout_path {
        if !preprocessed.contains("<!DOCTYPE html>") && !preprocessed.contains("<html") {
            let layout_content = read_file_or_vfs(&lp)?;
            if preprocessed.trim() != layout_content.trim() {
                let page_res = process_component_tree_with_options(
                    file_path,
                    &preprocessed,
                    &mut visited,
                    None,
                    &params,
                    &mut if_counter,
                    &mut for_counter,
                    &mut state_var_sources,
                    None,
                    opts,
                )?;

                let wrapped_html = if let Some(ref l_res) = loading_res {
                    format!(
                        "<div id=\"erm-loading-container\" class=\"erm-loading-container\" style=\"display: contents;\">\n  <div id=\"erm-loading-fallback\" class=\"erm-loading-fallback\" style=\"display: block;\">\n    {}\n  </div>\n  <div id=\"erm-loading-content\" class=\"erm-loading-content\" style=\"display: none;\">\n    {}\n  </div>\n</div>",
                        l_res.html, page_res.html
                    )
                } else {
                    page_res.html.clone()
                };

                let mut layout_res = process_component_tree_with_options(
                    &lp.to_string_lossy(),
                    &layout_content,
                    &mut visited,
                    Some(&wrapped_html),
                    &params,
                    &mut if_counter,
                    &mut for_counter,
                    &mut state_var_sources,
                    None,
                    opts,
                )?;
                for s in page_res.scripts {
                    if !layout_res.scripts.contains(&s) {
                        layout_res.scripts.push(s);
                    }
                }
                for s in page_res.styles {
                    if !layout_res.styles.contains(&s) {
                        layout_res.styles.push(s);
                    }
                }
                for v in page_res.state_vars {
                    if !layout_res.state_vars.contains(&v) {
                        layout_res.state_vars.push(v);
                    }
                }
                layout_res
            } else {
                process_component_tree_with_options(
                    file_path,
                    &preprocessed,
                    &mut visited,
                    None,
                    &params,
                    &mut if_counter,
                    &mut for_counter,
                    &mut state_var_sources,
                    None,
                    opts,
                )?
            }
        } else {
            process_component_tree_with_options(
                file_path,
                &preprocessed,
                &mut visited,
                None,
                &params,
                &mut if_counter,
                &mut for_counter,
                &mut state_var_sources,
                None,
                opts,
            )?
        }
    } else {
        let page_res = process_component_tree_with_options(
            file_path,
            &preprocessed,
            &mut visited,
            None,
            &params,
            &mut if_counter,
            &mut for_counter,
            &mut state_var_sources,
            None,
            opts,
        )?;
        if let Some(ref l_res) = loading_res {
            super::tree::ProcessResult {
                html: format!(
                    "<div id=\"erm-loading-container\" class=\"erm-loading-container\" style=\"display: contents;\">\n  <div id=\"erm-loading-fallback\" class=\"erm-loading-fallback\" style=\"display: block;\">\n    {}\n  </div>\n  <div id=\"erm-loading-content\" class=\"erm-loading-content\" style=\"display: none;\">\n    {}\n  </div>\n</div>",
                    l_res.html, page_res.html
                ),
                scripts: page_res.scripts,
                styles: page_res.styles,
                state_vars: page_res.state_vars,
            }
        } else {
            page_res
        }
    };

    if let Some(ref l_res) = loading_res {
        for s in &l_res.scripts {
            if !result.scripts.contains(s) {
                result.scripts.push(s.clone());
            }
        }
        for s in &l_res.styles {
            if !result.styles.contains(s) {
                result.styles.push(s.clone());
            }
        }
        for v in &l_res.state_vars {
            if !result.state_vars.contains(v) {
                result.state_vars.push(v.clone());
            }
        }
    }

    let style_assets = format_style_assets(&mut result.styles, base_dir, is_prod);
    let uses_client_runtime = has_client_reactivity_usage(&result.scripts, &result.state_vars);
    let script_assets = if uses_client_runtime {
        build_client_script_assets(
            &result.scripts,
            &result.state_vars,
            &state_var_sources,
            &params,
            is_prod,
        )
    } else {
        String::new()
    };

    let clean_html = apply_prod_manifest_and_env(
        result.html.replace("__erm_anchor_id_prefix__", ""),
        is_prod,
    );
    let full_template = wrap_html_document_shell(clean_html, &style_assets, &script_assets, is_prod);
    let nodes = parse_er_template_nodes(&full_template);

    let is_pure_static = server_blocks.is_empty()
        && matches!(nodes.as_slice(), [] | [ErTemplateNode::Static(_)]);
    let static_html = if is_pure_static {
        match nodes.as_slice() {
            [] => Some(String::new()),
            [ErTemplateNode::Static(s)] => Some(s.clone()),
            _ => None,
        }
    } else {
        None
    };

    let mut er_source = String::new();
    if include_helpers {
        er_source.push_str(shared_er_html_helpers());
        er_source.push('\n');
    } else {
        er_source.push_str("import { __erm_escape_html, __erm_to_str } from \"./_helpers.er\"\n\n");
    }

    er_source.push_str(&format!("export fn {}(c) {{\n", fn_name));
    for stmt in &server_stmts {
        er_source.push_str(&format!("  {}\n", stmt));
    }

    if let Some(ref html_literal) = static_html {
        er_source.push_str(&format!(
            "  return {}\n}}\n",
            escape_er_string_literal(html_literal)
        ));
    } else {
        er_source.push_str("  let __erm_buf = []\n");
        let mut loop_counter = 0usize;
        emit_nodes_push_statements(&nodes, "__erm_buf", "  ", &mut loop_counter, &mut er_source);
        er_source.push_str("  return __erm_buf.join(\"\")\n}\n");
    }

    Ok(LoweredErmPage {
        fn_name: fn_name.to_string(),
        er_source,
        is_pure_static,
        static_html,
        uses_client_runtime,
    })
}
