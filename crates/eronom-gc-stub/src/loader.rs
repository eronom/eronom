//! Relocates an `AotNativePayload` into executable memory and runs the compiled entrypoint.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use eronom_core::aot_payload::{
    AotArch, AotNativePayload, AotRelocKind, AotSec, AotTargetKind,
};
use eronom_core::aot_rt::{
    er_aot_cleanup, er_aot_drain_event_loop, er_aot_init, resolve_aot_symbol,
};

use crate::platform::{ExecutableRegion, align_up};

pub type SymbolResolverFn = fn(&str) -> Option<*const ()>;

static AOT_APP_ROOT: OnceLock<PathBuf> = OnceLock::new();

/// Returns the application root directory resolved when loading the active AOT payload.
#[allow(dead_code)]
pub fn get_aot_app_root() -> Option<&'static Path> {
    AOT_APP_ROOT.get().map(|p| p.as_path())
}

fn record_app_root_from_file(file_path: &Path) {
    let dir = match file_path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let canonical = dir.canonicalize().unwrap_or(dir);
    let _ = AOT_APP_ROOT.set(canonical);
}

fn parse_explicit_payload_arg(args: &[String]) -> Option<PathBuf> {
    if args.len() >= 3 && (args[1] == "--run-payload" || args[1] == "--payload") {
        return Some(PathBuf::from(&args[2]));
    }
    if let Some(arg) = args.get(1) {
        if let Some(val) = arg.strip_prefix("--payload=") {
            if !val.is_empty() {
                return Some(PathBuf::from(val));
            }
        }
    }
    None
}

