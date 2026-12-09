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
            aot,
            in_process,
            cranelift,
            mir,
        } => {
            if sc && (cranelift || aot || mir) {
                anyhow::bail!("Cannot use --sc together with --cranelift, --aot, or --mir.");
            }

            if dir.starts_with("target=") || dir.starts_with("target:") {
                let _val = dir.split_once('=').or_else(|| dir.split_once(':')).unwrap().1;
                dir = ".".to_string();
            }

            let raw_path = Path::new(&dir);
            let resolved_script = resolve_build_script_path(raw_path, &dir);
            let is_script = resolved_script.is_some();
            let wants_binary = sc
                || aot
                || cranelift
                || mir
                || output.is_some()
                || target.is_some()
                || runner_stub.is_some()
                || is_script;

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
                ensure_parent_dir(&out_path)?;

                let use_sc = sc
                    || (runner_stub.is_some() && !aot && !cranelift && !mir)
                    || (no_clif && !aot && !cranelift && !mir);
                if use_sc {
                    package_self_contained(
                        script_path,
                        None,
                        &out_path,
                        target.as_deref(),
                        runner_stub.as_deref(),
                    )?;
                } else if (aot && !(cranelift || mir || in_process)) || (aot && no_clif) {
                    println!(
                        "Compiling {} into native standalone binary (AOT): {}",
                        script_path.display(),
                        out_path.display()
                    );
                    crate::jit::aot::build_aot_binary_with_target_and_options(
                        script_path,
                        &out_path,
                        target.as_deref(),
                        in_process,
                        runner_stub.as_deref().map(Path::new),
                    )?;
                } else {
                    if no_clif {
                        anyhow::bail!("Cranelift build disabled by ERONOM_NO_CRANELIFT");
                    }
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
                }
                println!("✓ Successfully built native executable: {}", out_path.display());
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

            // Build web assets / templates
            build_project(&dir, mode)?;

            // If user requested a binary output from the project directory, compile or package the entrypoint
            if wants_binary {
                let build_server = raw_path.join("build").join("server.er");
                let direct_server = raw_path.join("server.er");
                let script_to_compile = if build_server.exists() {
                    build_server
                } else if direct_server.exists() {
                    direct_server
                } else {
                    raw_path.join("main.er")
                };

                ensure_parent_dir(&out_path)?;

                if !sc && (cranelift || mir || (aot && in_process)) && !no_clif {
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
                } else if !sc && aot {
                    println!(
                        "Compiling {} into native standalone binary (AOT): {}",
                        script_to_compile.display(),
                        out_path.display()
                    );
                    crate::jit::aot::build_aot_binary_with_target_and_options(
                        &script_to_compile,
                        &out_path,
                        target.as_deref(),
                        in_process,
                        runner_stub.as_deref().map(Path::new),
                    )?;
                } else {
                    package_self_contained(
                        &script_to_compile,
                        Some(raw_path),
                        &out_path,
                        target.as_deref(),
                        runner_stub.as_deref(),
                    )?;
                }
                println!("✓ Successfully built native executable: {}", out_path.display());
            }
        }
        Commands::Start {
            dir_or_port,
            port_pos,
            port,
        } => {
            let (mut dir, port_val) = commands::parse_dir_and_port(dir_or_port, port_pos, port, "build")?;
            if Path::new(&dir).join("build").exists() {
                dir = Path::new(&dir).join("build").to_string_lossy().to_string();
            } else if dir == "build" && !Path::new("build").exists() && Path::new("app/build").exists() {
                dir = "app/build".to_string();
            }
            let resolved_port = commands::resolve_port(&dir, port_val, false)?;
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

        let res_aot = run_cli(vec![
            "eronom".into(),
            "build".into(),
            "app.er".into(),
            "--sc".into(),
            "--aot".into(),
        ]);
        assert!(res_aot.is_err());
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
}

