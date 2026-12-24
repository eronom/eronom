pub mod commands;
pub mod spinner;
pub mod init;
pub mod build;
pub mod bundle;

use std::path::Path;

pub use commands::{Cli, Commands, BuildMode, ToolchainAction};
pub use init::init_project;
pub use build::build_project;

pub const ROOT_PARAMS: &[eronom_clap::Param<eronom_clap::Help>] = eronom_clap::concat_params!(eronom_clap::params!(
    "--debug-alloc  Enable manual memory leak, double-free, and UAF tracking",
    "-v, --version  Print version information",
    "-h, --help     Print help information",
));

pub static ROOT_TABLE: &eronom_clap::ConvertedTable = eronom_clap::comptime_table!(ROOT_PARAMS);

pub const ROOT_COMMANDS: &[(&str, &str)] = &[
    ("init", "Initialize a fresh Eronom project"),
    ("build", "Build the project or compile into a standalone binary"),
    ("start", "Start the server in production mode"),
    ("dev", "Start the server in development mode"),
    ("test", "Run Eronom test files"),
    ("check", "Type-check an Eronom script or project without running it"),
    ("transpile", "Transpile an Eronom (.er) script to JavaScript (.js)"),
    ("toolchain", "Manage optional Eronom toolchains (e.g. cranelift, stubs)"),
];

pub fn print_root_help() {
    let help = eronom_clap::format_help(
        "eronom <COMMAND|FILE> [OPTIONS]",
        ROOT_PARAMS,
        ROOT_COMMANDS,
    );
    print!("{}", help);
}

pub fn run_cli(args: Vec<String>) -> anyhow::Result<()> {
    let cli = Cli::try_parse_from(args)?;
    if let Some(cmd) = cli.command {
        run_command(cmd)
    } else if let Some(file_path) = cli.file {
        anyhow::bail!("Running files is handled via the main entrypoint: {}", file_path.display())
    } else {
        anyhow::bail!("No command or file specified")
    }
}

fn resolve_build_script_path(raw_path: &Path, raw_arg: &str) -> Option<std::path::PathBuf> {
    if raw_arg.ends_with(".er") {
        return Some(raw_path.to_path_buf());
    }
    if raw_path.is_dir() {
        return None;
    }
    let with_er = std::path::PathBuf::from(format!("{}.er", raw_arg));
    if with_er.is_file() {
        return Some(with_er);
    }
    if raw_path.is_file() {
        return Some(raw_path.to_path_buf());
    }
    None
}

fn resolve_external_bundle_paths(
    output: Option<&str>,
    bin_name: &str,
    is_project: bool,
) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
    let bin_file = if cfg!(windows) && !bin_name.ends_with(".exe") {
        format!("{}.exe", bin_name)
    } else {
        bin_name.to_string()
    };

    let (bundle_dir, stub_path) = match output {
        None => {
            let dir = std::path::PathBuf::from("dist");
            let stub = dir.join(&bin_file);
            (dir, stub)
        }
        Some(raw) => {
            let p = std::path::Path::new(raw);
            let treat_as_dir = if is_project {
                p.extension().is_none() || p.is_dir() || raw.ends_with('/') || raw.ends_with('\\')
            } else {
                p.is_dir()
                    || raw.ends_with('/')
                    || raw.ends_with('\\')
                    || (!raw.contains('/') && !raw.contains('\\') && p.extension().is_none())
            };
            if treat_as_dir {
                let dir = p.to_path_buf();
                let stub = dir.join(&bin_file);
                (dir, stub)
            } else {
                let dir = match p.parent() {
                    Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
                    _ => std::path::PathBuf::from("."),
                };
                (dir, p.to_path_buf())
            }
        }
    };

    let payload_path = bundle_dir.join("app.eraot");
    (bundle_dir, stub_path, payload_path)
}