fn discover_sidecar_payload(exe_path: &Path) -> Option<PathBuf> {
    if let Some(exe_dir) = exe_path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let app_sidecar = exe_dir.join("app.eraot");
        if app_sidecar.is_file() {
            return Some(app_sidecar);
        }
        if let Some(stem) = exe_path.file_stem().and_then(|s| s.to_str()) {
            let named_sidecar = exe_dir.join(format!("{}.eraot", stem));
            if named_sidecar.is_file() {
                return Some(named_sidecar);
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        let cwd_sidecar = cwd.join("app.eraot");
        if cwd_sidecar.is_file() {
            return Some(cwd_sidecar);
        }
    }
    None
}

fn run_external_payload_file(path: &Path, extra_resolver: Option<SymbolResolverFn>) -> ! {
    record_app_root_from_file(path);
    match std::fs::read(path)
        .map_err(|e| format!("Failed to read AOT payload '{}': {}", path.display(), e))
        .and_then(|bytes| AotNativePayload::decode(&bytes))
        .and_then(|payload| execute_payload(&payload, extra_resolver))
    {
        Ok(code) => std::process::exit(code as i32),
        Err(err) => {
            eprintln!("AOT payload execution error: {}", err);
            std::process::exit(1);
        }
    }
}

fn is_got_reloc(kind: AotRelocKind) -> bool {
    matches!(
        kind,
        AotRelocKind::GotRel32
            | AotRelocKind::GotArm64Adrp21
            | AotRelocKind::GotArm64PageOff12
    )
}

fn target_kind_key(kind: AotTargetKind) -> u8 {
    match kind {
        AotTargetKind::Text => 0,
        AotTargetKind::Rodata => 1,
        AotTargetKind::Data => 2,
        AotTargetKind::Import => 3,
    }
}

fn resolve_raw_target_va(
    target_kind: AotTargetKind,
    target_index: u64,
    exec_base: u64,
    rodata_off: usize,
    data_base: u64,
    import_addrs: &[u64],
) -> u64 {
    match target_kind {
        AotTargetKind::Text => exec_base + target_index,
        AotTargetKind::Rodata => exec_base + rodata_off as u64 + target_index,
        AotTargetKind::Data => data_base + target_index,
        AotTargetKind::Import => import_addrs[target_index as usize],
    }
}

/// Maps, relocates, initializes runtime state for, and executes an `AotNativePayload`.
pub fn execute_payload(
    payload: &AotNativePayload,
    extra_resolver: Option<SymbolResolverFn>,
) -> Result<i64, String> {
    let is_arm64 = matches!(payload.arch, AotArch::Aarch64);

    // 1. Resolve external imports and reserve 16-byte direct trampolines inside executable memory
    let mut import_addrs = Vec::with_capacity(payload.imports.len());
    for sym in &payload.imports {
        let addr = extra_resolver
            .and_then(|r| r(sym))
            .or_else(|| resolve_aot_symbol(sym))
            .ok_or_else(|| format!("Unresolved AOT runtime symbol: {}", sym))?;
        import_addrs.push(addr as u64);
    }

    // Collect every unique target referenced via GOT relocations (both imports and local symbols).
    let mut got_entries: Vec<(AotTargetKind, u64)> = Vec::new();
    let mut got_map: HashMap<(u8, u64), usize> = HashMap::new();
    for reloc in &payload.relocs {
        if is_got_reloc(reloc.kind) {
            let key = (target_kind_key(reloc.target_kind), reloc.target_index);
            if !got_map.contains_key(&key) {
                let slot = got_entries.len();
                got_map.insert(key, slot);
                got_entries.push((reloc.target_kind, reloc.target_index));
            }
        }
    }

    let tramp_start_off = align_up(payload.text_bytes.len(), 16);
    let tramp_size = import_addrs.len() * 16;
    let code_total_len = tramp_start_off + tramp_size;

    // 2. Place read-only constants (.rodata) and GOT table immediately after trampolines
    let rodata_off = align_up(code_total_len, 16);
    let got_off = align_up(rodata_off + payload.rodata_bytes.len(), 8);
    let got_size = got_entries.len() * 8;
    let exec_region_len = got_off + got_size;

    let data_region_len = payload.data_bytes.len();
    let mut region = ExecutableRegion::allocate(exec_region_len, data_region_len)?;

    let exec_base = region.exec_base() as u64;
    let data_base = region.data_base() as u64;

    // 3. Copy sections, emit import trampolines and GOT entries into mapped buffers
    {
        let exec_slice = region.exec_slice_mut();
        exec_slice[..payload.text_bytes.len()].copy_from_slice(&payload.text_bytes);
        if !payload.rodata_bytes.is_empty() {
            exec_slice[rodata_off..rodata_off + payload.rodata_bytes.len()]
                .copy_from_slice(&payload.rodata_bytes);
        }

        for (idx, &fn_addr) in import_addrs.iter().enumerate() {
            let t_off = tramp_start_off + idx * 16;
            if is_arm64 {
                // ldr x16, #8 ; br x16 ; .quad fn_addr
                exec_slice[t_off..t_off + 4].copy_from_slice(&0x5800_0050u32.to_le_bytes());
                exec_slice[t_off + 4..t_off + 8].copy_from_slice(&0xd61f_0200u32.to_le_bytes());
                exec_slice[t_off + 8..t_off + 16].copy_from_slice(&fn_addr.to_le_bytes());
            } else {
                // movabs rax, fn_addr ; jmp rax ; int3 padding
                exec_slice[t_off] = 0x48;
                exec_slice[t_off + 1] = 0xb8;
                exec_slice[t_off + 2..t_off + 10].copy_from_slice(&fn_addr.to_le_bytes());
                exec_slice[t_off + 10] = 0xff;
                exec_slice[t_off + 11] = 0xe0;
                exec_slice[t_off + 12..t_off + 16].copy_from_slice(&[0xcc; 4]);
            }
        }

        for (slot, &(tkind, tidx)) in got_entries.iter().enumerate() {
            let sym_va = resolve_raw_target_va(
                tkind,
                tidx,
                exec_base,
                rodata_off,
                data_base,
                &import_addrs,
            );
            let g_off = got_off + slot * 8;
            exec_slice[g_off..g_off + 8].copy_from_slice(&sym_va.to_le_bytes());
        }
    }

    if data_region_len > 0 {
        let data_slice = region.data_slice_mut();
        data_slice[..data_region_len].copy_from_slice(&payload.data_bytes);
    }

    // 4. Apply all recorded relocations relative to actual mapped addresses
    for reloc in &payload.relocs {
        let (patch_slice, patch_base_addr, patch_local_off) = match reloc.patch_sec {
            AotSec::Text => (
                region.exec_slice_mut(),
                exec_base,
                reloc.patch_offset as usize,
            ),
            AotSec::Rodata => (
                region.exec_slice_mut(),
                exec_base,
                rodata_off + reloc.patch_offset as usize,
            ),
            AotSec::Data => (
                region.data_slice_mut(),
                data_base,
                reloc.patch_offset as usize,
            ),
        };
        let patch_va = patch_base_addr + patch_local_off as u64;

        let target_va = if is_got_reloc(reloc.kind) {
            let key = (target_kind_key(reloc.target_kind), reloc.target_index);
            let slot = got_map[&key];
            exec_base + got_off as u64 + (slot * 8) as u64
        } else {
            match reloc.target_kind {
                AotTargetKind::Text => exec_base + reloc.target_index,
                AotTargetKind::Rodata => exec_base + rodata_off as u64 + reloc.target_index,
                AotTargetKind::Data => data_base + reloc.target_index,
                AotTargetKind::Import => match reloc.kind {
                    AotRelocKind::Abs64 => import_addrs[reloc.target_index as usize],
                    _ => exec_base + tramp_start_off as u64 + (reloc.target_index as usize * 16) as u64,
                },
            }
        };

        let resolved_va = (target_va as i64).wrapping_add(reloc.addend) as u64;

        match reloc.kind {
            AotRelocKind::Abs64 => {
                if patch_local_off + 8 <= patch_slice.len() {
                    patch_slice[patch_local_off..patch_local_off + 8]
                        .copy_from_slice(&resolved_va.to_le_bytes());
                }
            }
            AotRelocKind::Rel32 | AotRelocKind::GotRel32 => {
                if patch_local_off + 4 <= patch_slice.len() {
                    let disp = (resolved_va as i64) - (patch_va as i64);
                    patch_slice[patch_local_off..patch_local_off + 4]
                        .copy_from_slice(&(disp as i32).to_le_bytes());
                }
            }
            AotRelocKind::Arm64Branch26 => {
                patch_arm64_bl(patch_slice, patch_local_off, patch_va, resolved_va);
            }
            AotRelocKind::Arm64Adrp21 | AotRelocKind::GotArm64Adrp21 => {
                patch_arm64_adrp(patch_slice, patch_local_off, patch_va, resolved_va);
            }
            AotRelocKind::Arm64PageOff12 => {
                patch_arm64_pageoff12(patch_slice, patch_local_off, resolved_va, None);
            }
            AotRelocKind::GotArm64PageOff12 => {
                patch_arm64_pageoff12(patch_slice, patch_local_off, resolved_va, Some(3));
            }
        }
    }

    // 5. Switch executable section to RX, flush icache, initialize GC, run entry, and clean up
    region.make_executable(code_total_len)?;

    let entry_addr = (exec_base + payload.entry_offset) as *const ();
    let entry_fn: extern "C" fn() -> i64 = unsafe { std::mem::transmute(entry_addr) };

    er_aot_init();
    let result = entry_fn();
    if result == 0 {
        er_aot_drain_event_loop();
    }
    er_aot_cleanup();

    Ok(result)
}

/// Runs the standalone stub executable from `--run-payload <file>`, `--payload <file>`,
/// an embedded footer payload, or an adjacent `app.eraot` sidecar file.
pub fn run_stub_cli(stub_label: &str, extra_resolver: Option<SymbolResolverFn>) -> ! {
    let args: Vec<String> = std::env::args().collect();
    if let Some(payload_path) = parse_explicit_payload_arg(&args) {
        run_external_payload_file(&payload_path, extra_resolver);
    }

    let exe_path = match std::env::current_exe() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("Failed to locate executable: {}", e);
            std::process::exit(1);
        }
    };

    let exe_bytes = match std::fs::read(&exe_path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("Failed to read executable bytes: {}", e);
            std::process::exit(1);
        }
    };

    match AotNativePayload::extract_from_executable_bytes(&exe_bytes) {
        Ok(Some(payload)) => {
            record_app_root_from_file(&exe_path);
            match execute_payload(&payload, extra_resolver) {
                Ok(code) => std::process::exit(code as i32),
                Err(err) => {
                    eprintln!("Runtime execution error: {}", err);
                    std::process::exit(1);
                }
            }
        }
        Ok(None) => {
            if let Some(sidecar) = discover_sidecar_payload(&exe_path) {
                run_external_payload_file(&sidecar, extra_resolver);
            }
            eprintln!(
                "{}: no embedded Eronom AOT payload found (and no app.eraot sidecar found).",
                stub_label
            );
            std::process::exit(1);
        }
        Err(err) => {
            eprintln!("Corrupted Eronom AOT payload: {}", err);
            std::process::exit(1);
        }
    }
}

