use std::env;
use std::path::Path;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_HTTP");
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_HTTP_PLAIN");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "linux" {
        println!("cargo:rustc-link-arg=-no-pie");
        println!("cargo:rustc-link-arg=-Wl,-z,lazy");
        println!("cargo:rustc-link-arg=-Wl,--hash-style=gnu");
        println!("cargo:rustc-link-arg=-Wl,--gc-sections");
        println!("cargo:rustc-link-arg=-Wl,--as-needed");

        let has_http = env::var_os("CARGO_FEATURE_HTTP").is_some()
            || env::var_os("CARGO_FEATURE_HTTP_PLAIN").is_some();
        if has_http {
            if let Some(dir) = find_static_libstdcxx_dir() {
                println!("cargo:rustc-link-search=native={}", dir.display());
                println!("cargo:rustc-link-lib=static=stdc++");
                println!("cargo:rustc-link-arg=-static-libgcc");
            } else {
                println!("cargo:rustc-link-lib=stdc++");
            }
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

