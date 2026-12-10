
pub fn scope_css(css: &str, scope_id: &str) -> anyhow::Result<String> {
    let mut result = String::new();
    let mut i = 0;
    while i < css.len() {
        let brace_idx = match css[i..].find('{') {
            Some(idx) => i + idx,
            None => break,
        };
        let selector = &css[i..brace_idx];
        let block_end = match css[brace_idx..].find('}') {
            Some(idx) => brace_idx + idx,
            None => break,
        };
        let block = &css[brace_idx..block_end + 1];

        let mut first = true;
        for s in selector.split(',') {
            if !first { result.push_str(", "); }
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                if trimmed.contains('%') || trimmed == "to" || trimmed == "from" || trimmed.starts_with("body") || trimmed.starts_with("html") || trimmed.starts_with(":root") || trimmed.starts_with('@') {
                    result.push_str(trimmed);
                } else {
                    if let Some(idx) = trimmed.find(':') {
                        result.push_str(&trimmed[..idx]);
                        result.push('[');
                        result.push_str(scope_id);
                        result.push(']');
                        result.push_str(&trimmed[idx..]);
                    } else {
                        result.push_str(trimmed);
                        result.push('[');
                        result.push_str(scope_id);
                        result.push(']');
                    }
                }
            }
            first = false;
        }
        result.push(' ');
        result.push_str(block);
        i = block_end + 1;
    }
    if i < css.len() { result.push_str(&css[i..]); }
    Ok(result)
}

pub fn scope_html(html: &str, scope_id: &str) -> anyhow::Result<String> {
    let mut result = String::new();
    let mut i = 0;
    while i < html.len() {
        let tag_start = match html[i..].find('<') {
            Some(idx) => i + idx,
            None => {
                result.push_str(&html[i..]);
                break;
            }
        };
        result.push_str(&html[i..tag_start]);

        if html[tag_start..].starts_with("<!--") {
            let comment_end = html[tag_start + 4..]
                .find("-->")
                .map(|off| tag_start + 4 + off + 3)
                .unwrap_or(html.len());
            result.push_str(&html[tag_start..comment_end]);
            i = comment_end;
            continue;
        }

        let tag_end = match html[tag_start..].find('>') {
            Some(idx) => tag_start + idx,
            None => {
                result.push_str(&html[tag_start..]);
                break;
            }
        };

        let tag_content = &html[tag_start + 1..tag_end];
        if !tag_content.is_empty() && !tag_content.starts_with('/') {
            let mut parts = tag_content.split_whitespace();
            let tag_name = parts.next().unwrap_or("");

            let is_component = !tag_name.is_empty() && tag_name.chars().next().unwrap().is_ascii_uppercase();
            let is_global = matches!(tag_name, "html" | "head" | "body" | "!DOCTYPE" | "script" | "style");

            if !is_component && !is_global && !tag_content.contains(scope_id) {
                result.push('<');
                result.push_str(tag_name);
                result.push(' ');
                result.push_str(scope_id);
                result.push_str(&tag_content[tag_name.len()..]);
                result.push('>');
            } else {
                result.push('<');
                result.push_str(tag_content);
                result.push('>');
            }
        } else {
            result.push('<');
            result.push_str(tag_content);
            result.push('>');
        }
        i = tag_end + 1;
    }
    Ok(result)
}

pub fn is_eds_enabled(base_path: &std::path::Path) -> bool {
    if let Some(toml_val) = crate::vm::er_http::load_cached_toml_for_dir(base_path) {
        if let Some(ds) = toml_val.get("eds").or_else(|| toml_val.get("design_system")) {
            if let Some(enabled) = ds.get("enabled").and_then(|v| v.as_bool()) {
                return enabled;
            }
        }
    }

    true
}

fn camel_to_kebab(s: &str) -> String {
    let mut result = String::new();
    for c in s.chars() {
        if c.is_uppercase() {
            result.push('-');
            result.push(c.to_ascii_lowercase());
        } else {
            result.push(c);
        }
    }
    result
}

