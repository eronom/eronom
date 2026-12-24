use std::collections::HashMap;
use crate::eval::{self, ErmEval};
use super::utils::*;
use super::tree::{
    TreeProcessOptions, process_component_tree_with_options, process_component_tree_with_scope,
};

fn extract_parent_scripts_from_content(content: &str) -> String {
    let mut parent_scripts = String::new();
    let mut temp_search = 0;
    while let Some(start_idx) = content[temp_search..].find("<script") {
        let script_start = temp_search + start_idx;
        if let Some(end_idx) = content[script_start..].find("</script>") {
            let script_end = script_start + end_idx;
            parent_scripts.push_str(&content[script_start..script_end + 9]);
            parent_scripts.push('\n');
            temp_search = script_end + 9;
        } else {
            break;
        }
    }
    parent_scripts
}

pub fn compile_slotted_children(
    children_raw: &str,
    parent_content: &str,
    file_path: &str,
    parent_scope_id: &str,
    visited: &mut HashMap<String, String>,
    parent_slot_html: Option<&str>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
) -> anyhow::Result<String> {
    compile_slotted_children_with_options(
        children_raw,
        parent_content,
        file_path,
        parent_scope_id,
        visited,
        parent_slot_html,
        params,
        if_counter,
        for_counter,
        state_var_sources,
        scripts,
        styles,
        state_vars,
        TreeProcessOptions::default(),
    )
}

pub fn compile_slotted_children_with_options(
    children_raw: &str,
    parent_content: &str,
    file_path: &str,
    parent_scope_id: &str,
    visited: &mut HashMap<String, String>,
    parent_slot_html: Option<&str>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
    options: TreeProcessOptions,
) -> anyhow::Result<String> {
    let parent_scripts = extract_parent_scripts_from_content(parent_content);
    let parent_scripts_res = if !parent_scripts.is_empty() {
        let mut dummy_if = 9999;
        let mut dummy_for = 9999;
        process_component_tree_with_scope(
            file_path,
            &parent_scripts,
            visited,
            None,
            params,
            &mut dummy_if,
            &mut dummy_for,
            state_var_sources,
            Some(parent_scope_id),
        )
        .ok()
    } else {
        None
    };

    let mut children_full = parent_scripts;
    children_full.push_str(children_raw);
    let children_res = process_component_tree_with_options(
        file_path,
        &children_full,
        visited,
        parent_slot_html,
        params,
        if_counter,
        for_counter,
        state_var_sources,
        Some(parent_scope_id),
        options,
    )?;

    let mut children_html = children_res.html;
    let mut children_scripts = Vec::new();
    for s in children_res.scripts {
        let is_parent_script = parent_scripts_res
            .as_ref()
            .map_or(false, |r| r.scripts.contains(&s));
        if !is_parent_script {
            children_scripts.push(s);
        }
    }

    *if_counter += 1;
    let slot_prefix = format!("erm-slot-{}-", *if_counter);
    scope_generated_ids(&mut children_html, &mut children_scripts, &slot_prefix);

    for s in children_scripts {
        if !scripts.contains(&s) {
            scripts.push(s);
        }
    }
    for s in children_res.styles {
        let is_parent_style = parent_scripts_res
            .as_ref()
            .map_or(false, |r| r.styles.contains(&s));
        if !is_parent_style && !styles.contains(&s) {
            styles.push(s);
        }
    }
    for v in children_res.state_vars {
        if !state_vars.contains(&v) {
            state_vars.push(v);
        }
    }

    Ok(children_html)
}

fn is_plain_literal_expr(expr: &str) -> bool {
    let t = expr.trim();
    if t.is_empty() || t == "true" || t == "false" || t == "null" {
        return true;
    }
    if t.parse::<f64>().is_ok() {
        return true;
    }
    (t.starts_with('"') && t.ends_with('"') && t.len() >= 2)
        || (t.starts_with('\'') && t.ends_with('\'') && t.len() >= 2)
}

fn parse_full_param_value(raw: &str) -> eval::Value {
    let trimmed = raw.trim();
    if let Ok((Some(parsed_val), consumed)) = eval::parse_js_value(trimmed, None) {
        if consumed == trimmed.len()
            && matches!(
                parsed_val,
                eval::Value::Number(_) | eval::Value::Boolean(_) | eval::Value::Null
            )
        {
            return parsed_val;
        }
    }
    eval::Value::String(raw.to_string())
}

