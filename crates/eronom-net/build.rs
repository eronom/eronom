use std::env;
use std::path::Path;

fn collect_sources_with_exts(dir: &Path, out: &mut Vec<std::path::PathBuf>, exts: &[&str]) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        let mut sorted: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        sorted.sort();
        for p in sorted {
            if p.is_dir() {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name == "des" || name == "rc4" || name == "md4" || name == "dsa" {
                    continue;
                }
                collect_sources_with_exts(&p, out, exts);
            } else if p.extension().and_then(|e| e.to_str()).is_some_and(|ext| exts.contains(&ext)) {
                out.push(p);
            }
        }
    }
}

fn main() {
    let manifest_dir = env::var("CARGO_MANIFEST_DIR").unwrap();
    let root_dir = Path::new(&manifest_dir).join("../..");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let is_windows = target_os == "windows";

    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_TLS");
    let use_tls = env::var_os("CARGO_FEATURE_TLS").is_some();

    let bssl_dir = root_dir.join("deps").join("boringssl");
    let with_bssl = use_tls && bssl_dir.exists();
    if with_bssl {
        let mut bssl_sources = Vec::new();
        let exts: &[&str] = if is_windows { &["cc"] } else { &["cc", "S"] };
        collect_sources_with_exts(&bssl_dir.join("crypto"), &mut bssl_sources, exts);
        collect_sources_with_exts(&bssl_dir.join("ssl"), &mut bssl_sources, exts);
        collect_sources_with_exts(&bssl_dir.join("gen"), &mut bssl_sources, exts);
        collect_sources_with_exts(&bssl_dir.join("third_party"), &mut bssl_sources, exts);

        let mut bssl_build = cc::Build::new();
        bssl_build
            .cpp(true)
            .cpp_link_stdlib(None)
            .std("c++17")
            .include(bssl_dir.join("include"))
            .flag_if_supported("-fno-exceptions")
            .flag_if_supported("-fno-rtti")
            .flag_if_supported("-fno-unwind-tables")
            .flag_if_supported("-fno-asynchronous-unwind-tables")
            .flag_if_supported("-fvisibility=hidden")
            .flag_if_supported("-fno-strict-aliasing")
            .flag_if_supported("-fno-stack-protector")
            .flag_if_supported("-ffunction-sections")
            .flag_if_supported("-fdata-sections")
            .define("NDEBUG", None)
            .define("OPENSSL_SMALL", None)
            .define("OPENSSL_NO_DSA", None)
            .define("OPENSSL_NO_DES", None)
            .define("OPENSSL_NO_RC4", None)
            .define("OPENSSL_NO_MD4", None)
            .warnings(false)
            .opt_level_str("z");

        if is_windows {
            bssl_build
                .define("WIN32_LEAN_AND_MEAN", None)
                .define("NOMINMAX", None)
                .define("OPENSSL_NO_ASM", None);
        }

        for src in &bssl_sources {
            println!("cargo:rerun-if-changed={}", src.display());
            bssl_build.file(src);
        }

        bssl_build.compile("boringssl");
    }

    let libuv_dir = root_dir.join("deps").join("libuv");
    if is_windows {
        let mut libuv_build = cc::Build::new();
        let libuv_src = libuv_dir.join("src");
        let libuv_win = libuv_src.join("win");

        libuv_build
            .include(libuv_dir.join("include"))
            .include(&libuv_src)
            .include(&libuv_win)
            .define("_WIN32_WINNT", "0x0A00")
            .define("WIN32_LEAN_AND_MEAN", None)
            .define("_CRT_DECLARE_NONSTDC_NAMES", "0")
            .define("_CRT_SECURE_NO_WARNINGS", None)
            .warnings(false)
            .opt_level(3)
            .file(libuv_src.join("fs-poll.c"))
            .file(libuv_src.join("idna.c"))
            .file(libuv_src.join("inet.c"))
            .file(libuv_src.join("random.c"))
            .file(libuv_src.join("strscpy.c"))
            .file(libuv_src.join("strtok.c"))
            .file(libuv_src.join("thread-common.c"))
            .file(libuv_src.join("threadpool.c"))
            .file(libuv_src.join("timer.c"))
            .file(libuv_src.join("uv-common.c"))
            .file(libuv_src.join("uv-data-getter-setters.c"))
            .file(libuv_src.join("version.c"))
            .file(libuv_win.join("async.c"))
            .file(libuv_win.join("core.c"))
            .file(libuv_win.join("detect-wakeup.c"))
            .file(libuv_win.join("dl.c"))
            .file(libuv_win.join("error.c"))
            .file(libuv_win.join("fs.c"))
            .file(libuv_win.join("fs-event.c"))
            .file(libuv_win.join("getaddrinfo.c"))
            .file(libuv_win.join("getnameinfo.c"))
            .file(libuv_win.join("handle.c"))
            .file(libuv_win.join("loop-watcher.c"))
            .file(libuv_win.join("pipe.c"))
            .file(libuv_win.join("thread.c"))
            .file(libuv_win.join("poll.c"))
            .file(libuv_win.join("process.c"))
            .file(libuv_win.join("process-stdio.c"))
            .file(libuv_win.join("signal.c"))
            .file(libuv_win.join("snprintf.c"))
            .file(libuv_win.join("stream.c"))
            .file(libuv_win.join("tcp.c"))
            .file(libuv_win.join("tty.c"))
            .file(libuv_win.join("udp.c"))
            .file(libuv_win.join("util.c"))
            .file(libuv_win.join("winapi.c"))
            .file(libuv_win.join("winsock.c"))
            .compile("uv");
    }

    // Compile uSockets C files
    let u_sockets_dir = root_dir.join("deps").join("uWebSockets").join("uSockets");
    let mut u_sockets_build = cc::Build::new();
    u_sockets_build
        .file(u_sockets_dir.join("src").join("bsd.c"))
        .file(u_sockets_dir.join("src").join("context.c"))
        .file(u_sockets_dir.join("src").join("loop.c"))
        .file(u_sockets_dir.join("src").join("socket.c"))
        .file(u_sockets_dir.join("src").join("udp.c"))
        .include(u_sockets_dir.join("src"))
        .flag_if_supported("-fno-unwind-tables")
        .flag_if_supported("-fno-asynchronous-unwind-tables")
        .flag_if_supported("-ffunction-sections")
        .flag_if_supported("-fdata-sections")
        .flag_if_supported("-fvisibility=hidden")
        .warnings(false)
        .opt_level_str("z");

    if with_bssl {
        u_sockets_build
            .file(u_sockets_dir.join("src").join("crypto").join("openssl.c"))
            .include(bssl_dir.join("include"))
            .define("LIBUS_USE_OPENSSL", None);

        let mut sni_build = cc::Build::new();
        sni_build
            .cpp(true)
            .cpp_link_stdlib(None)
            .std("c++17")
            .file(u_sockets_dir.join("src").join("crypto").join("sni_tree.cpp"))
            .include(u_sockets_dir.join("src"))
            .include(bssl_dir.join("include"))
            .define("LIBUS_USE_OPENSSL", None)
            .flag_if_supported("-fno-exceptions")
            .flag_if_supported("-fno-rtti")
            .flag_if_supported("-fno-unwind-tables")
            .flag_if_supported("-fno-asynchronous-unwind-tables")
            .flag_if_supported("-ffunction-sections")
            .flag_if_supported("-fdata-sections")
            .flag_if_supported("-fvisibility=hidden")
            .warnings(false)
            .opt_level_str("z");
        if is_windows {
            sni_build
                .include(libuv_dir.join("include"))
                .define("LIBUS_USE_LIBUV", None)
                .define("WIN32_LEAN_AND_MEAN", None)
                .define("_CRT_SECURE_NO_WARNINGS", None);
        }
        for obj in sni_build.compile_intermediates() {
            u_sockets_build.object(obj);
        }
    } else {
        u_sockets_build.define("LIBUS_NO_SSL", None);
    }

    if is_windows {
        u_sockets_build.file(u_sockets_dir.join("src").join("eventing").join("libuv.c"));
        u_sockets_build.include(libuv_dir.join("include"));
        u_sockets_build.define("LIBUS_USE_LIBUV", None);
        u_sockets_build.define("WIN32_LEAN_AND_MEAN", None);
        u_sockets_build.define("_CRT_SECURE_NO_WARNINGS", None);
    } else {
        u_sockets_build.file(u_sockets_dir.join("src").join("eventing").join("epoll_kqueue.c"));
    }

    u_sockets_build.compile("usockets");

    // Compile uWebSockets C++ wrapper
    let u_websockets_dir = root_dir.join("deps").join("uWebSockets");
    let zlib_dir = root_dir.join("deps").join("zlib");
    let er_http_cpp = Path::new(&manifest_dir).join("cpp").join("er_http.cpp");
    let er_clif_cpp = Path::new(&manifest_dir).join("cpp").join("er_clif.cpp");
    let er_fetch_cpp = Path::new(&manifest_dir).join("cpp").join("er_fetch.cpp");

    println!("cargo:rerun-if-changed={}", er_http_cpp.display());
    println!("cargo:rerun-if-changed={}", er_clif_cpp.display());
    if with_bssl {
        println!("cargo:rerun-if-changed={}", er_fetch_cpp.display());
    }

    let mut u_websockets_build = cc::Build::new();
    u_websockets_build
        .cpp(true)
        .cpp_link_stdlib(None)
        .std("c++17")
        .file(&er_http_cpp)
        .file(&er_clif_cpp)
        .include(u_websockets_dir.join("src"))
        .include(u_sockets_dir.join("src"))
        .include(&zlib_dir)
        .flag_if_supported("-fno-exceptions")
        .flag_if_supported("-fno-rtti")
        .flag_if_supported("-fno-unwind-tables")
        .flag_if_supported("-fno-asynchronous-unwind-tables")
        .flag_if_supported("-ffunction-sections")
        .flag_if_supported("-fdata-sections")
        .flag_if_supported("-fvisibility=hidden")
        .warnings(false)
        .opt_level_str("z");

    let zstd_dir = root_dir.join("deps").join("zstd");
    if with_bssl {
        u_websockets_build
            .file(&er_fetch_cpp)
            .include(bssl_dir.join("include"))
            .include(root_dir.join("deps").join("libdeflate"))
            .include(root_dir.join("deps").join("brotli").join("c").join("include"))
            .include(zstd_dir.join("lib"))
            .define("LIBUS_USE_OPENSSL", None);
    } else {
        u_websockets_build.define("LIBUS_NO_SSL", None);
    }

    if is_windows {
        u_websockets_build.define("LIBUS_USE_LIBUV", None);
        u_websockets_build.include(libuv_dir.join("include"));
        u_websockets_build.define("WIN32_LEAN_AND_MEAN", None);
        u_websockets_build.define("NOMINMAX", None);
        u_websockets_build.define("_CRT_SECURE_NO_WARNINGS", None);
        println!("cargo:rustc-link-lib=psapi");
        println!("cargo:rustc-link-lib=user32");
        println!("cargo:rustc-link-lib=advapi32");
        println!("cargo:rustc-link-lib=iphlpapi");
        println!("cargo:rustc-link-lib=userenv");
        println!("cargo:rustc-link-lib=ws2_32");
        println!("cargo:rustc-link-lib=dbghelp");
        println!("cargo:rustc-link-lib=ole32");
        println!("cargo:rustc-link-lib=shell32");
        println!("cargo:rustc-link-lib=bcrypt");
    } else if target_os == "macos" {
        println!("cargo:rustc-link-lib=c++");
    }

    u_websockets_build.compile("er_http");

    let out_dir = env::var("OUT_DIR").unwrap();
    let native_dir = root_dir.join("target").join("er_native");
    let _ = std::fs::create_dir_all(&native_dir);

    let brotli_dir = root_dir.join("deps").join("brotli");
    if brotli_dir.exists() {
        let mut brotli_sources = Vec::new();
        collect_sources_with_exts(&brotli_dir.join("c").join("common"), &mut brotli_sources, &["c"]);
        collect_sources_with_exts(&brotli_dir.join("c").join("dec"), &mut brotli_sources, &["c"]);
        collect_sources_with_exts(&brotli_dir.join("c").join("enc"), &mut brotli_sources, &["c"]);

        let mut brotli_build = cc::Build::new();
        brotli_build
            .include(brotli_dir.join("c").join("include"))
            .define("NDEBUG", None)
            .flag_if_supported("-fno-unwind-tables")
            .flag_if_supported("-fno-asynchronous-unwind-tables")
            .flag_if_supported("-ffunction-sections")
            .flag_if_supported("-fdata-sections")
            .flag_if_supported("-fvisibility=hidden")
            .warnings(false)
            .opt_level_str("z");

        for src in &brotli_sources {
            println!("cargo:rerun-if-changed={}", src.display());
            brotli_build.file(src);
        }
        brotli_build.compile("brotli");
    }

    let libdeflate_dir = root_dir.join("deps").join("libdeflate");
    if libdeflate_dir.exists() {
        let mut deflate_sources = Vec::new();
        let mut deflate_headers = Vec::new();
        collect_sources_with_exts(&libdeflate_dir.join("lib"), &mut deflate_sources, &["c"]);
        collect_sources_with_exts(&libdeflate_dir.join("lib"), &mut deflate_headers, &["h"]);

        println!(
            "cargo:rerun-if-changed={}",
            libdeflate_dir.join("libdeflate.h").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            libdeflate_dir.join("common_defs.h").display()
        );
        for hdr in &deflate_headers {
            println!("cargo:rerun-if-changed={}", hdr.display());
        }

        let mut deflate_build = cc::Build::new();
        deflate_build
            .std("c11")
            .include(&libdeflate_dir)
            .include(libdeflate_dir.join("lib"))
            .define("NDEBUG", None)
            .flag_if_supported("-fno-unwind-tables")
            .flag_if_supported("-fno-asynchronous-unwind-tables")
            .flag_if_supported("-ffunction-sections")
            .flag_if_supported("-fdata-sections")
            .flag_if_supported("-fvisibility=hidden")
            .warnings(false)
            .opt_level(3);

        if target_os == "macos" {
            deflate_build.flag_if_supported("-mno-outline");
        }
        if is_windows {
            deflate_build.define("_CRT_SECURE_NO_WARNINGS", None);
        }

        for src in &deflate_sources {
            println!("cargo:rerun-if-changed={}", src.display());
            deflate_build.file(src);
        }
        deflate_build.compile("deflate");
    }

    if zlib_dir.exists() {
        const ZLIB_HEADERS: &[&str] = &[
            "zlib.h",
            "zconf.h",
            "crc32.h",
            "deflate.h",
            "gzguts.h",
            "inffast.h",
            "inffixed.h",
            "inflate.h",
            "inftrees.h",
            "trees.h",
            "zutil.h",
        ];
        const ZLIB_SRCS: &[&str] = &[
            "adler32.c",
            "compress.c",
            "crc32.c",
            "deflate.c",
            "gzclose.c",
            "gzlib.c",
            "gzread.c",
            "gzwrite.c",
            "inflate.c",
            "infback.c",
            "inftrees.c",
            "inffast.c",
            "trees.c",
            "uncompr.c",
            "zutil.c",
        ];

        for hdr in ZLIB_HEADERS {
            println!("cargo:rerun-if-changed={}", zlib_dir.join(hdr).display());
        }

        let mut zlib_build = cc::Build::new();
        zlib_build
            .include(&zlib_dir)
            .define("NDEBUG", None)
            .flag_if_supported("-fno-unwind-tables")
            .flag_if_supported("-fno-asynchronous-unwind-tables")
            .flag_if_supported("-ffunction-sections")
            .flag_if_supported("-fdata-sections")
            .flag_if_supported("-fvisibility=hidden")
            .warnings(false)
            .opt_level(3);

        if is_windows {
            zlib_build
                .define("_CRT_SECURE_NO_WARNINGS", None)
                .define("_CRT_NONSTDC_NO_DEPRECATE", None);
        } else {
            zlib_build
                .define("HAVE_UNISTD_H", "1")
                .define("HAVE_STDARG_H", "1");
        }

        for src in ZLIB_SRCS {
            let src_path = zlib_dir.join(src);
            println!("cargo:rerun-if-changed={}", src_path.display());
            zlib_build.file(src_path);
        }
        zlib_build.compile("z");
    }

    if zstd_dir.exists() {
        let zstd_lib_dir = zstd_dir.join("lib");
        let mut zstd_sources = Vec::new();
        let mut zstd_headers = Vec::new();

        for sub in ["common", "compress", "decompress", "dictBuilder"] {
            let sub_dir = zstd_lib_dir.join(sub);
            collect_sources_with_exts(&sub_dir, &mut zstd_sources, &["c"]);
            collect_sources_with_exts(&sub_dir, &mut zstd_headers, &["h"]);
        }

        for top_hdr in ["zstd.h", "zstd_errors.h", "zdict.h"] {
            println!(
                "cargo:rerun-if-changed={}",
                zstd_lib_dir.join(top_hdr).display()
            );
        }
        for hdr in &zstd_headers {
            println!("cargo:rerun-if-changed={}", hdr.display());
        }

        let mut zstd_build = cc::Build::new();
        zstd_build
            .include(&zstd_lib_dir)
            .include(zstd_lib_dir.join("common"))
            .define("NDEBUG", None)
            .define("ZSTD_LEGACY_SUPPORT", "0")
            .define("XXH_NAMESPACE", "ZSTD_")
            .flag_if_supported("-fno-unwind-tables")
            .flag_if_supported("-fno-asynchronous-unwind-tables")
            .flag_if_supported("-ffunction-sections")
            .flag_if_supported("-fdata-sections")
            .flag_if_supported("-fvisibility=hidden")
            .warnings(false)
            .opt_level(3);

        if target_os == "macos" {
            zstd_build.flag_if_supported("-mno-outline");
        }
        if is_windows {
            zstd_build.define("_CRT_SECURE_NO_WARNINGS", None);
        }

        let asm_path = zstd_lib_dir.join("decompress").join("huf_decompress_amd64.S");
        if !is_windows && target_arch == "x86_64" && asm_path.exists() {
            println!("cargo:rerun-if-changed={}", asm_path.display());
            zstd_build.file(&asm_path);
        } else {
            zstd_build.define("ZSTD_DISABLE_ASM", "1");
        }

        for src in &zstd_sources {
            println!("cargo:rerun-if-changed={}", src.display());
            zstd_build.file(src);
        }
        zstd_build.compile("zstd");
    }

    // Copy compiled static libraries to target/er_native/
    for name in &["er_http", "usockets", "uv", "boringssl", "brotli", "deflate", "z", "zstd"] {
        let candidates = [
            format!("{}.lib", name),
            format!("lib{}.a", name),
            format!("lib{}.lib", name),
        ];
        for src_name in &candidates {
            let src_file = Path::new(&out_dir).join(src_name);
            if src_file.exists() {
                for dst_name in &candidates {
                    let _ = std::fs::copy(&src_file, native_dir.join(dst_name));
                }
                break;
            }
        }
    }
}
