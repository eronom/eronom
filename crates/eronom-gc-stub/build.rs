use std::env;
use std::path::Path;

fn main() {
    if env::var_os("CARGO_FEATURE_HTTP").is_none() {
        return;
    }

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "linux" {
        if let Some(dir) = find_static_libstdcxx_dir() {
            println!("cargo:rustc-link-search=native={}", dir.display());
            println!("cargo:rustc-link-lib=static=stdc++");
            println!("cargo:rustc-link-arg=-static-libgcc");
        } else {
            println!("cargo:rustc-link-lib=stdc++");
        }
    }
}

fn find_static_libstdcxx_dir() -> Option<std::path::PathBuf> {
    for cc in &["g++", "clang++", "c++"] {
        if let Ok(output) = std::process::Command::new(cc)
            .args(["-print-file-name=libstdc++.a"])
            .output()
        {
            if output.status.success() {
                let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
                if s != "libstdc++.a" {
                    let p = Path::new(&s);
                    if p.is_file() {
                        return p.parent().map(Path::to_path_buf);
                    }
                }
            }
        }
    }
    None
}