fn skip_ws_and_comments(s: &str, mut pos: usize) -> usize {
    while pos < s.len() {
        let ch = s[pos..].chars().next().unwrap();
        if ch.is_whitespace() || ch == ',' {
            pos += ch.len_utf8();
        } else if s[pos..].starts_with("//") {
            if let Some(nl) = s[pos..].find('\n') {
                pos += nl + 1;
            } else {
                pos = s.len();
            }
        } else if s[pos..].starts_with("/*") {
            if let Some(end_c) = s[pos + 2..].find("*/") {
                pos += 2 + end_c + 2;
            } else {
                pos = s.len();
            }
        } else {
            break;
        }
    }
    pos
}

fn split_top_level_props(props_str: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut in_string: Option<char> = None;
    let mut escaped = false;
    let mut paren_depth = 0usize;
    let mut bracket_depth = 0usize;
    let mut brace_depth = 0usize;
    let mut idx = 0usize;

    while idx < props_str.len() {
        let c = props_str[idx..].chars().next().unwrap();
        if escaped {
            escaped = false;
            current.push(c);
            idx += c.len_utf8();
            continue;
        }
        if let Some(q) = in_string {
            if c == '\\' {
                escaped = true;
            } else if c == q {
                in_string = None;
            }
            current.push(c);
            idx += c.len_utf8();
            continue;
        }
        if props_str[idx..].starts_with("//") {
            if let Some(nl) = props_str[idx..].find('\n') {
                idx += nl + 1;
            } else {
                break;
            }
            continue;
        }
        if props_str[idx..].starts_with("/*") {
            if let Some(end_c) = props_str[idx + 2..].find("*/") {
                idx += 2 + end_c + 2;
            } else {
                break;
            }
            continue;
        }
        match c {
            '\'' | '"' | '`' => {
                in_string = Some(c);
                current.push(c);
            }
            '(' => {
                paren_depth += 1;
                current.push(c);
            }
            ')' => {
                paren_depth = paren_depth.saturating_sub(1);
                current.push(c);
            }
            '[' => {
                bracket_depth += 1;
                current.push(c);
            }
            ']' => {
                bracket_depth = bracket_depth.saturating_sub(1);
                current.push(c);
            }
            '{' => {
                brace_depth += 1;
                current.push(c);
            }
            '}' => {
                brace_depth = brace_depth.saturating_sub(1);
                current.push(c);
            }
            ',' | ';' if paren_depth == 0 && bracket_depth == 0 && brace_depth == 0 => {
                parts.push(current);
                current = String::new();
            }
            _ => current.push(c),
        }
        idx += c.len_utf8();
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

fn strip_outer_quotes(raw: &str) -> &str {
    let s = raw.trim().trim_end_matches(';').trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn is_js_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '$'
}

fn detect_assigned_var_name(before_use_style: &str) -> Option<String> {
    let trimmed = before_use_style.trim_end();
    if !trimmed.ends_with('=') {
        return None;
    }
    let eq_lhs = &trimmed[..trimmed.len() - 1];
    if eq_lhs.ends_with('=') || eq_lhs.ends_with('!') || eq_lhs.ends_with('<') || eq_lhs.ends_with('>') {
        return None;
    }
    let lhs = eq_lhs.trim_end();
    let ident_end = lhs.len();
    let mut ident_start = ident_end;
    for (idx, c) in lhs.char_indices().rev() {
        if is_js_ident_char(c) {
            ident_start = idx;
        } else {
            break;
        }
    }
    if ident_start == ident_end {
        return None;
    }
    let var_name = &lhs[ident_start..ident_end];
    let before_ident = &lhs[..ident_start];
    if before_ident == lhs || !before_ident.chars().last().map_or(false, |c| c.is_whitespace()) {
        return None;
    }
    let kw_part = before_ident.trim_end();
    for kw in ["const", "let", "var"] {
        if kw_part.ends_with(kw) {
            let before_kw = &kw_part[..kw_part.len() - kw.len()];
            let boundary_ok = before_kw
                .chars()
                .last()
                .map_or(true, |c| !is_js_ident_char(c));
            if boundary_ok {
                return Some(var_name.to_string());
            }
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UseStyleBinding {
    pub var_name: String,
    pub decl_snippet: String,
    pub class_map: Vec<(String, String)>,
}

pub struct UseStyleResult {
    pub script: String,
    pub css: Vec<String>,
    pub bindings: Vec<UseStyleBinding>,
}

pub fn extract_use_style(script: &str, scope_id: &str) -> (String, Vec<String>) {
    let res = extract_use_style_with_bindings(script, scope_id);
    (res.script, res.css)
}

pub fn extract_use_style_with_bindings(script: &str, scope_id: &str) -> UseStyleResult {
    let mut result_script = String::new();
    let mut generated_css = Vec::new();
    let mut bindings = Vec::new();
    let clean_scope = scope_id.trim_matches(|c| c == '[' || c == ']' || c == '"');
    let mut i = 0;
    let mut brace_depth = 0usize;
    let mut in_string: Option<char> = None;
    let mut escaped = false;
    let mut in_line_comment = false;
    let mut in_block_comment = false;

    while i < script.len() {
        let c = script[i..].chars().next().unwrap();
        if escaped {
            escaped = false;
            result_script.push(c);
            i += c.len_utf8();
            continue;
        }
        if in_line_comment {
            if c == '\n' {
                in_line_comment = false;
            }
            result_script.push(c);
            i += c.len_utf8();
            continue;
        }
        if in_block_comment {
            if c == '*' && script[i..].starts_with("*/") {
                in_block_comment = false;
                result_script.push_str("*/");
                i += 2;
                continue;
            }
            result_script.push(c);
            i += c.len_utf8();
            continue;
        }
        if let Some(q) = in_string {
            if c == '\\' {
                escaped = true;
            } else if c == q {
                in_string = None;
            }
            result_script.push(c);
            i += c.len_utf8();
            continue;
        }
        if c == '/' && script[i..].starts_with("//") {
            in_line_comment = true;
            result_script.push_str("//");
            i += 2;
            continue;
        }
        if c == '/' && script[i..].starts_with("/*") {
            in_block_comment = true;
            result_script.push_str("/*");
            i += 2;
            continue;
        }
        if c == '\'' || c == '"' || c == '`' {
            in_string = Some(c);
            result_script.push(c);
            i += c.len_utf8();
            continue;
        }

        let prev_ok = i == 0
            || !script[..i]
                .chars()
                .last()
                .map_or(false, is_js_ident_char);
        if prev_ok && script[i..].starts_with("useStyle") {
            let mut j = i + 8;
            while j < script.len() && script[j..].chars().next().unwrap().is_whitespace() {
                j += 1;
            }
            if j < script.len() && script[j..].starts_with('(') {
                let mut paren_depth = 1;
                let mut arg_in_string: Option<char> = None;
                let mut arg_escaped = false;
                let mut k = j + 1;
                while k < script.len() {
                    let ch = script[k..].chars().next().unwrap();
                    if arg_escaped {
                        arg_escaped = false;
                    } else if let Some(q) = arg_in_string {
                        if ch == '\\' {
                            arg_escaped = true;
                        } else if ch == q {
                            arg_in_string = None;
                        }
                    } else if ch == '\'' || ch == '"' || ch == '`' {
                        arg_in_string = Some(ch);
                    } else if ch == '(' {
                        paren_depth += 1;
                    } else if ch == ')' {
                        paren_depth -= 1;
                        if paren_depth == 0 {
                            break;
                        }
                    }
                    k += ch.len_utf8();
                }

                if paren_depth == 0 {
                    let inner_arg = script[j + 1..k].trim();
                    if inner_arg.starts_with('{') && inner_arg.ends_with('}') {
                        let inner_obj = inner_arg[1..inner_arg.len() - 1].trim();
                        let mut class_map = Vec::new();
                        let mut p = 0;
                        while p < inner_obj.len() {
                            p = skip_ws_and_comments(inner_obj, p);
                            if p >= inner_obj.len() { break; }
                            if let Some(colon_pos) = inner_obj[p..].find(':') {
                                let key = strip_outer_quotes(inner_obj[p..p + colon_pos].trim());
                                let after_colon = p + colon_pos + 1;
                                let brace_start = skip_ws_and_comments(inner_obj, after_colon);
                                if brace_start < inner_obj.len() && inner_obj[brace_start..].starts_with('{') {
                                    if let Some(cb) = super::utils::find_matching_close_brace(&inner_obj[brace_start + 1..]) {
                                        let props_str = &inner_obj[brace_start + 1..brace_start + 1 + cb];
                                        let cls_name = format!("erm-{}-{}", key, clean_scope);

                                        let mut css_rule = format!(".{} {{\n", cls_name);
                                        for line in split_top_level_props(props_str) {
                                            let line = line.trim();
                                            if line.is_empty() {
                                                continue;
                                            }
                                            if let Some(cp) = line.find(':') {
                                                let prop = strip_outer_quotes(line[..cp].trim());
                                                let val = strip_outer_quotes(line[cp + 1..].trim());
                                                if !prop.is_empty() && !val.is_empty() {
                                                    let kebab = camel_to_kebab(prop);
                                                    css_rule.push_str(&format!("  {}: {};\n", kebab, val));
                                                }
                                            }
                                        }
                                        css_rule.push_str("}\n");
                                        generated_css.push(css_rule);
                                        class_map.push((key.to_string(), cls_name));
                                        p = brace_start + 1 + cb + 1;
                                        continue;
                                    }
                                }
                            }
                            p += inner_obj[p..].chars().next().unwrap().len_utf8();
                        }

                        if !class_map.is_empty() {
                            let mut replacement_dict = String::from("{\n");
                            for (key, cls_name) in &class_map {
                                replacement_dict.push_str(&format!("  {}: \"{}\",\n", key, cls_name));
                            }
                            replacement_dict.push('}');
                            if brace_depth == 0 {
                                if let Some(var_name) = detect_assigned_var_name(&result_script) {
                                    bindings.push(UseStyleBinding {
                                        var_name,
                                        decl_snippet: replacement_dict.clone(),
                                        class_map,
                                    });
                                }
                            }
                            result_script.push_str(&replacement_dict);
                            i = k + 1;
                            continue;
                        }
                    }
                }
            }
        }
        if c == '{' {
            brace_depth += 1;
        } else if c == '}' {
            brace_depth = brace_depth.saturating_sub(1);
        }
        result_script.push(c);
        i += c.len_utf8();
    }

    UseStyleResult {
        script: result_script,
        css: generated_css,
        bindings,
    }
}

fn contains_ident_token(haystack: &str, ident: &str) -> bool {
    if ident.is_empty() {
        return false;
    }
    let mut search_from = 0;
    while let Some(pos) = haystack[search_from..].find(ident) {
        let abs = search_from + pos;
        let before_ok = abs == 0
            || !haystack[..abs]
                .chars()
                .last()
                .map_or(false, is_js_ident_char);
        let after = abs + ident.len();
        let after_ok = after >= haystack.len()
            || !haystack[after..]
                .chars()
                .next()
                .map_or(false, is_js_ident_char);
        if before_ok && after_ok {
            return true;
        }
        search_from = abs + ident.len();
    }
    false
}

fn find_style_decl_span(script: &str, var_name: &str, decl_snippet: &str) -> Option<(usize, usize)> {
    let mut search_from = 0;
    while let Some(off) = script[search_from..].find(decl_snippet) {
        let obj_start = search_from + off;
        let obj_end = obj_start + decl_snippet.len();
        let lhs_with_eq = script[..obj_start].trim_end();
        if let Some(before_eq) = lhs_with_eq.strip_suffix('=') {
            let lhs = before_eq.trim_end();
            if let Some(before_var) = lhs.strip_suffix(var_name) {
                let var_boundary_ok = before_var
                    .chars()
                    .last()
                    .map_or(false, |c| c.is_whitespace());
                if var_boundary_ok {
                    let kw_part = before_var.trim_end();
                    for kw in ["const", "let", "var"] {
                        if let Some(before_kw) = kw_part.strip_suffix(kw) {
                            let kw_boundary_ok = before_kw
                                .chars()
                                .last()
                                .map_or(true, |c| !is_js_ident_char(c));
                            if kw_boundary_ok {
                                let decl_start = before_kw.len();
                                let mut decl_end = obj_end;
                                while decl_end < script.len() {
                                    let ch = script[decl_end..].chars().next().unwrap();
                                    if ch == ' ' || ch == '\t' {
                                        decl_end += ch.len_utf8();
                                    } else {
                                        break;
                                    }
                                }
                                if decl_end < script.len() && script[decl_end..].starts_with(';') {
                                    decl_end += 1;
                                }
                                return Some((decl_start, decl_end));
                            }
                        }
                    }
                }
            }
        }
        search_from = obj_start + 1;
    }
    None
}

fn has_ident_in_html_braces(html: &str, ident: &str) -> bool {
    let mut i = 0;
    while i < html.len() {
        let c = html[i..].chars().next().unwrap();
        if c == '{' {
            if let Some(close_rel) = super::utils::find_matching_close_brace(&html[i + 1..]) {
                let close_idx = i + 1 + close_rel;
                let expr = &html[i + 1..close_idx];
                if contains_ident_token(expr, ident) {
                    return true;
                }
                i = close_idx + 1;
                continue;
            }
        }
        i += c.len_utf8();
    }
    false
}

/// Inline static `{styleVar.key}` expressions in HTML markup for extracted `useStyle` bindings.
pub fn inline_use_style_in_html(html: &mut String, bindings: &[UseStyleBinding]) {
    if bindings.is_empty() || !html.contains('{') {
        return;
    }
    let mut out = String::with_capacity(html.len());
    let mut i = 0;
    let mut in_tag = false;
    let mut in_quote: Option<char> = None;

    while i < html.len() {
        let c = html[i..].chars().next().unwrap();
        if !in_tag {
            if c == '<' {
                in_tag = true;
                in_quote = None;
                out.push(c);
                i += 1;
                continue;
            }
        } else if c == '>' && in_quote.is_none() {
            in_tag = false;
            out.push(c);
            i += 1;
            continue;
        } else if c == '"' || c == '\'' {
            if let Some(q) = in_quote {
                if q == c {
                    in_quote = None;
                }
            } else {
                in_quote = Some(c);
            }
            out.push(c);
            i += 1;
            continue;
        }

        if c == '{' {
            if let Some(close_rel) = super::utils::find_matching_close_brace(&html[i + 1..]) {
                let close_idx = i + 1 + close_rel;
                let inner = html[i + 1..close_idx].trim();
                if let Some((var_raw, key_raw)) = inner.split_once('.') {
                    let var_name = var_raw.trim();
                    let key_name = key_raw.trim();
                    if let Some(cls) = bindings.iter().find_map(|b| {
                        if b.var_name == var_name {
                            b.class_map
                                .iter()
                                .find(|(k, _)| k == key_name)
                                .map(|(_, cls)| cls.as_str())
                        } else {
                            None
                        }
                    }) {
                        let needs_quotes = in_tag
                            && in_quote.is_none()
                            && out.trim_end_matches(|ch| ch == ' ' || ch == '\t').ends_with('=');
                        if needs_quotes {
                            out.push('"');
                            out.push_str(cls);
                            out.push('"');
                        } else {
                            out.push_str(cls);
                        }
                        i = close_idx + 1;
                        continue;
                    }
                }
            }
        }

        out.push(c);
        i += c.len_utf8();
    }

    *html = out;
}

/// Strip `useStyle` variable declarations whose identifiers are no longer referenced after static inlining.
pub fn strip_unused_use_style_decls(
    scripts: &mut Vec<String>,
    block_logic: &[String],
    html: &str,
    bindings: &[UseStyleBinding],
) {
    if bindings.is_empty() {
        return;
    }

    for binding in bindings {
        if has_ident_in_html_braces(html, &binding.var_name) {
            continue;
        }
        if block_logic
            .iter()
            .any(|b| contains_ident_token(b, &binding.var_name))
        {
            continue;
        }

        let mut target_span: Option<(usize, usize, usize)> = None;
        for (idx, s) in scripts.iter().enumerate() {
            if let Some((start, end)) =
                find_style_decl_span(s, &binding.var_name, &binding.decl_snippet)
            {
                target_span = Some((idx, start, end));
                break;
            }
        }

        let Some((decl_idx, decl_start, decl_end)) = target_span else {
            continue;
        };

        let mut used_elsewhere = false;
        for (idx, s) in scripts.iter().enumerate() {
            if idx == decl_idx {
                if contains_ident_token(&s[..decl_start], &binding.var_name)
                    || contains_ident_token(&s[decl_end..], &binding.var_name)
                {
                    used_elsewhere = true;
                    break;
                }
            } else if contains_ident_token(s, &binding.var_name) {
                used_elsewhere = true;
                break;
            }
        }

        if !used_elsewhere {
            scripts[decl_idx].replace_range(decl_start..decl_end, "");
        }
    }

    scripts.retain(|s| !s.trim().is_empty());
}
