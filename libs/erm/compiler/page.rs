use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use crate::eval::{self, ErmEval};
use super::utils::*;
use super::blocks::validate_template_directives;
use super::transform::preprocess_erm_template;
use super::tree::{process_component_tree, ProcessResult};

pub static ASSET_MANIFEST: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn is_valid_js_identifier(name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    const RESERVED: &[&str] = &[
        "break", "case", "catch", "class", "const", "continue", "debugger", "default",
        "delete", "do", "else", "export", "extends", "finally", "for", "function",
        "if", "import", "in", "instanceof", "new", "return", "super", "switch",
        "this", "throw", "try", "typeof", "var", "void", "while", "with", "yield",
        "let", "static", "enum", "await", "null", "true", "false",
    ];
    if RESERVED.contains(&name) {
        return false;
    }
    let mut chars = name.chars();
    let first = chars.next().unwrap();
    if !first.is_ascii_alphabetic() && first != '_' && first != '$' {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$')
}

pub(crate) fn discover_layout_and_loading_paths(
    base_dir: &str,
) -> (Option<std::path::PathBuf>, Option<std::path::PathBuf>) {
    // Automatic Layout support: search for layout.erm in current and parent directories.
    let mut layout_path = None;
    let mut curr = std::path::PathBuf::from(base_dir);
    loop {
        let p_layouts = curr.join("layouts").join("layout.erm");
        if file_exists_or_vfs(&p_layouts) {
            layout_path = Some(p_layouts);
            break;
        }
        let p_direct = curr.join("layout.erm");
        if file_exists_or_vfs(&p_direct) {
            layout_path = Some(p_direct);
            break;
        }
        if let Some(parent) = curr.parent() {
            if curr.join("Cargo.toml").exists() || curr.join(".git").exists() {
                break;
            }
            curr = parent.to_path_buf();
        } else {
            break;
        }
    }
    if layout_path.is_none() {
        let fallback_app_layout = std::path::PathBuf::from("app/layouts/layout.erm");
        if file_exists_or_vfs(&fallback_app_layout) {
            layout_path = Some(fallback_app_layout);
        } else {
            let fallback_layout = std::path::PathBuf::from("layouts/layout.erm");
            if file_exists_or_vfs(&fallback_layout) {
                layout_path = Some(fallback_layout);
            }
        }
    }

    // Automatic Loading support: search for loading.erm in current and parent directories.
    let mut loading_path = None;
    let mut curr_load = std::path::PathBuf::from(base_dir);
    loop {
        let p_loadings = curr_load.join("layouts").join("loading.erm");
        if file_exists_or_vfs(&p_loadings) {
            loading_path = Some(p_loadings);
            break;
        }
        let p_loading_direct = curr_load.join("loading.erm");
        if file_exists_or_vfs(&p_loading_direct) {
            loading_path = Some(p_loading_direct);
            break;
        }
        if let Some(parent) = curr_load.parent() {
            if curr_load.join("Cargo.toml").exists() || curr_load.join(".git").exists() {
                break;
            }
            curr_load = parent.to_path_buf();
        } else {
            break;
        }
    }
    if loading_path.is_none() {
        let fallback_app_loading = std::path::PathBuf::from("app/layouts/loading.erm");
        if file_exists_or_vfs(&fallback_app_loading) {
            loading_path = Some(fallback_app_loading);
        }
    }

    (layout_path, loading_path)
}

pub fn process_erm_component(file_path: &str, content: &str, is_prod: bool, params: &HashMap<String, String>) -> anyhow::Result<String> {
    let cleaned = super::transform::strip_template_comments(content);
    let content = &cleaned;
    let preprocessed = preprocess_erm_template(content)?;
    validate_template_directives(&preprocessed, file_path)?;
    let content = &preprocessed;
    
    let path = std::path::Path::new(file_path);
    let base_dir = if path.is_file() {
        path.parent().unwrap().to_str().unwrap()
    } else {
        file_path
    };

    let mut visited = HashMap::new();
    let mut state_var_sources = HashMap::new();

    let (layout_path, loading_path) = discover_layout_and_loading_paths(base_dir);

    let mut if_counter = 0;
    let mut for_counter = 0;

    let loading_res = if let Some(ref l_path) = loading_path {
        let loading_content = read_file_or_vfs(l_path)?;
        let res = process_component_tree(&l_path.to_string_lossy(), &loading_content, &mut visited, None, params, &mut if_counter, &mut for_counter, &mut state_var_sources)?;
        Some(res)
    } else {
        None
    };

    let mut result = if let Some(lp) = layout_path {
        if !content.contains("<!DOCTYPE html>") && !content.contains("<html") {
            let layout_content = read_file_or_vfs(&lp)?;
            if content.trim() != layout_content.trim() {
                let page_res = process_component_tree(file_path, content, &mut visited, None, params, &mut if_counter, &mut for_counter, &mut state_var_sources)?;
                
                let wrapped_html = if let Some(ref l_res) = loading_res {
                    format!(
                        r#"<div id="erm-loading-container" class="erm-loading-container" style="display: contents;">
  <div id="erm-loading-fallback" class="erm-loading-fallback" style="display: block;">
    {}
  </div>
  <div id="erm-loading-content" class="erm-loading-content" style="display: none;">
    {}
  </div>
</div>"#,
                        l_res.html, page_res.html
                    )
                } else {
                    page_res.html.clone()
                };

                let mut layout_res = process_component_tree(&lp.to_string_lossy(), &layout_content, &mut visited, Some(&wrapped_html), params, &mut if_counter, &mut for_counter, &mut state_var_sources)?;
                
                for s in page_res.scripts {
                    if !layout_res.scripts.contains(&s) { layout_res.scripts.push(s); }
                }
                for s in page_res.styles {
                    if !layout_res.styles.contains(&s) { layout_res.styles.push(s); }
                }
                for v in page_res.state_vars {
                    if !layout_res.state_vars.contains(&v) { layout_res.state_vars.push(v); }
                }
                layout_res
            } else {
                process_component_tree(file_path, content, &mut visited, None, params, &mut if_counter, &mut for_counter, &mut state_var_sources)?
            }
        } else {
            process_component_tree(file_path, content, &mut visited, None, params, &mut if_counter, &mut for_counter, &mut state_var_sources)?
        }
    } else {
        let page_res = process_component_tree(file_path, content, &mut visited, None, params, &mut if_counter, &mut for_counter, &mut state_var_sources)?;
        if let Some(ref l_res) = loading_res {
            let wrapped_html = format!(
                r#"<div id="erm-loading-container" class="erm-loading-container" style="display: contents;">
  <div id="erm-loading-fallback" class="erm-loading-fallback" style="display: block;">
    {}
  </div>
  <div id="erm-loading-content" class="erm-loading-content" style="display: none;">
    {}
  </div>
</div>"#,
                l_res.html, page_res.html
            );
            ProcessResult {
                html: wrapped_html,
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
            if !result.scripts.contains(s) { result.scripts.push(s.clone()); }
        }
        for s in &l_res.styles {
            if !result.styles.contains(s) { result.styles.push(s.clone()); }
        }
        for v in &l_res.state_vars {
            if !result.state_vars.contains(v) { result.state_vars.push(v.clone()); }
        }
    }

    let mut ev = ErmEval::new();
    let mut params_map = HashMap::new();
    for (k, v) in params {
        let parsed = if let Ok((Some(parsed_val), _)) = eval::parse_js_value(v, None) {
            parsed_val
        } else {
            eval::Value::String(v.clone())
        };
        ev.set(k, parsed.clone());
        params_map.insert(k.clone(), parsed);
    }
    ev.set("__erm_params", eval::Value::Map(params_map));

    let mut script_all = String::new();
    for s in &result.scripts {
        script_all.push_str(s);
        script_all.push('\n');
    }
    let script_for_eval = script_all.replace("useParams()", "__erm_params");

    ev.parse_script_vars(&script_for_eval)?;

    let mut res_html = result.html.clone();
    
    // Extract bindings and evaluate them on the server to pre-populate spans
    for s in &result.scripts {
        if s.starts_with("bindText(\"") {
            if let Some(id_end) = s[10..].find('"') {
                let id = &s[10..10 + id_end];
                if let Some(get_start) = s.find("() => (") {
                    if let Some(get_end) = s[get_start + 7..].rfind(')') {
                        let expr = &s[get_start + 7..get_start + 7 + get_end];
                        if let Ok(val) = ev.eval(expr) {
                            if val != eval::Value::Null {
                                let val_str = val.to_string();
                                let id_pattern = format!("id=\"{}\"", id);
                                if let Some(pos) = res_html.find(&id_pattern) {
                                    if let Some(close_tag) = res_html[pos..].find('>') {
                                        let insert_pos = pos + close_tag + 1;
                                        res_html.insert_str(insert_pos, &val_str);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else if s.starts_with("window.__erm_bindings.push(") {
            if let Some(id_start) = s.find("id: \"") {
                let id_end = s[id_start + 5..].find('"').unwrap_or(0);
                let id = &s[id_start + 5..id_start + 5 + id_end];
                if let Some(get_start) = s.find("get: () => (") {
                    if let Some(get_end) = s[get_start + 12..].rfind(')') {
                        let expr = &s[get_start + 12..get_start + 12 + get_end];
                        if let Ok(val) = ev.eval(expr) {
                            if val != eval::Value::Null {
                                let val_str = val.to_string();
                                let id_pattern = format!("id=\"{}\"", id);
                                if let Some(pos) = res_html.find(&id_pattern) {
                                    if let Some(close_tag) = res_html[pos..].find('>') {
                                        let insert_pos = pos + close_tag + 1;
                                        res_html.insert_str(insert_pos, &val_str);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    res_html = evaluate_braces_in_html(&res_html, &mut ev, &result.state_vars);

    let script_assets = build_client_script_assets(
        &result.scripts,
        &result.state_vars,
        &state_var_sources,
        params,
        is_prod,
    );
    let output = apply_prod_manifest_and_env(res_html.replace("__erm_anchor_id_prefix__", ""), is_prod);
    let mut styles = result.styles;
    let usage_haystack = format!("{}\n{}", output, script_assets);
    let style_assets = format_style_assets_with_usage(&mut styles, base_dir, is_prod, Some(&usage_haystack));
    Ok(wrap_html_document_shell(output, &style_assets, &script_assets, is_prod))
}

fn is_css_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'-' || b == b'_'
}

fn collect_eds_tokens(haystack: &str) -> (HashSet<String>, Vec<String>) {
    let mut exact = HashSet::new();
    let mut prefixes = Vec::new();
    let bytes = haystack.as_bytes();
    let mut idx = 0usize;

    while let Some(rel) = haystack[idx..].find("eds-") {
        let start = idx + rel;
        let prev_ok = start == 0 || !is_css_ident_byte(bytes[start - 1]);
        if !prev_ok {
            idx = start + 4;
            continue;
        }
        let mut end = start + 4;
        while end < bytes.len() && is_css_ident_byte(bytes[end]) {
            end += 1;
        }
        let token = &haystack[start..end];
        let next_b = bytes.get(end).copied();
        if token.ends_with('-')
            && matches!(next_b, Some(b'{') | Some(b'$') | Some(b'\'') | Some(b'"') | Some(b'`'))
        {
            if !prefixes.iter().any(|p| p == token) {
                prefixes.push(token.to_string());
            }
        } else if token.len() > 4 {
            exact.insert(token.to_string());
        }
        idx = end;
    }

    (exact, prefixes)
}

fn collect_eds_var_refs(haystack: &str) -> HashSet<String> {
    let mut vars = HashSet::new();
    let bytes = haystack.as_bytes();
    let mut idx = 0usize;

    while let Some(rel) = haystack[idx..].find("--eds-") {
        let start = idx + rel;
        let prev_ok = start == 0 || !is_css_ident_byte(bytes[start - 1]);
        if !prev_ok {
            idx = start + 6;
            continue;
        }
        let mut end = start + 6;
        while end < bytes.len() && is_css_ident_byte(bytes[end]) {
            end += 1;
        }
        if end > start + 6 {
            vars.insert(haystack[start..end].to_string());
        }
        idx = end;
    }

    vars
}

fn split_css_blocks(css: &str) -> Vec<&str> {
    let mut blocks = Vec::new();
    let bytes = css.as_bytes();
    let len = bytes.len();
    let mut i = 0usize;

    while i < len {
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }
        if i + 1 < len && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(len);
            continue;
        }

        let start = i;
        let mut depth = 0usize;
        let mut in_single = false;
        let mut in_double = false;
        while i < len {
            let b = bytes[i];
            if b == b'\'' && !in_double {
                in_single = !in_single;
            } else if b == b'"' && !in_single {
                in_double = !in_double;
            } else if !in_single && !in_double {
                if i + 1 < len && b == b'/' && bytes[i + 1] == b'*' {
                    i += 2;
                    while i + 1 < len && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(len);
                    continue;
                }
                if b == b'{' {
                    depth += 1;
                } else if b == b'}' && depth > 0 {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
            }
            i += 1;
        }
        let block = css[start..i].trim();
        if !block.is_empty() {
            blocks.push(block);
        }
    }

    blocks
}

fn extract_selector_eds_classes(selector: &str) -> Vec<&str> {
    let mut classes = Vec::new();
    let bytes = selector.as_bytes();
    let mut idx = 0usize;

    while let Some(rel) = selector[idx..].find(".eds-") {
        let start = idx + rel + 1;
        let mut end = start + 4;
        while end < bytes.len() && is_css_ident_byte(bytes[end]) {
            end += 1;
        }
        if end > start + 4 {
            classes.push(&selector[start..end]);
        }
        idx = end;
    }

    classes
}

pub(crate) fn prune_unused_eds_css(eds_css: &str, non_eds_context: &str) -> String {
    let (exact_classes, dynamic_prefixes) = collect_eds_tokens(non_eds_context);
    let blocks = split_css_blocks(eds_css);

    let mut root_blocks = Vec::new();
    let mut kept_rules = Vec::new();

    for block in blocks {
        let Some(brace_pos) = block.find('{') else {
            continue;
        };
        let selector = block[..brace_pos].trim();
        if selector.starts_with(":root") {
            root_blocks.push(block);
            continue;
        }

        let sel_classes = extract_selector_eds_classes(selector);
        let keep = if sel_classes.is_empty() {
            true
        } else {
            sel_classes.iter().any(|cls| {
                exact_classes.contains(*cls)
                    || dynamic_prefixes.iter().any(|prefix| cls.starts_with(prefix.as_str()))
            })
        };
        if keep {
            kept_rules.push(block);
        }
    }

    let mut var_scan = String::with_capacity(non_eds_context.len() + kept_rules.len() * 48);
    var_scan.push_str(non_eds_context);
    for rule in &kept_rules {
        var_scan.push('\n');
        var_scan.push_str(rule);
    }
    let used_vars = collect_eds_var_refs(&var_scan);

    let mut out = String::new();
    for root_block in root_blocks {
        if let (Some(open), Some(close)) = (root_block.find('{'), root_block.rfind('}')) {
            let body = &root_block[open + 1..close];
            let mut kept_decls = Vec::new();
            for raw_decl in body.split(';') {
                let decl = raw_decl.trim();
                if decl.is_empty() {
                    continue;
                }
                if decl.starts_with("--eds-") {
                    if let Some(colon) = decl.find(':') {
                        let var_name = decl[..colon].trim();
                        if used_vars.contains(var_name) {
                            kept_decls.push(decl);
                        }
                    }
                } else {
                    kept_decls.push(decl);
                }
            }
            if !kept_decls.is_empty() {
                out.push_str(":root { ");
                out.push_str(&kept_decls.join("; "));
                out.push_str("; }\n");
            }
        }
    }

    for rule in kept_rules {
        out.push_str(rule);
        out.push('\n');
    }

    out
}

pub(crate) fn format_style_assets_with_usage(
    styles: &mut Vec<String>,
    base_dir: &str,
    is_prod: bool,
    usage_haystack: Option<&str>,
) -> String {
    // Inject Eronom Design System styles if enabled
    if crate::compiler::css::is_eds_enabled(std::path::Path::new(base_dir)) {
        let eds_css = crate::compiler::eds::generate_root_css(Some(std::path::Path::new(base_dir)));
        if !styles.iter().any(|s| s.contains("Eronom Design System (EDS)")) {
            styles.insert(0, eds_css);
        }
    }

    let non_eds_context = if is_prod {
        usage_haystack.map(|haystack| {
            let mut combined = String::from(haystack);
            for s in styles.iter() {
                if !s.contains("Eronom Design System (EDS)") {
                    combined.push('\n');
                    combined.push_str(s);
                }
            }
            combined
        })
    } else {
        None
    };

    let mut style_assets = String::new();
    if !styles.is_empty() {
        style_assets.push_str("\n<style id=\"__erm_scoped_styles\">\n");
        for s in styles.iter() {
            if is_prod {
                let effective = if s.contains("Eronom Design System (EDS)") {
                    if let Some(ref ctx) = non_eds_context {
                        std::borrow::Cow::Owned(prune_unused_eds_css(s, ctx))
                    } else {
                        std::borrow::Cow::Borrowed(s.as_str())
                    }
                } else {
                    std::borrow::Cow::Borrowed(s.as_str())
                };
                style_assets.push_str(&crate::compiler::minify_css(&effective));
            } else {
                style_assets.push_str(s);
            }
            style_assets.push('\n');
        }
        style_assets.push_str("</style>\n");
    }
    style_assets
}

fn is_js_ident_byte_for_scan(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

fn is_js_lhs_declared(script: &str, ident: &str) -> bool {
    let bytes = script.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if !script.is_char_boundary(i) {
            i += 1;
            continue;
        }
        let prev_ok = i == 0 || !is_js_ident_byte_for_scan(bytes[i - 1]);
        let kw_len = if prev_ok {
            if script[i..].starts_with("const") {
                5
            } else if script[i..].starts_with("function") {
                8
            } else if script[i..].starts_with("let") || script[i..].starts_with("var") {
                3
            } else {
                0
            }
        } else {
            0
        };
        if kw_len > 0 {
            let after_kw = i + kw_len;
            let mut j = after_kw;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j > after_kw && script[j..].starts_with(ident) {
                let after_ident = j + ident.len();
                let next_b = bytes.get(after_ident).copied();
                if matches!(next_b, None | Some(b'=') | Some(b';') | Some(b':') | Some(b'('))
                    || next_b.is_some_and(|b| b.is_ascii_whitespace())
                {
                    return true;
                }
            }
            i = after_kw;
        } else {
            i += 1;
        }
    }
    false
}

fn script_references_ident(haystack: &str, ident: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut from = 0usize;
    while let Some(rel) = haystack[from..].find(ident) {
        let start = from + rel;
        let end = start + ident.len();
        let prev_ok = start == 0
            || (!is_js_ident_byte_for_scan(bytes[start - 1]) && bytes[start - 1] != b'.');
        let next_ok = end >= bytes.len() || !is_js_ident_byte_for_scan(bytes[end]);
        if prev_ok && next_ok {
            return true;
        }
        from = end;
    }
    false
}

pub(crate) fn build_client_script_assets(
    scripts: &[String],
    state_vars: &[String],
    state_var_sources: &HashMap<String, String>,
    params: &HashMap<String, String>,
    is_prod: bool,
) -> String {
    let mut params_obj = String::from("{");
    for (k, v) in params {
        let is_json_literal = (v.starts_with('{') && v.ends_with('}'))
            || (v.starts_with('[') && v.ends_with(']'))
            || v == "true"
            || v == "false"
            || v == "null"
            || v.parse::<f64>().is_ok();

        if is_json_literal {
            params_obj.push_str(&format!("{}: {},", k, v));
        } else {
            let mut quoted = String::new();
            eronom_core::json::escape_json_string(&mut quoted, v);
            params_obj.push_str(&format!("{}: {},", k, quoted));
        }
    }
    params_obj.push('}');
    let params_js = format!("setParams({});\nlet __params = useParams();", params_obj);

    let combined_scripts = scripts.join("\n");
    let mut declarations = String::from("let anchorId = \"\";\n");

    for (k, _) in params {
        if is_valid_js_identifier(k) {
            if !super::utils::is_js_var_declared(&combined_scripts, k) && !state_vars.contains(k) {
                declarations.push_str(&format!("let {} = __params[\"{}\"];\n", k, k));
            }
        }
    }

    for v in state_vars {
        if !super::utils::is_js_var_declared(&combined_scripts, v) {
            let mut fallback_val = match v.as_str() {
                "activeTheme" => "'light'".to_string(),
                "count" => "0".to_string(),
                "timer" => "0".to_string(),
                "todos" => "[]".to_string(),
                "showExtraContent" => "true".to_string(),
                "submitted" => "false".to_string(),
                _ => {
                    if params.contains_key(v) {
                        format!("__params[\"{}\"]", v)
                    } else {
                        "null".to_string()
                    }
                }
            };

            if let Some(source_file) = state_var_sources.get(v) {
                if let Ok(src_content) = std::fs::read_to_string(source_file) {
                    if let Some(extracted) = extract_state_variable_init(&src_content, v) {
                        fallback_val = extracted;
                    }
                }
            }
            let scoped_name = if let Some(source_file) = state_var_sources.get(v) {
                let rel_path = if let Ok(cwd) = std::env::current_dir() {
                    if let Ok(rel) = std::path::Path::new(source_file).strip_prefix(&cwd) {
                        rel.to_string_lossy().into_owned()
                    } else {
                        source_file.clone()
                    }
                } else {
                    source_file.clone()
                };
                let source_file_id: String = rel_path
                    .chars()
                    .map(|c| if c.is_alphanumeric() { c } else { '_' })
                    .collect();
                format!("{}__{}", source_file_id, v)
            } else {
                v.clone()
            };
            declarations.push_str(&format!(
                "let {} = erm.init({}, \"{}\");\n",
                v, fallback_val, scoped_name
            ));
        }
    }

    let has_runtime_scripts = scripts.iter().any(|s| {
        s.lines().any(|raw_line| {
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with("//") {
                return false;
            }
            let no_comment = if let Some(pos) = line.find(" // line:") {
                line[..pos].trim()
            } else {
                line
            };
            if no_comment.is_empty() {
                return false;
            }
            !(no_comment.ends_with("= useProps();")
                || no_comment.ends_with("= useProps()")
                || no_comment.ends_with("= useParams();")
                || no_comment.ends_with("= useParams()"))
        })
    });
    let needs_client_runtime = has_runtime_scripts || !state_vars.is_empty();

    let mut script_assets = String::new();
    if needs_client_runtime {
        let mut scripts_to_inject = Vec::new();
        scripts_to_inject.push(params_js);
        if !declarations.is_empty() {
            scripts_to_inject.push(declarations);
        }
        scripts_to_inject.extend(scripts.iter().cloned());

        let (runtime_path, a11y_path, indexeddb_path) = if is_prod {
            let manifest = ASSET_MANIFEST.lock().unwrap();
            (
                manifest.get("/modules/erm/runtime.js")
                    .cloned()
                    .unwrap_or_else(|| "/modules/erm/runtime.js".to_string()),
                manifest.get("/modules/erm/a11y.js")
                    .cloned()
                    .unwrap_or_else(|| "/modules/erm/a11y.js".to_string()),
                manifest.get("/modules/erm/indexeddb.js")
                    .cloned()
                    .unwrap_or_else(|| "/modules/erm/indexeddb.js".to_string()),
            )
        } else {
            (
                "/modules/erm/runtime.js".to_string(),
                "/modules/erm/a11y.js".to_string(),
                "/modules/erm/indexeddb.js".to_string(),
            )
        };

        const A11Y_EXPORTS: &[&str] = &[
            "resolveTarget",
            "spreadAttrs",
            "registerLayer",
            "trapFocus",
            "rovingFocus",
            "announce",
            "bindDialog",
            "bindPopover",
            "bindTabs",
            "bindAccordion",
            "bindMenu",
            "bindSelect",
        ];

        const INDEXEDDB_EXPORTS: &[&str] = &[
            "isIndexedDBSupported",
            "keyRange",
            "openDB",
            "deleteDB",
            "listDatabases",
            "useIndexedDB",
            "useIndexedDBQuery",
            "createIndexedDBStore",
            "idb",
        ];

        let mut raw_body_joined = String::new();
        for s in &scripts_to_inject {
            raw_body_joined.push_str(s);
            raw_body_joined.push('\n');
        }
        let used_a11y: Vec<&str> = A11Y_EXPORTS
            .iter()
            .copied()
            .filter(|sym| raw_body_joined.contains(sym))
            .collect();
        let used_indexeddb: Vec<&str> = INDEXEDDB_EXPORTS
            .iter()
            .copied()
            .filter(|sym| {
                script_references_ident(&raw_body_joined, sym)
                    && !is_js_lhs_declared(&raw_body_joined, sym)
            })
            .collect();

        let mut script_body = String::new();
        script_body.push_str(&format!("import {{\n  createSignal, createEffect, createMemo, createRoot, createRenderEffect,\n  onMount, onCleanup, batch, untrack,\n  useState, useEffect, useStyle, useProps, useFetch, unwrap, useParams, setParams, effect,\n  bindText, bindEvent, bindAttr, bindSpread, bindProvider, renderFor, renderIf, registerEvent, escapeHtml,\n  Show, For, setCurrentPageDispose, mount, createRouter, navigate, setContext, getContext, createResource, template, child, sibling, ifBlock, eachBlock, createHmrProxy,\n  erm\n}} from '{}';\n", runtime_path));
        if !used_a11y.is_empty() {
            script_body.push_str(&format!(
                "import {{ {} }} from '{}';\n",
                used_a11y.join(", "),
                a11y_path
            ));
        }
        if !used_indexeddb.is_empty() {
            script_body.push_str(&format!(
                "import {{ {} }} from '{}';\n",
                used_indexeddb.join(", "),
                indexeddb_path
            ));
        }
        script_body.push_str("createRoot(async (dispose) => {\n");
        script_body.push_str("  setCurrentPageDispose(dispose);\n");
        script_body.push_str(&raw_body_joined);
        script_body.push_str("});\n");

        if is_prod {
            script_body = crate::compiler::inline_public_env_vars(&script_body);
            script_body = crate::compiler::minify_js(&script_body);
        }

        script_assets.push_str("<script type=\"module\" class=\"__erm_script\">\n");
        script_assets.push_str(&script_body);
        script_assets.push_str("\n</script>\n");
    }
    script_assets
}

pub(crate) fn apply_prod_manifest_and_env(mut output: String, is_prod: bool) -> String {
    if is_prod {
        output = crate::compiler::inline_public_env_vars(&output);
        let manifest = ASSET_MANIFEST.lock().unwrap();
        if !manifest.is_empty() {
            for (orig, hashed) in manifest.iter() {
                output = output.replace(orig, hashed);
            }
        }
    }
    output
}

pub(crate) fn wrap_html_document_shell(
    mut output: String,
    style_assets: &str,
    script_assets: &str,
    is_prod: bool,
) -> String {
    if !output.contains("<html") {
        let mut final_res = String::new();
        final_res.push_str("<!DOCTYPE html><html><head>");
        if !is_prod {
            final_res.push_str("<script type=\"module\" src=\"/modules/erm/hmr.js\"></script>\n");
        }
        final_res.push_str(style_assets);
        final_res.push_str("</head><body>\n");
        final_res.push_str(&output);
        final_res.push('\n');
        final_res.push_str(script_assets);
        final_res.push_str("</body></html>");
        return final_res;
    }

    if !is_prod {
        let hmr_script = "<script type=\"module\" src=\"/modules/erm/hmr.js\"></script>";
        if let Some(pos) = output.find("<head>") {
            output.insert_str(pos + 6, hmr_script);
        } else {
            output.insert_str(0, hmr_script);
        }
    }

    if let Some(pos) = output.find("</head>") {
        output.insert_str(pos, style_assets);
    } else {
        output.insert_str(0, style_assets);
    }

    if let Some(pos) = output.find("</body>") {
        output.insert_str(pos, script_assets);
    } else {
        output.push_str(script_assets);
    }

    output
}
