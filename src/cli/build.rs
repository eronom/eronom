use std::collections::HashSet;
use std::fs;
use std::path::Path;
use crate::compiler;
use super::commands::{get_port_from_config_file, BuildMode};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildRuntime {
    Default,
    Jit,
}

pub const JIT_BUILD_METADATA_FILE: &str = ".eronom-build.json";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JitBuildMetadata {
    pub runtime: String,
    pub mode: String,
    pub entry: String,
    pub port: u16,
}

pub fn write_jit_build_metadata(
    bundle_dir: &Path,
    mode: BuildMode,
    entry: &str,
    port: u16,
) -> anyhow::Result<()> {
    let mode_str = match mode {
        BuildMode::Ssr => "ssr",
        BuildMode::Ssg => "ssg",
        BuildMode::Ppr => "ppr",
    };
    let mut escaped_entry = String::new();
    eronom_core::json::escape_json_string(&mut escaped_entry, entry);
    let json = format!(
        "{{\n  \"runtime\": \"jit\",\n  \"mode\": \"{}\",\n  \"entry\": {},\n  \"port\": {}\n}}\n",
        mode_str, escaped_entry, port
    );
    fs::write(bundle_dir.join(JIT_BUILD_METADATA_FILE), json)?;
    Ok(())
}