fn patch_arm64_bl(code: &mut [u8], offset: usize, curr_vaddr: u64, target_vaddr: u64) {
    if offset + 4 > code.len() {
        return;
    }
    let delta = ((target_vaddr as i64) - (curr_vaddr as i64)) >> 2;
    let imm26 = (delta as u32) & 0x03ff_ffff;
    let insn = u32::from_le_bytes(code[offset..offset + 4].try_into().unwrap());
    let patched = (insn & !0x03ff_ffff) | imm26;
    code[offset..offset + 4].copy_from_slice(&patched.to_le_bytes());
}

fn patch_arm64_adrp(code: &mut [u8], offset: usize, curr_vaddr: u64, target_vaddr: u64) {
    if offset + 4 > code.len() {
        return;
    }
    let curr_page = (curr_vaddr & !0xfff) as i64;
    let target_page = (target_vaddr & !0xfff) as i64;
    let page_delta = (target_page - curr_page) >> 12;
    let immlo = ((page_delta as u32) & 0x3) << 29;
    let immhi = (((page_delta >> 2) as u32) & 0x7ffff) << 5;
    let insn = u32::from_le_bytes(code[offset..offset + 4].try_into().unwrap());
    let mask = (0x3u32 << 29) | (0x7ffffu32 << 5);
    let patched = (insn & !mask) | immlo | immhi;
    code[offset..offset + 4].copy_from_slice(&patched.to_le_bytes());
}

fn patch_arm64_pageoff12(
    code: &mut [u8],
    offset: usize,
    target_vaddr: u64,
    forced_shift: Option<u32>,
) {
    if offset + 4 > code.len() {
        return;
    }
    let insn = u32::from_le_bytes(code[offset..offset + 4].try_into().unwrap());
    let page_off = (target_vaddr & 0xfff) as u32;
    let shift = if let Some(s) = forced_shift {
        s
    } else if (insn >> 24) & 0x1f == 0x11 {
        0
    } else if (insn >> 24) & 0x3b == 0x39 {
        (insn >> 30) & 0x3
    } else {
        0
    };
    let imm12 = (page_off >> shift) & 0xfff;
    let patched = (insn & !(0xfffu32 << 10)) | (imm12 << 10);
    code[offset..offset + 4].copy_from_slice(&patched.to_le_bytes());
}
