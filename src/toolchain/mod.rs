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
    let env_key = format!("ERONOM_{}_PATH", name.to_ascii_uppercase().replace('-', "_"));
    if let Ok(explicit) = std::env::var(&env_key) {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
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

fn invoke_cranelift_compile(
    script: &Path,
    output: Option<&Path>,
    payload_output: Option<&Path>,
    target: Option<&str>,
) -> anyhow::Result<()> {
    let toolchain_bin = ensure_toolchain("cranelift")?;

    let mut cmd = Command::new(&toolchain_bin);
    cmd.arg("compile").arg(script);

    if let Some(out) = output {
        cmd.arg("-o").arg(out);
    }
    if let Some(payload) = payload_output {
        cmd.arg("--emit-payload").arg(payload);
    }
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

/// Execute a Cranelift AOT compilation using the decoupled `eronom-cranelift` toolchain binary
pub fn run_cranelift_build(script: &Path, output: &Path, target: Option<&str>) -> anyhow::Result<()> {
    invoke_cranelift_compile(script, Some(output), None, target)
}

/// Execute a Cranelift AOT build emitting an external `.eraot` payload and clean generic stub binary.
pub fn run_cranelift_external_build(
    script: &Path,
    stub_output: Option<&Path>,
    payload_output: &Path,
    target: Option<&str>,
) -> anyhow::Result<()> {
    invoke_cranelift_compile(script, stub_output, Some(payload_output), target)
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

fn eronom_home_dir() -> anyhow::Result<PathBuf> {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE"))?;
    Ok(PathBuf::from(home).join(".eronom"))
}

fn host_stub_target_slug() -> &'static str {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "linux-x86_64"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "linux-aarch64"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "windows-x86_64"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macos-x86_64"
    } else {
        "unknown"
    }
}

fn fetch_url_bytes(url: &str) -> anyhow::Result<Vec<u8>> {
    let url_c = std::ffi::CString::new(url)?;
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
        let bytes = unsafe { std::slice::from_raw_parts(out_body as *const u8, out_body_len) }.to_vec();
        unsafe { eronom_net::ffi::er_fetch_free(out_body); }
        Ok(bytes)
    } else {
        let err_msg = if !out_err.is_null() {
            let msg = unsafe { std::ffi::CStr::from_ptr(out_err).to_string_lossy().to_string() };
            unsafe { eronom_net::ffi::er_fetch_free(out_err); }
            msg
        } else {
            "Unknown download error".to_string()
        };
        anyhow::bail!("{}", err_msg)
    }
}

fn set_executable_if_unix(path: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Lists target directories containing prebuilt `eronom-gc-stub` binaries.
pub fn list_installed_stub_targets() -> Vec<String> {
    let home_dir = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from);
    let current_exe = std::env::current_exe().ok();
    let current_dir = std::env::current_dir().ok();
    list_installed_stub_targets_in_context(
        home_dir.as_deref(),
        current_exe.as_deref(),
        current_dir.as_deref(),
    )
}

fn list_installed_stub_targets_in_context(
    home_dir: Option<&Path>,
    current_exe: Option<&Path>,
    current_dir: Option<&Path>,
) -> Vec<String> {
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(home) = home_dir {
        roots.push(home.join(".eronom").join("stubs"));
    }
    if let Some(exe) = current_exe {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("stubs"));
            if let Some(parent) = dir.parent() {
                roots.push(parent.join("stubs"));
            }
        }
    }
    if let Some(cwd) = current_dir {
        for ancestor in cwd.ancestors() {
            roots.push(ancestor.join("stubs"));
        }
    }

    let mut targets = Vec::new();
    for root in roots {
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && (p.join("eronom-gc-stub").is_file()
                        || p.join("eronom-gc-stub.exe").is_file())
                {
                    if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                        let name_str = name.to_string();
                        if !targets.contains(&name_str) {
                            targets.push(name_str);
                        }
                    }
                }
            }
        }
    }
    targets.sort();
    targets
}