pub fn read_jit_build_metadata(bundle_dir: &Path) -> Option<JitBuildMetadata> {
    let meta_path = bundle_dir.join(JIT_BUILD_METADATA_FILE);
    let content = fs::read_to_string(&meta_path).ok()?;
    let val = eronom_core::json::json_parse(&content)?;
    if !val.is_object() {
        return None;
    }
    let mut runtime = None;
    let mut mode = None;
    let mut entry = None;
    let mut port = None;
    unsafe {
        match &(*val.as_gc_ptr()).data {
            eronom_core::gc::GcData::Struct(s) => {
                for (key, &idx) in &s.descriptor.field_indices {
                    let Some(k) = key.0.as_str() else { continue };
                    let fv = s.fields[idx];
                    match k {
                        "runtime" => runtime = fv.as_str().map(|v| v.to_string()),
                        "mode" => mode = fv.as_str().map(|v| v.to_string()),
                        "entry" => entry = fv.as_str().map(|v| v.to_string()),
                        "port" if fv.is_number() => port = Some(fv.as_number() as u16),
                        _ => {}
                    }
                }
            }
            eronom_core::gc::GcData::Object(map) => {
                for (key, &fv) in map {
                    let Some(k) = key.0.as_str() else { continue };
                    match k {
                        "runtime" => runtime = fv.as_str().map(|v| v.to_string()),
                        "mode" => mode = fv.as_str().map(|v| v.to_string()),
                        "entry" => entry = fv.as_str().map(|v| v.to_string()),
                        "port" if fv.is_number() => port = Some(fv.as_number() as u16),
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    Some(JitBuildMetadata {
        runtime: runtime?,
        mode: mode.unwrap_or_else(|| "ssr".to_string()),
        entry: entry.unwrap_or_else(|| "server.er".to_string()),
        port: port.unwrap_or(3000),
    })
}

#[derive(Debug, Clone)]
pub struct PageRoute {
    pub rel_path: String,
    pub route_path: String,
}

pub fn get_page_route(rel_path: &str) -> Option<PageRoute> {
    let path_str = rel_path.replace("\\", "/");
    let mut parts: Vec<&str> = path_str.split('/').collect();
    
    if let Some(pages_idx) = parts.iter().position(|&s| s == "pages") {
        parts = parts[(pages_idx + 1)..].to_vec();
    } else {
        return None;
    }
    
    // Check if filename starts with uppercase (it's a component, not a page)
    if let Some(last) = parts.last() {
        if last.chars().next().map_or(false, |c| c.is_ascii_uppercase()) {
            return None;
        }
        if *last == "layout.erm" || *last == "loading.erm" {
            return None;
        }
    }
    
    // Remove extension from last part
    if let Some(last) = parts.last_mut() {
        if last.ends_with(".erm") {
            *last = &last[..last.len() - 4];
        }
    }
    
    // Handle index / page
    if let Some(last) = parts.last() {
        if *last == "index" || *last == "page" {
            parts.pop();
        }
    }
    
    let mut route_segments = Vec::new();
    
    for part in parts.iter() {
        if part.starts_with('[') && part.ends_with(']') {
            let param_name = &part[1..part.len() - 1];
            route_segments.push(format!(":{}", param_name));
        } else {
            route_segments.push(part.to_string());
        }
    }
    
    let route_path = if route_segments.is_empty() {
        "/".to_string()
    } else {
        format!("/{}", route_segments.join("/"))
    };
    
    Some(PageRoute {
        rel_path: path_str,
        route_path,
    })
}

fn sort_routes_root_first(routes: &[PageRoute]) -> Vec<PageRoute> {
    let mut sorted_routes = routes.to_vec();
    sorted_routes.sort_by(|a, b| {
        if a.route_path == "/" {
            std::cmp::Ordering::Less
        } else if b.route_path == "/" {
            std::cmp::Ordering::Greater
        } else {
            a.route_path.cmp(&b.route_path)
        }
    });
    sorted_routes
}

pub fn generate_server_script<F>(routes: &[PageRoute], api_routes: &[String], port: u16, get_render_path: F) -> String
where
    F: Fn(&PageRoute) -> String,
{
    let sorted_routes = sort_routes_root_first(routes);

    let mut code = String::new();
    for api in api_routes {
        code.push_str(&format!("import \"./{}\"\n", api.replace('\\', "/")));
    }
    if !api_routes.is_empty() {
        code.push_str("\n");
    }

    code.push_str("import { router } from \"std/http\"\n\nlet app = router()\n\n");
    for route in &sorted_routes {
        let render_path = get_render_path(route);
        let route_block = format!(
            r#"app.get("{}", (c) => {{
  let template = render("{}", c.req.params)
  return c.html(template)
}})"#,
            route.route_path, render_path
        );
        code.push_str(&route_block);
        code.push_str("\n\n");
    }
    code.push_str(&format!("app.listen({}, () => {{\n  print(\"Server running on port {}\")\n}})\n", port, port));
    code
}

pub fn generate_server_er(routes: &[PageRoute], api_routes: &[String], port: u16) -> String {
    generate_server_script(routes, api_routes, port, |r| r.rel_path.clone())
}

pub fn get_ssg_html_path(rel_path: &str) -> String {
    let path = Path::new(rel_path);
    let name_str = path.file_name().unwrap_or_default().to_string_lossy();
    let mut dest_path = path.to_path_buf();
    if name_str == "page.erm" || name_str == "index.erm" {
        dest_path.set_file_name("index.html");
    } else {
        dest_path.set_extension("html");
    }
    dest_path.to_string_lossy().replace("\\", "/")
}

pub fn generate_server_er_ssg(routes: &[PageRoute], api_routes: &[String], port: u16) -> String {
    generate_server_script(routes, api_routes, port, |r| get_ssg_html_path(&r.rel_path))
}

/// Generates an AOT-compatible SSG server entrypoint using static `c.file` and `app.static` mounts.
pub fn generate_server_er_aot_ssg(
    routes: &[PageRoute],
    api_routes: &[String],
    public_static_files: &[String],
    port: u16,
) -> String {
    let sorted_routes = sort_routes_root_first(routes);

    let mut code = String::new();
    for api in api_routes {
        code.push_str(&format!("import \"./{}\"\n", api.replace('\\', "/")));
    }
    if !api_routes.is_empty() {
        code.push('\n');
    }

    code.push_str("import { router } from \"std/http\"\n\nlet app = router()\n\n");
    code.push_str("app.static(\"/assets\", \"assets\")\n");
    code.push_str("app.static(\"/modules\", \"modules\")\n\n");

    let mut extra_static = public_static_files.to_vec();
    extra_static.sort();
    for rel_file in extra_static {
        let route_path = format!("/{}", rel_file.trim_start_matches('/'));
        code.push_str(&format!(
            "app.get(\"{}\", (c) => {{\n  return c.file(\"{}\")\n}})\n\n",
            route_path, rel_file
        ));
    }

    for route in &sorted_routes {
        let html_path = get_ssg_html_path(&route.rel_path);
        code.push_str(&format!(
            "app.get(\"{}\", (c) => {{\n  return c.file(\"{}\")\n}})\n\n",
            route.route_path, html_path
        ));
    }

    code.push_str(&format!(
        "app.listen({}, () => {{\n  print(\"Server running on port {}\")\n}})\n",
        port, port
    ));
    code
}

/// Lowered page entry compiled into `_erm_pages/<module>.er` for native Cranelift AOT builds.
#[derive(Debug, Clone)]
pub struct AotLoweredPageEntry {
    pub route_path: String,
    pub import_path: String,
    pub fn_name: String,
}

fn route_specificity_key(route: &PageRoute) -> (usize, String, String) {
    let dynamic_segments = route
        .route_path
        .split('/')
        .filter(|seg| seg.starts_with(':') || seg.starts_with('*'))
        .count();
    (
        dynamic_segments,
        route.route_path.clone(),
        route.rel_path.clone(),
    )
}

fn assemble_aot_server_with_handlers(
    extra_imports: &[String],
    page_handlers: &[String],
    api_routes: &[String],
    public_static: &[String],
    port: u16,
) -> String {
    let base = generate_server_er_aot_ssg(&[], api_routes, public_static, port);
    let listen_stmt = format!(
        "app.listen({}, () => {{\n  print(\"Server running on port {}\")\n}})\n",
        port, port
    );
    let prefix = base.strip_suffix(&listen_stmt).unwrap_or(base.as_str());

    let mut code = String::with_capacity(base.len() + 512);
    for imp in extra_imports {
        code.push_str(imp);
        if !imp.ends_with('\n') {
            code.push('\n');
        }
    }
    code.push_str(prefix);
    for handler in page_handlers {
        code.push_str(handler);
        if !handler.ends_with('\n') {
            code.push('\n');
        }
    }
    code.push_str(&listen_stmt);
    code
}

fn init_aot_pages_workspace(
    build_dir: &Path,
    routes: &[PageRoute],
) -> anyhow::Result<(std::path::PathBuf, Vec<PageRoute>)> {
    let pages_dir = build_dir.join("_erm_pages");
    if pages_dir.exists() {
        fs::remove_dir_all(&pages_dir)?;
    }
    fs::create_dir_all(&pages_dir)?;
    fs::write(pages_dir.join("_helpers.er"), compiler::shared_er_html_helpers())?;

    let mut sorted_routes = routes.to_vec();
    sorted_routes.sort_by_key(route_specificity_key);
    Ok((pages_dir, sorted_routes))
}

fn allocate_unique_page_fn_name(
    route_path: &str,
    idx: usize,
    used_fn_names: &mut HashSet<String>,
) -> String {
    let base_fn = compiler::page_fn_name_from_route(route_path);
    if used_fn_names.insert(base_fn.clone()) {
        return base_fn;
    }
    let mut counter = idx;
    let mut disambiguated = format!("{}_{}", base_fn, counter);
    while !used_fn_names.insert(disambiguated.clone()) {
        counter += 1;
        disambiguated = format!("{}_{}", base_fn, counter);
    }
    disambiguated
}

/// Compiles all SSR page `.erm` files into `.er` HTML builder modules under `build/_erm_pages/`.
pub fn emit_ssr_aot_pages(
    base_path: &Path,
    build_dir: &Path,
    routes: &[PageRoute],
) -> anyhow::Result<Vec<AotLoweredPageEntry>> {
    let (pages_dir, sorted_routes) = init_aot_pages_workspace(build_dir, routes)?;
    fs::write(pages_dir.join("_ppr.er"), compiler::shared_er_ppr_helpers())?;
    let mut used_fn_names = HashSet::new();
    let mut entries = Vec::with_capacity(sorted_routes.len());

    for (idx, route) in sorted_routes.iter().enumerate() {
        let fn_name = allocate_unique_page_fn_name(&route.route_path, idx, &mut used_fn_names);
        let src_path = base_path.join(&route.rel_path);
        let erm_src = fs::read_to_string(&src_path)?;
        let lowered = compiler::compile_erm_to_er_builder(
            &src_path.to_string_lossy(),
            &erm_src,
            &fn_name,
            true,
            false,
        )?;

        let file_name = format!("{}.er", fn_name);
        fs::write(pages_dir.join(&file_name), &lowered.er_source)?;

        entries.push(AotLoweredPageEntry {
            route_path: route.route_path.clone(),
            import_path: format!("./_erm_pages/{}", file_name),
            fn_name: lowered.fn_name,
        });
    }

    Ok(entries)
}

/// Partitioned page mode for Partial Prerendering (PPR) under Cranelift AOT.
#[derive(Debug, Clone)]
pub enum AotPprPageKind {
    PureStatic {
        html_path: String,
    },
    FullSsr {
        import_path: String,
        fn_name: String,
    },
    StreamedShell {
        html_path: String,
        import_path: String,
        holes: Vec<compiler::LoweredPprHole>,
    },
}

#[derive(Debug, Clone)]
pub struct AotPprPageEntry {
    pub route_path: String,
    pub kind: AotPprPageKind,
}

/// Partitions PPR `.erm` pages into static shell `.html` files and lowered `_erm_pages/*.er` dynamic hole builders.
pub fn emit_ppr_aot_pages(
    base_path: &Path,
    build_dir: &Path,
    routes: &[PageRoute],
) -> anyhow::Result<Vec<AotPprPageEntry>> {
    let (pages_dir, sorted_routes) = init_aot_pages_workspace(build_dir, routes)?;
    fs::write(pages_dir.join("_ppr.er"), compiler::shared_er_ppr_helpers())?;
    let mut used_fn_names = HashSet::new();
    let mut entries = Vec::with_capacity(sorted_routes.len());

    for (idx, route) in sorted_routes.iter().enumerate() {
        let fn_name = allocate_unique_page_fn_name(&route.route_path, idx, &mut used_fn_names);
        let src_path = base_path.join(&route.rel_path);
        let erm_src = fs::read_to_string(&src_path)?;
        let ppr = compiler::compile_erm_to_ppr_page(
            &src_path.to_string_lossy(),
            &erm_src,
            &fn_name,
            true,
            false,
        )?;

        let html_rel = get_ssg_html_path(&route.rel_path);
        let html_dest = build_dir.join(&html_rel);

        if ppr.requires_full_ssr {
            if html_dest.exists() {
                let _ = fs::remove_file(&html_dest);
            }
            let file_name = format!("{}.er", fn_name);
            if let Some(ref er_src) = ppr.er_source {
                fs::write(pages_dir.join(&file_name), er_src)?;
            }
            let target_fn = ppr
                .holes
                .first()
                .map(|h| h.fn_name.clone())
                .unwrap_or_else(|| ppr.base_fn_name.clone());
            entries.push(AotPprPageEntry {
                route_path: route.route_path.clone(),
                kind: AotPprPageKind::FullSsr {
                    import_path: format!("./_erm_pages/{}", file_name),
                    fn_name: target_fn,
                },
            });
            continue;
        }

        if let Some(ref shell) = ppr.shell_html {
            if let Some(parent) = html_dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&html_dest, shell)?;
        }

        if ppr.is_pure_static || ppr.holes.is_empty() {
            entries.push(AotPprPageEntry {
                route_path: route.route_path.clone(),
                kind: AotPprPageKind::PureStatic { html_path: html_rel },
            });
        } else {
            let file_name = format!("{}.er", fn_name);
            if let Some(ref er_src) = ppr.er_source {
                fs::write(pages_dir.join(&file_name), er_src)?;
            }
            entries.push(AotPprPageEntry {
                route_path: route.route_path.clone(),
                kind: AotPprPageKind::StreamedShell {
                    html_path: html_rel,
                    import_path: format!("./_erm_pages/{}", file_name),
                    holes: ppr.holes,
                },
            });
        }
    }

    Ok(entries)
}

/// Generates `server.aot.er` for PPR builds serving static shells followed by streamed dynamic hole chunks.
pub fn generate_server_er_aot_ppr(
    pages: &[AotPprPageEntry],
    api_routes: &[String],
    public_static: &[String],
    port: u16,
) -> String {
    let mut imports = Vec::new();
    let has_streamed_holes = pages
        .iter()
        .any(|p| matches!(p.kind, AotPprPageKind::StreamedShell { .. }));
    if has_streamed_holes {
        imports.push("import { __erm_ppr_chunk } from \"./_erm_pages/_ppr.er\"\n".to_string());
    }

    let mut handlers = Vec::with_capacity(pages.len());
    for page in pages {
        match &page.kind {
            AotPprPageKind::PureStatic { html_path } => {
                handlers.push(format!(
                    "app.get(\"{}\", (c) => {{\n  return c.file(\"{}\")\n}})\n\n",
                    page.route_path, html_path
                ));
            }
            AotPprPageKind::FullSsr { import_path, fn_name } => {
                imports.push(format!("import {{ {} }} from \"{}\"\n", fn_name, import_path));
                handlers.push(format!(
                    "app.get(\"{}\", (c) => {{\n  return c.html({}(c))\n}})\n\n",
                    page.route_path, fn_name
                ));
            }
            AotPprPageKind::StreamedShell {
                html_path,
                import_path,
                holes,
            } => {
                let hole_names: Vec<&str> = holes.iter().map(|h| h.fn_name.as_str()).collect();
                imports.push(format!(
                    "import {{ {} }} from \"{}\"\n",
                    hole_names.join(", "),
                    import_path
                ));
                let mut body = format!(
                    "app.get(\"{}\", (c) => {{\n  c.streamStart(200, \"text/html; charset=utf-8\")\n  let __ppr_tail = c.streamShell(\"{}\")\n",
                    page.route_path, html_path
                );
                for hole in holes {
                    body.push_str(&format!(
                        "  c.streamWrite(__erm_ppr_chunk(\"{}\", {}(c)))\n",
                        hole.hole_id, hole.fn_name
                    ));
                }
                body.push_str("  c.streamEnd(__ppr_tail)\n  return c\n})\n\n");
                handlers.push(body);
            }
        }
    }

    assemble_aot_server_with_handlers(&imports, &handlers, api_routes, public_static, port)
}

/// Generates `server.aot.er` for SSR builds importing lowered `_erm_pages/*.er` HTML builders.
pub fn generate_server_er_aot_ssr(
    pages: &[AotLoweredPageEntry],
    api_routes: &[String],
    public_static: &[String],
    port: u16,
) -> String {
    let imports: Vec<String> = pages
        .iter()
        .map(|p| format!("import {{ {} }} from \"{}\"\n", p.fn_name, p.import_path))
        .collect();
    let handlers: Vec<String> = pages
        .iter()
        .map(|p| {
            format!(
                "app.get(\"{}\", (c) => {{\n  return c.html({}(c))\n}})\n\n",
                p.route_path, p.fn_name
            )
        })
        .collect();
    assemble_aot_server_with_handlers(&imports, &handlers, api_routes, public_static, port)
}

fn collect_public_static_routes(build_root: &Path, curr: &Path, out: &mut Vec<String>) -> anyhow::Result<()> {
    for entry in fs::read_dir(curr)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            collect_public_static_routes(build_root, &path, out)?;
            continue;
        }
        let rel = path.strip_prefix(build_root)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");
        if rel_str == "manifest.json"
            || rel_str == JIT_BUILD_METADATA_FILE
            || rel_str == "app.eraot"
            || rel_str == "eronom.toml"
            || rel_str == "server.er"
            || rel_str == "server.aot.er"
            || rel_str.starts_with("assets/")
            || rel_str.starts_with("modules/")
            || rel_str.starts_with("app/pages/")
            || rel_str.starts_with("server/")
            || rel_str.starts_with("_erm_pages/")
            || rel_str.ends_with(".er")
            || rel_str.ends_with(".erm")
            || rel_str.ends_with(".br")
            || rel_str.ends_with(".gz")
            || rel_str.ends_with(".zst")
        {
            continue;
        }
        out.push(rel_str);
    }
    Ok(())
}