fn build_component_props_and_eval(
    tag_content: &str,
    parent_params: &HashMap<String, String>,
    sub_scripts: &[String],
    default_anchor_id: Option<&str>,
) -> (HashMap<String, String>, ErmEval, bool) {
    let raw_attrs = parse_raw_attributes(tag_content);
    let mut comp_params = parent_params.clone();
    let mut has_dynamic_prop = false;
    let mut props_map = HashMap::new();

    for (k, v) in parent_params {
        props_map.insert(k.clone(), parse_full_param_value(v));
    }

    for (k, raw_val) in &raw_attrs {
        if k.starts_with("on") && k.len() > 2 {
            has_dynamic_prop = true;
            continue;
        }
        let trimmed = raw_val.trim();
        if trimmed.starts_with('{') && trimmed.ends_with('}') && trimmed.len() >= 2 {
            let inner = trimmed[1..trimmed.len() - 1].trim();
            if !is_plain_literal_expr(inner) {
                has_dynamic_prop = true;
                continue;
            }
            if let Ok((Some(parsed_val), _)) = eval::parse_js_value(inner, None) {
                comp_params.insert(k.clone(), parsed_val.to_string());
                props_map.insert(k.clone(), parsed_val);
            }
        } else if raw_val.is_empty() && !tag_content.contains(&format!("{}=", k)) {
            comp_params.insert(k.clone(), "true".to_string());
            props_map.insert(k.clone(), eval::Value::Boolean(true));
        } else {
            comp_params.insert(k.clone(), raw_val.clone());
            props_map.insert(k.clone(), parse_full_param_value(raw_val));
        }
    }

    let has_tag_spread = super::utils::parse_component_prop_items(tag_content)
        .iter()
        .any(|(k, _)| k.is_none());
    if has_tag_spread {
        has_dynamic_prop = true;
    }

    let mut ev = ErmEval::new();
    if let Some(anchor_id) = default_anchor_id {
        ev.set("anchorId", eval::Value::String(anchor_id.to_string()));
        comp_params
            .entry("anchorId".to_string())
            .or_insert_with(|| anchor_id.to_string());
    }
    for (k, v) in &props_map {
        ev.set(k, v.clone());
    }
    ev.set("props", eval::Value::Map(props_map.clone()));
    ev.set("__erm_params", eval::Value::Map(props_map));

    let mut script_all = String::new();
    for s in sub_scripts {
        script_all.push_str(s);
        script_all.push('\n');
    }
    let script_for_eval = script_all
        .replace("useProps()", "__erm_params")
        .replace("useParams()", "__erm_params");
    let _ = ev.parse_script_vars(&script_for_eval);

    (comp_params, ev, has_dynamic_prop)
}

fn is_trivial_component_stmt(stmt: &str) -> bool {
    for raw_line in stmt.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let no_comment = if let Some(pos) = line.find(" // line:") {
            line[..pos].trim()
        } else {
            line
        };
        if no_comment.is_empty() {
            continue;
        }
        if no_comment.ends_with("= useProps();")
            || no_comment.ends_with("= useProps()")
            || no_comment.ends_with("= useParams();")
            || no_comment.ends_with("= useParams()")
            || no_comment == "let anchorId = \"\";"
        {
            continue;
        }
        return false;
    }
    true
}

fn extract_arrow_expr_arg(call_str: &str) -> Option<&str> {
    let get_start = call_str.find("() => (")?;
    let expr_start = get_start + 7;
    let mut depth = 1usize;
    let mut in_q: Option<u8> = None;
    let bytes = call_str.as_bytes();
    let mut i = expr_start;
    while i < bytes.len() && depth > 0 {
        let b = bytes[i];
        if let Some(q) = in_q {
            if b == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if b == q {
                in_q = None;
            }
        } else if b == b'"' || b == b'\'' || b == b'`' {
            in_q = Some(b);
        } else if b == b'(' {
            depth += 1;
        } else if b == b')' {
            depth -= 1;
            if depth == 0 {
                return Some(&call_str[expr_start..i]);
            }
        }
        i += 1;
    }
    None
}

