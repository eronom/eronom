use super::utils::match_attr_brace;

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

pub(crate) fn expr_uses_any_state(expr: &str, states: &[String]) -> bool {
    if states.is_empty() {
        return false;
    }
    for s in states {
        let mut from = 0;
        while let Some(pos) = expr[from..].find(s.as_str()) {
            let abs = from + pos;
            let before_ok = abs == 0 || !is_ident_byte(expr.as_bytes()[abs - 1]);
            let after = abs + s.len();
            let after_ok = after >= expr.len() || !is_ident_byte(expr.as_bytes()[after]);
            if before_ok && after_ok {
                return true;
            }
            from = abs + s.len();
        }
    }
    false
}

fn extract_static_attr_value<'a>(tag: &'a str, attr_name: &str) -> Option<&'a str> {
    let bytes = tag.as_bytes();
    let mut from = 0usize;
    while let Some(pos) = tag[from..].find(attr_name) {
        let idx = from + pos;
        let left_ok = idx > 0 && bytes[idx - 1].is_ascii_whitespace();
        let after = idx + attr_name.len();
        if left_ok && after + 1 < bytes.len() && bytes[after] == b'=' {
            let q = bytes[after + 1];
            if q == b'"' || q == b'\'' {
                let val_start = after + 2;
                if let Some(end) = tag[val_start..].find(q as char) {
                    let v = &tag[val_start..val_start + end];
                    if !v.contains('{') && !v.contains('}') {
                        return Some(v);
                    }
                }
            }
        }
        from = idx + attr_name.len();
    }
    None
}

fn has_any_id_attr(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    let mut from = 0usize;
    while let Some(pos) = tag[from..].find("id=") {
        let idx = from + pos;
        let left_ok = idx > 0 && bytes[idx - 1].is_ascii_whitespace();
        if left_ok {
            let next = bytes.get(idx + 3).copied();
            if next == Some(b'"') || next == Some(b'\'') {
                return true;
            }
        }
        from = idx + 3;
    }
    false
}

fn collect_full_tag(out: &str, html_rest: &str) -> String {
    let last_lt = out.rfind('<').unwrap_or(0);
    let tag_so_far = &out[last_lt..];
    let tag_end_pos = html_rest.find('>').unwrap_or(0);
    let tag_rest = &html_rest[..tag_end_pos];
    format!("{}{}", tag_so_far, tag_rest)
}

fn resolve_or_inject_tag_target(
    out: &mut String,
    html_rest: &str,
    prefix_kind: &str,
    offset_id: usize,
) -> String {
    let full_tag = collect_full_tag(out, html_rest);

    if let Some(existing_id) = extract_static_attr_value(&full_tag, "id") {
        return existing_id.to_string();
    }
    if let Some(bind_id) = extract_static_attr_value(&full_tag, "data-erm-bind-id") {
        return bind_id.to_string();
    }

    let new_id = format!("{}-{}", prefix_kind, offset_id);
    if has_any_id_attr(&full_tag) {
        out.push_str(&format!("data-erm-bind-id=\"{}\" ", new_id));
    } else {
        out.push_str(&format!("id=\"{}\" ", new_id));
    }
    new_id
}

fn resolve_or_inject_spread_target(
    out: &mut String,
    html_rest: &str,
    offset_id: usize,
) -> String {
    let full_tag = collect_full_tag(out, html_rest);

    if let Some(bind_id) = extract_static_attr_value(&full_tag, "data-erm-bind-id") {
        return bind_id.to_string();
    }
    if let Some(existing_id) = extract_static_attr_value(&full_tag, "id") {
        if existing_id.starts_with("erm-") {
            return existing_id.to_string();
        }
    }

    let new_id = format!("erm-attr-{}", offset_id);
    out.push_str(&format!("data-erm-bind-id=\"{}\" ", new_id));
    new_id
}