/// Copies deployable static files and compiled HTML assets from `build_dir` to an external bundle
/// directory while omitting intermediate `.er` and `.erm` source scripts.
pub fn copy_external_bundle_assets(build_dir: &Path, bundle_dir: &Path) -> anyhow::Result<()> {
    if let (Ok(cb), Ok(cd)) = (build_dir.canonicalize(), bundle_dir.canonicalize()) {
        if cb == cd {
            return Ok(());
        }
    }
    copy_external_dir_recursive(build_dir, build_dir, bundle_dir)
}

fn copy_external_dir_recursive(
    build_root: &Path,
    current: &Path,
    bundle_root: &Path,
) -> anyhow::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(build_root)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        if path.is_dir() {
            if rel_str == "server" || rel_str.starts_with("server/") || rel_str == "_erm_pages" {
                continue;
            }
            copy_external_dir_recursive(build_root, &path, bundle_root)?;
        } else {
            if rel_str == "server.er"
                || rel_str == "server.aot.er"
                || rel_str == JIT_BUILD_METADATA_FILE
                || rel_str.ends_with(".er")
                || rel_str.ends_with(".erm")
            {
                continue;
            }
            let dest = bundle_root.join(rel);
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&path, &dest)?;
        }
    }
    Ok(())
}

fn skip_ws_idx(s: &str, pos: usize) -> usize {
    for (off, ch) in s[pos..].char_indices() {
        if !ch.is_whitespace() {
            return pos + off;
        }
    }
    s.len()
}

pub fn rewrite_api_route_paths(content: &str, prefix: &str) -> String {
    let bytes = content.as_bytes();
    let mut out = String::with_capacity(content.len());
    let mut last = 0usize;
    let mut search_from = 0usize;

    while let Some(off) = content[search_from..].find("app") {
        let app_start = search_from + off;
        if app_start > 0
            && (bytes[app_start - 1].is_ascii_alphanumeric() || bytes[app_start - 1] == b'_')
        {
            search_from = app_start + 3;
            continue;
        }
        let mut p = skip_ws_idx(content, app_start + 3);
        if bytes.get(p) != Some(&b'.') {
            search_from = app_start + 3;
            continue;
        }
        p = skip_ws_idx(content, p + 1);
        let method = ["delete", "patch", "post", "get", "put", "ws"]
            .iter()
            .copied()
            .find(|m| content[p..].starts_with(m));
        let Some(method) = method else {
            search_from = app_start + 3;
            continue;
        };
        p = skip_ws_idx(content, p + method.len());
        if bytes.get(p) != Some(&b'(') {
            search_from = app_start + 3;
            continue;
        }
        p = skip_ws_idx(content, p + 1);
        let Some(&open_q) = bytes.get(p) else {
            break;
        };
        if open_q != b'\'' && open_q != b'"' {
            search_from = app_start + 3;
            continue;
        }
        let path_start = p + 1;
        let mut path_end = path_start;
        while path_end < bytes.len() && bytes[path_end] != b'\'' && bytes[path_end] != b'"' {
            path_end += 1;
        }
        let Some(&close_q) = bytes.get(path_end) else {
            break;
        };
        let path = &content[path_start..path_end];
        let new_path = if path == "/" {
            prefix.to_string()
        } else if path.starts_with('/') {
            format!("{}{}", prefix, path)
        } else {
            format!("{}/{}", prefix, path)
        };

        out.push_str(&content[last..app_start]);
        out.push_str(&format!(
            "app.{}({}{}{}",
            method, open_q as char, new_path, close_q as char
        ));
        last = path_end + 1;
        search_from = last;
    }

    if last == 0 {
        return content.to_string();
    }
    out.push_str(&content[last..]);
    out
}

#[cfg(test)]
fn replace_hmr_import(src: &str, replacement: &str) -> String {
    compiler::replace_hmr_import(src, replacement)
}

fn is_ignored_build_file(name_str: &str, path: &Path) -> bool {
    name_str.starts_with('.') || 
    name_str == "target" || 
    name_str == "build" || 
    name_str == "dist" ||
    name_str == "deps" ||
    name_str == "graphify-out" ||
    name_str == "example-er" ||
    name_str == "node_modules" || 
    name_str == "src" ||
    name_str == "libs" ||
    name_str == "external" ||
    name_str == "std" ||
    name_str == "Cargo.toml" ||
    name_str == "Cargo.lock" ||
    name_str == "cargo.log" ||
    name_str == "build.rs" ||
    name_str == "eronom" ||
    name_str == "hmr.js" ||
    name_str == "LICENSE" ||
    name_str == "README.md" ||
    path.extension().map_or(false, |ext| ext == "rs" || ext == "py" || ext == "log" || ext == "exe")
}

