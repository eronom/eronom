use std::collections::HashMap;

use super::blocks::{parse_for_block_at, parse_if_block_at, try_parse_for_header, try_parse_if_header, validate_template_directives};
use super::page::{
    apply_prod_manifest_and_env, build_client_script_assets, discover_layout_and_loading_paths,
    format_style_assets_with_usage, wrap_html_document_shell,
};
use super::reactivity::expr_uses_any_state;
use super::template_js::{ScriptStyleRanges, compile_template_to_js};
use super::transform::{preprocess_erm_template, strip_template_comments};
use super::tree::{TreeProcessOptions, process_component_tree_with_options};
use super::utils::{
    extract_idb_query_binding_and_init, extract_state_variable_init, find_matching_close_brace,
    parse_import_default, parse_import_named, read_file_or_vfs, scan_state_decls,
    strip_leading_export, wrap_unquoted_braces,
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
pub struct LoweredPprHole {
    pub hole_id: String,
    pub fn_name: String,
}

#[derive(Debug, Clone)]
pub struct LoweredPprPage {
    pub base_fn_name: String,
    pub is_pure_static: bool,
    pub requires_full_ssr: bool,
    pub shell_html: Option<String>,
    pub er_source: Option<String>,
    pub holes: Vec<LoweredPprHole>,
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

/// Returns shared Eronom runtime helper functions for PPR streaming hole chunks.
pub fn shared_er_ppr_helpers() -> &'static str {
    r#"export fn __erm_ppr_chunk(id, frag) {
  let cid = ""
  if (id != null) {
    cid = "" + id
  }
  let body = ""
  if (frag != null) {
    body = "" + frag
  }
  return "<template data-erm-hole-content=\"" + cid + "\">" + body + "</template><script>(function()\{var h=document.querySelector('[data-erm-hole=\"" + cid + "\"]');var t=document.querySelector('template[data-erm-hole-content=\"" + cid + "\"]');if(h&&t)\{h.replaceWith(t.content);t.remove();\}var s=document.currentScript;if(s)s.remove();\})()</script>"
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
        "useIndexedDB(",
        "useIndexedDBQuery(",
        "createIndexedDBStore(",
        "openDB(",
        "deleteDB(",
        "listDatabases(",
        "keyRange.",
        "idb.",
        "indexedDB.",
        "IDBKeyRange.",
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

        // Preserve pure top-level helper declarations (e.g. static arrays/objects/functions),
        // dropping multi-line blocks that contain client-only APIs.
        let mut brace_depth = 0usize;
        let mut pending_block: Vec<String> = Vec::new();
        let mut block_is_client = false;
        let mut query_stmt_buf = String::new();

        for raw_line in body.lines() {
            let trimmed = raw_line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let starts_client_fn = brace_depth == 0
                && (trimmed.starts_with("async function ") || trimmed.starts_with("async fn "));
            if starts_client_fn || is_client_only_stmt(trimmed) {
                block_is_client = true;
            }
            if trimmed.contains("useIndexedDBQuery(") || !query_stmt_buf.is_empty() {
                if !query_stmt_buf.is_empty() {
                    query_stmt_buf.push('\n');
                }
                query_stmt_buf.push_str(trimmed);
            }

            let cleaned_line = if brace_depth == 0 {
                replace_unquoted_keyword_calls(strip_leading_export(trimmed).as_ref())
            } else {
                replace_unquoted_keyword_calls(raw_line)
            };
            pending_block.push(cleaned_line);

            let next_depth = (brace_depth as isize) + delta_depth(trimmed);
            brace_depth = next_depth.max(0) as usize;

            if brace_depth == 0 {
                if !query_stmt_buf.is_empty() {
                    if let Some((var_name, init_expr)) = extract_idb_query_binding_and_init(&query_stmt_buf) {
                        let clean_init = sanitize_expr_for_er(&init_expr);
                        lines.push(format!("let {} = {}", var_name, clean_init));
                    }
                    query_stmt_buf.clear();
                }
                if !block_is_client {
                    lines.extend(pending_block.drain(..));
                } else {
                    pending_block.clear();
                }
                block_is_client = false;
            }
        }
        if !pending_block.is_empty() && !block_is_client {
            lines.extend(pending_block);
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
        "useIndexedDB(",
        "useIndexedDBQuery(",
        "createIndexedDBStore(",
        "openDB(",
        "deleteDB(",
        "listDatabases(",
        "keyRange.",
        "idb.",
        "indexedDB.",
        "IDBKeyRange.",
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

struct PreparedErmTemplate {
    server_blocks: Vec<String>,
    server_stmts: Vec<String>,
    full_template: String,
    uses_client_runtime: bool,
}

enum PprTemplateSegment {
    Outer(String),
    Hole { fallback: String, body: String },
}

fn find_loading_tag_open(src: &str, pos: usize) -> Option<usize> {
    if src[pos..].starts_with("<Loading") {
        let next = src.as_bytes().get(pos + 8).copied();
        if matches!(next, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            return Some(8);
        }
    }
    if src[pos..].starts_with("<Suspense") {
        let next = src.as_bytes().get(pos + 9).copied();
        if matches!(next, Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n')) {
            return Some(9);
        }
    }
    None
}

fn find_loading_tag_close(src: &str, pos: usize) -> Option<usize> {
    let prefix_len = if src[pos..].starts_with("</Loading") {
        9
    } else if src[pos..].starts_with("</Suspense") {
        10
    } else {
        return None;
    };
    let mut k = pos + prefix_len;
    let bytes = src.as_bytes();
    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
        k += 1;
    }
    if bytes.get(k) == Some(&b'>') {
        Some(k + 1)
    } else {
        None
    }
}

fn scan_tag_open_end_balanced(src: &str, attr_start: usize) -> Option<(usize, bool)> {
    let bytes = src.as_bytes();
    let mut i = attr_start;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'{' {
            if let Some(close_rel) = find_matching_close_brace(&src[i + 1..]) {
                i = i + 1 + close_rel + 1;
                continue;
            }
        }
        if b == b'>' {
            let trimmed_before = src[attr_start..i].trim_end();
            let self_closing = trimmed_before.ends_with('/');
            return Some((i + 1, self_closing));
        }
        i += 1;
    }
    None
}

fn extract_loading_fallback_attr(attrs: &str) -> String {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    let mut in_quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = in_quote {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == b'\'' {
            in_quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'{' {
            if let Some(close_rel) = find_matching_close_brace(&attrs[i + 1..]) {
                i = i + 1 + close_rel + 1;
                continue;
            }
        }
        let prev_boundary = i == 0 || bytes[i - 1].is_ascii_whitespace();
        if prev_boundary && attrs[i..].starts_with("fallback") {
            let mut p = i + 8;
            while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                p += 1;
            }
            if bytes.get(p) == Some(&b'=') {
                p += 1;
                while p < bytes.len() && bytes[p].is_ascii_whitespace() {
                    p += 1;
                }
                if bytes.get(p) == Some(&b'{') {
                    if let Some(close_rel) = find_matching_close_brace(&attrs[p + 1..]) {
                        return attrs[p + 1..p + 1 + close_rel].trim().to_string();
                    }
                } else if matches!(bytes.get(p), Some(b'"' | b'\'')) {
                    let q = bytes[p];
                    let val_start = p + 1;
                    let mut val_end = val_start;
                    while val_end < bytes.len() && bytes[val_end] != q {
                        if bytes[val_end] == b'\\' && val_end + 1 < bytes.len() {
                            val_end += 2;
                        } else {
                            val_end += 1;
                        }
                    }
                    return attrs[val_start..val_end].trim().to_string();
                }
            }
        }
        i += 1;
    }
    "<div class=\"erm-loading\">Loading...</div>".to_string()
}

fn transform_loading_boundaries(src: &str, unwrap_only: bool) -> String {
    let ranges = ScriptStyleRanges::new(src);
    let mut out = String::with_capacity(src.len());
    let bytes = src.as_bytes();
    let mut i = 0usize;
    let mut last = 0usize;

    while i < bytes.len() {
        if let Some(skip_to) = ranges.get_skip_pos(i) {
            i = skip_to;
            continue;
        }
        if src[i..].starts_with("<!--") {
            i = src[i..]
                .find("-->")
                .map(|rel| i + rel + 3)
                .unwrap_or(bytes.len());
            continue;
        }
        if let Some(tag_len) = find_loading_tag_open(src, i) {
            if let Some((open_end, self_closing)) = scan_tag_open_end_balanced(src, i + tag_len) {
                if self_closing {
                    i = open_end;
                    continue;
                }
                let attrs_slice = &src[i + tag_len..open_end - 1];
                let fallback = extract_loading_fallback_attr(attrs_slice);

                let mut depth = 1usize;
                let mut scan = open_end;
                let mut close_tag_start = None;
                let mut close_tag_end = None;

                while scan < bytes.len() {
                    if let Some(skip_to) = ranges.get_skip_pos(scan) {
                        scan = skip_to;
                        continue;
                    }
                    if src[scan..].starts_with("<!--") {
                        scan = src[scan..]
                            .find("-->")
                            .map(|rel| scan + rel + 3)
                            .unwrap_or(bytes.len());
                        continue;
                    }
                    if let Some(nested_len) = find_loading_tag_open(src, scan) {
                        if let Some((nested_end, nested_self)) =
                            scan_tag_open_end_balanced(src, scan + nested_len)
                        {
                            if !nested_self {
                                depth += 1;
                            }
                            scan = nested_end;
                            continue;
                        }
                    }
                    if let Some(c_end) = find_loading_tag_close(src, scan) {
                        depth -= 1;
                        if depth == 0 {
                            close_tag_start = Some(scan);
                            close_tag_end = Some(c_end);
                            break;
                        }
                        scan = c_end;
                        continue;
                    }
                    let ch_len = src[scan..].chars().next().map_or(1, |c| c.len_utf8());
                    scan += ch_len;
                }

                if let (Some(inner_end), Some(full_end)) = (close_tag_start, close_tag_end) {
                    out.push_str(&src[last..i]);
                    let unwrapped_inner = transform_loading_boundaries(&src[open_end..inner_end], true);
                    if unwrap_only {
                        out.push_str(&unwrapped_inner);
                    } else {
                        out.push_str("<erm-ppr-hole><erm-ppr-fallback>");
                        out.push_str(&fallback);
                        out.push_str("</erm-ppr-fallback><erm-ppr-body>");
                        out.push_str(&unwrapped_inner);
                        out.push_str("</erm-ppr-body></erm-ppr-hole>");
                    }
                    last = full_end;
                    i = full_end;
                    continue;
                }
            }
        }
        let ch_len = src[i..].chars().next().map_or(1, |c| c.len_utf8());
        i += ch_len;
    }

    out.push_str(&src[last..]);
    out
}

fn find_synthetic_open_tag_end(s: &str, from: usize, tag_prefix: &str) -> Option<(usize, usize)> {
    let mut pos = from;
    while let Some(rel) = s[pos..].find(tag_prefix) {
        let start = pos + rel;
        let after = start + tag_prefix.len();
        let next = s.as_bytes().get(after).copied();
        if matches!(next, Some(b'>' | b' ' | b'\t' | b'\r' | b'\n')) {
            if let Some(gt_rel) = s[after..].find('>') {
                return Some((start, after + gt_rel + 1));
            }
        }
        pos = after;
    }
    None
}

fn split_ppr_template_holes(html: &str) -> Vec<PprTemplateSegment> {
    let mut segments = Vec::new();
    let mut cursor = 0usize;

    while let Some((hole_start, after_hole_open)) =
        find_synthetic_open_tag_end(html, cursor, "<erm-ppr-hole")
    {
        let Some((_fb_start, after_fb_open)) =
            find_synthetic_open_tag_end(html, after_hole_open, "<erm-ppr-fallback")
        else {
            break;
        };
        let Some(fb_close_rel) = html[after_fb_open..].find("</erm-ppr-fallback>") else {
            break;
        };
        let fb_end = after_fb_open + fb_close_rel;
        let after_fb_close = fb_end + "</erm-ppr-fallback>".len();

        let Some((_body_start, after_body_open)) =
            find_synthetic_open_tag_end(html, after_fb_close, "<erm-ppr-body")
        else {
            break;
        };
        let Some(body_close_rel) = html[after_body_open..].find("</erm-ppr-body>") else {
            break;
        };
        let body_end = after_body_open + body_close_rel;
        let after_body_close = body_end + "</erm-ppr-body>".len();

        let Some(hole_close_rel) = html[after_body_close..].find("</erm-ppr-hole>") else {
            break;
        };
        let after_hole_close = after_body_close + hole_close_rel + "</erm-ppr-hole>".len();

        if hole_start > cursor {
            segments.push(PprTemplateSegment::Outer(html[cursor..hole_start].to_string()));
        }
        segments.push(PprTemplateSegment::Hole {
            fallback: html[after_fb_open..fb_end].to_string(),
            body: html[after_body_open..body_end].to_string(),
        });
        cursor = after_hole_close;
    }

    if cursor < html.len() {
        segments.push(PprTemplateSegment::Outer(html[cursor..].to_string()));
    }
    segments
}

/// Wraps client-reactive `@for` and `@if` directives in SSR/PPR templates with stable DOM anchor
/// spans and emits matching `renderFor`/`renderIf` registrations into `scripts`, while keeping the
/// inner server directives intact for `.er` HTML lowering.
fn hydrate_client_directives_in_er_html(
    html: &str,
    scripts: &mut Vec<String>,
    state_vars: &[String],
) -> String {
    if state_vars.is_empty() {
        return html.to_string();
    }
    let ranges = ScriptStyleRanges::new(html);
    let mut out = String::with_capacity(html.len() + 256);
    let mut i = 0usize;
    let mut for_counter = 0usize;
    let mut if_counter = 0usize;

    while i < html.len() {
        if let Some(skip_to) = ranges.get_skip_pos(i) {
            out.push_str(&html[i..skip_to]);
            i = skip_to;
            continue;
        }
        if html[i..].starts_with("<!--") {
            let end = html[i + 4..]
                .find("-->")
                .map(|off| i + 4 + off + 3)
                .unwrap_or(html.len());
            out.push_str(&html[i..end]);
            i = end;
            continue;
        }
        if let Some((header, body_start)) = try_parse_for_header(html, i) {
            if let Some(parsed) = parse_for_block_at(html, &header, body_start) {
                if expr_uses_any_state(&parsed.collection_expr, state_vars) {
                    let anchor_id = format!("erm-for-{}", for_counter);
                    for_counter += 1;
                    let collection_expr =
                        crate::frontend::transpile_expr_reactivity(&parsed.collection_expr, state_vars)
                            .unwrap_or_else(|| parsed.collection_expr.clone());
                    let js_params = match parsed.index_var.as_deref() {
                        Some(idx) if !idx.is_empty() => format!("{}, {}", parsed.item_var, idx),
                        _ => parsed.item_var.clone(),
                    };
                    let body = wrap_unquoted_braces(&parsed.body);
                    let compiled_body = compile_template_to_js(&body, state_vars);
                    let logic = if let Some(ref raw_empty) = parsed.empty_body {
                        let empty_body = wrap_unquoted_braces(raw_empty);
                        let compiled_empty = compile_template_to_js(&empty_body, state_vars);
                        format!(
                            r#"renderFor("{}", () => ({}), ({}) => {}, () => {});"#,
                            anchor_id, collection_expr, js_params, compiled_body, compiled_empty
                        )
                    } else {
                        format!(
                            r#"renderFor("{}", () => ({}), ({}) => {});"#,
                            anchor_id, collection_expr, js_params, compiled_body
                        )
                    };
                    if !scripts.contains(&logic) {
                        scripts.push(logic);
                    }
                    out.push_str(&format!("<span id=\"{}\" style=\"display:contents;\">", anchor_id));
                    out.push_str(&html[i..parsed.end_idx]);
                    out.push_str("</span>");
                    i = parsed.end_idx;
                    continue;
                }
            }
        }
        if let Some((cond, body_start)) = try_parse_if_header(html, i) {
            let parsed = parse_if_block_at(html, cond, body_start);
            let is_client_if = parsed.branches.iter().any(|(cond_opt, _)| {
                cond_opt
                    .as_deref()
                    .map_or(false, |c| expr_uses_any_state(c, state_vars))
            });
            if is_client_if {
                let anchor_id = format!("erm-if-{}", if_counter);
                if_counter += 1;
                let mut branches_js = String::new();
                for (cond_opt, raw_body) in parsed.branches {
                    let cond_raw = cond_opt.unwrap_or_else(|| "true".to_string());
                    let cond_expr = crate::frontend::transpile_expr_reactivity(&cond_raw, state_vars)
                        .unwrap_or(cond_raw);
                    let body = wrap_unquoted_braces(&raw_body);
                    let compiled_body = compile_template_to_js(&body, state_vars);
                    if branches_js.is_empty() {
                        branches_js.push_str(&format!(
                            "if ({}) {{ __erm_new = {}; }}",
                            cond_expr, compiled_body
                        ));
                    } else if cond_expr == "true" {
                        branches_js.push_str(&format!(" else {{ __erm_new = {}; }}", compiled_body));
                    } else {
                        branches_js.push_str(&format!(
                            " else if ({}) {{ __erm_new = {}; }}",
                            cond_expr, compiled_body
                        ));
                    }
                }
                let logic = format!(
                    r#"renderIf("{}", () => {{ let __erm_new = ""; {}; return __erm_new; }});"#,
                    anchor_id, branches_js
                );
                if !scripts.contains(&logic) {
                    scripts.push(logic);
                }
                out.push_str(&format!("<span id=\"{}\" style=\"display:contents;\">", anchor_id));
                out.push_str(&html[i..parsed.end_idx]);
                out.push_str("</span>");
                i = parsed.end_idx;
                continue;
            }
        }
        let ch = html[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }

    out
}

fn prepare_erm_for_er_lowering(
    file_path: &str,
    content: &str,
    is_prod: bool,
    rewrite_loading_holes: bool,
) -> anyhow::Result<PreparedErmTemplate> {
    let cleaned = strip_template_comments(content);
    let (server_blocks, client_template_raw) = extract_server_script_blocks(&cleaned);
    let staged_raw = if rewrite_loading_holes {
        transform_loading_boundaries(&client_template_raw, false)
    } else {
        client_template_raw
    };
    let preprocessed = preprocess_erm_template(&staged_raw)?;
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

    result.html = hydrate_client_directives_in_er_html(
        &result.html,
        &mut result.scripts,
        &result.state_vars,
    );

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
    let mut usage_haystack = format!("{}\n{}", clean_html, script_assets);
    for stmt in &server_stmts {
        usage_haystack.push('\n');
        usage_haystack.push_str(stmt);
    }
    let style_assets = format_style_assets_with_usage(
        &mut result.styles,
        base_dir,
        is_prod,
        Some(&usage_haystack),
    );
    let full_template = wrap_html_document_shell(clean_html, &style_assets, &script_assets, is_prod);

    Ok(PreparedErmTemplate {
        server_blocks,
        server_stmts,
        full_template,
        uses_client_runtime,
    })
}

fn split_top_level_server_imports(server_stmts: &[String]) -> (Vec<String>, Vec<String>) {
    let mut imports = Vec::new();
    let mut body = Vec::new();
    for stmt in server_stmts {
        if stmt.trim_start().starts_with("import ") {
            if !imports.contains(stmt) {
                imports.push(stmt.clone());
            }
        } else {
            body.push(stmt.clone());
        }
    }
    (imports, body)
}

fn append_er_builder_fn(
    out: &mut String,
    fn_name: &str,
    body_stmts: &[String],
    nodes: &[ErTemplateNode],
    static_literal: Option<&str>,
) {
    out.push_str(&format!("export fn {}(c) {{\n", fn_name));
    for stmt in body_stmts {
        out.push_str(&format!("  {}\n", stmt));
    }
    if let Some(html_literal) = static_literal {
        out.push_str(&format!(
            "  return {}\n}}\n",
            escape_er_string_literal(html_literal)
        ));
    } else {
        out.push_str("  let __erm_buf = []\n");
        let mut loop_counter = 0usize;
        emit_nodes_push_statements(nodes, "__erm_buf", "  ", &mut loop_counter, out);
        out.push_str("  return __erm_buf.join(\"\")\n}\n");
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
    let prepared = prepare_erm_for_er_lowering(file_path, content, is_prod, false)?;
    let nodes = parse_er_template_nodes(&prepared.full_template);

    let is_pure_static = prepared.server_blocks.is_empty()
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

    let (top_imports, body_stmts) = split_top_level_server_imports(&prepared.server_stmts);
    let mut er_source = String::new();
    if include_helpers {
        er_source.push_str(shared_er_html_helpers());
        er_source.push('\n');
    } else {
        er_source.push_str("import { __erm_escape_html, __erm_to_str } from \"./_helpers.er\"\n\n");
    }
    for imp in &top_imports {
        er_source.push_str(imp);
        er_source.push('\n');
    }
    if !top_imports.is_empty() {
        er_source.push('\n');
    }

    append_er_builder_fn(
        &mut er_source,
        fn_name,
        &body_stmts,
        &nodes,
        static_html.as_deref(),
    );

    Ok(LoweredErmPage {
        fn_name: fn_name.to_string(),
        er_source,
        is_pure_static,
        static_html,
        uses_client_runtime: prepared.uses_client_runtime,
    })
}

/// Partitions an `.erm` page for Partial Prerendering (PPR), producing a static HTML shell with
/// fallback `<div data-erm-hole="N">` markers and `.er` dynamic hole builder functions for `app.eraot`.
/// Purely static `<Loading>` boundaries are folded directly into the shell at build time.
pub fn compile_erm_to_ppr_page(
    file_path: &str,
    content: &str,
    fn_name: &str,
    is_prod: bool,
    include_helpers: bool,
) -> anyhow::Result<LoweredPprPage> {
    let prepared = prepare_erm_for_er_lowering(file_path, content, is_prod, true)?;
    let segments = split_ppr_template_holes(&prepared.full_template);

    let outer_has_dynamic = segments.iter().any(|seg| match seg {
        PprTemplateSegment::Outer(html) => parse_er_template_nodes(html)
            .iter()
            .any(|node| !matches!(node, ErTemplateNode::Static(_))),
        PprTemplateSegment::Hole { .. } => false,
    });

    if outer_has_dynamic {
        let ssr = compile_erm_to_er_builder(file_path, content, fn_name, is_prod, include_helpers)?;
        let hole_fn = ssr.fn_name.clone();
        return Ok(LoweredPprPage {
            base_fn_name: fn_name.to_string(),
            is_pure_static: false,
            requires_full_ssr: true,
            shell_html: None,
            er_source: Some(ssr.er_source),
            holes: vec![LoweredPprHole {
                hole_id: String::new(),
                fn_name: hole_fn,
            }],
            uses_client_runtime: ssr.uses_client_runtime,
        });
    }

    let mut shell_html = String::with_capacity(prepared.full_template.len());
    let mut holes: Vec<LoweredPprHole> = Vec::new();
    let mut hole_defs: Vec<(String, Vec<ErTemplateNode>)> = Vec::new();

    for seg in segments {
        match seg {
            PprTemplateSegment::Outer(html) => shell_html.push_str(&html),
            PprTemplateSegment::Hole { fallback, body } => {
                let body_nodes = parse_er_template_nodes(&body);
                let hole_is_dynamic = body_nodes
                    .iter()
                    .any(|n| !matches!(n, ErTemplateNode::Static(_)));
                if !hole_is_dynamic {
                    // Purely static <Loading> content evaluates directly into the shell at build time.
                    shell_html.push_str(&body);
                } else {
                    let hole_id = holes.len().to_string();
                    let hole_fn = format!("{}_hole_{}", fn_name, hole_id);
                    shell_html.push_str(&format!(
                        "<div data-erm-hole=\"{}\">{}</div>",
                        hole_id, fallback
                    ));
                    holes.push(LoweredPprHole {
                        hole_id,
                        fn_name: hole_fn.clone(),
                    });
                    hole_defs.push((hole_fn, body_nodes));
                }
            }
        }
    }

    if holes.is_empty() {
        return Ok(LoweredPprPage {
            base_fn_name: fn_name.to_string(),
            is_pure_static: true,
            requires_full_ssr: false,
            shell_html: Some(shell_html),
            er_source: None,
            holes,
            uses_client_runtime: prepared.uses_client_runtime,
        });
    }

    let (top_imports, body_stmts) = split_top_level_server_imports(&prepared.server_stmts);
    let mut er_source = String::new();
    if include_helpers {
        er_source.push_str(shared_er_html_helpers());
        er_source.push('\n');
        er_source.push_str(shared_er_ppr_helpers());
        er_source.push('\n');
    } else {
        er_source.push_str("import { __erm_escape_html, __erm_to_str } from \"./_helpers.er\"\n\n");
    }
    for imp in &top_imports {
        er_source.push_str(imp);
        er_source.push('\n');
    }
    if !top_imports.is_empty() {
        er_source.push('\n');
    }

    for (idx, (hole_fn, body_nodes)) in hole_defs.iter().enumerate() {
        if idx > 0 {
            er_source.push('\n');
        }
        append_er_builder_fn(&mut er_source, hole_fn, &body_stmts, body_nodes, None);
    }

    Ok(LoweredPprPage {
        base_fn_name: fn_name.to_string(),
        is_pure_static: false,
        requires_full_ssr: false,
        shell_html: Some(shell_html),
        er_source: Some(er_source),
        holes,
        uses_client_runtime: prepared.uses_client_runtime,
    })
}