fn build_quoted_attr_js_expr(raw_attr_val: &str, states: &[String]) -> Option<String> {
    if !raw_attr_val.contains('{') || !expr_uses_any_state(raw_attr_val, states) {
        return None;
    }
    let trimmed = raw_attr_val.trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Some(close_rel) = super::utils::find_matching_close_brace(&trimmed[1..]) {
            if 1 + close_rel + 1 == trimmed.len() {
                let inner = &trimmed[1..trimmed.len() - 1];
                let expr = crate::frontend::transpile_expr_reactivity(inner, states)
                    .unwrap_or_else(|| inner.to_string());
                return Some(expr);
            }
        }
    }

    let mut js = String::from("`");
    let mut k = 0;
    while k < raw_attr_val.len() {
        let ch = raw_attr_val[k..].chars().next().unwrap();
        if ch == '{' {
            if let Some(close_rel) = super::utils::find_matching_close_brace(&raw_attr_val[k + 1..]) {
                let close_idx = k + 1 + close_rel;
                let inner = &raw_attr_val[k + 1..close_idx];
                let expr = crate::frontend::transpile_expr_reactivity(inner, states)
                    .unwrap_or_else(|| inner.to_string());
                js.push_str("${");
                js.push_str(&expr);
                js.push('}');
                k = close_idx + 1;
                continue;
            }
        }
        if ch == '`' || ch == '$' || ch == '\\' {
            js.push('\\');
        }
        js.push(ch);
        k += ch.len_utf8();
    }
    js.push('`');
    Some(js)
}

pub fn parse_reactivity(html: &str, bindings: &mut Vec<String>, events: &mut Vec<String>, states: &[String]) -> anyhow::Result<String> {
    parse_reactivity_with_spread(html, bindings, events, states, false)
}

pub fn parse_reactivity_with_spread(
    html: &str,
    bindings: &mut Vec<String>,
    events: &mut Vec<String>,
    states: &[String],
    track_non_state_spreads: bool,
) -> anyhow::Result<String> {
    parse_reactivity_with_mode(html, bindings, events, states, track_non_state_spreads, false)
}