pub fn process_static_assets(
    root: &Path,
    current: &Path,
    build_root: &Path,
    skip_dir: Option<&Path>,
    manifest: &mut std::collections::HashMap<String, String>,
) -> anyhow::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if is_ignored_build_file(&name_str, &path) {
            continue;
        }
        if let Some(skip) = skip_dir {
            if path.canonicalize().ok().as_deref() == Some(skip) {
                continue;
            }
        }

        if path.is_dir() {
            process_static_assets(root, &path, build_root, skip_dir, manifest)?;
        } else {
            let rel_path = path.strip_prefix(root)?;
            let dest_path = build_root.join(rel_path);

            if let Some(parent) = dest_path.parent() {
                fs::create_dir_all(parent)?;
            }

            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            if ext == "css" {
                if let Ok(css_content) = fs::read_to_string(&path) {
                    let minified = compiler::minify_css(&css_content);
                    let hash = compiler::compute_asset_hash(minified.as_bytes());
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    let hashed_name = format!("{}-{}.css", stem, hash);
                    let assets_dir = build_root.join("assets");
                    fs::create_dir_all(&assets_dir)?;
                    fs::write(assets_dir.join(&hashed_name), &minified)?;
                    fs::write(&dest_path, &minified)?;

                    let rel_str = rel_path.to_string_lossy().replace('\\', "/");
                    let logical_path = if rel_str.starts_with('/') { rel_str } else { format!("/{}", rel_str) };
                    manifest.insert(logical_path, format!("/assets/{}", hashed_name));
                } else {
                    fs::copy(&path, &dest_path)?;
                }
            } else if ext == "js"
                && !rel_path.starts_with("server/")
                && rel_path != Path::new("modules/erm/runtime.js")
                && rel_path != Path::new("modules/erm/a11y.js")
                && rel_path != Path::new("modules/erm/indexeddb.js")
                && rel_path != Path::new("modules/erm/hmr.js")
            {
                if let Ok(js_content) = fs::read_to_string(&path) {
                    let minified = compiler::minify_js(&js_content);
                    let hash = compiler::compute_asset_hash(minified.as_bytes());
                    let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                    let hashed_name = format!("{}-{}.js", stem, hash);
                    let assets_dir = build_root.join("assets");
                    fs::create_dir_all(&assets_dir)?;
                    fs::write(assets_dir.join(&hashed_name), &minified)?;
                    fs::write(&dest_path, &minified)?;

                    let rel_str = rel_path.to_string_lossy().replace('\\', "/");
                    let logical_path = if rel_str.starts_with('/') { rel_str } else { format!("/{}", rel_str) };
                    manifest.insert(logical_path, format!("/assets/{}", hashed_name));
                } else {
                    fs::copy(&path, &dest_path)?;
                }
            } else if ext != "erm" && ext != "er" {
                fs::copy(&path, &dest_path)?;
            }
        }
    }
    Ok(())
}

pub fn build_dir_recursive(
    root: &Path,
    current: &Path,
    build_root: &Path,
    skip_dir: Option<&Path>,
    mode: BuildMode,
    runtime: BuildRuntime,
    routes: &mut Vec<PageRoute>,
    api_routes: &mut Vec<String>,
) -> anyhow::Result<()> {
    for entry in fs::read_dir(current)? {
        let entry = entry?;
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();

        if is_ignored_build_file(&name_str, &path) {
            continue;
        }
        if let Some(skip) = skip_dir {
            if path.canonicalize().ok().as_deref() == Some(skip) {
                continue;
            }
        }

        if path.is_dir() {
            build_dir_recursive(root, &path, build_root, skip_dir, mode, runtime, routes, api_routes)?;
        } else {
            let rel_path = path.strip_prefix(root)?;
            let dest_path = build_root.join(rel_path);

            if name_str.ends_with(".erm") {
                if mode == BuildMode::Ssr {
                    if runtime == BuildRuntime::Default {
                        if let Some(parent) = dest_path.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        fs::copy(&path, &dest_path)?;
                    }
                    if let Some(r) = get_page_route(&rel_path.to_string_lossy()) {
                        routes.push(r);
                    }
                } else {
                    if name_str == "layout.erm" || name_str == "loading.erm" {
                        continue;
                    }
                    // Skip components (starts with uppercase)
                    if name_str.chars().next().unwrap().is_ascii_uppercase() {
                        continue;
                    }
                    if let Some(parent) = dest_path.parent() {
                        fs::create_dir_all(parent)?;
                    }

                    let content = fs::read_to_string(&path)?;
                    let parent_dir = path.parent().unwrap().to_string_lossy();
                    match compiler::process_erm_component(path.to_str().unwrap_or(&parent_dir), &content, true, &std::collections::HashMap::new()) {
                        Ok(processed) => {
                            let mut html_dest = dest_path.clone();
                            if name_str == "page.erm" || name_str == "index.erm" {
                                html_dest.set_file_name("index.html");
                            } else {
                                html_dest.set_extension("html");
                            }
                            fs::write(html_dest, processed)?;
                            if let Some(r) = get_page_route(&rel_path.to_string_lossy()) {
                                routes.push(r);
                            }
                        }
                        Err(e) => {
                            eprintln!("Error compiling {}: {}", path.display(), e);
                        }
                    }
                }
            } else if name_str.ends_with(".er") {
                if let Some(parent) = dest_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                let rel_path_str = rel_path.to_string_lossy().replace('\\', "/");
                if rel_path_str.starts_with("server/api/") {
                    let content = fs::read_to_string(&path)?;
                    let parent = rel_path.parent().unwrap_or(Path::new(""));
                    let mut parent_str = parent.to_string_lossy().replace('\\', "/");
                    if parent_str.starts_with("server/") {
                        parent_str = parent_str["server/".len()..].to_string();
                    }
                    let prefix = if parent_str.is_empty() {
                        String::new()
                    } else {
                        format!("/{}", parent_str)
                    };
                    
                    let rewritten = rewrite_api_route_paths(&content, &prefix);
                    fs::write(&dest_path, rewritten)?;
                    api_routes.push(rel_path.to_string_lossy().into_owned());
                } else {
                    fs::copy(&path, &dest_path)?;
                }
            } else if !dest_path.exists() {
                if let Some(parent) = dest_path.parent() {
                    fs::create_dir_all(parent)?;
                }
                // Copy any other static assets not processed in pass 1
                fs::copy(&path, &dest_path)?;
            }
        }
    }
    Ok(())
}