fn ensure_parent_dir(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

fn package_self_contained(
    entry_script: &Path,
    project_dir: Option<&Path>,
    out_path: &Path,
    target: Option<&str>,
    runner_stub: Option<&str>,
) -> anyhow::Result<()> {
    let display_target = project_dir.unwrap_or(entry_script);
    println!(
        "Packaging {} into self-contained standalone binary: {}",
        display_target.display(),
        out_path.display()
    );
    let stub_path = if let Some(s) = runner_stub {
        std::path::PathBuf::from(s)
    } else if let Some(p) = crate::jit::aot::resolve_target_stub(None, target) {
        p
    } else {
        std::env::current_exe()?
    };
    bundle::create_standalone_binary(&stub_path, entry_script, project_dir, out_path)
}

pub fn run_command(cmd: Commands) -> anyhow::Result<()> {
    match cmd {
        Commands::Init {
            dir,
            template,
            branch,
            force,
            git,
            no_commit,
            offline,
        } => {
            init_project(&dir, template, branch, force, git, no_commit, offline)?;
        }
        Commands::Build {
            mut dir,
            target,
            output,
            runner_stub,
            ssr: _,
            ssg,
            ppr,
            sc,
            in_process: _,
            cranelift,
            external,
            jit,
        } => {
            if sc && (cranelift || external) {
                anyhow::bail!("Cannot use --sc together with --cranelift or --external.");
            }
            if jit && (sc || cranelift || external || target.is_some() || runner_stub.is_some()) {
                anyhow::bail!(
                    "Cannot use --jit together with --sc, --cranelift, --external, --target, or --runner-stub."
                );
            }

            if dir.starts_with("target=") || dir.starts_with("target:") {
                let _val = dir.split_once('=').or_else(|| dir.split_once(':')).unwrap().1;
                dir = ".".to_string();
            }

            let raw_path = Path::new(&dir);
            let resolved_script = resolve_build_script_path(raw_path, &dir);
            let is_script = resolved_script.is_some();
            if jit && is_script {
                anyhow::bail!(
                    "Cannot use --jit with single script '{}'. Run 'eronom {}' directly or pass a project directory.",
                    dir,
                    dir
                );
            }
            let wants_binary = !jit
                && (sc
                    || cranelift
                    || external
                    || output.is_some()
                    || target.is_some()
                    || runner_stub.is_some()
                    || is_script);

            let stem = if let Some(ref script_path) = resolved_script {
                script_path.file_stem().unwrap_or_default()
            } else {
                raw_path.file_name().unwrap_or_default()
            };
            let bin_name = if stem == "." || stem.is_empty() {
                "server_bin".to_string()
            } else {
                stem.to_string_lossy().to_string()
            };

            let mut out_path = output.clone().map(std::path::PathBuf::from).unwrap_or_else(|| {
                std::path::PathBuf::from("dist").join(&bin_name)
            });
            if out_path.is_dir() {
                out_path = out_path.join(&bin_name);
            }

            let no_clif = std::env::var("ERONOM_NO_CRANELIFT")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false);

            if let Some(ref script_path) = resolved_script {
                if !script_path.exists() {
                    anyhow::bail!("Source script not found: {}", script_path.display());
                }

                let use_sc = sc
                    || (runner_stub.is_some() && !cranelift && !external)
                    || (no_clif && !cranelift && !external);
                if use_sc {
                    ensure_parent_dir(&out_path)?;
                    package_self_contained(
                        script_path,
                        None,
                        &out_path,
                        target.as_deref(),
                        runner_stub.as_deref(),
                    )?;
                    println!("✓ Successfully built native executable: {}", out_path.display());
                } else if external {
                    if no_clif {
                        anyhow::bail!("Cranelift build disabled by ERONOM_NO_CRANELIFT");
                    }
                    let (bundle_dir, stub_bin_path, payload_path) =
                        resolve_external_bundle_paths(output.as_deref(), &bin_name, false);
                    std::fs::create_dir_all(&bundle_dir)?;
                    println!(
                        "Compiling {} into generic stub + external payload: {} + {}",
                        script_path.display(),
                        stub_bin_path.display(),
                        payload_path.display()
                    );
                    crate::toolchain::run_cranelift_external_build(
                        script_path,
                        Some(&stub_bin_path),
                        &payload_path,
                        target.as_deref(),
                    )?;
                    println!("✓ Successfully built external bundle: {}", bundle_dir.display());
                } else {
                    if no_clif {
                        anyhow::bail!("Cranelift build disabled by ERONOM_NO_CRANELIFT");
                    }
                    ensure_parent_dir(&out_path)?;
                    println!(
                        "Compiling {} into native standalone binary with Cranelift: {}",
                        script_path.display(),
                        out_path.display()
                    );
                    crate::toolchain::run_cranelift_build(
                        script_path,
                        &out_path,
                        target.as_deref(),
                    )?;
                    println!("✓ Successfully built native executable: {}", out_path.display());
                }
                return Ok(());
            }

            if !raw_path.exists() && wants_binary {
                anyhow::bail!(
                    "Source script '{}' (or '{}.er') or project directory not found.",
                    dir,
                    dir
                );
            }

            let mode = if ppr {
                BuildMode::Ppr
            } else if ssg {
                BuildMode::Ssg
            } else {
                BuildMode::Ssr
            };

            if jit {
                let runtime = build::BuildRuntime::Jit;
                build::build_project_with_options(&dir, mode, runtime, output.as_deref().map(Path::new))?;
                return Ok(());
            }

            // Build web assets / templates
            build_project(&dir, mode)?;

            // If user requested a binary output from the project directory, compile or package the entrypoint
            if wants_binary {
                let build_dir = raw_path.join("build");
                let build_aot_server = build_dir.join("server.aot.er");
                let build_server = build_dir.join("server.er");
                let direct_server = raw_path.join("server.er");
                let use_cranelift = !sc && (cranelift || external) && !no_clif;
                let script_to_compile = if use_cranelift && build_aot_server.exists() {
                    build_aot_server
                } else if build_server.exists() {
                    build_server
                } else if direct_server.exists() {
                    direct_server
                } else {
                    raw_path.join("main.er")
                };

                if external && use_cranelift {
                    let (bundle_dir, stub_bin_path, payload_path) =
                        resolve_external_bundle_paths(output.as_deref(), &bin_name, true);
                    std::fs::create_dir_all(&bundle_dir)?;
                    build::copy_external_bundle_assets(&build_dir, &bundle_dir)?;
                    println!(
                        "Compiling {} into external Cranelift bundle: {} + {}",
                        script_to_compile.display(),
                        stub_bin_path.display(),
                        payload_path.display()
                    );
                    crate::toolchain::run_cranelift_external_build(
                        &script_to_compile,
                        Some(&stub_bin_path),
                        &payload_path,
                        target.as_deref(),
                    )?;
                    println!("✓ Successfully built external bundle: {}", bundle_dir.display());
                } else if use_cranelift {
                    ensure_parent_dir(&out_path)?;
                    println!(
                        "Compiling {} into native standalone binary with Cranelift: {}",
                        script_to_compile.display(),
                        out_path.display()
                    );
                    crate::toolchain::run_cranelift_build(
                        &script_to_compile,
                        &out_path,
                        target.as_deref(),
                    )?;
                    println!("✓ Successfully built native executable: {}", out_path.display());
                } else {
                    ensure_parent_dir(&out_path)?;
                    package_self_contained(
                        &script_to_compile,
                        Some(raw_path),
                        &out_path,
                        target.as_deref(),
                        runner_stub.as_deref(),
                    )?;
                    println!("✓ Successfully built native executable: {}", out_path.display());
                }
            }
        }
        Commands::Start {
            dir_or_port,
            port_pos,
            port,
        } => {
            let (mut dir, port_val) = commands::parse_dir_and_port(dir_or_port, port_pos, port, "build")?;
            let build_meta_direct = build::read_jit_build_metadata(Path::new(&dir));
            if build_meta_direct.is_none() && Path::new(&dir).join("build").exists() {
                dir = Path::new(&dir).join("build").to_string_lossy().to_string();
            } else if dir == "build" && !Path::new("build").exists() && Path::new("app/build").exists() {
                dir = "app/build".to_string();
            }
            let resolved_port = commands::resolve_port(&dir, port_val, false)?;
            if let Some(meta) = build_meta_direct.or_else(|| build::read_jit_build_metadata(Path::new(&dir))) {
                if meta.runtime == "jit" {
                    let entry_path = Path::new(&dir).join(&meta.entry);
                    if !entry_path.exists() {
                        anyhow::bail!(
                            "JIT build entrypoint '{}' not found in '{}'. Rebuild with 'eronom build --jit'.",
                            meta.entry,
                            dir
                        );
                    }
                    println!(
                        "Production server (JIT, {}) starting from {} on port {}...",
                        meta.mode,
                        entry_path.display(),
                        resolved_port
                    );
                    crate::vm::er_http::set_production_mode(true);
                    crate::vm::er_http::set_override_listen_port(Some(resolved_port as i32));
                    return crate::runner::run_file(&entry_path.to_string_lossy());
                }
            }
            crate::server::start_server(&dir, true, resolved_port)?;
        }
        Commands::Dev {
            dir_or_port,
            port_pos,
            port,
        } => {
            let (dir, port_val) = commands::parse_dir_and_port(dir_or_port, port_pos, port, ".")?;
            let resolved_port = commands::resolve_port(&dir, port_val, false)?;
            crate::server::start_server(&dir, false, resolved_port)?;
        }
        Commands::Test { file: _ } => {
            // Handled via the main binary entrypoint
        }
        Commands::Check { .. } => {
            // Handled via the main binary entrypoint
        }
        Commands::Transpile { .. } => {
            // Handled via the main binary entrypoint
        }
        Commands::Toolchain { action } => {
            match action {
                ToolchainAction::List => {
                    let toolchains = crate::toolchain::list_toolchains();
                    println!("Available Eronom toolchains:");
                    for tc in toolchains {
                        let status = if tc.installed {
                            let ver_str = tc.version.as_deref().unwrap_or("installed");
                            format!("{} ({})", ver_str, tc.path.as_ref().map(|p| p.display().to_string()).unwrap_or_default())
                        } else {
                            "not installed (install with: eronom toolchain add <name>)".to_string()
                        };
                        println!("  - {}: {}", tc.name, status);
                    }
                    let stub_targets = crate::toolchain::list_installed_stub_targets();
                    if stub_targets.is_empty() {
                        println!("  - stubs: not installed (install with: eronom toolchain add stubs)");
                    } else {
                        println!("  - stubs: installed ({})", stub_targets.join(", "));
                    }
                }
                ToolchainAction::Add { name } => {
                    crate::toolchain::install_toolchain(&name)?;
                }
                ToolchainAction::Remove { name } => {
                    crate::toolchain::remove_toolchain(&name)?;
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn test_resolve_build_script_path_supports_omitted_er_extension() {
        let temp_dir = std::env::temp_dir().join(format!(
            "eronom_cli_resolve_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let script = temp_dir.join("hello.er");
        std::fs::write(&script, "print(42)\n").unwrap();

        // Without .er extension when output binary doesn't exist
        let stem_arg = temp_dir.join("hello");
        let resolved = resolve_build_script_path(&stem_arg, stem_arg.to_str().unwrap());
        assert_eq!(resolved, Some(script.clone()));

        // Without .er extension even when output binary already exists
        std::fs::write(&stem_arg, b"previous binary").unwrap();
        let resolved_with_existing_out =
            resolve_build_script_path(&stem_arg, stem_arg.to_str().unwrap());
        assert_eq!(resolved_with_existing_out, Some(script));

        // Explicit .er path
        let explicit = temp_dir.join("missing.er");
        assert_eq!(
            resolve_build_script_path(&explicit, explicit.to_str().unwrap()),
            Some(explicit)
        );

        // Directory resolves to None (project build)
        assert_eq!(
            resolve_build_script_path(&temp_dir, temp_dir.to_str().unwrap()),
            None
        );

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_build_sc_rejects_conflicting_flags() {
        let res_clif = run_cli(vec![
            "eronom".into(),
            "build".into(),
            "app.er".into(),
            "--sc".into(),
            "--cranelift".into(),
        ]);
        assert!(res_clif.is_err());

        let res_jit_conflict = run_cli(vec![
            "eronom".into(),
            "build".into(),
            ".".into(),
            "--jit".into(),
            "--cranelift".into(),
        ]);
        assert!(res_jit_conflict.is_err());

        let res_jit_script = run_cli(vec![
            "eronom".into(),
            "build".into(),
            "app.er".into(),
            "--jit".into(),
        ]);
        assert!(res_jit_script.is_err());
    }

    #[test]
    fn test_build_default_cranelift_without_flag_and_extension() {
        let temp_dir = std::env::temp_dir().join(format!(
            "eronom_cli_clif_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let script = temp_dir.join("calc.er");
        let stem_arg = temp_dir.join("calc");
        let out_bin = temp_dir.join("calc");
        std::fs::write(&script, "let a = 19\nlet b = 23\nprint(a + b)\n").unwrap();

        let res = run_cli(vec![
            "eronom".into(),
            "build".into(),
            stem_arg.to_str().unwrap().into(),
            "-o".into(),
            out_bin.to_str().unwrap().into(),
        ]);
        assert!(res.is_ok(), "Default Cranelift build failed: {:?}", res.err());

        let actual_bin = if cfg!(windows) && out_bin.with_extension("exe").exists() {
            out_bin.with_extension("exe")
        } else {
            out_bin.clone()
        };
        assert!(actual_bin.exists());
        let meta = std::fs::metadata(&actual_bin).unwrap();
        assert!(
            meta.len() < 100_000,
            "Expected native Cranelift micro-binary < 100KB, got {} bytes",
            meta.len()
        );

        let output = Command::new(&actual_bin)
            .output()
            .expect("Failed to execute compiled binary");
        assert!(output.status.success());
        assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "42");

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_build_sc_self_contained_standalone() {
        let temp_dir = std::env::temp_dir().join(format!(
            "eronom_cli_sc_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&temp_dir).unwrap();

        let script = temp_dir.join("app.er");
        let out_bin = temp_dir.join("app_sc");
        std::fs::write(
            &script,
            "let obj = { msg: \"self-contained\" }\nlet arr = [10, 20]\nprint(obj.msg)\nprint(arr[1])\n",
        )
        .unwrap();

        let res = run_cli(vec![
            "eronom".into(),
            "build".into(),
            script.to_str().unwrap().into(),
            "--sc".into(),
            "-o".into(),
            out_bin.to_str().unwrap().into(),
        ]);
        assert!(res.is_ok(), "--sc build failed: {:?}", res.err());
        assert!(out_bin.exists());

        let bytes = std::fs::read(&out_bin).unwrap();
        assert!(bytes.ends_with(bundle::MAGIC_BYTES));

        if crate::jit::aot::resolve_target_stub(None, None).is_some() {
            let output = Command::new(&out_bin)
                .output()
                .expect("Failed to execute --sc standalone binary");
            assert!(
                output.status.success(),
                "Standalone binary failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(
                String::from_utf8_lossy(&output.stdout).trim(),
                "self-contained\n20"
            );
        }

        let _ = std::fs::remove_dir_all(&temp_dir);
    }

    #[test]
    fn test_resolve_external_bundle_paths_project_and_script() {
        let (b1, s1, p1) = resolve_external_bundle_paths(Some("/tmp/dist"), "ermproject", true);
        assert_eq!(b1, std::path::PathBuf::from("/tmp/dist"));
        assert!(s1.starts_with(&b1));
        assert_eq!(p1, b1.join("app.eraot"));

        let (b2, s2, p2) = resolve_external_bundle_paths(Some("/tmp/dist/custom_srv"), "srv", false);
        assert_eq!(b2, std::path::PathBuf::from("/tmp/dist"));
        assert_eq!(s2, std::path::PathBuf::from("/tmp/dist/custom_srv"));
        assert_eq!(p2, std::path::PathBuf::from("/tmp/dist/app.eraot"));
    }

    struct ExternalTestBins {
        clif: std::path::PathBuf,
        http_plain: std::path::PathBuf,
        eronom: std::path::PathBuf,
    }

    fn find_debug_external_test_bins() -> Option<ExternalTestBins> {
        let manifest_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let debug_dir = manifest_root.join("target").join("debug");
        let name = |base: &str| {
            if cfg!(windows) {
                format!("{}.exe", base)
            } else {
                base.to_string()
            }
        };
        let clif = debug_dir.join(name("eronom-cranelift"));
        let http_plain = debug_dir.join(name("eronom-http-plain-stub"));
        let eronom = debug_dir.join(name("eronom"));
        if clif.is_file() && http_plain.is_file() && eronom.is_file() {
            Some(ExternalTestBins {
                clif,
                http_plain,
                eronom,
            })
        } else {
            None
        }
    }

    fn bind_ephemeral_test_port() -> u16 {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        listener.local_addr().unwrap().port()
    }

    fn send_http_with_retry(port: u16, req_bytes: &[u8]) -> Option<String> {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        use std::time::{Duration, Instant};

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match TcpStream::connect(("127.0.0.1", port)) {
                Ok(mut stream) => {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                    stream.write_all(req_bytes).ok()?;
                    let mut buf = String::new();
                    let _ = stream.read_to_string(&mut buf);
                    return Some(buf);
                }
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25));
                }
                Err(_) => return None,
            }
        }
    }

    fn assert_dir_has_no_source_scripts(dir: &std::path::Path) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if path.is_dir() {
                assert_dir_has_no_source_scripts(&path);
            } else if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                assert!(
                    ext != "er" && ext != "erm",
                    "Source script leaked into external dist bundle: {}",
                    path.display()
                );
            }
        }
    }

    fn assert_generic_external_stub_layout(dist_dir: &std::path::Path) -> std::path::PathBuf {
        let bin_path = dist_dir.join(if cfg!(windows) {
            "ermproject.exe"
        } else {
            "ermproject"
        });
        let eraot_path = dist_dir.join("app.eraot");
        assert!(bin_path.is_file(), "Generic stub binary missing in dist/");
        assert!(eraot_path.is_file(), "app.eraot missing in dist/");
        assert!(!dist_dir.join("server.aot.er").exists(), "Intermediate .er must not be shipped");
        assert!(!dist_dir.join("server").exists(), "Intermediate server/ must not be shipped");
        assert_dir_has_no_source_scripts(dist_dir);

        let bin_bytes = std::fs::read(&bin_path).expect("read dist/ermproject");
        let embedded = eronom_core::aot_payload::AotNativePayload::extract_from_executable_bytes(&bin_bytes)
            .expect("scan generic stub executable trailer");
        assert!(
            embedded.is_none(),
            "Generic stub binary must NOT embed an ERONOM_AOT_v1 trailer"
        );

        let eraot_bytes = std::fs::read(&eraot_path).expect("read dist/app.eraot");
        assert!(
            eronom_core::aot_payload::AotNativePayload::decode(&eraot_bytes).is_ok(),
            "External app.eraot must decode as valid ERONOM_AOT_v1 payload"
        );
        bin_path
    }

    #[test]
    fn test_build_project_ssg_external_bundle_http_e2e() {
        let Some(bins) = find_debug_external_test_bins() else {
            return;
        };

        let port = bind_ephemeral_test_port();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_cli_ext_ssg_{}", unique));
        let proj_dir = temp_dir.join("ermproject");
        let dist_dir = temp_dir.join("dist");
        let other_cwd = temp_dir.join("other_cwd");
        std::fs::create_dir_all(proj_dir.join("app/pages")).unwrap();
        std::fs::create_dir_all(proj_dir.join("server/api")).unwrap();
        std::fs::create_dir_all(&other_cwd).unwrap();

        std::fs::write(
            proj_dir.join("eronom.toml"),
            format!("[server]\nport = {}\n", port),
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/index.erm"),
            "<h1>SSG External Bundle Home</h1>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true, ssg: true }) })\n",
        )
        .unwrap();

        let build_out = Command::new(&bins.eronom)
            .arg("build")
            .arg(&proj_dir)
            .arg("--ssg")
            .arg("--cranelift")
            .arg("--external")
            .arg("-o")
            .arg(&dist_dir)
            .env("ERONOM_CRANELIFT_PATH", &bins.clif)
            .env("ERONOM_HTTP_PLAIN_STUB_PATH", &bins.http_plain)
            .output()
            .expect("run eronom build --ssg --cranelift --external");
        assert!(
            build_out.status.success(),
            "CLI build failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );

        let bin_path = assert_generic_external_stub_layout(&dist_dir);
        assert!(dist_dir.join("app/pages/index.html").is_file(), "index.html missing in dist/");

        let mut srv = Command::new(&bin_path)
            .current_dir(&other_cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn dist/ermproject");

        let home = send_http_with_retry(port, b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let ping = send_http_with_retry(port, b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let rt_js = send_http_with_retry(port, b"GET /modules/erm/runtime.js HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let leak_eraot = send_http_with_retry(port, b"GET /app.eraot HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        let leak_toml = send_http_with_retry(port, b"GET /eronom.toml HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");

        let _ = srv.kill();
        let srv_out = srv.wait_with_output().expect("wait server");
        let _ = std::fs::remove_dir_all(&temp_dir);

        let stderr = String::from_utf8_lossy(&srv_out.stderr);
        let home = home.expect("GET / response");
        let ping = ping.expect("GET /api/ping response");
        let rt_js = rt_js.expect("GET /modules/erm/runtime.js response");
        let leak_eraot = leak_eraot.expect("GET /app.eraot response");
        let leak_toml = leak_toml.expect("GET /eronom.toml response");

        assert!(home.contains("200") && home.contains("SSG External Bundle Home"), "GET /: {}\nstderr: {}", home, stderr);
        assert!(ping.contains("200") && ping.contains("\"ssg\":true"), "GET /api/ping: {}\nstderr: {}", ping, stderr);
        assert!(rt_js.contains("200"), "GET /modules/erm/runtime.js: {}", rt_js);
        assert!(leak_eraot.contains("404"), "app.eraot must not be exposed: {}", leak_eraot);
        assert!(leak_toml.contains("404"), "eronom.toml must not be exposed: {}", leak_toml);
    }

    #[test]
    fn test_build_project_ssr_external_bundle_http_e2e() {
        let Some(bins) = find_debug_external_test_bins() else {
            return;
        };

        let port = bind_ephemeral_test_port();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_cli_ext_ssr_{}", unique));
        let proj_dir = temp_dir.join("ermproject");
        let dist_dir = temp_dir.join("dist");
        let other_cwd = temp_dir.join("other_cwd");
        std::fs::create_dir_all(proj_dir.join("app/pages/user")).unwrap();
        std::fs::create_dir_all(proj_dir.join("server/api")).unwrap();
        std::fs::create_dir_all(&other_cwd).unwrap();

        std::fs::write(
            proj_dir.join("eronom.toml"),
            format!("[server]\nport = {}\n", port),
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/index.erm"),
            "<script server>\nlet heading = \"SSR Home\";\nlet items = [\"Alpha\", \"Beta\"];\nlet showList = c.req.query.show == \"1\";\n</script>\n<h1>{heading}</h1>\n@if showList {\n<ul>@for item in items {<li>{item}</li>}</ul>\n} @else {\n<p>Hidden</p>\n}\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/user/[id].erm"),
            "<script server>\nlet uid = c.req.params.id;\nlet note = c.req.query.note;\n</script>\n<section><h2>User: {uid}</h2>@if note {<p class=\"note\">{note}</p>}</section>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true, ssr: true }) })\n",
        )
        .unwrap();

        let build_out = Command::new(&bins.eronom)
            .arg("build")
            .arg(&proj_dir)
            .arg("--ssr")
            .arg("--cranelift")
            .arg("--external")
            .arg("-o")
            .arg(&dist_dir)
            .env("ERONOM_CRANELIFT_PATH", &bins.clif)
            .env("ERONOM_HTTP_PLAIN_STUB_PATH", &bins.http_plain)
            .output()
            .expect("run eronom build --ssr --cranelift --external");
        assert!(
            build_out.status.success(),
            "CLI SSR build failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );

        let bin_path = assert_generic_external_stub_layout(&dist_dir);

        let mut srv = Command::new(&bin_path)
            .current_dir(&other_cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn dist/ermproject");

        let home_hidden = send_http_with_retry(
            port,
            b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let home_shown = send_http_with_retry(
            port,
            b"GET /?show=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let user_page = send_http_with_retry(
            port,
            b"GET /user/alice?note=<bad>&x=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let user_no_note = send_http_with_retry(
            port,
            b"GET /user/bob HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let ping = send_http_with_retry(
            port,
            b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let leak_eraot = send_http_with_retry(
            port,
            b"GET /app.eraot HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );

        let _ = srv.kill();
        let srv_out = srv.wait_with_output().expect("wait server");
        let _ = std::fs::remove_dir_all(&temp_dir);

        let stderr = String::from_utf8_lossy(&srv_out.stderr);
        let home_hidden = home_hidden.expect("GET / response");
        let home_shown = home_shown.expect("GET /?show=1 response");
        let user_page = user_page.expect("GET /user/alice response");
        let user_no_note = user_no_note.expect("GET /user/bob response");
        let ping = ping.expect("GET /api/ping response");
        let leak_eraot = leak_eraot.expect("GET /app.eraot response");

        assert!(
            home_hidden.contains("200")
                && home_hidden.contains("SSR Home</h1>")
                && home_hidden.contains(">Hidden</p>")
                && !home_hidden.contains("Alpha</li>"),
            "GET /: {}\nstderr: {}",
            home_hidden,
            stderr
        );
        assert!(
            home_shown.contains("200")
                && home_shown.contains("Alpha</li>")
                && home_shown.contains("Beta</li>")
                && !home_shown.contains(">Hidden</p>"),
            "GET /?show=1: {}\nstderr: {}",
            home_shown,
            stderr
        );
        assert!(
            user_page.contains("200")
                && user_page.contains("User: alice</h2>")
                && user_page.contains("&lt;bad&gt;</p>")
                && !user_page.contains("<bad>"),
            "GET /user/alice: {}\nstderr: {}",
            user_page,
            stderr
        );
        assert!(
            user_no_note.contains("200")
                && user_no_note.contains("User: bob</h2>")
                && !user_no_note.contains("class=\"note\""),
            "GET /user/bob: {}\nstderr: {}",
            user_no_note,
            stderr
        );
        assert!(
            ping.contains("200") && ping.contains("\"ssr\":true"),
            "GET /api/ping: {}\nstderr: {}",
            ping,
            stderr
        );
        assert!(
            leak_eraot.contains("404"),
            "app.eraot must not be exposed: {}",
            leak_eraot
        );
    }

    #[test]
    fn test_build_project_ppr_external_bundle_streaming_http_e2e() {
        let Some(bins) = find_debug_external_test_bins() else {
            return;
        };

        let port = bind_ephemeral_test_port();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_cli_ext_ppr_{}", unique));
        let proj_dir = temp_dir.join("ermproject");
        let dist_dir = temp_dir.join("dist");
        let other_cwd = temp_dir.join("other_cwd");
        std::fs::create_dir_all(proj_dir.join("app/pages/deal")).unwrap();
        std::fs::create_dir_all(proj_dir.join("server/api")).unwrap();
        std::fs::create_dir_all(&other_cwd).unwrap();

        std::fs::write(
            proj_dir.join("eronom.toml"),
            format!("[server]\nport = {}\n", port),
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/index.erm"),
            "<script server>\nlet title = c.req.query.deal || \"DefaultDeal\";\nlet badges = [\"Flash\", \"Verified\"];\nlet region = c.req.query.region || \"US\";\n</script>\n<header><h1>PPR Shell Banner</h1></header>\n<Loading fallback={<div class=\"skeleton\">Loading deals...</div>}>\n  <div class=\"deal-card\"><h3>Deal: {title}</h3><ul>@for b in badges {<li>{b}</li>}</ul></div>\n</Loading>\n<Loading fallback={<span>Loading region...</span>}>\n  <p class=\"region\">Region: {region}</p>\n</Loading>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/deal/[id].erm"),
            "<script server>\nlet did = c.req.params.id;\n</script>\n<h2>Deal Page Frame</h2>\n<Loading fallback={<div class=\"skel-id\">Loading item...</div>}>\n  <p class=\"deal-id\">ID={did}</p>\n</Loading>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/about.erm"),
            "<h1>About PPR</h1>\n<Loading fallback={<span>ShouldNotRemain</span>}><p>Static Block Folded</p></Loading>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true, ppr: true }) })\n",
        )
        .unwrap();

        let build_out = Command::new(&bins.eronom)
            .arg("build")
            .arg(&proj_dir)
            .arg("--ppr")
            .arg("--cranelift")
            .arg("--external")
            .arg("-o")
            .arg(&dist_dir)
            .env("ERONOM_CRANELIFT_PATH", &bins.clif)
            .env("ERONOM_HTTP_PLAIN_STUB_PATH", &bins.http_plain)
            .output()
            .expect("run eronom build --ppr --cranelift --external");
        assert!(
            build_out.status.success(),
            "CLI PPR build failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );

        let bin_path = assert_generic_external_stub_layout(&dist_dir);

        let shell_disk = std::fs::read_to_string(dist_dir.join("app/pages/index.html")).unwrap();
        assert!(shell_disk.contains("PPR Shell Banner"));
        assert!(shell_disk.contains("data-erm-hole=\"0\""));
        assert!(shell_disk.contains("data-erm-hole=\"1\""));
        assert!(shell_disk.contains("Loading deals..."));
        assert!(shell_disk.contains("Loading region..."));

        let deal_shell_disk =
            std::fs::read_to_string(dist_dir.join("app/pages/deal/[id].html")).unwrap();
        assert!(deal_shell_disk.contains("Deal Page Frame"));
        assert!(deal_shell_disk.contains("data-erm-hole=\"0\""));
        assert!(deal_shell_disk.contains("Loading item..."));

        let about_disk = std::fs::read_to_string(dist_dir.join("app/pages/about.html")).unwrap();
        assert!(about_disk.contains("Static Block Folded"));
        assert!(!about_disk.contains("ShouldNotRemain"));

        let mut srv = Command::new(&bin_path)
            .current_dir(&other_cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn dist/ermproject");

        let home = send_http_with_retry(
            port,
            b"GET /?deal=<Turbo>&region=EU&v=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let deal_param = send_http_with_retry(
            port,
            b"GET /deal/pro99 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let about = send_http_with_retry(
            port,
            b"GET /about HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let ping = send_http_with_retry(
            port,
            b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let leak_eraot = send_http_with_retry(
            port,
            b"GET /app.eraot HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );

        let _ = srv.kill();
        let srv_out = srv.wait_with_output().expect("wait server");
        let _ = std::fs::remove_dir_all(&temp_dir);

        let stderr = String::from_utf8_lossy(&srv_out.stderr);
        let home = home.expect("GET / response");
        let deal_param = deal_param.expect("GET /deal/pro99 response");
        let about = about.expect("GET /about response");
        let ping = ping.expect("GET /api/ping response");
        let leak_eraot = leak_eraot.expect("GET /app.eraot response");

        let home_lower = home.to_ascii_lowercase();
        assert!(
            home.contains("200")
                && home_lower.contains("transfer-encoding: chunked")
                && home.contains("PPR Shell Banner")
                && home.contains("data-erm-hole=\"0\"")
                && home.contains("data-erm-hole=\"1\"")
                && home.contains("Loading deals...")
                && home.contains("Loading region...")
                && home.contains("<template data-erm-hole-content=\"0\">")
                && home.contains("Deal: &lt;Turbo&gt;")
                && home.contains("Flash</li>")
                && home.contains("Verified</li>")
                && home.contains("<template data-erm-hole-content=\"1\">")
                && home.contains("Region: EU</p>")
                && home.contains("</body></html>"),
            "GET / chunked PPR response:\n{}\nstderr: {}",
            home,
            stderr
        );
        let shell_pos = home.find("data-erm-hole=\"1\"").unwrap();
        let hole0_pos = home.find("<template data-erm-hole-content=\"0\">").unwrap();
        let hole1_pos = home.find("<template data-erm-hole-content=\"1\">").unwrap();
        let close_pos = home.rfind("</body></html>").unwrap();
        assert!(
            shell_pos < hole0_pos && hole0_pos < hole1_pos && hole1_pos < close_pos,
            "Expected shell -> hole 0 -> hole 1 -> closing tags order in:\n{}",
            home
        );
        assert!(
            deal_param.contains("200")
                && deal_param.contains("Deal Page Frame")
                && deal_param.contains("ID=pro99</p>"),
            "GET /deal/pro99 response:\n{}\nstderr: {}",
            deal_param,
            stderr
        );
        assert!(
            about.contains("200")
                && about.contains("Static Block Folded")
                && !about.contains("ShouldNotRemain"),
            "GET /about response: {}\nstderr: {}",
            about,
            stderr
        );
        assert!(
            ping.contains("200") && ping.contains("\"ppr\":true"),
            "GET /api/ping response: {}\nstderr: {}",
            ping,
            stderr
        );
        assert!(
            leak_eraot.contains("404"),
            "app.eraot must not be exposed: {}",
            leak_eraot
        );
    }

    fn find_debug_eronom_bin() -> Option<std::path::PathBuf> {
        let manifest_root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let bin = manifest_root.join("target").join("debug").join(if cfg!(windows) {
            "eronom.exe"
        } else {
            "eronom"
        });
        if bin.is_file() {
            Some(bin)
        } else {
            None
        }
    }

    fn assert_jit_bundle_common_layout(dist_dir: &std::path::Path, expected_mode: &str) {
        let meta = build::read_jit_build_metadata(dist_dir)
            .unwrap_or_else(|| panic!("Missing {} in {}", build::JIT_BUILD_METADATA_FILE, dist_dir.display()));
        assert_eq!(meta.runtime, "jit");
        assert_eq!(meta.mode, expected_mode);
        assert_eq!(meta.entry, "server.er");
        assert!(dist_dir.join("server.er").is_file(), "dist/server.er missing");
        assert!(dist_dir.join("manifest.json").is_file(), "dist/manifest.json missing");
        assert!(!dist_dir.join("server.aot.er").exists(), "server.aot.er must not exist in --jit bundle");
        assert!(!dist_dir.join("app.eraot").exists(), "app.eraot must not exist in --jit bundle");
        assert!(!dist_dir.join("ermproject").exists() && !dist_dir.join("ermproject.exe").exists());
        assert!(!dist_dir.join("server_bin").exists() && !dist_dir.join("server_bin.exe").exists());

        fn walk_no_erm(dir: &std::path::Path) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if path.is_dir() {
                    walk_no_erm(&path);
                } else if path.extension().and_then(|e| e.to_str()) == Some("erm") {
                    panic!("Raw .erm template must not be shipped in --jit bundle: {}", path.display());
                }
            }
        }
        walk_no_erm(dist_dir);
    }

    fn extract_http_header_value(raw_http: &str, name: &str) -> Option<String> {
        let head = raw_http.split("\r\n\r\n").next().unwrap_or(raw_http);
        for line in head.lines().skip(1) {
            if let Some((k, v)) = line.split_once(':') {
                if k.trim().eq_ignore_ascii_case(name) {
                    return Some(v.trim().to_string());
                }
            }
        }
        None
    }

    #[test]
    fn test_jit_build_and_start_ssg_e2e() {
        let Some(eronom_bin) = find_debug_eronom_bin() else {
            return;
        };

        let port = bind_ephemeral_test_port();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_cli_jit_ssg_{}", unique));
        let proj_dir = temp_dir.join("ermproject");
        let dist_dir = temp_dir.join("dist");
        let other_cwd = temp_dir.join("other_cwd");
        let isolated_bin_dir = temp_dir.join("installed_bin");
        std::fs::create_dir_all(proj_dir.join("app/pages")).unwrap();
        std::fs::create_dir_all(proj_dir.join("server/api")).unwrap();
        std::fs::create_dir_all(&other_cwd).unwrap();
        std::fs::create_dir_all(&isolated_bin_dir).unwrap();

        // Intentionally omit eronom.toml to verify default metadata port + CLI port override
        std::fs::write(
            proj_dir.join("app/pages/index.erm"),
            "<script>\nlet count = useState(0);\n</script>\n<h1>JIT SSG Home</h1>\n<button @click={count = count + 1}>{count}</button>\n",
        )
        .unwrap();
        std::fs::write(proj_dir.join("styles.css"), "/* comment */ body { color: #123456; }").unwrap();
        std::fs::write(
            proj_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true, jitSsg: true }) })\n",
        )
        .unwrap();

        let build_out = Command::new(&eronom_bin)
            .arg("build")
            .arg(&proj_dir)
            .arg("--jit")
            .arg("--ssg")
            .arg("-o")
            .arg(&dist_dir)
            .output()
            .expect("run eronom build --jit --ssg");
        assert!(
            build_out.status.success(),
            "CLI JIT SSG build failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );
        assert_jit_bundle_common_layout(&dist_dir, "ssg");

        let manifest_str = std::fs::read_to_string(dist_dir.join("manifest.json")).unwrap();
        let runtime_asset_path = manifest_str
            .lines()
            .find_map(|l| {
                let (_, v) = l.split_once(':')?;
                let val = v.trim().trim_end_matches(',').trim_matches('"');
                if val.starts_with("/assets/runtime-") { Some(val.to_string()) } else { None }
            })
            .expect("manifest must contain hashed runtime asset");

        // Copy only the eronom executable into /tmp/.../installed_bin with NO std/ directory nearby
        let installed_eronom = isolated_bin_dir.join(eronom_bin.file_name().unwrap());
        std::fs::copy(&eronom_bin, &installed_eronom).unwrap();

        let mut srv = Command::new(&installed_eronom)
            .arg("start")
            .arg(&dist_dir)
            .arg("-p")
            .arg(port.to_string())
            .current_dir(&other_cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn installed eronom start");

        let home = send_http_with_retry(
            port,
            b"GET / HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let ping = send_http_with_retry(
            port,
            b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let styles = send_http_with_retry(
            port,
            b"GET /styles.css HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let runtime_req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            runtime_asset_path
        );
        let runtime_resp = send_http_with_retry(port, runtime_req.as_bytes());
        let etag = runtime_resp
            .as_deref()
            .and_then(|r| extract_http_header_value(r, "ETag"))
            .unwrap_or_default();
        let conditional_req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: {}\r\nConnection: close\r\n\r\n",
            runtime_asset_path, etag
        );
        let runtime_304 = send_http_with_retry(port, conditional_req.as_bytes());
        let leak_meta = send_http_with_retry(
            port,
            b"GET /.eronom-build.json HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );

        let _ = srv.kill();
        let srv_out = srv.wait_with_output().expect("wait server");
        let _ = std::fs::remove_dir_all(&temp_dir);

        let stderr = String::from_utf8_lossy(&srv_out.stderr);
        let home = home.expect("GET / response");
        let ping = ping.expect("GET /api/ping response");
        let styles = styles.expect("GET /styles.css response");
        let runtime_resp = runtime_resp.expect("GET hashed runtime.js response");
        let runtime_304 = runtime_304.expect("GET hashed runtime.js conditional 304 response");
        let leak_meta = leak_meta.expect("GET /.eronom-build.json response");

        assert!(home.contains("200") && home.contains("JIT SSG Home"), "GET /: {}\nstderr: {}", home, stderr);
        assert!(ping.contains("200") && ping.contains("\"jitSsg\":true"), "GET /api/ping: {}\nstderr: {}", ping, stderr);
        assert!(styles.contains("200") && styles.contains("color:#123456"), "GET /styles.css: {}\nstderr: {}", styles, stderr);
        assert!(
            runtime_resp.contains("200")
                && runtime_resp.to_ascii_lowercase().contains("max-age=31536000, immutable")
                && !runtime_resp.contains("hmr.js"),
            "GET {}: {}\nstderr: {}",
            runtime_asset_path,
            runtime_resp,
            stderr
        );
        assert!(runtime_304.contains("304 Not Modified"), "Expected 304 for matching ETag: {}", runtime_304);
        assert!(leak_meta.contains("404"), ".eronom-build.json must not be served: {}", leak_meta);
    }

    #[test]
    fn test_jit_build_and_start_ssr_e2e() {
        let Some(eronom_bin) = find_debug_eronom_bin() else {
            return;
        };

        let port = bind_ephemeral_test_port();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_cli_jit_ssr_{}", unique));
        let proj_dir = temp_dir.join("ermproject");
        let dist_dir = temp_dir.join("dist");
        let other_cwd = temp_dir.join("other_cwd");
        std::fs::create_dir_all(proj_dir.join("app/pages/user")).unwrap();
        std::fs::create_dir_all(proj_dir.join("server/api")).unwrap();
        std::fs::create_dir_all(&other_cwd).unwrap();

        // Configured port 3999 must be overridden cleanly by positional CLI port arg on start
        std::fs::write(proj_dir.join("eronom.toml"), "[server]\nport = 3999\n").unwrap();
        std::fs::write(
            proj_dir.join("app/pages/index.erm"),
            "<script server>\nlet show = c.req.query.show || \"0\";\nlet items = [\"Alpha\", \"Beta\"];\n</script>\n<section>@if show == \"1\" {<ul>@for it in items {<li>{it}</li>}</ul>} @else {<p>Hidden</p>}</section>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/user/[id].erm"),
            "<script server>\nlet uid = c.req.params.id;\nlet note = c.req.query.note || \"\";\n</script>\n<h2>User: {uid}</h2>@if note != \"\" {<p class=\"note\">{note}</p>}\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true, jitSsr: true }) })\n",
        )
        .unwrap();

        let build_out = Command::new(&eronom_bin)
            .arg("build")
            .arg(&proj_dir)
            .arg("--jit")
            .arg("--ssr")
            .arg("-o")
            .arg(&dist_dir)
            .output()
            .expect("run eronom build --jit --ssr");
        assert!(
            build_out.status.success(),
            "CLI JIT SSR build failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );
        assert_jit_bundle_common_layout(&dist_dir, "ssr");
        assert!(dist_dir.join("_erm_pages/_helpers.er").is_file());

        let mut srv = Command::new(&eronom_bin)
            .arg("start")
            .arg(&dist_dir)
            .arg(port.to_string())
            .current_dir(&other_cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn eronom start");

        let home_shown = send_http_with_retry(
            port,
            b"GET /?show=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let user_page = send_http_with_retry(
            port,
            b"GET /user/alice?note=%3Cbad%3E HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let ping = send_http_with_retry(
            port,
            b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );

        // Warm past default jit_threshold (20) to verify JIT-compiled handlers stay healthy
        for _ in 0..24 {
            let warm = send_http_with_retry(
                port,
                b"GET /?show=0 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .expect("warm request");
            assert!(warm.contains("200") && warm.contains("Hidden"), "Unexpected warm SSR response: {}", warm);
        }

        let _ = srv.kill();
        let srv_out = srv.wait_with_output().expect("wait server");
        let _ = std::fs::remove_dir_all(&temp_dir);

        let stderr = String::from_utf8_lossy(&srv_out.stderr);
        let home_shown = home_shown.expect("GET /?show=1 response");
        let user_page = user_page.expect("GET /user/alice response");
        let ping = ping.expect("GET /api/ping response");

        assert!(
            home_shown.contains("200") && home_shown.contains("Alpha</li>") && home_shown.contains("Beta</li>"),
            "GET /?show=1: {}\nstderr: {}",
            home_shown,
            stderr
        );
        assert!(
            user_page.contains("200")
                && user_page.contains("User: alice</h2>")
                && user_page.contains("&lt;bad&gt;</p>")
                && !user_page.contains("<bad>"),
            "GET /user/alice: {}\nstderr: {}",
            user_page,
            stderr
        );
        assert!(ping.contains("200") && ping.contains("\"jitSsr\":true"), "GET /api/ping: {}\nstderr: {}", ping, stderr);
    }

    #[test]
    fn test_jit_build_and_start_ppr_streaming_e2e() {
        let Some(eronom_bin) = find_debug_eronom_bin() else {
            return;
        };

        let port = bind_ephemeral_test_port();
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_cli_jit_ppr_{}", unique));
        let proj_dir = temp_dir.join("ermproject");
        let dist_dir = temp_dir.join("dist");
        let other_cwd = temp_dir.join("other_cwd");
        std::fs::create_dir_all(proj_dir.join("app/pages/deal")).unwrap();
        std::fs::create_dir_all(proj_dir.join("server/api")).unwrap();
        std::fs::create_dir_all(&other_cwd).unwrap();

        std::fs::write(
            proj_dir.join("app/pages/index.erm"),
            "<script server>\nlet title = c.req.query.deal || \"DefaultDeal\";\nlet badges = [\"Flash\", \"Verified\"];\nlet region = c.req.query.region || \"US\";\n</script>\n<header><h1>PPR Shell Banner</h1></header>\n<Loading fallback={<div class=\"skeleton\">Loading deals...</div>}>\n  <div class=\"deal-card\"><h3>Deal: {title}</h3><ul>@for b in badges {<li>{b}</li>}</ul></div>\n</Loading>\n<Loading fallback={<span>Loading region...</span>}>\n  <p class=\"region\">Region: {region}</p>\n</Loading>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/deal/[id].erm"),
            "<script server>\nlet did = c.req.params.id;\n</script>\n<h2>Deal Page Frame</h2>\n<Loading fallback={<div class=\"skel-id\">Loading item...</div>}>\n  <p class=\"deal-id\">ID={did}</p>\n</Loading>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("app/pages/about.erm"),
            "<h1>About PPR</h1>\n<Loading fallback={<span>ShouldNotRemain</span>}><p>Static Block Folded</p></Loading>\n",
        )
        .unwrap();
        std::fs::write(
            proj_dir.join("server/api/routes.er"),
            "import { router } from \"std/http\"\nlet app = router()\napp.get('/ping', (c) => { return c.json({ ok: true, jitPpr: true }) })\n",
        )
        .unwrap();

        let build_out = Command::new(&eronom_bin)
            .arg("build")
            .arg(&proj_dir)
            .arg("--jit")
            .arg("--ppr")
            .arg("-o")
            .arg(&dist_dir)
            .output()
            .expect("run eronom build --jit --ppr");
        assert!(
            build_out.status.success(),
            "CLI JIT PPR build failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&build_out.stdout),
            String::from_utf8_lossy(&build_out.stderr)
        );
        assert_jit_bundle_common_layout(&dist_dir, "ppr");

        let mut srv = Command::new(&eronom_bin)
            .arg("start")
            .arg(&dist_dir)
            .arg("-p")
            .arg(port.to_string())
            .current_dir(&other_cwd)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn eronom start");

        let home = send_http_with_retry(
            port,
            b"GET /?deal=<Turbo>&region=EU&v=1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let deal_param = send_http_with_retry(
            port,
            b"GET /deal/pro99 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let about = send_http_with_retry(
            port,
            b"GET /about HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let ping = send_http_with_retry(
            port,
            b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );

        for _ in 0..24 {
            let warm = send_http_with_retry(
                port,
                b"GET /?deal=WarmDeal HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            )
            .expect("warm PPR request");
            assert!(
                warm.contains("200") && warm.contains("Deal: WarmDeal") && warm.contains("</body></html>"),
                "Unexpected warm PPR response: {}",
                warm
            );
        }

        let _ = srv.kill();
        let srv_out = srv.wait_with_output().expect("wait server");
        let _ = std::fs::remove_dir_all(&temp_dir);

        let stderr = String::from_utf8_lossy(&srv_out.stderr);
        let home = home.expect("GET / response");
        let deal_param = deal_param.expect("GET /deal/pro99 response");
        let about = about.expect("GET /about response");
        let ping = ping.expect("GET /api/ping response");

        let home_lower = home.to_ascii_lowercase();
        assert!(
            home.contains("200")
                && home_lower.contains("transfer-encoding: chunked")
                && home.contains("PPR Shell Banner")
                && home.contains("data-erm-hole=\"0\"")
                && home.contains("data-erm-hole=\"1\"")
                && home.contains("<template data-erm-hole-content=\"0\">")
                && home.contains("Deal: &lt;Turbo&gt;")
                && home.contains("Flash</li>")
                && home.contains("Verified</li>")
                && home.contains("<template data-erm-hole-content=\"1\">")
                && home.contains("Region: EU</p>")
                && home.contains("</body></html>"),
            "GET / chunked PPR response:\n{}\nstderr: {}",
            home,
            stderr
        );
        let shell_pos = home.find("data-erm-hole=\"1\"").unwrap();
        let hole0_pos = home.find("<template data-erm-hole-content=\"0\">").unwrap();
        let hole1_pos = home.find("<template data-erm-hole-content=\"1\">").unwrap();
        let close_pos = home.rfind("</body></html>").unwrap();
        assert!(
            shell_pos < hole0_pos && hole0_pos < hole1_pos && hole1_pos < close_pos,
            "Expected shell -> hole 0 -> hole 1 -> closing tags order in:\n{}",
            home
        );
        assert!(
            deal_param.contains("200") && deal_param.contains("Deal Page Frame") && deal_param.contains("ID=pro99</p>"),
            "GET /deal/pro99 response:\n{}\nstderr: {}",
            deal_param,
            stderr
        );
        assert!(
            about.contains("200") && about.contains("Static Block Folded") && !about.contains("ShouldNotRemain"),
            "GET /about response: {}\nstderr: {}",
            about,
            stderr
        );
        assert!(ping.contains("200") && ping.contains("\"jitPpr\":true"), "GET /api/ping: {}\nstderr: {}", ping, stderr);
    }

    fn send_http_raw_with_retry(port: u16, req: &[u8]) -> Option<Vec<u8>> {
        use std::io::{Read, Write};
        use std::net::TcpStream;
        use std::time::Duration;

        for _ in 0..40 {
            if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                if stream.write_all(req).is_ok() {
                    let mut buf = Vec::new();
                    if stream.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                        return Some(buf);
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        None
    }

    fn split_http_head_and_body(raw: &[u8]) -> (String, &[u8]) {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&raw[..pos]).to_string();
            (head, &raw[pos + 4..])
        } else {
            (String::from_utf8_lossy(raw).to_string(), b"")
        }
    }

    #[test]
    fn test_jit_build_and_start_serves_brotli_sidecars_and_gzip_fallback() {
        let Some(eronom_bin) = find_debug_eronom_bin() else {
            return;
        };

        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let temp_dir = std::env::temp_dir().join(format!("eronom_br_e2e_{}", unique));
        std::fs::create_dir_all(temp_dir.join("app/pages")).unwrap();
        std::fs::create_dir_all(temp_dir.join("server/api")).unwrap();

        let index_erm = r#"
<script server>
let label = c.req.query.q || "default";
</script>
<section>
  <h1>Hello {label}</h1>
  <p>Repeated SSR block for Brotli dynamic compression verification across routes and content types.</p>
  <p>Repeated SSR block for Brotli dynamic compression verification across routes and content types.</p>
  <p>Repeated SSR block for Brotli dynamic compression verification across routes and content types.</p>
</section>
"#;
        let static_erm = r#"
<main>
  <h1>Static Sidecar Page</h1>
  <p>Static precompressed HTML content repeated to ensure payload crosses 256 bytes cleanly.</p>
  <p>Static precompressed HTML content repeated to ensure payload crosses 256 bytes cleanly.</p>
  <p>Static precompressed HTML content repeated to ensure payload crosses 256 bytes cleanly.</p>
</main>
"#;
        let ping_api = r#"
import { router } from "std/http"
let app = router()
app.get("/ping", (c) => {
  return c.json({ ok: true, msg: "Repeated API payload for compression threshold verification across dynamic handlers and JSON routes. Repeated API payload for compression threshold verification across dynamic handlers and JSON routes. Repeated API payload for compression threshold verification across dynamic handlers and JSON routes." })
})
"#;
        std::fs::write(temp_dir.join("app/pages/index.erm"), index_erm).unwrap();
        std::fs::write(temp_dir.join("app/pages/about.erm"), static_erm).unwrap();
        std::fs::write(temp_dir.join("server/api/routes.er"), ping_api).unwrap();

        let dist_dir = temp_dir.join("dist");
        build::build_project_with_options(
            temp_dir.to_str().unwrap(),
            commands::BuildMode::Ppr,
            build::BuildRuntime::Jit,
            Some(&dist_dir),
        )
        .expect("jit build should succeed");

        assert!(dist_dir.join("app/pages/about.html").is_file());
        assert!(dist_dir.join("app/pages/about.html.br").is_file());
        assert!(dist_dir.join("app/pages/about.html.gz").is_file());
        assert!(dist_dir.join("app/pages/about.html.zst").is_file());

        let port = bind_ephemeral_test_port();
        let mut srv = std::process::Command::new(&eronom_bin)
            .args([
                "start",
                dist_dir.to_str().unwrap(),
                "-p",
                &port.to_string(),
            ])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("spawn eronom start");

        // 1. Dynamic SSR HTML with Accept-Encoding: gzip, deflate, br -> prefers br
        let ssr_br_raw = send_http_raw_with_retry(
            port,
            b"GET /?q=BrotliTest HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br\r\nConnection: close\r\n\r\n",
        );
        // 1b. Dynamic SSR HTML with Accept-Encoding: gzip, deflate, br, zstd -> prefers zstd
        let ssr_zst_raw = send_http_raw_with_retry(
            port,
            b"GET /?q=ZstdTest HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br, zstd\r\nConnection: close\r\n\r\n",
        );
        // 2. Dynamic SSR HTML with Accept-Encoding: gzip -> falls back to gzip
        let ssr_gz_raw = send_http_raw_with_retry(
            port,
            b"GET /?q=GzipFallback HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip\r\nConnection: close\r\n\r\n",
        );
        // 2b. Dynamic SSR HTML with Accept-Encoding: deflate -> compresses with zlib/deflate
        let ssr_df_raw = send_http_raw_with_retry(
            port,
            b"GET /?q=DeflateFallback HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: deflate\r\nConnection: close\r\n\r\n",
        );
        // 3. Dynamic JSON API -> prefers br
        let api_br_raw = send_http_raw_with_retry(
            port,
            b"GET /api/ping HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, br\r\nConnection: close\r\n\r\n",
        );
        // 4. Static HTML with br -> serves exact .br sidecar bytes + -br ETag
        let about_br_raw = send_http_raw_with_retry(
            port,
            b"GET /about HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br\r\nConnection: close\r\n\r\n",
        );
        // 5. Static HTML conditional GET with -br ETag -> 304 Not Modified
        let about_etag = about_br_raw
            .as_ref()
            .and_then(|r| extract_http_header_value(&split_http_head_and_body(r).0, "etag"));
        let about_304_raw = about_etag.as_ref().and_then(|tag| {
            let req = format!(
                "GET /about HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: br\r\nIf-None-Match: {}\r\nConnection: close\r\n\r\n",
                tag
            );
            send_http_raw_with_retry(port, req.as_bytes())
        });
        // 6. Static HTML with zstd -> serves exact .zst sidecar bytes + -zst ETag -> 304
        let about_zst_raw = send_http_raw_with_retry(
            port,
            b"GET /about HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: gzip, deflate, br, zstd\r\nConnection: close\r\n\r\n",
        );
        let about_zst_etag = about_zst_raw
            .as_ref()
            .and_then(|r| extract_http_header_value(&split_http_head_and_body(r).0, "etag"));
        let about_zst_304_raw = about_zst_etag.as_ref().and_then(|tag| {
            let req = format!(
                "GET /about HTTP/1.1\r\nHost: 127.0.0.1\r\nAccept-Encoding: zstd\r\nIf-None-Match: {}\r\nConnection: close\r\n\r\n",
                tag
            );
            send_http_raw_with_retry(port, req.as_bytes())
        });

        let expected_sidecar = std::fs::read(dist_dir.join("app/pages/about.html.br")).unwrap();
        let expected_gz_sidecar = std::fs::read(dist_dir.join("app/pages/about.html.gz")).unwrap();
        let expected_zst_sidecar = std::fs::read(dist_dir.join("app/pages/about.html.zst")).unwrap();
        let expected_plain = std::fs::read(dist_dir.join("app/pages/about.html")).unwrap();

        let _ = srv.kill();
        let _ = srv.wait_with_output();
        let _ = std::fs::remove_dir_all(&temp_dir);

        let (ssr_br_head, ssr_br_body) = split_http_head_and_body(ssr_br_raw.as_ref().expect("SSR br"));
        assert_eq!(extract_http_header_value(&ssr_br_head, "content-encoding").as_deref(), Some("br"));
        assert_eq!(extract_http_header_value(&ssr_br_head, "vary").as_deref(), Some("Accept-Encoding"));
        assert!(!ssr_br_body.is_empty());
        let ssr_decoded = String::from_utf8(
            eronom_net::brotli::decompress(ssr_br_body, 1024 * 1024).expect("decode SSR br"),
        )
        .unwrap();
        assert!(ssr_decoded.contains("Hello BrotliTest"), "{}", ssr_decoded);

        let (ssr_zst_head, ssr_zst_body) = split_http_head_and_body(ssr_zst_raw.as_ref().expect("SSR zstd"));
        assert_eq!(extract_http_header_value(&ssr_zst_head, "content-encoding").as_deref(), Some("zstd"));
        assert_eq!(extract_http_header_value(&ssr_zst_head, "vary").as_deref(), Some("Accept-Encoding"));
        let ssr_zst_decoded = String::from_utf8(
            eronom_net::zstd::decompress(ssr_zst_body, 1024 * 1024).expect("decode SSR zstd"),
        )
        .unwrap();
        assert!(ssr_zst_decoded.contains("Hello ZstdTest"), "{}", ssr_zst_decoded);

        let (ssr_gz_head, ssr_gz_body) = split_http_head_and_body(ssr_gz_raw.as_ref().expect("SSR gz"));
        assert_eq!(extract_http_header_value(&ssr_gz_head, "content-encoding").as_deref(), Some("gzip"));
        assert!(!ssr_gz_body.is_empty());
        let ssr_gz_decoded = String::from_utf8(
            eronom_net::deflate::gzip_decompress(ssr_gz_body, 1024 * 1024).expect("decode SSR gz"),
        )
        .unwrap();
        assert!(ssr_gz_decoded.contains("Hello GzipFallback"), "{}", ssr_gz_decoded);

        let (ssr_df_head, ssr_df_body) = split_http_head_and_body(ssr_df_raw.as_ref().expect("SSR deflate"));
        assert_eq!(extract_http_header_value(&ssr_df_head, "content-encoding").as_deref(), Some("deflate"));
        assert!(!ssr_df_body.is_empty());
        let ssr_df_decoded = String::from_utf8(
            eronom_net::deflate::zlib_decompress(ssr_df_body, 1024 * 1024).expect("decode SSR deflate"),
        )
        .unwrap();
        assert!(ssr_df_decoded.contains("Hello DeflateFallback"), "{}", ssr_df_decoded);

        let about_gz_decoded = eronom_net::deflate::gzip_decompress(&expected_gz_sidecar, 1024 * 1024)
            .expect("decode static gz sidecar");
        assert_eq!(about_gz_decoded, expected_plain);

        let (api_br_head, api_br_body) = split_http_head_and_body(api_br_raw.as_ref().expect("API br"));
        assert_eq!(extract_http_header_value(&api_br_head, "content-encoding").as_deref(), Some("br"));
        assert!(!api_br_body.is_empty());
        let api_decoded = String::from_utf8(
            eronom_net::brotli::decompress(api_br_body, 1024 * 1024).expect("decode API br"),
        )
        .unwrap();
        assert!(api_decoded.contains("Repeated API payload"), "{}", api_decoded);

        let (about_br_head, about_br_body) = split_http_head_and_body(about_br_raw.as_ref().expect("static br"));
        assert_eq!(extract_http_header_value(&about_br_head, "content-encoding").as_deref(), Some("br"));
        assert_eq!(about_br_body, expected_sidecar.as_slice());
        assert!(about_br_body.len() < expected_plain.len());
        assert!(about_etag.unwrap().ends_with("-br\""));
        let about_decoded = eronom_net::brotli::decompress(about_br_body, 1024 * 1024).expect("decode static br");
        assert_eq!(about_decoded, expected_plain);

        let (about_304_head, _) = split_http_head_and_body(about_304_raw.as_ref().expect("static 304"));
        assert!(about_304_head.starts_with("HTTP/1.1 304"));

        let (about_zst_head, about_zst_body) =
            split_http_head_and_body(about_zst_raw.as_ref().expect("static zstd"));
        assert_eq!(extract_http_header_value(&about_zst_head, "content-encoding").as_deref(), Some("zstd"));
        assert_eq!(about_zst_body, expected_zst_sidecar.as_slice());
        assert!(about_zst_body.len() < expected_plain.len());
        assert!(about_zst_etag.unwrap().ends_with("-zst\""));
        let about_zst_decoded =
            eronom_net::zstd::decompress(about_zst_body, 1024 * 1024).expect("decode static zst");
        assert_eq!(about_zst_decoded, expected_plain);

        let (about_zst_304_head, _) =
            split_http_head_and_body(about_zst_304_raw.as_ref().expect("static zst 304"));
        assert!(about_zst_304_head.starts_with("HTTP/1.1 304"));
    }
}

