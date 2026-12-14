use std::path::{Path, PathBuf};
use std::collections::{HashSet, HashMap};
use super::Parser;
use crate::frontend::ast::Stmt;

pub fn parse_and_resolve_imports(path: &Path) -> Result<Vec<Stmt>, String> {
    let mut visited = HashSet::new();
    let mut visited_embedded = HashSet::new();
    let mut visited_exports = HashMap::new();
    resolve_imports_recursive(path, &mut visited, &mut visited_embedded, &mut visited_exports)
}

pub fn get_imported_file_paths(path: &Path) -> Result<HashSet<PathBuf>, String> {
    let mut visited = HashSet::new();
    let mut visited_embedded = HashSet::new();
    let mut visited_exports = HashMap::new();
    let _ = resolve_imports_recursive(path, &mut visited, &mut visited_embedded, &mut visited_exports)?;
    Ok(visited)
}

const ERM_INDEXEDDB_EXPORTS: &[&str] = &[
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

pub fn is_erm_client_module(import_path: &str) -> bool {
    matches!(
        import_path.replace('\\', "/").as_str(),
        "erm/indexeddb" | "/modules/erm/indexeddb.js"
    )
}

fn erm_client_module_exports(import_path: &str) -> Option<&'static [&'static str]> {
    match import_path.replace('\\', "/").as_str() {
        "erm/indexeddb" | "/modules/erm/indexeddb.js" => Some(ERM_INDEXEDDB_EXPORTS),
        _ => None,
    }
}

fn embedded_std_module(import_path: &str) -> Option<(&'static str, &'static str)> {
    let normalized = import_path.replace('\\', "/");
    let stripped = normalized.strip_prefix("std/")?;
    let name = stripped.strip_suffix(".er").unwrap_or(stripped);
    match name {
        "clock" => Some(("std/clock.er", include_str!("../../../../std/clock.er"))),
        "compress" => Some(("std/compress.er", include_str!("../../../../std/compress.er"))),
        "crypto" => Some(("std/crypto.er", include_str!("../../../../std/crypto.er"))),
        "env" => Some(("std/env.er", include_str!("../../../../std/env.er"))),
        "fs" => Some(("std/fs.er", include_str!("../../../../std/fs.er"))),
        "http" => Some(("std/http.er", include_str!("../../../../std/http.er"))),
        "io" => Some(("std/io.er", include_str!("../../../../std/io.er"))),
        "json" => Some(("std/json.er", include_str!("../../../../std/json.er"))),
        "mem" => Some(("std/mem.er", include_str!("../../../../std/mem.er"))),
        "path" => Some(("std/path.er", include_str!("../../../../std/path.er"))),
        "process" => Some(("std/process.er", include_str!("../../../../std/process.er"))),
        "schedule" => Some(("std/schedule.er", include_str!("../../../../std/schedule.er"))),
        "task" => Some(("std/task.er", include_str!("../../../../std/task.er"))),
        "test" => Some(("std/test.er", include_str!("../../../../std/test.er"))),
        _ => None,
    }
}

fn get_exported_names(stmts: &[Stmt]) -> HashSet<String> {
    let mut names = HashSet::new();
    for stmt in stmts {
        if let Stmt::Export(inner) = stmt {
            match &**inner {
                Stmt::VarDecl(name, _, _, _, _) => {
                    names.insert(name.clone());
                }
                Stmt::Struct(name, _, _, _, _) => {
                    names.insert(name.clone());
                }
                Stmt::Interface(name, _, _, _) => {
                    names.insert(name.clone());
                }
                _ => {}
            }
        }
    }
    names
}

fn find_std_dir(start_dir: &Path) -> Option<PathBuf> {
    // 1. Search upwards from the compiling file's directory
    let mut current = Some(start_dir);
    while let Some(dir) = current {
        let std_dir = dir.join("std");
        if std_dir.is_dir() {
            return Some(std_dir);
        }
        current = dir.parent();
    }

    // 2. Search upwards from current working directory
    if let Ok(cwd) = std::env::current_dir() {
        let mut current = Some(cwd.as_path());
        while let Some(dir) = current {
            let std_dir = dir.join("std");
            if std_dir.is_dir() {
                return Some(std_dir);
            }
            current = dir.parent();
        }
    }

    // 3. Search relative to executable
    if let Ok(exe_path) = std::env::current_exe() {
        if let Some(exe_dir) = exe_path.parent() {
            let mut current = Some(exe_dir);
            while let Some(dir) = current {
                let std_dir = dir.join("std");
                if std_dir.is_dir() {
                    return Some(std_dir);
                }
                current = dir.parent();
            }
        }
    }

    None
}