fn strip_tag_spread_tokens(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut i = 0usize;
    let mut in_tag = false;
    let mut in_quote: Option<char> = None;
    while i < html.len() {
        let c = html[i..].chars().next().unwrap();
        if c == '<' && (!in_tag || in_quote.is_none()) {
            in_tag = true;
            in_quote = None;
        } else if in_tag && in_quote.is_none() && c == '>' {
            in_tag = false;
        } else if in_tag && (c == '"' || c == '\'') {
            in_quote = if in_quote == Some(c) { None } else { in_quote.or(Some(c)) };
        } else if in_tag && in_quote.is_none() && html[i..].starts_with("{...") {
            if let Some(close_rel) = super::utils::find_matching_close_brace(&html[i + 1..]) {
                if out.ends_with(' ') {
                    out.pop();
                }
                i += 1 + close_rel + 1;
                continue;
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    out
}

fn try_elide_static_component(
    sub_html: &mut String,
    sub_scripts: &mut Vec<String>,
    state_vars: &[String],
    comp_ev: &mut ErmEval,
    has_dynamic_prop: bool,
) -> bool {
    if !state_vars.is_empty() || has_dynamic_prop {
        return false;
    }

    let mut bind_patches: Vec<(String, String)> = Vec::new();
    let mut elided_spread_ids: Vec<String> = Vec::new();
    for s in sub_scripts.iter() {
        let trimmed = s.trim();
        if trimmed.is_empty() || is_trivial_component_stmt(trimmed) {
            continue;
        }
        if trimmed.starts_with("bindText(\"") {
            if let Some(id_end) = trimmed[10..].find('"') {
                let id = &trimmed[10..10 + id_end];
                if let Some(expr) = extract_arrow_expr_arg(trimmed) {
                    if let Ok(val) = comp_ev.eval(expr) {
                        let val_str = if val == eval::Value::Null {
                            String::new()
                        } else {
                            val.to_string()
                        };
                        bind_patches.push((id.to_string(), val_str));
                        continue;
                    }
                }
            }
            return false;
        }
        if trimmed.starts_with("bindSpread(\"") {
            if let Some(id_end) = trimmed[12..].find('"') {
                let id = &trimmed[12..12 + id_end];
                if let Some(expr) = extract_arrow_expr_arg(trimmed) {
                    if comp_ev.eval(expr).is_ok() {
                        elided_spread_ids.push(id.to_string());
                        continue;
                    }
                }
            }
            return false;
        }
        return false;
    }

    for (id, val_str) in bind_patches {
        if !val_str.is_empty() {
            let id_pattern = format!("id=\"{}\"", id);
            if let Some(pos) = sub_html.find(&id_pattern) {
                if let Some(close_tag) = sub_html[pos..].find('>') {
                    let insert_pos = pos + close_tag + 1;
                    sub_html.insert_str(insert_pos, &val_str);
                }
            }
        }
    }

    for sid in elided_spread_ids {
        let bind_attr_dq = format!(" data-erm-bind-id=\"{}\"", sid);
        *sub_html = sub_html.replace(&bind_attr_dq, "");
        let bind_attr_raw = format!("data-erm-bind-id=\"{}\" ", sid);
        *sub_html = sub_html.replace(&bind_attr_raw, "");
        if sid.starts_with("erm-attr-") {
            let id_attr_dq = format!(" id=\"{}\"", sid);
            *sub_html = sub_html.replace(&id_attr_dq, "");
        }
    }

    sub_scripts.clear();
    true
}

pub fn resolve_suspense_loading(
    tag_name: &str,
    tag_content: &str,
    content: &str,
    i: usize,
    tag_end: usize,
    file_path: &str,
    visited: &mut HashMap<String, String>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
    html_buf: &mut String,
) -> anyhow::Result<Option<usize>> {
    resolve_suspense_loading_with_options(
        tag_name,
        tag_content,
        content,
        i,
        tag_end,
        file_path,
        visited,
        params,
        if_counter,
        for_counter,
        state_var_sources,
        scripts,
        styles,
        state_vars,
        html_buf,
        TreeProcessOptions::default(),
    )
}

pub fn resolve_suspense_loading_with_options(
    tag_name: &str,
    tag_content: &str,
    content: &str,
    i: usize,
    tag_end: usize,
    file_path: &str,
    visited: &mut HashMap<String, String>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
    html_buf: &mut String,
    options: TreeProcessOptions,
) -> anyhow::Result<Option<usize>> {
    let mut parent_scripts = String::new();
    let mut temp_search = 0;
    while let Some(start_idx) = content[temp_search..].find("<script") {
        let script_start = temp_search + start_idx;
        if let Some(end_idx) = content[script_start..].find("</script>") {
            let script_end = script_start + end_idx;
            parent_scripts.push_str(&content[script_start..script_end + 9]);
            parent_scripts.push('\n');
            temp_search = script_end + 9;
        } else {
            break;
        }
    }

    let mut parent_scripts_res = None;
    if !parent_scripts.is_empty() {
        let mut dummy_if = 9999;
        let mut dummy_for = 9999;
        if let Ok(res) = process_component_tree_with_options(
            file_path,
            &parent_scripts,
            visited,
            None,
            params,
            &mut dummy_if,
            &mut dummy_for,
            state_var_sources,
            None,
            options,
        ) {
            parent_scripts_res = Some(res);
        }
    }

    let fallback_html = if let Some(fallback_expr) = extract_attribute(tag_content, "fallback") {
        let mut fallback_full = parent_scripts.clone();
        fallback_full.push_str(&fallback_expr);
        let sub_res = process_component_tree_with_options(
            file_path,
            &fallback_full,
            visited,
            None,
            params,
            if_counter,
            for_counter,
            state_var_sources,
            None,
            options,
        )?;
        for s in sub_res.scripts {
            let is_parent_script = parent_scripts_res.as_ref().map_or(false, |r| r.scripts.contains(&s));
            if !is_parent_script && !scripts.contains(&s) {
                scripts.push(s);
            }
        }
        for s in sub_res.styles {
            if !styles.contains(&s) { styles.push(s); }
        }
        for v in sub_res.state_vars {
            if !state_vars.contains(&v) { state_vars.push(v); }
        }
        sub_res.html
    } else {
        "".to_string()
    };

    // Find matching </Loading> or </Suspense> tag
    let open_prefix = format!("<{}", tag_name);
    let close_tag = format!("</{}>", tag_name);
    let open_len = open_prefix.len();
    let close_len = close_tag.len();

    let mut depth = 1;
    let mut search_pos = i + tag_end + 1;
    let mut closing_idx = None;
    while search_pos < content.len() {
        if content[search_pos..].starts_with(&open_prefix)
            && content[search_pos + open_len..].chars().next().map_or(true, |c| c.is_whitespace() || c == '>' || c == '/')
        {
            depth += 1;
            search_pos += open_len;
        } else if content[search_pos..].starts_with(&close_tag) {
            depth -= 1;
            if depth == 0 {
                closing_idx = Some(search_pos);
                break;
            }
            search_pos += close_len;
        } else {
            let c = content[search_pos..].chars().next().unwrap();
            search_pos += c.len_utf8();
        }
    }

    if let Some(closing) = closing_idx {
        let children_raw = &content[i + tag_end + 1..closing];
        let mut children_full = parent_scripts.clone();
        children_full.push_str(children_raw);
        let children_res = process_component_tree_with_options(
            file_path,
            &children_full,
            visited,
            None,
            params,
            if_counter,
            for_counter,
            state_var_sources,
            None,
            options,
        )?;
        for s in children_res.scripts {
            let is_parent_script = parent_scripts_res.as_ref().map_or(false, |r| r.scripts.contains(&s));
            if !is_parent_script && !scripts.contains(&s) {
                scripts.push(s);
            }
        }
        for s in children_res.styles {
            if !styles.contains(&s) { styles.push(s); }
        }
        for v in children_res.state_vars {
            if !state_vars.contains(&v) { state_vars.push(v); }
        }

        let suspense_id = format!("erm-suspense-{}", i);
        html_buf.push_str(&format!(
            r#"<div id="{}" class="erm-suspense-container" style="display: contents;">
  <div id="{}-fallback" class="erm-suspense-fallback" style="display: block;">
    {}
  </div>
  <div id="{}-content" class="erm-suspense-content" style="display: none;">
    {}
  </div>
</div>"#,
            suspense_id, suspense_id, fallback_html, suspense_id, children_res.html
        ));

        Ok(Some(closing + close_len))
    } else {
        Err(anyhow::anyhow!("Unclosed <{}> tag", tag_name))
    }
}

pub fn find_custom_component_path(
    tag_name: &str,
    base_dir: &str,
    component_imports: &HashMap<String, String>,
) -> Option<std::path::PathBuf> {
    let comp_filename = format!("{}.erm", tag_name);

    if let Some(import_path) = component_imports.get(tag_name) {
        let path_buf = std::path::PathBuf::from(base_dir).join(import_path);
        if path_buf.extension().map_or(true, |ext| ext != "erm") {
            if path_buf.exists() {
                return Some(path_buf);
            }
            let mut path_with_ext = path_buf.clone();
            path_with_ext.set_extension("erm");
            if path_with_ext.exists() {
                return Some(path_with_ext);
            }
        } else if path_buf.exists() {
            return Some(path_buf);
        }
    }

    let mut curr = std::path::PathBuf::from(base_dir);
    loop {
        let p_comp = curr.join(&comp_filename);
        if file_exists_or_vfs(&p_comp) {
            return Some(p_comp);
        }
        let p_comp_dir = curr.join("components").join(&comp_filename);
        if file_exists_or_vfs(&p_comp_dir) {
            return Some(p_comp_dir);
        }
        if let Some(parent) = curr.parent() {
            if curr.join("eronom.toml").exists() || curr.join("Cargo.toml").exists() || curr.join(".git").exists() {
                break;
            }
            curr = parent.to_path_buf();
        } else {
            break;
        }
    }

    let fallback_app = std::path::PathBuf::from("app/components").join(&comp_filename);
    if file_exists_or_vfs(&fallback_app) {
        return Some(fallback_app);
    }
    None
}

pub fn get_embedded_eds_component(name: &str) -> Option<&'static str> {
    match name {
        "Box" => Some(include_str!("../../eds/components/Box.erm")),
        "Text" => Some(include_str!("../../eds/components/Text.erm")),
        "Title" => Some(include_str!("../../eds/components/Title.erm")),
        "Code" => Some(include_str!("../../eds/components/Code.erm")),
        "Badge" => Some(include_str!("../../eds/components/Badge.erm")),
        "Button" => Some(include_str!("../../eds/components/Button.erm")),
        "Card" => Some(include_str!("../../eds/components/Card.erm")),
        "Stack" => Some(include_str!("../../eds/components/Stack.erm")),
        "Group" => Some(include_str!("../../eds/components/Group.erm")),
        "Center" => Some(include_str!("../../eds/components/Center.erm")),
        "Dialog" => Some(include_str!("../../eds/components/Dialog.erm")),
        "Popover" => Some(include_str!("../../eds/components/Popover.erm")),
        "Menu" => Some(include_str!("../../eds/components/Menu.erm")),
        "Accordion" => Some(include_str!("../../eds/components/Accordion.erm")),
        "Tabs" => Some(include_str!("../../eds/components/Tabs.erm")),
        "Select" => Some(include_str!("../../eds/components/Select.erm")),
        _ => None,
    }
}

enum ResolvedComponentSource {
    DiskPath(std::path::PathBuf),
    EmbeddedEds { name: String, source: &'static str },
}

fn resolve_component_source(
    tag_name: &str,
    base_dir: &str,
    component_imports: &HashMap<String, String>,
) -> Option<ResolvedComponentSource> {
    if let Some(import_path) = component_imports.get(tag_name) {
        if let Some(rest) = import_path.strip_prefix("@eds/") {
            let stem = rest.strip_suffix(".erm").unwrap_or(rest);
            if let Some(source) = get_embedded_eds_component(stem) {
                return Some(ResolvedComponentSource::EmbeddedEds {
                    name: stem.to_string(),
                    source,
                });
            }
        }
    }

    if let Some(disk_path) = find_custom_component_path(tag_name, base_dir, component_imports) {
        return Some(ResolvedComponentSource::DiskPath(disk_path));
    }

    get_embedded_eds_component(tag_name).map(|source| ResolvedComponentSource::EmbeddedEds {
        name: tag_name.to_string(),
        source,
    })
}

pub fn resolve_custom_component(
    tag_name: &str,
    tag_content: &str,
    base_dir: &str,
    component_imports: &HashMap<String, String>,
    i: usize,
    visited: &mut HashMap<String, String>,
    slot_html: Option<&str>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
    html_buf: &mut String,
) -> anyhow::Result<()> {
    resolve_custom_component_with_options(
        tag_name,
        tag_content,
        base_dir,
        component_imports,
        i,
        visited,
        slot_html,
        params,
        if_counter,
        for_counter,
        state_var_sources,
        scripts,
        styles,
        state_vars,
        html_buf,
        TreeProcessOptions::default(),
    )
}

pub fn resolve_custom_component_with_options(
    tag_name: &str,
    tag_content: &str,
    base_dir: &str,
    component_imports: &HashMap<String, String>,
    i: usize,
    visited: &mut HashMap<String, String>,
    slot_html: Option<&str>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
    html_buf: &mut String,
    options: TreeProcessOptions,
) -> anyhow::Result<()> {
    let source = resolve_component_source(tag_name, base_dir, component_imports);

    if let Some(source) = source {
        let (comp_path_str, comp_content) = match source {
            ResolvedComponentSource::DiskPath(comp_path) => {
                let canonical_comp_path = if comp_path.exists() {
                    std::fs::canonicalize(&comp_path).unwrap_or(comp_path.clone())
                } else {
                    comp_path.clone()
                };
                let path_str = canonical_comp_path.to_string_lossy().into_owned();
                let content = read_file_or_vfs(&canonical_comp_path)?;
                (path_str, content)
            }
            ResolvedComponentSource::EmbeddedEds { name, source } => {
                (format!("__eds_builtin__/{}.erm", name), source.to_string())
            }
        };
        let comp_stack_key = format!("stack:custom:{}", comp_path_str);
        if visited.get(&comp_stack_key).map_or(false, |v| v == "IN_PROGRESS") {
            return Ok(());
        }
        visited.insert(comp_stack_key.clone(), "IN_PROGRESS".to_string());

        let anchor_id = format!("erm-anchor-{}-{}", tag_name.to_lowercase(), i);
        let prop_items = super::utils::parse_component_prop_items_with_states(tag_content, state_vars);
        let mut props_fields = Vec::new();
        for (opt_k, v) in prop_items {
            if let Some(k) = opt_k {
                let escaped_k = k.replace('\\', "\\\\").replace('"', "\\\"");
                props_fields.push(format!("\"{}\": {}", escaped_k, v));
            } else {
                props_fields.push(v);
            }
        }
        let props_js = if props_fields.is_empty() {
            "{}".to_string()
        } else {
            format!("{{ {} }}", props_fields.join(", "))
        };

        let (comp_params, _, _) =
            build_component_props_and_eval(tag_content, params, &[], Some(&anchor_id));
        let slot_marker = slot_html.map(|_| "__ERM_SLOT_CONTENT__");
        let sub_res = process_component_tree_with_options(
            &comp_path_str,
            &comp_content,
            visited,
            slot_marker,
            &comp_params,
            if_counter,
            for_counter,
            state_var_sources,
            None,
            options,
        );
        visited.remove(&comp_stack_key);
        let mut sub_res = sub_res?;

        let mut sub_html = sub_res.html;
        let mut sub_scripts = sub_res.scripts;
        let (_, mut comp_ev, has_dynamic_prop) =
            build_component_props_and_eval(tag_content, params, &sub_scripts, Some(&anchor_id));

        let is_static = try_elide_static_component(
            &mut sub_html,
            &mut sub_scripts,
            &sub_res.state_vars,
            &mut comp_ev,
            has_dynamic_prop,
        );

        for s in sub_res.styles.drain(..) {
            if !styles.contains(&s) {
                styles.push(s);
            }
        }
        for v in &sub_res.state_vars {
            if !state_vars.contains(v) {
                state_vars.push(v.clone());
            }
        }

        if is_static {
            *if_counter += 1;
            let instance_prefix = format!("erm-ci-{}-", *if_counter);
            scope_instance_ids(&mut sub_html, &mut sub_scripts, &instance_prefix);
            sub_html = evaluate_braces_in_html(&sub_html, &mut comp_ev, &[]);
            if let Some(slot_content) = slot_html {
                sub_html = sub_html.replace("__ERM_SLOT_CONTENT__", slot_content);
            }
            html_buf.push_str(&sub_html);
            return Ok(());
        }

        scope_component_ids(&mut sub_html, &mut sub_scripts);
        let fn_def_key = format!("fn_def:{}", comp_path_str);
        if !visited.contains_key(&fn_def_key) {
            visited.insert(fn_def_key, "1".to_string());
            let sub_combined_script = sub_scripts.join("\n");
            let fallback_html = strip_tag_spread_tokens(
                &sub_html
                    .replace("__erm_anchor_id_prefix__", "${anchorId}")
                    .replace("__ERM_SLOT_CONTENT__", ""),
            )
            .replace("`", "\\`");
            let component_def = format!(
                "async function {}(anchorId, __erm_raw_props) {{\n  const useProps = (p = __erm_raw_props) => erm.useProps(p);\n  const useState = (v, n) => erm.init(v, n ? (anchorId + \":\" + n) : anchorId);\n  try {{\n    let el = document.getElementById(anchorId);\n    if (el && el.innerHTML.trim() === \"\") {{\n      el.innerHTML = `{}`;\n    }}\n  }} catch(e) {{ console.error(e); }}\n  {}\n}};\n",
                tag_name, fallback_html, sub_combined_script
            );
            scripts.push(component_def);
        }

        let evaluated_html = evaluate_braces_in_html(&sub_html, &mut comp_ev, &sub_res.state_vars);
        let mut sub_html_scoped = evaluated_html
            .replace("__erm_anchor_id_prefix__", &format!("__erm_anchor_id_prefix__{}", anchor_id));
        if let Some(slot_content) = slot_html {
            sub_html_scoped = sub_html_scoped.replace("__ERM_SLOT_CONTENT__", slot_content);
        }
        html_buf.push_str(&sub_html_scoped);
        scripts.push(format!("await {}(anchorId + \"{}\", {});", tag_name, anchor_id, props_js));
        Ok(())
    } else {
        anyhow::bail!("Component '{}' not found in components/ or current directory.", tag_name);
    }
}

#[derive(Debug, Clone)]
pub struct LocalFunctionComponent {
    pub name: String,
    pub params: String,
    pub script: String,
    pub markup: String,
    pub full_erm: String,
}

pub fn extract_local_components(content: &str) -> HashMap<String, LocalFunctionComponent> {
    let mut local_map = HashMap::new();

    for hdr in super::utils::find_fn_headers(content, false) {
        let fn_name = hdr.name.to_string();
        if !fn_name.chars().next().map_or(false, |c| c.is_ascii_uppercase()) {
            continue;
        }

        let params = hdr.params.to_string();
        let body_start = hdr.body_start;
        if let Some(cb) = super::utils::find_matching_close_brace(&content[body_start..]) {
            let body = &content[body_start..body_start + cb];

            if !body.contains('<') && !body.contains('@') {
                continue;
            }

            let trimmed_params = params.trim();
            let clean_params = if trimmed_params.starts_with('{') {
                if let Some(cb) = super::utils::find_matching_close_brace(&trimmed_params[1..]) {
                    trimmed_params[..=cb + 1].trim()
                } else {
                    trimmed_params
                }
            } else if let Some(colon_pos) = trimmed_params.find(':') {
                trimmed_params[..colon_pos].trim()
            } else {
                trimmed_params
            };

            let mut script_lines = Vec::new();
            let mut markup_lines = Vec::new();

            if body.contains("return `") {
                let mut in_return_template = false;
                for line in body.lines() {
                    let trimmed = line.trim();
                    if trimmed.starts_with("return `") {
                        in_return_template = true;
                        let after = trimmed[8..].trim();
                        if !after.is_empty() && after != "`" && after != "`;" {
                            markup_lines.push(after.trim_end_matches(';').trim_end_matches('`').to_string());
                        }
                        continue;
                    }
                    if in_return_template {
                        if trimmed == "`" || trimmed == "`;" || trimmed.ends_with("`;") {
                            in_return_template = false;
                            continue;
                        }
                        markup_lines.push(line.to_string());
                    } else {
                        script_lines.push(line);
                    }
                }
            } else {
                let mut script_mode = true;
                let mut paren_depth = 0;
                let mut bracket_depth = 0;
                for line in body.lines() {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    if script_mode {
                        let starts_with_markup = paren_depth == 0 && bracket_depth == 0 && (
                            super::utils::starts_with_html_tag(trimmed)
                            || trimmed.starts_with('@')
                            || (trimmed.starts_with('{') && !trimmed.starts_with("{//") && !trimmed.starts_with("{/*"))
                        );
                        if starts_with_markup {
                            script_mode = false;
                        }
                    }
                    if script_mode {
                        for c in line.chars() {
                            if c == '(' { paren_depth += 1; }
                            else if c == ')' && paren_depth > 0 { paren_depth -= 1; }
                            else if c == '[' { bracket_depth += 1; }
                            else if c == ']' && bracket_depth > 0 { bracket_depth -= 1; }
                        }
                        script_lines.push(line);
                    } else {
                        let trimmed = line.trim();
                        let cleaned_line = if trimmed.starts_with("return ") {
                            trimmed["return ".len()..].trim_start_matches('(').trim_end_matches(';').trim_end_matches(')').to_string()
                        } else {
                            line.to_string()
                        };
                        markup_lines.push(cleaned_line);
                    }
                }
            }

            let mut full_erm = String::new();
            full_erm.push_str("<script>\n");
            if !clean_params.is_empty() {
                if clean_params.starts_with('{') {
                    full_erm.push_str(&format!("const {} = useProps();\n", clean_params));
                } else {
                    full_erm.push_str(&format!("const {} = useProps();\n", clean_params));
                }
            } else {
                full_erm.push_str("const props = useProps();\n");
            }
            for s in &script_lines {
                full_erm.push_str(s);
                full_erm.push('\n');
            }
            full_erm.push_str("</script>\n");
            for m in &markup_lines {
                full_erm.push_str(m);
                full_erm.push('\n');
            }

            local_map.insert(
                fn_name.clone(),
                LocalFunctionComponent {
                    name: fn_name,
                    params,
                    script: script_lines.join("\n"),
                    markup: markup_lines.join("\n"),
                    full_erm,
                },
            );
        }
    }

    local_map
}

pub fn resolve_local_component(
    tag_name: &str,
    tag_content: &str,
    local_comp: &LocalFunctionComponent,
    file_path: &str,
    visited: &mut HashMap<String, String>,
    slot_html: Option<&str>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
    html_buf: &mut String,
) -> anyhow::Result<()> {
    resolve_local_component_with_options(
        tag_name,
        tag_content,
        local_comp,
        file_path,
        visited,
        slot_html,
        params,
        if_counter,
        for_counter,
        state_var_sources,
        scripts,
        styles,
        state_vars,
        html_buf,
        TreeProcessOptions::default(),
    )
}

pub fn resolve_local_component_with_options(
    tag_name: &str,
    tag_content: &str,
    local_comp: &LocalFunctionComponent,
    file_path: &str,
    visited: &mut HashMap<String, String>,
    slot_html: Option<&str>,
    params: &HashMap<String, String>,
    if_counter: &mut usize,
    for_counter: &mut usize,
    state_var_sources: &mut HashMap<String, String>,
    scripts: &mut Vec<String>,
    styles: &mut Vec<String>,
    state_vars: &mut Vec<String>,
    html_buf: &mut String,
    options: TreeProcessOptions,
) -> anyhow::Result<()> {
    let comp_stack_key = format!("stack:{}:{}", file_path, tag_name);
    if visited.get(&comp_stack_key).map_or(false, |v| v == "IN_PROGRESS") {
        return Ok(());
    }
    visited.insert(comp_stack_key.clone(), "IN_PROGRESS".to_string());

    let (comp_params, _, _) = build_component_props_and_eval(tag_content, params, &[], None);
    let slot_marker = slot_html.map(|_| "__ERM_SLOT_CONTENT__");

    let sub_res = process_component_tree_with_options(
        file_path,
        &local_comp.full_erm,
        visited,
        slot_marker,
        &comp_params,
        if_counter,
        for_counter,
        state_var_sources,
        None,
        options,
    );

    visited.remove(&comp_stack_key);
    let sub_res = sub_res?;

    *if_counter += 1;
    let instance_prefix = format!("erm-ci-{}-", *if_counter);
    let mut sub_html = sub_res.html;
    let mut sub_scripts = sub_res.scripts;
    let (_, mut comp_ev, has_dynamic_prop) =
        build_component_props_and_eval(tag_content, params, &sub_scripts, None);

    let is_static = try_elide_static_component(
        &mut sub_html,
        &mut sub_scripts,
        &sub_res.state_vars,
        &mut comp_ev,
        has_dynamic_prop,
    );
    super::utils::scope_instance_ids(&mut sub_html, &mut sub_scripts, &instance_prefix);
    if is_static {
        sub_html = evaluate_braces_in_html(&sub_html, &mut comp_ev, &sub_res.state_vars);
    }
    if let Some(slot_content) = slot_html {
        sub_html = sub_html.replace("__ERM_SLOT_CONTENT__", slot_content);
    }

    for s in sub_res.styles {
        if !styles.contains(&s) {
            styles.push(s);
        }
    }
    for v in sub_res.state_vars {
        if !state_vars.contains(&v) {
            state_vars.push(v);
        }
    }
    for sc in sub_scripts {
        if !scripts.contains(&sc) {
            scripts.push(sc);
        }
    }

    html_buf.push_str(&sub_html);
    Ok(())
}