/// Lowers reactive text/attribute/event bindings while optionally preserving server-evaluated
/// template expressions for `.er` lowering.
pub fn parse_reactivity_with_mode(
    html: &str,
    bindings: &mut Vec<String>,
    events: &mut Vec<String>,
    states: &[String],
    track_non_state_spreads: bool,
    preserve_server_exprs: bool,
) -> anyhow::Result<String> {
    let mut out = String::new();
    let mut i = 0;
    let mut in_tag = false;
    let mut directive_depth = 0usize;
    while i < html.len() {
        let c = html[i..].chars().next().unwrap();

        if !in_tag {
            if html[i..].starts_with("<!--") {
                let comment_end = html[i + 4..]
                    .find("-->")
                    .map(|off| i + 4 + off + 3)
                    .unwrap_or(html.len());
                out.push_str(&html[i..comment_end]);
                i = comment_end;
                continue;
            }
            if preserve_server_exprs {
                if let Some(body_start) = super::blocks::try_directive_block_header_end(html, i) {
                    out.push_str(&html[i..body_start]);
                    directive_depth += 1;
                    i = body_start;
                    continue;
                }
                if c == '}' && directive_depth > 0 {
                    directive_depth -= 1;
                    out.push('}');
                    i += 1;
                    continue;
                }
            }
            if c == '<' {
                in_tag = true;
                out.push(c);
                i += 1;
                continue;
            }
            if c == '{' && i + 1 < html.len() {
                let mut depth = 1;
                let mut j = i + 1;
                while j < html.len() && depth > 0 {
                    let cur_c = html[j..].chars().next().unwrap();
                    if cur_c == '{' { depth += 1; }
                    else if cur_c == '}' { depth -= 1; }
                    j += cur_c.len_utf8();
                }
                if depth == 0 {
                    let raw_expr = &html[i + 1..j - 1];
                    let trimmed = raw_expr.trim();

                    // Check for raw unquoted HTML tags inside interpolation braces
                    let mut in_quote = false;
                    let mut quote_c = ' ';
                    let mut has_unquoted_tag = false;
                    let chars: Vec<char> = trimmed.chars().collect();
                    for idx in 0..chars.len() {
                        let ch = chars[idx];
                        if in_quote {
                            if ch == quote_c && (idx == 0 || chars[idx - 1] != '\\') {
                                in_quote = false;
                            }
                        } else if ch == '"' || ch == '\'' || ch == '`' {
                            in_quote = true;
                            quote_c = ch;
                        } else if ch == '<' && idx + 1 < chars.len() {
                            let next_ch = chars[idx + 1];
                            if next_ch.is_ascii_alphabetic() || next_ch == '/' {
                                has_unquoted_tag = true;
                                break;
                            }
                        }
                    }

                    if has_unquoted_tag {
                        return Err(crate::compiler::errors::CompileError::new(
                            "template",
                            html,
                            i,
                            (j + 1).saturating_sub(i),
                            format!("Invalid interpolation '{{{}}}' contains raw HTML markup '<...>'", trimmed),
                            Some("For conditional markup use '@if' and '@else'. For array mapping use '{collection.map(item => (...))}' or '@for item in collection'.".to_string()),
                        ).into());
                    }

                    if preserve_server_exprs {
                        if expr_uses_any_state(raw_expr, states) {
                            let expr = crate::frontend::transpile_expr_reactivity(raw_expr, states)
                                .unwrap_or_else(|| raw_expr.to_string());
                            let id = format!("erm-bind-{}", j);
                            out.push_str(&format!("<span id=\"{}\">{{{}}}</span>", id, raw_expr));
                            bindings.push(format!("bindText(\"{}\", () => ({}));", id, expr));
                        } else {
                            out.push_str(&html[i..j]);
                        }
                    } else {
                        let expr = crate::frontend::transpile_expr_reactivity(raw_expr, states)
                            .unwrap_or_else(|| raw_expr.to_string());
                        let id = format!("erm-bind-{}", j);
                        out.push_str(&format!("<span id=\"{}\"></span>", id));
                        bindings.push(format!("bindText(\"{}\", () => ({}));", id, expr));
                    }
                    i = j;
                    continue;
                }
            }
        } else {
            if c == '>' {
                in_tag = false;
                out.push(c);
                i += 1;
                continue;
            }

            // Handle tag-level attribute spreads like {...props} or {...extraAttrs}
            if i > 0
                && html[i - 1..i].chars().next().unwrap().is_ascii_whitespace()
                && html[i..].starts_with("{...")
            {
                if let Some(close_rel) = super::utils::find_matching_close_brace(&html[i + 1..]) {
                    let j = i + 1 + close_rel + 1;
                    let expr = html[i + 4..j - 1].trim();
                    if !expr.is_empty() && (track_non_state_spreads || expr_uses_any_state(expr, states)) {
                        let transpiled = crate::frontend::transpile_expr_reactivity(expr, states)
                            .unwrap_or_else(|| expr.to_string());
                        let full_tag = collect_full_tag(&out, &html[i..]);
                        let base_class = extract_static_attr_value(&full_tag, "class")
                            .unwrap_or("")
                            .trim()
                            .to_string();
                        let target_id = resolve_or_inject_spread_target(&mut out, &html[i..], j);
                        if base_class.is_empty() {
                            events.push(format!("bindSpread(\"{}\", () => ({}));", target_id, transpiled));
                        } else {
                            let escaped_base = base_class.replace('\\', "\\\\").replace('"', "\\\"");
                            events.push(format!(
                                "bindSpread(\"{}\", () => ({}), \"{}\");",
                                target_id, transpiled, escaped_base
                            ));
                        }
                    }
                    out.push_str(&html[i..j]);
                    i = j;
                    continue;
                }
            }

            // Handle reactive unquoted brace attributes like value={name} or aria-expanded={open}
            if i > 0 && html[i-1..i].chars().next().unwrap().is_ascii_whitespace() && !html[i..].starts_with("on") {
                if let Some(attr_name) = match_attr_brace(&html[i..]) {
                    let start_expr = i + attr_name.len() + 2;
                    let mut depth = 1;
                    let mut j = start_expr;
                    while j < html.len() && depth > 0 {
                        let cur_c = html[j..].chars().next().unwrap();
                        if cur_c == '{' { depth += 1; }
                        else if cur_c == '}' { depth -= 1; }
                        j += cur_c.len_utf8();
                    }
                    if depth == 0 {
                        let expr = &html[start_expr..j-1];
                        if expr_uses_any_state(expr, states) {
                            let transpiled = crate::frontend::transpile_expr_reactivity(expr, states)
                                .unwrap_or_else(|| expr.to_string());
                            let target_id = resolve_or_inject_tag_target(&mut out, &html[i..], "erm-attr", j);
                            events.push(format!("bindAttr(\"{}\", \"{}\", () => ({}));", target_id, attr_name, transpiled));
                        }
                        out.push_str(&format!("{}=\"{{{}}}\" ", attr_name, expr));
                        i = j;
                        continue;
                    }
                }
            }

            // Handle quoted attributes containing reactive state expressions like aria-expanded="{open}"
            if i > 0 && html[i-1..i].chars().next().unwrap().is_ascii_whitespace() && !html[i..].starts_with("on") {
                let bytes = html.as_bytes();
                let mut k = i;
                while k < bytes.len() && (bytes[k].is_ascii_alphanumeric() || bytes[k] == b'_' || bytes[k] == b'-') {
                    k += 1;
                }
                if k > i && k + 1 < bytes.len() && bytes[k] == b'=' && (bytes[k + 1] == b'"' || bytes[k + 1] == b'\'') {
                    let attr_name = &html[i..k];
                    let quote = bytes[k + 1] as char;
                    let val_start = k + 2;
                    let mut val_end = val_start;
                    let mut brace_d = 0usize;
                    while val_end < html.len() {
                        let ch = html[val_end..].chars().next().unwrap();
                        if ch == '{' {
                            brace_d += 1;
                        } else if ch == '}' {
                            brace_d = brace_d.saturating_sub(1);
                        } else if ch == quote && brace_d == 0 {
                            break;
                        }
                        val_end += ch.len_utf8();
                    }
                    if val_end < html.len() && html[val_end..].starts_with(quote) {
                        let raw_val = &html[val_start..val_end];
                        if attr_name != "id" {
                            if let Some(js_expr) = build_quoted_attr_js_expr(raw_val, states) {
                                let target_id = resolve_or_inject_tag_target(&mut out, &html[i..], "erm-attr", val_end + 1);
                                events.push(format!("bindAttr(\"{}\", \"{}\", () => ({}));", target_id, attr_name, js_expr));
                            }
                        }
                        out.push_str(&html[i..val_end + 1]);
                        i = val_end + 1;
                        continue;
                    }
                }
            }

            if i > 0 && html[i-1..i].chars().next().unwrap().is_ascii_whitespace() && html[i..].starts_with("on") {
                let mut k = i + 2;
                let mut ev_start = i + 2;
                if k < html.len() && html.as_bytes()[k] == b':' {
                    k += 1;
                    ev_start = k;
                }
                while k < html.len() && html[k..k+1].chars().next().unwrap().is_ascii_alphabetic() { k += 1; }
                if k > ev_start && k < html.len() && html[k..k+1].starts_with('=') {
                    let attr_name = &html[ev_start..k];
                    if k + 1 < html.len() && html[k+1..k+2].starts_with('{') {
                        let mut depth = 1;
                        let mut j = k + 2;
                        while j < html.len() && depth > 0 {
                            let cur_c = html[j..].chars().next().unwrap();
                            if cur_c == '{' { depth += 1; }
                            else if cur_c == '}' { depth -= 1; }
                            j += cur_c.len_utf8();
                        }
                        if depth == 0 {
                            let raw_expr = &html[k + 2..j - 1];
                            let expr = crate::frontend::transpile_expr_reactivity(raw_expr, states)
                                .unwrap_or_else(|| raw_expr.to_string());
                            let event_type = attr_name.to_lowercase();

                            let last_lt = out.rfind('<').unwrap_or(0);
                            let tag_so_far = &out[last_lt..];
                            let tag_end_pos = html[i..].find('>').unwrap_or(0);
                            let tag_rest = &html[i..i+tag_end_pos];
                            let full_tag = format!("{}{}", tag_so_far, tag_rest);

                            let id = resolve_or_inject_tag_target(&mut out, &html[i..], "erm-evt", j);

                            let mut tag_line = None;
                            if let Some(line_pos) = full_tag.find("data-erm-line=\"") {
                                let line_val_start = line_pos + 15;
                                if let Some(line_val_end) = full_tag[line_val_start..].find('"') {
                                    if let Ok(ln) = full_tag[line_val_start..line_val_start + line_val_end].parse::<usize>() {
                                        tag_line = Some(ln);
                                    }
                                }
                            }
                            let event_line = tag_line.unwrap_or_else(|| {
                                html[..i].chars().filter(|&ch| ch == '\n').count() + 1
                            });

                            events.push(format!("bindEvent(\"{}\", \"{}\", (event) => {{ ({})(event); }}); // line:{}", id, event_type, expr, event_line));
                            i = j;
                            continue;
                        }
                    }
                }
            }
        }
        out.push(c);
        i += c.len_utf8();
    }
    Ok(out)
}

pub fn get_event_attribute_name(prefix: &str) -> Option<String> {
    let trimmed = prefix.trim_end();
    if trimmed.ends_with('=') {
        let name_part = trimmed[..trimmed.len() - 1].trim_end();
        if let Some(last_word) = name_part.split(|c: char| c.is_ascii_whitespace() || c == '<' || c == '>').last() {
            if let Some(rest) = last_word.strip_prefix("on:") {
                if !rest.is_empty() {
                    return Some(rest.to_lowercase());
                }
            } else if last_word.starts_with("on") && last_word.len() > 2 {
                let event_name = last_word[2..].to_lowercase();
                return Some(event_name);
            }
        }
    }
    None
}
