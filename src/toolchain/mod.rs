use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct ToolchainInfo {
    pub name: String,
    pub path: Option<PathBuf>,
    pub installed: bool,
    pub version: Option<String>,
}

fn is_toolchain_dir_named(path: &Path, name: &str) -> bool {
    path.file_name().and_then(|n| n.to_str()) == Some(name)
}

fn find_exe_relative_toolchain(exe: &Path, bin_name: &str, release_only: bool) -> Option<PathBuf> {
    let dir = exe.parent()?;
    if is_toolchain_dir_named(dir, "debug") {
        if release_only {
            let rel = dir.parent()?.join("release").join(bin_name);
            if rel.is_file() {
                return Some(rel);
            }
        } else {
            let dbg = dir.join(bin_name);
            if dbg.is_file() {
                return Some(dbg);
            }
        }
    } else if is_toolchain_dir_named(dir, "deps")
        && dir.parent().is_some_and(|p| is_toolchain_dir_named(p, "debug"))
    {
        let debug_parent = dir.parent()?;
        if release_only {
            let rel = debug_parent.parent()?.join("release").join(bin_name);
            if rel.is_file() {
                return Some(rel);
            }
        } else {
            let dbg = debug_parent.join(bin_name);
            if dbg.is_file() {
                return Some(dbg);
            }
        }
    } else if release_only {
        let candidate = dir.join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn find_in_target_ancestors(start: &Path, profile: &str, bin_name: &str) -> Option<PathBuf> {
    let mut curr = Some(start);
    while let Some(parent) = curr {
        let candidate = parent.join("target").join(profile).join(bin_name);
        if candidate.is_file() {
            return Some(candidate);
        }
        curr = parent.parent();
    }
    None
}

fn find_toolchain_in_context(
    name: &str,
    home_dir: Option<&Path>,
    current_exe: Option<&Path>,
    path_var: Option<&std::ffi::OsStr>,
    current_dir: Option<&Path>,
) -> Option<PathBuf> {
    let bin_name = if cfg!(windows) {
        format!("eronom-{}.exe", name)
    } else {
        format!("eronom-{}", name)
    };

    // 1. Check ~/.eronom/toolchains/bin/
    if let Some(home) = home_dir {
        let p = home.join(".eronom").join("toolchains").join("bin").join(&bin_name);
        if p.is_file() {
            return Some(p);
        }
    }

    let canonical_exe = current_exe.and_then(|exe| exe.canonicalize().ok());

    // 2. Check release/installed sibling next to current executable
    if let Some(ref canonical) = canonical_exe {
        if let Some(found) = find_exe_relative_toolchain(canonical, &bin_name, true) {
            return Some(found);
        }
    }
    if let Some(exe) = current_exe {
        if let Some(found) = find_exe_relative_toolchain(exe, &bin_name, true) {
            return Some(found);
        }
    }

    // 3. Check system PATH
    if let Some(pv) = path_var {
        for dir in std::env::split_paths(pv) {
            let candidate = dir.join(&bin_name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }

    // 4. Check release workspace target directories before debug fallback
    let release_target_dirs = [
        "target/release",
        "../target/release",
        "target/x86_64-unknown-linux-gnu/release",
        "target/x86_64-pc-windows-msvc/release",
    ];
    for td in &release_target_dirs {
        let p = match current_dir {
            Some(cwd) => cwd.join(td).join(&bin_name),
            None => PathBuf::from(td).join(&bin_name),
        };
        if p.is_file() {
            return Some(p);
        }
    }

    // 5. Walk ancestors of CWD and current_exe for target/release/<bin_name>
    if let Some(cwd) = current_dir {
        if let Some(found) = find_in_target_ancestors(cwd, "release", &bin_name) {
            return Some(found);
        }
    }
    if let Some(exe) = canonical_exe.as_deref().or(current_exe) {
        if let Some(parent) = exe.parent() {
            if let Some(found) = find_in_target_ancestors(parent, "release", &bin_name) {
                return Some(found);
            }
        }
    }

    // 6. Debug fallback: check debug sibling, debug target_dirs, and debug ancestors
    if let Some(ref canonical) = canonical_exe {
        if let Some(found) = find_exe_relative_toolchain(canonical, &bin_name, false) {
            return Some(found);
        }
    }
    if let Some(exe) = current_exe {
        if let Some(found) = find_exe_relative_toolchain(exe, &bin_name, false) {
            return Some(found);
        }
    }

    let debug_target_dirs = [
        "target/debug",
        "../target/debug",
        "target/x86_64-unknown-linux-gnu/debug",
        "target/x86_64-pc-windows-msvc/debug",
    ];
    for td in &debug_target_dirs {
        let p = match current_dir {
            Some(cwd) => cwd.join(td).join(&bin_name),
            None => PathBuf::from(td).join(&bin_name),
        };
        if p.is_file() {
            return Some(p);
        }
    }

    if let Some(cwd) = current_dir {
        if let Some(found) = find_in_target_ancestors(cwd, "debug", &bin_name) {
            return Some(found);
        }
    }
    if let Some(exe) = canonical_exe.as_deref().or(current_exe) {
        if let Some(parent) = exe.parent() {
            if let Some(found) = find_in_target_ancestors(parent, "debug", &bin_name) {
                return Some(found);
            }
        }
    }

    None
}

/// Find a toolchain executable by name (e.g. "cranelift" -> "eronom-cranelift")
pub fn find_toolchain(name: &str) -> Option<PathBuf> {
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    let path_var = std::env::var_os("PATH");
    let current_dir = std::env::current_dir().ok();

    find_toolchain_in_context(
        name,
        home_dir.as_deref(),
        current_exe.as_deref(),
        path_var.as_deref(),
        current_dir.as_deref(),
    )
}

/// Ensure the specified toolchain is available, building or installing on demand if missing
pub fn ensure_toolchain(name: &str) -> anyhow::Result<PathBuf> {
    if let Some(p) = find_toolchain(name) {
        return Ok(p);
    }

    // If running inside the Eronom development repository, auto-build the workspace toolchain crate
    let is_workspace_repo = check_workspace_repo(name);
    if is_workspace_repo {
        println!("ℹ Toolchain 'eronom-{}' not found in target/. Building it now...", name);
        let status = Command::new("cargo")
            .arg("build")
            .arg("-p")
            .arg(format!("eronom-{}", name))
            .status();

        if let Ok(s) = status {
            if s.success() {
                if let Some(p) = find_toolchain(name) {
                    return Ok(p);
                }
            }
        }
    }

    // In production / standalone usage:
    install_toolchain(name)?;
    if let Some(p) = find_toolchain(name) {
        return Ok(p);
    }

    anyhow::bail!(
        "Toolchain 'eronom-{}' is required but could not be located or installed.\n\
         Try running: eronom toolchain add {}",
        name,
        name
    )
}

fn check_workspace_repo(name: &str) -> bool {
    // Check if `crates/eronom-<name>/Cargo.toml` exists relative to CWD or current_exe
    let crate_rel = format!("crates/eronom-{}/Cargo.toml", name);
    if Path::new(&crate_rel).exists() {
        return true;
    }

    if let Ok(cwd) = std::env::current_dir() {
        let mut curr = Some(cwd.as_path());
        while let Some(parent) = curr {
            if parent.join(&crate_rel).exists() {
                return true;
            }
            curr = parent.parent();
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        let mut curr = exe.parent();
        while let Some(parent) = curr {
            if parent.join(&crate_rel).exists() {
                return true;
            }
            curr = parent.parent();
        }
    }

    false
}

/// Execute a Cranelift AOT compilation using the decoupled `eronom-cranelift` toolchain binary
pub fn run_cranelift_build(script: &Path, output: &Path, target: Option<&str>) -> anyhow::Result<()> {
    let toolchain_bin = ensure_toolchain("cranelift")?;

    let mut cmd = Command::new(&toolchain_bin);
    cmd.arg("compile")
        .arg(script)
        .arg("-o")
        .arg(output);

    if let Some(t) = target {
        cmd.arg("--target").arg(t);
    }

    let status = cmd.status().map_err(|e| {
        anyhow::anyhow!("Failed to invoke eronom-cranelift toolchain at {}: {}", toolchain_bin.display(), e)
    })?;

    if !status.success() {
        anyhow::bail!("Cranelift build failed with exit code: {:?}", status.code());
    }

    Ok(())
}

/// List available and installed Eronom toolchains
pub fn list_toolchains() -> Vec<ToolchainInfo> {
    let known_toolchains = ["cranelift"];
    let mut list = Vec::new();

    for name in &known_toolchains {
        let p = find_toolchain(name);
        let installed = p.is_some();
        let version = p.as_ref().and_then(|bin| {
            Command::new(bin)
                .arg("version")
                .output()
                .ok()
                .and_then(|out| String::from_utf8(out.stdout).ok())
                .map(|s| s.trim().to_string())
        });

        list.push(ToolchainInfo {
            name: name.to_string(),
            path: p,
            installed,
            version,
        });
    }

    list
}

/// Install an optional toolchain to ~/.eronom/toolchains/bin/
pub fn install_toolchain(name: &str) -> anyhow::Result<()> {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))?;
    let bin_dir = PathBuf::from(&home).join(".eronom").join("toolchains").join("bin");
    std::fs::create_dir_all(&bin_dir)?;

    let bin_name = if cfg!(windows) {
        format!("eronom-{}.exe", name)
    } else {
        format!("eronom-{}", name)
    };
    let dest_file = bin_dir.join(&bin_name);

    if check_workspace_repo(name) {
        println!("ℹ Compiling eronom-{} toolchain from local workspace source...", name);
        let status = Command::new("cargo")
            .arg("build")
            .arg("--release")
            .arg("-p")
            .arg(format!("eronom-{}", name))
            .status()?;

        if status.success() {
            let built_bin = PathBuf::from("target").join("release").join(&bin_name);
            if built_bin.exists() {
                std::fs::copy(&built_bin, &dest_file)?;
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(&dest_file, std::fs::Permissions::from_mode(0o755));
                }
                println!("✓ Successfully installed eronom-{} to {}", name, dest_file.display());
                return Ok(());
            }
        }
    }

    // Production remote install fallback (e.g. from GitHub releases)
    let host_triple = if cfg!(target_os = "linux") && cfg!(target_arch = "x86_64") {
        "x86_64-linux"
    } else if cfg!(target_os = "windows") && cfg!(target_arch = "x86_64") {
        "x86_64-windows.exe"
    } else if cfg!(target_os = "macos") && cfg!(target_arch = "aarch64") {
        "aarch64-macos"
    } else {
        "unknown"
    };

    println!("ℹ Downloading pre-built eronom-{} ({}) from releases...", name, host_triple);
    let download_url = format!(
        "https://github.com/eronom/eronom/releases/latest/download/eronom-{}-{}",
        name, host_triple
    );

    let url_c = std::ffi::CString::new(download_url.clone())?;
    let mut out_body: *mut std::os::raw::c_char = std::ptr::null_mut();
    let mut out_body_len: usize = 0;
    let mut out_err: *mut std::os::raw::c_char = std::ptr::null_mut();

    let rc = unsafe {
        eronom_net::ffi::er_fetch(
            url_c.as_ptr(),
            &mut out_body,
            &mut out_body_len,
            &mut out_err,
        )
    };

    if rc == 0 && !out_body.is_null() {
        let bytes = unsafe { std::slice::from_raw_parts(out_body as *const u8, out_body_len) };
        std::fs::write(&dest_file, bytes)?;
        unsafe { eronom_net::ffi::er_fetch_free(out_body); }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&dest_file, std::fs::Permissions::from_mode(0o755));
        }
        println!("✓ Installed eronom-{} to {}", name, dest_file.display());
        Ok(())
    } else {
        let err_msg = if !out_err.is_null() {
            let msg = unsafe { std::ffi::CStr::from_ptr(out_err).to_string_lossy().to_string() };
            unsafe { eronom_net::ffi::er_fetch_free(out_err); }
            msg
        } else {
            "Unknown download error".to_string()
        };
        anyhow::bail!(
            "Failed to download pre-built toolchain from {}: {}\n\
             You can compile it locally with: cargo build -p eronom-{}",
            download_url,
            err_msg,
            name
        )
    }
}