fn resolve_imports_recursive(
    path: &Path,
    visited: &mut HashSet<PathBuf>,
    visited_embedded: &mut HashSet<&'static str>,
    visited_exports: &mut HashMap<PathBuf, HashSet<String>>,
) -> Result<Vec<Stmt>, String> {
    let (canonical, content) = if path.exists() {
        let canonical = path.canonicalize()
            .map_err(|e| format!("Failed to canonicalize path {:?}: {}", path, e))?;
        let content = std::fs::read_to_string(&canonical)
            .map_err(|e| format!("Failed to read file {:?}: {}", canonical, e))?;
        (canonical, content)
    } else {
        return Err(format!("File not found on disk: {:?}", path));
    };

    if visited.contains(&canonical) {
        return Ok(Vec::new());
    }
    visited.insert(canonical.clone());

    let parent_dir = canonical.parent().map(|p| p.to_path_buf());
    parse_and_resolve_module_content(
        canonical.clone(),
        &canonical.to_string_lossy(),
        parent_dir.as_deref(),
        &content,
        visited,
        visited_embedded,
        visited_exports,
    )
}

fn resolve_embedded_std_recursive(
    virtual_key: &'static str,
    content: &'static str,
    visited: &mut HashSet<PathBuf>,
    visited_embedded: &mut HashSet<&'static str>,
    visited_exports: &mut HashMap<PathBuf, HashSet<String>>,
) -> Result<Vec<Stmt>, String> {
    if visited_embedded.contains(virtual_key) {
        return Ok(Vec::new());
    }
    visited_embedded.insert(virtual_key);

    parse_and_resolve_module_content(
        PathBuf::from(virtual_key),
        virtual_key,
        None,
        content,
        visited,
        visited_embedded,
        visited_exports,
    )
}