fn stringify_manifest(manifest: &std::collections::HashMap<String, String>) -> String {
    let mut out = String::from("{\n");
    let mut entries: Vec<_> = manifest.iter().collect();
    entries.sort_by_key(|(k, _)| *k);
    for (i, (k, v)) in entries.iter().enumerate() {
        let mut escaped_k = String::new();
        let mut escaped_v = String::new();
        eronom_core::json::escape_json_string(&mut escaped_k, k);
        eronom_core::json::escape_json_string(&mut escaped_v, v);
        out.push_str(&format!("  {}: {}", escaped_k, escaped_v));
        if i + 1 < entries.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push('}');
    out
}

#[cfg(test)]
fn parse_manifest(manifest_str: &str) -> Option<std::collections::HashMap<String, String>> {
    let val = eronom_core::json::json_parse(manifest_str)?;
    if !val.is_object() {
        return None;
    }
    unsafe {
        if let eronom_core::gc::GcData::Struct(s) = &(*val.as_gc_ptr()).data {
            let mut map = std::collections::HashMap::new();
            for (key, &idx) in &s.descriptor.field_indices {
                let key_str = key.0.as_str()?;
                let field_val = s.fields[idx];
                let val_str = field_val.as_str()?;
                map.insert(key_str.to_string(), val_str.to_string());
            }
            return Some(map);
        }
    }
    None
}

fn bundle_erm_submodule(
    base_path: &Path,
    modules_erm: &Path,
    assets_dir: &Path,
    manifest: &mut std::collections::HashMap<String, String>,
    stem: &str,
    embedded_src: &str,
    hashed_runtime_name: &str,
) -> anyhow::Result<()> {
    let fname = format!("{}.js", stem);
    let disk_path = base_path.join("modules").join("erm").join(&fname);
    let src = if disk_path.exists() {
        fs::read_to_string(&disk_path).unwrap_or_default()
    } else {
        embedded_src.to_string()
    };
    let minified_local = compiler::minify_js(&src);
    fs::write(modules_erm.join(&fname), &minified_local)?;

    let hashed_src = src
        .replace("'./runtime.js'", &format!("'./{}'", hashed_runtime_name))
        .replace("\"./runtime.js\"", &format!("\"./{}\"", hashed_runtime_name));
    let minified_hashed = compiler::minify_js(&hashed_src);
    let hash = compiler::compute_asset_hash(minified_hashed.as_bytes());
    let hashed_name = format!("{}-{}.js", stem, hash);
    fs::write(assets_dir.join(&hashed_name), &minified_hashed)?;

    manifest.insert(format!("/modules/erm/{}", fname), format!("/assets/{}", hashed_name));
    Ok(())
}

pub fn build_project(dir: &str, mode: BuildMode) -> anyhow::Result<()> {
    build_project_with_options(dir, mode, BuildRuntime::Default, None)?;
    Ok(())
}

pub fn build_project_with_options(
    dir: &str,
    mode: BuildMode,
    runtime: BuildRuntime,
    output_dir: Option<&Path>,
) -> anyhow::Result<std::path::PathBuf> {
    let input_path = Path::new(dir);
    if !input_path.exists() {
        anyhow::bail!("Project directory not found: '{}'", dir);
    }
    if input_path.is_file() {
        anyhow::bail!("Cannot build project from single file '{}'. Use 'eronom build {} --target <target>' to compile a script.", dir, dir);
    }
    let build_dir = match output_dir {
        Some(custom) => custom.to_path_buf(),
        None => input_path.join("build"),
    };
    let base_path = fs::canonicalize(dir)?;
    if let Ok(canon_out) = build_dir.canonicalize() {
        if canon_out == base_path {
            anyhow::bail!("Output directory '{}' cannot be the same as the project directory.", build_dir.display());
        }
    }
    let runtime_label = if runtime == BuildRuntime::Jit { " (JIT)" } else { "" };
    match mode {
        BuildMode::Ssr => println!("Building project for SSR{} to {:?}", runtime_label, build_dir),
        BuildMode::Ssg => println!("Building project (SSG{}) to {:?}", runtime_label, build_dir),
        BuildMode::Ppr => println!("Building project for PPR (Partial Prerendering{}) to {:?}", runtime_label, build_dir),
    }
    
    if build_dir.exists() {
        fs::remove_dir_all(&build_dir)?;
    }
    fs::create_dir_all(&build_dir)?;

    let canon_build_dir = build_dir.canonicalize().ok();
    let skip_dir = canon_build_dir.as_deref();

    let assets_dir = build_dir.join("assets");
    fs::create_dir_all(&assets_dir)?;

    let mut manifest = std::collections::HashMap::new();

    // Bundle and minify runtime.js
    let runtime_src = if base_path.join("modules/erm/runtime.js").exists() {
        fs::read_to_string(base_path.join("modules/erm/runtime.js")).unwrap_or_default()
    } else {
        include_str!("../../libs/init/modules/erm/runtime.js").to_string()
    };
    // Strip HMR development dependency from production runtime
    let prod_runtime = compiler::strip_hmr_for_prod(&runtime_src);
    let minified_runtime = compiler::minify_js(&prod_runtime);
    let runtime_hash = compiler::compute_asset_hash(minified_runtime.as_bytes());
    let hashed_runtime_name = format!("runtime-{}.js", runtime_hash);
    fs::write(assets_dir.join(&hashed_runtime_name), &minified_runtime)?;

    let modules_erm = build_dir.join("modules").join("erm");
    fs::create_dir_all(&modules_erm)?;
    fs::write(modules_erm.join("runtime.js"), &minified_runtime)?;

    manifest.insert("/modules/erm/runtime.js".to_string(), format!("/assets/{}", hashed_runtime_name));

    // Bundle and minify modular ERM submodules (a11y.js, indexeddb.js), rewriting relative runtime imports
    bundle_erm_submodule(
        &base_path,
        &modules_erm,
        &assets_dir,
        &mut manifest,
        "a11y",
        include_str!("../../libs/init/modules/erm/a11y.js"),
        &hashed_runtime_name,
    )?;
    bundle_erm_submodule(
        &base_path,
        &modules_erm,
        &assets_dir,
        &mut manifest,
        "indexeddb",
        include_str!("../../libs/init/modules/erm/indexeddb.js"),
        &hashed_runtime_name,
    )?;

    // Pass 1: Process and bundle all static assets (CSS, JS, images)
    process_static_assets(&base_path, &base_path, &build_dir, skip_dir, &mut manifest)?;

    // Update in-memory manifest for component compilation
    *crate::compiler::ASSET_MANIFEST.lock().unwrap() = manifest.clone();

    // Write manifest.json
    let manifest_json = stringify_manifest(&manifest);
    fs::write(build_dir.join("manifest.json"), manifest_json)?;

    // Pass 2: Compile routes, templates, and API endpoints
    let mut routes = Vec::new();
    let mut api_routes = Vec::new();
    build_dir_recursive(&base_path, &base_path, &build_dir, skip_dir, mode, runtime, &mut routes, &mut api_routes)?;

    let port = get_port_from_config_file(dir).unwrap_or(3000);

    match (runtime, mode) {
        (BuildRuntime::Jit, BuildMode::Ssr) => {
            let lowered_pages = emit_ssr_aot_pages(&base_path, &build_dir, &routes)?;
            let mut public_static = Vec::new();
            collect_public_static_routes(&build_dir, &build_dir, &mut public_static)?;
            let jit_server_content =
                generate_server_er_aot_ssr(&lowered_pages, &api_routes, &public_static, port);
            fs::write(build_dir.join("server.er"), jit_server_content)?;
            write_jit_build_metadata(&build_dir, mode, "server.er", port)?;
        }
        (BuildRuntime::Jit, BuildMode::Ssg) => {
            let mut public_static = Vec::new();
            collect_public_static_routes(&build_dir, &build_dir, &mut public_static)?;
            let jit_server_content =
                generate_server_er_aot_ssg(&routes, &api_routes, &public_static, port);
            fs::write(build_dir.join("server.er"), jit_server_content)?;
            write_jit_build_metadata(&build_dir, mode, "server.er", port)?;
        }
        (BuildRuntime::Jit, BuildMode::Ppr) => {
            let ppr_pages = emit_ppr_aot_pages(&base_path, &build_dir, &routes)?;
            let mut public_static = Vec::new();
            collect_public_static_routes(&build_dir, &build_dir, &mut public_static)?;
            let jit_server_content =
                generate_server_er_aot_ppr(&ppr_pages, &api_routes, &public_static, port);
            fs::write(build_dir.join("server.er"), jit_server_content)?;
            write_jit_build_metadata(&build_dir, mode, "server.er", port)?;
        }
        (BuildRuntime::Default, BuildMode::Ssr) => {
            // Write server.er (for VM/runner) plus lowered _erm_pages + server.aot.er (for Cranelift AOT)
            let server_er_content = generate_server_er(&routes, &api_routes, port);
            let server_er_path = build_dir.join("server.er");
            fs::write(server_er_path, server_er_content)?;

            let aot_pages = emit_ssr_aot_pages(&base_path, &build_dir, &routes)?;
            let mut public_static = Vec::new();
            collect_public_static_routes(&build_dir, &build_dir, &mut public_static)?;
            let aot_server_content =
                generate_server_er_aot_ssr(&aot_pages, &api_routes, &public_static, port);
            fs::write(build_dir.join("server.aot.er"), aot_server_content)?;
        }
        (BuildRuntime::Default, BuildMode::Ssg) => {
            // Write generated server.er (for runner/start) and server.aot.er (for Cranelift AOT)
            let server_er_content = generate_server_er_ssg(&routes, &api_routes, port);
            let server_er_path = build_dir.join("server.er");
            fs::write(server_er_path, server_er_content)?;

            let mut public_static = Vec::new();
            collect_public_static_routes(&build_dir, &build_dir, &mut public_static)?;
            let aot_server_content = generate_server_er_aot_ssg(&routes, &api_routes, &public_static, port);
            fs::write(build_dir.join("server.aot.er"), aot_server_content)?;
        }
        (BuildRuntime::Default, BuildMode::Ppr) => {
            // Write server.er (for runner/start) plus static shells + hole builders in _erm_pages + streaming server.aot.er
            let server_er_content = generate_server_er_ssg(&routes, &api_routes, port);
            let server_er_path = build_dir.join("server.er");
            fs::write(server_er_path, server_er_content)?;

            let ppr_pages = emit_ppr_aot_pages(&base_path, &build_dir, &routes)?;
            let mut public_static = Vec::new();
            collect_public_static_routes(&build_dir, &build_dir, &mut public_static)?;
            let aot_server_content =
                generate_server_er_aot_ppr(&ppr_pages, &api_routes, &public_static, port);
            fs::write(build_dir.join("server.aot.er"), aot_server_content)?;
        }
    }

    precompress_build_tree(&build_dir)?;

    println!("✓ Successfully built project to \"{}\"", build_dir.display());

    Ok(build_dir)
}

fn emit_compressed_sidecars(path: &Path) -> anyhow::Result<()> {
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    let mime = crate::vm::er_http::utils::get_mime_type_for_extension(ext);
    if !eronom_net::http_encoding::is_compressible_mime(mime) {
        return Ok(());
    }

    let bytes = fs::read(path)?;
    if bytes.len() < 256 {
        return Ok(());
    }

    if let Some(br_bytes) =
        eronom_net::brotli::compress_if_smaller(&bytes, eronom_net::brotli::BROTLI_MAX_QUALITY)
    {
        let mut br_os = path.as_os_str().to_os_string();
        br_os.push(".br");
        fs::write(Path::new(&br_os), br_bytes)?;
    }

    if let Some(gz_bytes) = eronom_net::deflate::gzip_compress_if_smaller(
        &bytes,
        eronom_net::deflate::DEFLATE_MAX_LEVEL,
    ) {
        let mut gz_os = path.as_os_str().to_os_string();
        gz_os.push(".gz");
        fs::write(Path::new(&gz_os), gz_bytes)?;
    }

    if let Some(zst_bytes) =
        eronom_net::zstd::compress_if_smaller(&bytes, eronom_net::zstd::ZSTD_MAX_LEVEL)
    {
        let mut zst_os = path.as_os_str().to_os_string();
        zst_os.push(".zst");
        fs::write(Path::new(&zst_os), zst_bytes)?;
    }

    Ok(())
}

fn precompress_build_dir_recursive(build_root: &Path, curr: &Path) -> anyhow::Result<()> {
    for entry in fs::read_dir(curr)? {
        let entry = entry?;
        let path = entry.path();
        let rel = path.strip_prefix(build_root)?;
        let rel_str = rel.to_string_lossy().replace('\\', "/");

        if path.is_dir() {
            if rel_str == "_erm_pages" || rel_str == "server" {
                continue;
            }
            precompress_build_dir_recursive(build_root, &path)?;
            continue;
        }

        if rel_str == "manifest.json"
            || rel_str == JIT_BUILD_METADATA_FILE
            || rel_str == "app.eraot"
            || rel_str == "eronom.toml"
            || rel_str == "server.er"
            || rel_str == "server.aot.er"
            || rel_str.ends_with(".er")
            || rel_str.ends_with(".erm")
            || rel_str.ends_with(".br")
            || rel_str.ends_with(".gz")
            || rel_str.ends_with(".zst")
        {
            continue;
        }

        emit_compressed_sidecars(&path)?;
    }
    Ok(())
}

/// Generates high-ratio `.zst`, `.br`, and `.gz` sidecar files alongside built static assets and HTML pages.
pub fn precompress_build_tree(build_dir: &Path) -> anyhow::Result<()> {
    precompress_build_dir_recursive(build_dir, build_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_build_project_production_manifest_and_assets() {
        let temp_dir = std::env::temp_dir().join(format!("eronom_build_test_{}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(temp_dir.join("app/pages")).unwrap();

        // Write index.erm and styles.css
        let erm_content = r#"
        <script>
            let count = useState(0);
        </script>
        <h1>Hello Production</h1>
        "#;
        fs::write(temp_dir.join("app/pages/index.erm"), erm_content).unwrap();

        let css_content = r#"
        /* Header CSS */
        body {
            background-color: #000000;
            margin: 0;
        }
        "#;
        fs::write(temp_dir.join("styles.css"), css_content).unwrap();

        // Run build in SSG mode
        let build_res = build_project(temp_dir.to_str().unwrap(), BuildMode::Ssg);
        assert!(build_res.is_ok(), "build_project failed: {:?}", build_res.err());

        let build_dir = temp_dir.join("build");
        assert!(build_dir.exists());

        // Check manifest.json
        let manifest_path = build_dir.join("manifest.json");
        assert!(manifest_path.exists());
        let manifest_str = fs::read_to_string(&manifest_path).unwrap();
        let manifest = parse_manifest(&manifest_str).unwrap();

        assert!(manifest.contains_key("/modules/erm/runtime.js"));
        let runtime_hashed = manifest.get("/modules/erm/runtime.js").unwrap();
        assert!(runtime_hashed.starts_with("/assets/runtime-"));

        assert!(manifest.contains_key("/styles.css"));
        let styles_hashed = manifest.get("/styles.css").unwrap();
        assert!(styles_hashed.starts_with("/assets/styles-"));

        // Verify hashed assets exist on disk in build/assets/
        let runtime_file = build_dir.join(runtime_hashed.trim_start_matches('/'));
        assert!(runtime_file.exists());
        let runtime_data = fs::read_to_string(&runtime_file).unwrap();
        assert!(
            !runtime_data.contains("./hmr.js"),
            "Production runtime.js must strip ./hmr.js import"
        );
        assert!(
            runtime_data.contains("clearError")
                && runtime_data.contains("dispose")
                && runtime_data.contains("accept"),
            "Production runtime.js must provide no-op HMR stubs"
        );
        let runtime_br = build_dir.join(format!("{}.br", runtime_hashed.trim_start_matches('/')));
        let runtime_gz = build_dir.join(format!("{}.gz", runtime_hashed.trim_start_matches('/')));
        let runtime_zst = build_dir.join(format!("{}.zst", runtime_hashed.trim_start_matches('/')));
        assert!(runtime_br.exists(), "Expected Brotli sidecar for runtime asset");
        assert!(runtime_gz.exists(), "Expected gzip sidecar for runtime asset");
        assert!(runtime_zst.exists(), "Expected zstd sidecar for runtime asset");
        let runtime_gz_bytes = fs::read(&runtime_gz).unwrap();
        let runtime_gz_decoded = eronom_net::deflate::gzip_decompress(
            &runtime_gz_bytes,
            runtime_data.len() + 64,
        )
        .expect("gzip sidecar must roundtrip cleanly");
        assert_eq!(runtime_gz_decoded, runtime_data.as_bytes());
        let runtime_zst_bytes = fs::read(&runtime_zst).unwrap();
        let runtime_zst_decoded = eronom_net::zstd::decompress(
            &runtime_zst_bytes,
            runtime_data.len() + 64,
        )
        .expect("zstd sidecar must roundtrip cleanly");
        assert_eq!(runtime_zst_decoded, runtime_data.as_bytes());
        assert!(fs::metadata(&runtime_br).unwrap().len() < fs::metadata(&runtime_gz).unwrap().len());
        assert!(fs::metadata(&runtime_zst).unwrap().len() < runtime_data.len() as u64);
        assert!(
            !manifest
                .keys()
                .any(|k| k.ends_with(".br") || k.ends_with(".gz") || k.ends_with(".zst"))
        );

        let mut static_routes = Vec::new();
        collect_public_static_routes(&build_dir, &build_dir, &mut static_routes).unwrap();
        assert!(
            !static_routes
                .iter()
                .any(|r| r.ends_with(".br") || r.ends_with(".gz") || r.ends_with(".zst"))
        );

        let styles_file = build_dir.join(styles_hashed.trim_start_matches('/'));
        assert!(styles_file.exists());
        let styles_data = fs::read_to_string(&styles_file).unwrap();
        assert!(!styles_data.contains("/* Header CSS */"), "CSS comments should be minified");
        assert!(styles_data.contains("background-color:#000000"));

        // Verify server entrypoint script was generated
        let server_er_file = build_dir.join("server.er");
        assert!(server_er_file.exists());
        let server_er_src = fs::read_to_string(&server_er_file).unwrap();
        assert!(server_er_src.contains("std/http"));

        // Clean up
        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_rewrite_api_route_paths_and_hmr_strip() {
        let src = r#"
app.get("/", handler);
app . post ( '/users' , create );
myapp.get("/", untouched);
"#;
        let rewritten = rewrite_api_route_paths(src, "/api");
        assert!(rewritten.contains("app.get(\"/api\", handler);"));
        assert!(rewritten.contains("app.post('/api/users' , create );"));
        assert!(rewritten.contains("myapp.get(\"/\", untouched);"));

        let runtime = "import { createHotContext, showError } from './hmr.js';\nexport const x = 1;";
        let stripped = replace_hmr_import(runtime, "const h = 0;");
        assert_eq!(stripped, "const h = 0;\nexport const x = 1;");

        let runtime3 = "import { createHotContext, showError, clearError } from './hmr.js';\nexport const y = 2;";
        let stripped3 = replace_hmr_import(runtime3, "const h = 0;");
        assert_eq!(stripped3, "const h = 0;\nexport const y = 2;");
    }

    #[test]
    fn test_build_project_bundles_a11y_and_elides_static_js() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_a11y_build_{}", unique));
        fs::create_dir_all(temp_dir.join("app/pages")).unwrap();

        let static_page = r#"
        <script>
            import Card from '@eds/Card.erm';
            import Text from '@eds/Text.erm';
        </script>
        <Card class="hero-card">
            <Text>Static Landing Page</Text>
        </Card>
        "#;
        fs::write(temp_dir.join("app/pages/index.erm"), static_page).unwrap();

        let dialog_page = r#"
        <Dialog triggerLabel="Open Modal" title="Modal Title">
            <p>Modal content</p>
        </Dialog>
        "#;
        fs::write(temp_dir.join("app/pages/modal.erm"), dialog_page).unwrap();

        let build_res = build_project(temp_dir.to_str().unwrap(), BuildMode::Ssg);
        assert!(build_res.is_ok(), "build_project failed: {:?}", build_res.err());

        let build_dir = temp_dir.join("build");
        let manifest_str = fs::read_to_string(build_dir.join("manifest.json")).unwrap();
        let manifest = parse_manifest(&manifest_str).unwrap();

        let runtime_hashed = manifest
            .get("/modules/erm/runtime.js")
            .expect("Missing /modules/erm/runtime.js in manifest");
        let a11y_hashed = manifest
            .get("/modules/erm/a11y.js")
            .expect("Missing /modules/erm/a11y.js in manifest");
        assert!(a11y_hashed.starts_with("/assets/a11y-"));

        let a11y_asset_path = build_dir.join(a11y_hashed.trim_start_matches('/'));
        assert!(a11y_asset_path.exists(), "Hashed a11y asset missing on disk");
        let a11y_code = fs::read_to_string(&a11y_asset_path).unwrap();
        let runtime_file_name = runtime_hashed.trim_start_matches("/assets/");
        assert!(
            a11y_code.contains(runtime_file_name),
            "Bundled a11y asset should import hashed runtime '{}':\n{}",
            runtime_file_name,
            &a11y_code[..a11y_code.len().min(300)]
        );
        assert!(build_dir.join("modules/erm/a11y.js").exists());

        // Static page emits zero <script> tags (neither runtime.js nor a11y.js)
        let static_html = fs::read_to_string(build_dir.join("app/pages/index.html")).unwrap();
        assert!(
            !static_html.contains("<script"),
            "Static SSG page must emit zero JS:\n{}",
            static_html
        );
        assert!(static_html.contains("Static Landing Page"));

        // Interactive widget page references hashed runtime and a11y assets
        let modal_html = fs::read_to_string(build_dir.join("app/pages/modal.html")).unwrap();
        assert!(modal_html.contains(runtime_hashed), "Expected hashed runtime in modal.html");
        assert!(modal_html.contains(a11y_hashed), "Expected hashed a11y module in modal.html");
        assert!(modal_html.contains("role=\"dialog\""));

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_generate_server_er_aot_ssg_and_copy_external_bundle() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_aot_ssg_build_{}", unique));
        fs::create_dir_all(temp_dir.join("app/pages")).unwrap();
        fs::create_dir_all(temp_dir.join("server/api")).unwrap();

        fs::write(
            temp_dir.join("app/pages/index.erm"),
            "<h1>Static Home</h1>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true }) })\n",
        )
        .unwrap();
        fs::write(temp_dir.join("styles.css"), "body { color: #111; }").unwrap();

        build_project(temp_dir.to_str().unwrap(), BuildMode::Ssg).unwrap();
        let build_dir = temp_dir.join("build");
        let aot_server = fs::read_to_string(build_dir.join("server.aot.er")).unwrap();
        assert!(aot_server.contains("app.static(\"/assets\", \"assets\")"));
        assert!(aot_server.contains("app.static(\"/modules\", \"modules\")"));
        assert!(aot_server.contains("c.file(\"app/pages/index.html\")"));
        assert!(aot_server.contains("c.file(\"styles.css\")"));
        assert!(!aot_server.contains("render("), "AOT SSG script must not rely on runtime render()");

        let dist_dir = temp_dir.join("dist");
        copy_external_bundle_assets(&build_dir, &dist_dir).unwrap();
        assert!(dist_dir.join("manifest.json").is_file());
        assert!(dist_dir.join("app/pages/index.html").is_file());
        assert!(dist_dir.join("modules/erm/runtime.js").is_file());
        assert!(!dist_dir.join("server.er").exists());
        assert!(!dist_dir.join("server.aot.er").exists());
        assert!(!dist_dir.join("server").exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_generate_server_er_aot_ssr_and_external_bundle() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_aot_ssr_build_{}", unique));
        fs::create_dir_all(temp_dir.join("app/pages/user")).unwrap();
        fs::create_dir_all(temp_dir.join("server/api")).unwrap();

        fs::write(
            temp_dir.join("app/pages/index.erm"),
            "<script server>\nlet title = \"Dynamic SSR\";\n</script>\n<h1>{title}</h1>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("app/pages/user/[id].erm"),
            "<script server>\nlet uid = c.req.params.id;\n</script>\n<p>User: {uid}</p>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true }) })\n",
        )
        .unwrap();
        fs::write(temp_dir.join("styles.css"), "body { color: #222; }").unwrap();

        build_project(temp_dir.to_str().unwrap(), BuildMode::Ssr).unwrap();
        let build_dir = temp_dir.join("build");
        assert!(build_dir.join("_erm_pages/_helpers.er").is_file());
        let aot_server = fs::read_to_string(build_dir.join("server.aot.er")).unwrap();
        assert!(aot_server.contains("./_erm_pages/"));
        assert!(aot_server.contains("c.html("));
        assert!(aot_server.contains("app.get(\"/user/:id\""));
        assert!(aot_server.contains("c.file(\"styles.css\")"));

        let dist_dir = temp_dir.join("dist");
        copy_external_bundle_assets(&build_dir, &dist_dir).unwrap();
        assert!(dist_dir.join("manifest.json").is_file());
        assert!(!dist_dir.join("_erm_pages").exists());
        assert!(!dist_dir.join("server.er").exists());
        assert!(!dist_dir.join("server.aot.er").exists());
        assert!(!dist_dir.join("app/pages/index.erm").exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_generate_server_er_aot_ppr_and_external_bundle() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_aot_ppr_build_{}", unique));
        fs::create_dir_all(temp_dir.join("app/pages")).unwrap();
        fs::create_dir_all(temp_dir.join("server/api")).unwrap();

        fs::write(
            temp_dir.join("app/pages/index.erm"),
            "<script server>\nlet deal = c.req.query.deal || \"Special\";\n</script>\n<h1>PPR Storefront</h1>\n<Loading fallback={<div class=\"skeleton\">Loading deal...</div>}>\n  <div class=\"deal-card\"><h3>{deal}</h3></div>\n</Loading>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("app/pages/about.erm"),
            "<h1>About</h1>\n<Loading fallback={<span>Wait...</span>}><p>Static Evaluated Body</p></Loading>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true }) })\n",
        )
        .unwrap();

        build_project(temp_dir.to_str().unwrap(), BuildMode::Ppr).unwrap();
        let build_dir = temp_dir.join("build");
        let shell_index = fs::read_to_string(build_dir.join("app/pages/index.html")).unwrap();
        assert!(shell_index.contains("PPR Storefront"));
        assert!(shell_index.contains("data-erm-hole=\"0\""));
        assert!(shell_index.contains("Loading deal..."));

        let shell_about = fs::read_to_string(build_dir.join("app/pages/about.html")).unwrap();
        assert!(shell_about.contains("Static Evaluated Body"));
        assert!(!shell_about.contains("data-erm-hole"));
        assert!(!shell_about.contains("Wait..."));

        let aot_server = fs::read_to_string(build_dir.join("server.aot.er")).unwrap();
        assert!(aot_server.contains("__erm_ppr_chunk"));
        assert!(aot_server.contains("c.streamStart(200, \"text/html; charset=utf-8\")"));
        assert!(aot_server.contains("c.streamShell(\"app/pages/index.html\")"));
        assert!(aot_server.contains("c.file(\"app/pages/about.html\")"));

        let dist_dir = temp_dir.join("dist");
        copy_external_bundle_assets(&build_dir, &dist_dir).unwrap();
        assert!(dist_dir.join("app/pages/index.html").is_file());
        assert!(dist_dir.join("app/pages/about.html").is_file());
        assert!(!dist_dir.join("_erm_pages").exists());
        assert!(!dist_dir.join("server.aot.er").exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_jit_build_ssg_ssr_ppr_layouts_omit_binaries_and_aot_payloads() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_jit_layouts_{}", unique));
        fs::create_dir_all(temp_dir.join("app/pages/user")).unwrap();
        fs::create_dir_all(temp_dir.join("server/api")).unwrap();

        fs::write(
            temp_dir.join("app/pages/index.erm"),
            "<script server>\nlet deal = c.req.query.deal || \"Special\";\n</script>\n<h1>Home</h1>\n<Loading fallback={<div class=\"sk\">Loading</div>}>\n  <div>{deal}</div>\n</Loading>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("app/pages/user/[id].erm"),
            "<script server>\nlet uid = c.req.params.id;\n</script>\n<p>User: {uid}</p>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true }) })\n",
        )
        .unwrap();
        fs::write(temp_dir.join("styles.css"), "body { color: #333; }").unwrap();

        // 1. SSG --jit into custom output dir inside project
        let out_ssg = temp_dir.join("out_ssg");
        build_project_with_options(
            temp_dir.to_str().unwrap(),
            BuildMode::Ssg,
            BuildRuntime::Jit,
            Some(&out_ssg),
        )
        .unwrap();
        let meta_ssg = read_jit_build_metadata(&out_ssg).expect("missing .eronom-build.json for ssg");
        assert_eq!(meta_ssg.runtime, "jit");
        assert_eq!(meta_ssg.mode, "ssg");
        assert_eq!(meta_ssg.entry, "server.er");
        assert!(out_ssg.join("app/pages/index.html").is_file());
        assert!(!out_ssg.join("server.aot.er").exists());
        assert!(!out_ssg.join("app.eraot").exists());
        assert!(!out_ssg.join("_erm_pages").exists());

        // 2. SSR --jit into custom output dir
        let out_ssr = temp_dir.join("out_ssr");
        build_project_with_options(
            temp_dir.to_str().unwrap(),
            BuildMode::Ssr,
            BuildRuntime::Jit,
            Some(&out_ssr),
        )
        .unwrap();
        let meta_ssr = read_jit_build_metadata(&out_ssr).expect("missing .eronom-build.json for ssr");
        assert_eq!(meta_ssr.mode, "ssr");
        assert!(out_ssr.join("_erm_pages/_helpers.er").is_file());
        assert!(out_ssr.join("server.er").is_file());
        assert!(!out_ssr.join("server.aot.er").exists());
        assert!(!out_ssr.join("app/pages/index.erm").exists(), "JIT SSR must not ship raw .erm files");
        assert!(!out_ssr.join("app/pages/user/[id].erm").exists());

        // 3. PPR --jit into default build/
        let out_ppr = build_project_with_options(
            temp_dir.to_str().unwrap(),
            BuildMode::Ppr,
            BuildRuntime::Jit,
            None,
        )
        .unwrap();
        let meta_ppr = read_jit_build_metadata(&out_ppr).expect("missing .eronom-build.json for ppr");
        assert_eq!(meta_ppr.mode, "ppr");
        let srv_ppr = fs::read_to_string(out_ppr.join("server.er")).unwrap();
        assert!(srv_ppr.contains("c.streamStart"));
        assert!(srv_ppr.contains("c.streamShell"));
        assert!(!out_ppr.join("server.aot.er").exists());
        assert!(!out_ppr.join("app.eraot").exists());

        let _ = fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_build_project_bundles_indexeddb_and_precompresses_sidecars() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_idb_build_{}", unique));
        fs::create_dir_all(temp_dir.join("app/pages")).unwrap();

        fs::write(
            temp_dir.join("app/pages/index.erm"),
            "<h1>Static Home</h1>\n",
        )
        .unwrap();
        fs::write(
            temp_dir.join("app/pages/notes.erm"),
            "<script>\nconst notes = useIndexedDB(\"app\", \"notes\", \"list\", [\"hello\"]);\nasync function addNote() { const db = await openDB(\"app\", 1, {}); await db.put(\"notes\", [\"hello\"], \"list\"); }\n</script>\n<p>{notes}</p>\n<button onClick={addNote}>Save</button>\n",
        )
        .unwrap();

        build_project(temp_dir.to_str().unwrap(), BuildMode::Ssg).unwrap();
        let build_dir = temp_dir.join("build");
        let manifest_str = fs::read_to_string(build_dir.join("manifest.json")).unwrap();
        let manifest = parse_manifest(&manifest_str).unwrap();

        let runtime_hashed = manifest
            .get("/modules/erm/runtime.js")
            .expect("Missing /modules/erm/runtime.js in manifest");
        let idb_hashed = manifest
            .get("/modules/erm/indexeddb.js")
            .expect("Missing /modules/erm/indexeddb.js in manifest");
        assert!(idb_hashed.starts_with("/assets/indexeddb-"));

        let idb_asset_path = build_dir.join(idb_hashed.trim_start_matches('/'));
        assert!(idb_asset_path.is_file(), "Hashed indexeddb asset missing");
        let idb_code = fs::read_to_string(&idb_asset_path).unwrap();
        let runtime_fname = runtime_hashed.trim_start_matches("/assets/");
        assert!(idb_code.contains(runtime_fname), "Hashed indexeddb asset should import hashed runtime");
        assert!(build_dir.join("modules/erm/indexeddb.js").is_file());

        // Verify .br, .gz, .zst precompressed sidecars exist and roundtrip cleanly
        let br_path = build_dir.join(format!("{}.br", idb_hashed.trim_start_matches('/')));
        let gz_path = build_dir.join(format!("{}.gz", idb_hashed.trim_start_matches('/')));
        let zst_path = build_dir.join(format!("{}.zst", idb_hashed.trim_start_matches('/')));
        assert!(br_path.is_file() && gz_path.is_file() && zst_path.is_file());
        let gz_decoded = eronom_net::deflate::gzip_decompress(&fs::read(&gz_path).unwrap(), 8 * 1024 * 1024).unwrap();
        assert_eq!(gz_decoded, idb_code.as_bytes());
        let zst_decoded = eronom_net::zstd::decompress(&fs::read(&zst_path).unwrap(), 8 * 1024 * 1024).unwrap();
        assert_eq!(zst_decoded, idb_code.as_bytes());

        // Static page emits zero scripts; IndexedDB page references hashed indexeddb asset
        let static_html = fs::read_to_string(build_dir.join("app/pages/index.html")).unwrap();
        assert!(!static_html.contains("<script"));
        let notes_html = fs::read_to_string(build_dir.join("app/pages/notes.html")).unwrap();
        assert!(notes_html.contains(idb_hashed), "Expected hashed indexeddb module in notes.html");

        let _ = fs::remove_dir_all(&temp_dir);
    }
}