/// Remove an installed toolchain from ~/.eronom/toolchains/bin/
pub fn remove_toolchain(name: &str) -> anyhow::Result<()> {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))?;
    let bin_name = if cfg!(windows) {
        format!("eronom-{}.exe", name)
    } else {
        format!("eronom-{}", name)
    };
    let dest_file = PathBuf::from(&home).join(".eronom").join("toolchains").join("bin").join(&bin_name);

    if dest_file.exists() {
        std::fs::remove_file(&dest_file)?;
        println!("✓ Removed toolchain eronom-{} ({})", name, dest_file.display());
    } else {
        println!("Toolchain eronom-{} is not installed in ~/.eronom/toolchains/bin/", name);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn toolchain_bin_name(name: &str) -> String {
        if cfg!(windows) {
            format!("eronom-{}.exe", name)
        } else {
            format!("eronom-{}", name)
        }
    }

    #[test]
    fn test_find_toolchain_prefers_release_over_debug() {
        let base = std::env::temp_dir().join(format!("er_tc_rel_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let rel_dir = base.join("target").join("release");
        let dbg_dir = base.join("target").join("debug");
        let sub_cwd = base.join("example-er").join("testnew");
        let home_dir = base.join("home");
        std::fs::create_dir_all(&rel_dir).unwrap();
        std::fs::create_dir_all(&dbg_dir).unwrap();
        std::fs::create_dir_all(&sub_cwd).unwrap();
        std::fs::create_dir_all(&home_dir).unwrap();

        let bin = toolchain_bin_name("cranelift");
        let dbg_bin = dbg_dir.join(&bin);
        let rel_bin = rel_dir.join(&bin);
        let dbg_exe = dbg_dir.join(if cfg!(windows) { "eronom.exe" } else { "eronom" });
        std::fs::write(&dbg_bin, b"dbg").unwrap();
        std::fs::write(&rel_bin, b"rel").unwrap();
        std::fs::write(&dbg_exe, b"exe").unwrap();

        // Even when invoked from target/debug/eronom, target/release/eronom-cranelift wins.
        let found_from_debug_exe = find_toolchain_in_context(
            "cranelift",
            Some(&home_dir),
            Some(&dbg_exe),
            None,
            Some(&sub_cwd),
        );
        assert_eq!(found_from_debug_exe, Some(rel_bin.clone()));

        // Ancestor walk from nested project folder also chooses target/release before target/debug.
        let found_from_cwd = find_toolchain_in_context(
            "cranelift",
            Some(&home_dir),
            None,
            None,
            Some(&sub_cwd),
        );
        assert_eq!(found_from_cwd, Some(rel_bin));

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn test_find_toolchain_falls_back_to_debug_when_release_missing() {
        let base = std::env::temp_dir().join(format!("er_tc_dbg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let dbg_dir = base.join("target").join("debug");
        let sub_cwd = base.join("example-er").join("testnew");
        let home_dir = base.join("home");
        std::fs::create_dir_all(&dbg_dir).unwrap();
        std::fs::create_dir_all(&sub_cwd).unwrap();
        std::fs::create_dir_all(&home_dir).unwrap();

        let bin = toolchain_bin_name("cranelift");
        let dbg_bin = dbg_dir.join(&bin);
        let dbg_exe = dbg_dir.join(if cfg!(windows) { "eronom.exe" } else { "eronom" });
        std::fs::write(&dbg_bin, b"dbg").unwrap();
        std::fs::write(&dbg_exe, b"exe").unwrap();

        let found = find_toolchain_in_context(
            "cranelift",
            Some(&home_dir),
            Some(&dbg_exe),
            None,
            Some(&sub_cwd),
        );
        assert_eq!(found, Some(dbg_bin));

        let _ = std::fs::remove_dir_all(&base);
    }
}