fn parse_and_resolve_module_content(
    export_key: PathBuf,
    display_path: &str,
    parent_dir: Option<&Path>,
    content: &str,
    visited: &mut HashSet<PathBuf>,
    visited_embedded: &mut HashSet<&'static str>,
    visited_exports: &mut HashMap<PathBuf, HashSet<String>>,
) -> Result<Vec<Stmt>, String> {
    let tokens = crate::frontend::lexer::lex(content);
    let mut parser = Parser::new(tokens).with_file_path(display_path.to_string());
    let stmts = parser.parse()?;

    let direct_exports = get_exported_names(&stmts);
    visited_exports.insert(export_key, direct_exports);

    let mut resolved_stmts = Vec::new();
    let search_base = parent_dir.unwrap_or_else(|| Path::new(""));

    for stmt in stmts {
        match stmt {
            Stmt::Import(names, import_path) => {
                if let Some(allowed_exports) = erm_client_module_exports(&import_path) {
                    for name in &names {
                        if !allowed_exports.contains(&name.as_str()) {
                            return Err(format!(
                                "Name '{}' is not exported by client module '{}'",
                                name, import_path
                            ));
                        }
                    }
                    resolved_stmts.push(Stmt::Import(names, import_path));
                    continue;
                }
                let is_std_import = import_path.starts_with("std/") || import_path == "std" || import_path.starts_with("std\\");
                let mut resolved_path = if is_std_import {
                    if let Some(std_root) = find_std_dir(search_base) {
                        let std_parent = std_root.parent().unwrap_or(&std_root);
                        std_parent.join(&import_path)
                    } else {
                        search_base.join(&import_path)
                    }
                } else {
                    search_base.join(&import_path)
                };

                if !resolved_path.exists() && import_path.ends_with(".js") {
                    let er_path = resolved_path.with_extension("er");
                    if er_path.exists() {
                        resolved_path = er_path;
                    }
                }

                if !resolved_path.exists() {
                    let er_path = resolved_path.with_extension("er");
                    if er_path.exists() {
                        resolved_path = er_path;
                    }
                }

                if !resolved_path.exists() {
                    if is_std_import {
                        if let Some((virtual_key, embedded_src)) = embedded_std_module(&import_path) {
                            let sub_stmts = resolve_embedded_std_recursive(
                                virtual_key,
                                embedded_src,
                                visited,
                                visited_embedded,
                                visited_exports,
                            )?;
                            let exports = visited_exports.get(Path::new(virtual_key)).cloned().unwrap_or_default();
                            for name in &names {
                                if !exports.contains(name) {
                                    return Err(format!(
                                        "Name '{}' is not exported by {:?}",
                                        name, virtual_key
                                    ));
                                }
                            }
                            resolved_stmts.extend(sub_stmts);
                            continue;
                        }
                    }
                    return Err(format!(
                        "Imported file not found: {:?} (specified as {})",
                        resolved_path, import_path
                    ));
                }

                let final_path = resolved_path.canonicalize()
                    .map_err(|e| format!("Failed to canonicalize path {:?}: {}", resolved_path, e))?;

                let sub_stmts = resolve_imports_recursive(
                    &final_path,
                    visited,
                    visited_embedded,
                    visited_exports,
                )?;

                let exports = visited_exports.get(&final_path).cloned().unwrap_or_default();
                for name in &names {
                    if !exports.contains(name) {
                        return Err(format!(
                            "Name '{}' is not exported by {:?}",
                            name, final_path
                        ));
                    }
                }

                resolved_stmts.extend(sub_stmts);
            }
            Stmt::Export(inner) => {
                resolved_stmts.push(Stmt::Export(inner));
            }
            _ => {
                resolved_stmts.push(stmt);
            }
        }
    }

    Ok(resolved_stmts)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_embedded_std_fallback_without_disk_std() {
        let mut visited = HashSet::new();
        let mut visited_embedded = HashSet::new();
        let mut visited_exports = HashMap::new();

        let (http_key, http_src) = embedded_std_module("std/http").unwrap();
        let http_stmts = resolve_embedded_std_recursive(
            http_key,
            http_src,
            &mut visited,
            &mut visited_embedded,
            &mut visited_exports,
        )
        .expect("embedded std/http should parse cleanly");
        assert!(!http_stmts.is_empty());
        assert!(visited_exports.get(Path::new(http_key)).map_or(false, |e| e.contains("router")));

        let (proc_key, proc_src) = embedded_std_module("std/process.er").unwrap();
        let proc_stmts = resolve_embedded_std_recursive(
            proc_key,
            proc_src,
            &mut visited,
            &mut visited_embedded,
            &mut visited_exports,
        )
        .expect("embedded std/process should resolve transitive imports cleanly");
        assert!(!proc_stmts.is_empty());

        let (comp_key, comp_src) = embedded_std_module("std/compress").unwrap();
        let comp_stmts = resolve_embedded_std_recursive(
            comp_key,
            comp_src,
            &mut visited,
            &mut visited_embedded,
            &mut visited_exports,
        )
        .expect("embedded std/compress should parse cleanly");
        assert!(!comp_stmts.is_empty());
        assert!(visited_exports.get(Path::new(comp_key)).map_or(false, |e| e.contains("gzip")));
    }

    #[test]
    fn test_virtual_erm_indexeddb_client_module_resolution() {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("eronom_idb_res_{}", unique));
        std::fs::create_dir_all(&tmp).unwrap();

        let valid_file = tmp.join("valid.er");
        std::fs::write(
            &valid_file,
            "import { openDB, keyRange, useIndexedDB } from \"erm/indexeddb\"\nlet x = openDB(\"app\", 1, {})\n",
        )
        .unwrap();
        let stmts = parse_and_resolve_imports(&valid_file).expect("valid client import should resolve");
        assert!(matches!(&stmts[0], Stmt::Import(names, p) if names.len() == 3 && p == "erm/indexeddb"));

        let invalid_file = tmp.join("invalid.er");
        std::fs::write(
            &invalid_file,
            "import { nonexistentExport } from \"erm/indexeddb\"\n",
        )
        .unwrap();
        let err = parse_and_resolve_imports(&invalid_file).expect_err("unknown export must fail");
        assert!(err.contains("nonexistentExport"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
