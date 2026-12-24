use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use eronom::cli::build::{build_project_with_options, BuildRuntime};
use eronom::cli::BuildMode;
use eronom::frontend::{check_program, parse_and_resolve_imports, transpile_to_js};
use eronom::vm::net::{brotli, deflate, zstd};
use eronom::vm::{gc_free_all, json_parse, Compiler, GcData};

fn parse_manifest_map(raw: &str) -> std::collections::HashMap<String, String> {
    let mut out = std::collections::HashMap::new();
    let val = json_parse(raw).expect("valid manifest.json");
    if val.is_object() {
        unsafe {
            match &(*val.as_gc_ptr()).data {
                GcData::Struct(s) => {
                    for (key, &idx) in &s.descriptor.field_indices {
                        if let (Some(ks), Some(vs)) = (key.0.as_str(), s.fields[idx].as_str()) {
                            out.insert(ks.to_string(), vs.to_string());
                        }
                    }
                }
                GcData::Object(map) => {
                    for (k, v) in map {
                        if let (Some(ks), Some(vs)) = (k.0.as_str(), v.as_str()) {
                            out.insert(ks.to_string(), vs.to_string());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    gc_free_all();
    out
}

fn unique_temp_dir(prefix: &str) -> PathBuf {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), unique))
}

fn find_eronom_bin() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent().and_then(|p| p.parent()) {
            let candidate = dir.join("eronom");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/debug/eronom")
}

fn bind_ephemeral_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn send_http_with_retry(port: u16, req: &[u8]) -> Option<String> {
    for _ in 0..50 {
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            if stream.write_all(req).is_ok() {
                let mut buf = Vec::new();
                if stream.read_to_end(&mut buf).is_ok() && !buf.is_empty() {
                    return Some(String::from_utf8_lossy(&buf).to_string());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    None
}

fn extract_header(resp: &str, name: &str) -> Option<String> {
    let head = resp.split("\r\n\r\n").next().unwrap_or("");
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
fn test_indexeddb_cli_check_transpile_and_vm_guard_e2e() {
    let tmp = unique_temp_dir("eronom_idb_cli_e2e");
    fs::create_dir_all(&tmp).unwrap();

    let client_er = tmp.join("client_notes.er");
    let out_js = tmp.join("client_notes.js");
    fs::write(
        &client_er,
        r#"
import { openDB, keyRange, useIndexedDB, deleteDB } from "erm/indexeddb"

async fn loadNotes() {
    const db = await openDB("notes-db", 1, {})
    const list = await db.getAll("notes", keyRange.lowerBound("a", false), 50)
    const draft = useIndexedDB("notes-db", "prefs", "draft", "hello")
    await db.close()
    await deleteDB("notes-db-old", {})
    return list
}
"#,
    )
    .unwrap();

    // 1. Frontend parser + typechecker + JS transpiler
    let stmts = parse_and_resolve_imports(&client_er).expect("resolve client module imports");
    check_program(&stmts).expect("typecheck client IndexedDB script");
    let js = transpile_to_js(&stmts);
    assert!(
        js.contains("import { openDB, keyRange, useIndexedDB, deleteDB } from \"/modules/erm/indexeddb.js\";"),
        "Expected rewritten module import in transpiled JS:\n{}",
        js
    );
    assert!(js.contains("async function loadNotes()"));
    assert!(js.contains("await openDB(\"notes-db\", 1"));

    // 2. Server VM compiler rejects direct execution of browser client module with clear guidance
    let vm_compiler = Compiler::new();
    let vm_err = match vm_compiler.compile(&stmts) {
        Err(e) => e,
        Ok(_) => panic!("server VM must reject browser erm/indexeddb import"),
    };
    assert!(
        vm_err.contains("eronom transpile") && vm_err.contains("erm/indexeddb"),
        "Unexpected server VM error message: {}",
        vm_err
    );

    // 3. CLI `eronom check --json` and `eronom transpile`
    let bin = find_eronom_bin();
    if bin.is_file() {
        let chk = Command::new(&bin)
            .args(["check", client_er.to_str().unwrap(), "--json"])
            .output()
            .expect("run eronom check --json");
        assert!(
            chk.status.success(),
            "eronom check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&chk.stdout),
            String::from_utf8_lossy(&chk.stderr)
        );
        let chk_stdout = String::from_utf8_lossy(&chk.stdout);
        assert!(chk_stdout.contains("\"status\": \"ok\""), "{}", chk_stdout);

        let tr = Command::new(&bin)
            .args(["transpile", client_er.to_str().unwrap(), "-o", out_js.to_str().unwrap()])
            .output()
            .expect("run eronom transpile");
        assert!(
            tr.status.success(),
            "eronom transpile failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&tr.stdout),
            String::from_utf8_lossy(&tr.stderr)
        );
        let written_js = fs::read_to_string(&out_js).unwrap();
        assert!(written_js.contains("/modules/erm/indexeddb.js"));
    }

    let _ = fs::remove_dir_all(&tmp);
}

#[test]
fn test_indexeddb_erm_build_modes_and_http_serving_e2e() {
    let tmp = unique_temp_dir("eronom_idb_http_e2e");
    let proj = tmp.join("proj");
    fs::create_dir_all(proj.join("app/pages")).unwrap();
    fs::create_dir_all(proj.join("server/api")).unwrap();

    fs::write(
        proj.join("app/pages/index.erm"),
        "<h1>Static Landing</h1>\n",
    )
    .unwrap();
    fs::write(
        proj.join("app/pages/notes.erm"),
        r#"
<script>
    const notes = useIndexedDB("eronom-e2e-db", "notes", "items", ["first"]);
    const [filtered, filteredMeta] = useIndexedDBQuery("eronom-e2e-db", "items", { initialValue: [] });
    async function addOne() {
        const db = await openDB("eronom-e2e-db", 1, {
            upgrade: (uDb) => {
                uDb.ensureStore("notes");
                uDb.ensureStore("items", { keyPath: "id", autoIncrement: true });
            }
        });
        await db.put("notes", ["first", "second"], "items");
    }
</script>
<main>
    <p>{notes}</p>
    <ul>@for row in filtered {<li>{row}</li>}</ul>
    <button onClick={addOne}>Add</button>
</main>
"#,
    )
    .unwrap();
    fs::write(
        proj.join("server/api/routes.er"),
        "import { router } from \"std/http\"\nlet app = router()\napp.get('/api/ping', (c) => { return c.json({ ok: true }) })\n",
    )
    .unwrap();

    // 1. Verify SSG, SSR, and PPR builds
    let ssg_dir = proj.join("out_ssg");
    build_project_with_options(
        proj.to_str().unwrap(),
        BuildMode::Ssg,
        BuildRuntime::Jit,
        Some(&ssg_dir),
    )
    .unwrap();
    let manifest = parse_manifest_map(&fs::read_to_string(ssg_dir.join("manifest.json")).unwrap());
    let idb_hashed = manifest
        .get("/modules/erm/indexeddb.js")
        .expect("manifest must contain /modules/erm/indexeddb.js");
    assert!(idb_hashed.starts_with("/assets/indexeddb-"));
    let hashed_rel = idb_hashed.trim_start_matches('/');
    let hashed_bytes = fs::read(ssg_dir.join(hashed_rel)).unwrap();

    let br_bytes = fs::read(ssg_dir.join(format!("{}.br", hashed_rel))).unwrap();
    let gz_bytes = fs::read(ssg_dir.join(format!("{}.gz", hashed_rel))).unwrap();
    let zst_bytes = fs::read(ssg_dir.join(format!("{}.zst", hashed_rel))).unwrap();
    assert_eq!(brotli::decompress(&br_bytes, 8 * 1024 * 1024).unwrap(), hashed_bytes);
    assert_eq!(deflate::gzip_decompress(&gz_bytes, 8 * 1024 * 1024).unwrap(), hashed_bytes);
    assert_eq!(zstd::decompress(&zst_bytes, 8 * 1024 * 1024).unwrap(), hashed_bytes);

    let index_html = fs::read_to_string(ssg_dir.join("app/pages/index.html")).unwrap();
    assert!(!index_html.contains("<script"), "Static index page must stay zero-JS");
    let notes_html = fs::read_to_string(ssg_dir.join("app/pages/notes.html")).unwrap();
    assert!(notes_html.contains(idb_hashed), "Expected hashed indexeddb module in notes.html");

    let ssr_dir = proj.join("out_ssr");
    build_project_with_options(
        proj.to_str().unwrap(),
        BuildMode::Ssr,
        BuildRuntime::Jit,
        Some(&ssr_dir),
    )
    .unwrap();
    let notes_fn = eronom::erm::compiler::page_fn_name_from_route("/notes");
    let ssr_notes_er = fs::read_to_string(ssr_dir.join(format!("_erm_pages/{}.er", notes_fn))).unwrap();
    let (server_prelude, html_emission) = ssr_notes_er
        .split_once("let __erm_buf = []")
        .expect("SSR lowered builder must emit __erm_buf");
    assert!(!server_prelude.contains("openDB("));
    assert!(server_prelude.contains("let notes = [\"first\"]"));
    assert!(server_prelude.contains("let filtered = []"));
    assert!(html_emission.contains("/assets/indexeddb-") || html_emission.contains("/modules/erm/indexeddb.js"));

    let ppr_dir = proj.join("out_ppr");
    build_project_with_options(
        proj.to_str().unwrap(),
        BuildMode::Ppr,
        BuildRuntime::Jit,
        Some(&ppr_dir),
    )
    .unwrap();
    assert!(ppr_dir.join("server.er").is_file());

    // 2. Verify live dev server HTTP serving for /modules/erm/indexeddb.js and /assets/indexeddb-*.js
    let bin = find_eronom_bin();
    if bin.is_file() {
        let port = bind_ephemeral_port();
        fs::write(proj.join("eronom.toml"), format!("[server]\nport = {}\n", port)).unwrap();

        let mut dev_srv = Command::new(&bin)
            .args(["dev", proj.to_str().unwrap(), "--port", &port.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn eronom dev");

        let mod_resp = send_http_with_retry(
            port,
            b"GET /modules/erm/indexeddb.js HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );
        let page_resp = send_http_with_retry(
            port,
            b"GET /notes HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        );

        let _ = dev_srv.kill();
        let _ = dev_srv.wait_with_output();

        let mod_resp = mod_resp.expect("GET /modules/erm/indexeddb.js response");
        assert!(mod_resp.contains("200"), "GET /modules/erm/indexeddb.js: {}", mod_resp);
        assert!(mod_resp.contains("openDB") && mod_resp.contains("useIndexedDB"));

        let page_resp = page_resp.expect("GET /notes response");
        assert!(page_resp.contains("200"), "GET /notes: {}", page_resp);
        assert!(page_resp.contains("/modules/erm/indexeddb.js"));

        // 3. Verify `eronom start` serving hashed /assets/indexeddb-*.js with ETag + 304
        let prod_port = bind_ephemeral_port();
        fs::write(proj.join("eronom.toml"), format!("[server]\nport = {}\n", prod_port)).unwrap();
        let prod_build_dir = proj.join("build");
        build_project_with_options(
            proj.to_str().unwrap(),
            BuildMode::Ssg,
            BuildRuntime::Jit,
            Some(&prod_build_dir),
        )
        .unwrap();
        let prod_manifest = parse_manifest_map(&fs::read_to_string(prod_build_dir.join("manifest.json")).unwrap());
        let prod_idb_hashed = prod_manifest.get("/modules/erm/indexeddb.js").unwrap().clone();

        let mut start_srv = Command::new(&bin)
            .args(["start", proj.to_str().unwrap(), "--port", &prod_port.to_string()])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn eronom start");

        let asset_req = format!(
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
            prod_idb_hashed
        );
        let asset_resp = send_http_with_retry(prod_port, asset_req.as_bytes())
            .expect("GET hashed indexeddb asset");
        assert!(asset_resp.contains("200"), "GET {}: {}", prod_idb_hashed, asset_resp);
        let etag = extract_header(&asset_resp, "etag");
        if let Some(etag_val) = etag {
            let cond_req = format!(
                "GET {} HTTP/1.1\r\nHost: 127.0.0.1\r\nIf-None-Match: {}\r\nConnection: close\r\n\r\n",
                prod_idb_hashed, etag_val
            );
            let cond_resp = send_http_with_retry(prod_port, cond_req.as_bytes())
                .expect("conditional 304 response");
            assert!(cond_resp.contains("304"), "Expected 304 Not Modified:\n{}", cond_resp);
        }

        let _ = start_srv.kill();
        let _ = start_srv.wait_with_output();
    }

    let _ = fs::remove_dir_all(&tmp);
}