fn install_stubs_in_base(base_dir: &Path) -> anyhow::Result<()> {
    let stubs_dir = base_dir.join("stubs");
    std::fs::create_dir_all(&stubs_dir)?;

    if check_workspace_repo("gc-stub") {
        let target_slug = host_stub_target_slug();
        let target_dir = stubs_dir.join(target_slug);
        std::fs::create_dir_all(&target_dir)?;

        let ext = if cfg!(windows) { ".exe" } else { "" };
        let stub_specs: &[(&str, &[&str])] = &[
            ("eronom-gc-stub", &["--bin", "eronom-gc-stub"]),
            (
                "eronom-http-plain-stub",
                &["--features", "http-plain", "--bin", "eronom-http-plain-stub"],
            ),
            (
                "eronom-http-gc-stub",
                &["--features", "http", "--bin", "eronom-http-gc-stub"],
            ),
        ];

        println!(
            "ℹ Building release GC stubs from local workspace source for {}...",
            target_slug
        );
        let mut all_ok = true;
        for (bin_base, extra_args) in stub_specs {
            let status = Command::new("cargo")
                .args(["build", "--release", "-p", "eronom-gc-stub"])
                .args(*extra_args)
                .status();
            if !matches!(status, Ok(s) if s.success()) {
                all_ok = false;
                break;
            }
            let file_name = format!("{}{}", bin_base, ext);
            let built = PathBuf::from("target").join("release").join(&file_name);
            let dest = target_dir.join(&file_name);
            if !built.is_file() {
                all_ok = false;
                break;
            }
            std::fs::copy(&built, &dest)?;
            set_executable_if_unix(&dest);
        }

        if all_ok {
            println!("✓ Installed release stubs to {}", target_dir.display());
            return Ok(());
        }
    }

    let archive_url = "https://github.com/eronom/eronom/releases/latest/download/eronom-stubs-all.tar.gz";
    println!("ℹ Downloading prebuilt cross-OS stubs from {}...", archive_url);
    let bytes = fetch_url_bytes(archive_url).map_err(|e| {
        anyhow::anyhow!(
            "Failed to download prebuilt stubs from {}: {}\n\
             You can build host stubs locally with: cargo build --release -p eronom-gc-stub",
            archive_url,
            e
        )
    })?;

    let tmp_archive = std::env::temp_dir().join(format!("eronom_stubs_{}.tar.gz", std::process::id()));
    std::fs::write(&tmp_archive, &bytes)?;

    let extract_status = Command::new("tar")
        .arg("-xzf")
        .arg(&tmp_archive)
        .arg("-C")
        .arg(base_dir)
        .status();
    let _ = std::fs::remove_file(&tmp_archive);

    match extract_status {
        Ok(s) if s.success() => {
            println!("✓ Installed prebuilt cross-OS stubs to {}", stubs_dir.display());
            Ok(())
        }
        Ok(s) => anyhow::bail!("Failed to extract stubs archive (tar exited with {:?})", s.code()),
        Err(e) => anyhow::bail!("Failed to invoke tar while extracting stubs archive: {}", e),
    }
}

fn remove_stubs_in_base(base_dir: &Path) -> anyhow::Result<()> {
    let stubs_dir = base_dir.join("stubs");
    if stubs_dir.exists() {
        std::fs::remove_dir_all(&stubs_dir)?;
        println!("✓ Removed installed stubs ({})", stubs_dir.display());
    } else {
        println!("Stubs are not installed in ~/.eronom/stubs/");
    }
    Ok(())
}

/// Install an optional toolchain to ~/.eronom/toolchains/bin/
pub fn install_toolchain(name: &str) -> anyhow::Result<()> {
    if name == "stubs" {
        let base_dir = eronom_home_dir()?;
        return install_stubs_in_base(&base_dir);
    }

    let bin_dir = eronom_home_dir()?.join("toolchains").join("bin");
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
                set_executable_if_unix(&dest_file);
                println!("✓ Successfully installed eronom-{} to {}", name, dest_file.display());
                return Ok(());
            }
        }
    }

    // Production remote install fallback (e.g. from GitHub releases)
    let host_triple = if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        "x86_64-linux"
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        "aarch64-linux"
    } else if cfg!(all(target_os = "windows", target_arch = "x86_64")) {
        "x86_64-windows.exe"
    } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-macos"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "x86_64-macos"
    } else {
        "unknown"
    };

    println!("ℹ Downloading pre-built eronom-{} ({}) from releases...", name, host_triple);
    let download_url = format!(
        "https://github.com/eronom/eronom/releases/latest/download/eronom-{}-{}",
        name, host_triple
    );

    match fetch_url_bytes(&download_url) {
        Ok(bytes) => {
            std::fs::write(&dest_file, bytes)?;
            set_executable_if_unix(&dest_file);
            println!("✓ Installed eronom-{} to {}", name, dest_file.display());
            Ok(())
        }
        Err(err_msg) => {
            anyhow::bail!(
                "Failed to download pre-built toolchain from {}: {}\n\
                 You can compile it locally with: cargo build -p eronom-{}",
                download_url,
                err_msg,
                name
            )
        }
    }
}

/// Remove an installed toolchain from ~/.eronom/toolchains/bin/
pub fn remove_toolchain(name: &str) -> anyhow::Result<()> {
    if name == "stubs" {
        let base_dir = eronom_home_dir()?;
        return remove_stubs_in_base(&base_dir);
    }

    let bin_name = if cfg!(windows) {
        format!("eronom-{}.exe", name)
    } else {
        format!("eronom-{}", name)
    };
    let dest_file = eronom_home_dir()?.join("toolchains").join("bin").join(&bin_name);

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

    #[test]
    fn test_list_and_remove_installed_stub_targets() {
        let base = std::env::temp_dir().join(format!("er_stub_list_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let eronom_base = base.join(".eronom");
        let stubs_dir = eronom_base.join("stubs");
        let mac_dir = stubs_dir.join("macos-aarch64");
        let win_dir = stubs_dir.join("windows-x86_64");
        let empty_dir = stubs_dir.join("empty-target");
        std::fs::create_dir_all(&mac_dir).unwrap();
        std::fs::create_dir_all(&win_dir).unwrap();
        std::fs::create_dir_all(&empty_dir).unwrap();
        std::fs::write(mac_dir.join("eronom-gc-stub"), b"stub").unwrap();
        std::fs::write(win_dir.join("eronom-gc-stub.exe"), b"stub").unwrap();

        let listed = list_installed_stub_targets_in_context(Some(&base), None, None);
        assert_eq!(listed, vec!["macos-aarch64", "windows-x86_64"]);

        remove_stubs_in_base(&eronom_base).unwrap();
        assert!(!stubs_dir.exists());

        let _ = std::fs::remove_dir_all(&base);
    }
}
