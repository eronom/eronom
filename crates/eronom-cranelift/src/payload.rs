//! Serializes a compiled Cranelift relocatable object file (`.o` / `.obj`) into
//! a platform-independent `AotNativePayload` ready for `eronom-gc-stub`.

use std::collections::HashMap;

use anyhow::Context;
use eronom_core::aot_payload::{
    AotArch, AotNativePayload, AotReloc, AotRelocKind, AotSec, AotTargetKind,
};
use object::{
    BinaryFormat, Object, ObjectSection, ObjectSymbol, Relocation, RelocationFlags,
    RelocationTarget, SectionIndex, SectionKind,
};
use target_lexicon::{Architecture, Triple};

/// Converts an unlinked ELF, COFF, or Mach-O relocatable object produced by
/// `CraneliftBackend` into an `AotNativePayload`.
pub fn object_bytes_to_aot_payload(
    obj_bytes: &[u8],
    target: &Triple,
) -> anyhow::Result<AotNativePayload> {
    let obj = object::File::parse(obj_bytes)
        .map_err(|e| anyhow::anyhow!("Failed to parse relocatable object: {}", e))?;

    let arch = match target.architecture {
        Architecture::X86_64 => AotArch::X86_64,
        Architecture::Aarch64(_) => AotArch::Aarch64,
        other => anyhow::bail!("Unsupported architecture for GC stub payload: {}", other),
    };

    let format = obj.format();
    let is_macho = format == BinaryFormat::MachO;

    let mut text_bytes = Vec::new();
    let mut rodata_bytes = Vec::new();
    let mut data_bytes = Vec::new();
    let mut sec_map: HashMap<SectionIndex, (AotSec, u64, u64)> = HashMap::new();
    let mut mapped_sections: Vec<(SectionIndex, AotSec, u64)> = Vec::new();

    for sec in obj.sections() {
        let aot_sec = match sec.kind() {
            SectionKind::Text => AotSec::Text,
            SectionKind::ReadOnlyData
            | SectionKind::ReadOnlyDataWithRel
            | SectionKind::ReadOnlyString => AotSec::Rodata,
            SectionKind::Data | SectionKind::UninitializedData => AotSec::Data,
            _ => continue,
        };

        let align = (sec.align() as usize).max(8);
        let buf = match aot_sec {
            AotSec::Text => &mut text_bytes,
            AotSec::Rodata => &mut rodata_bytes,
            AotSec::Data => &mut data_bytes,
        };

        let rem = buf.len() % align;
        if rem != 0 {
            buf.resize(buf.len() + (align - rem), 0);
        }
        let base_off = buf.len() as u64;

        if sec.kind() == SectionKind::UninitializedData {
            buf.resize(buf.len() + sec.size() as usize, 0);
        } else {
            let raw = sec.data()?;
            buf.extend_from_slice(raw);
            if sec.size() as usize > raw.len() {
                buf.resize(buf.len() + (sec.size() as usize - raw.len()), 0);
            }
        }

        let sec_idx = sec.index();
        sec_map.insert(sec_idx, (aot_sec, base_off, sec.address()));
        mapped_sections.push((sec_idx, aot_sec, base_off));
    }

    let entry_offset = find_entry_offset(&obj, &sec_map, is_macho)?;

    let mut imports: Vec<String> = Vec::new();
    let mut import_map: HashMap<String, u64> = HashMap::new();
    let mut relocs: Vec<AotReloc> = Vec::new();

    for (sec_idx, patch_sec, sec_base) in mapped_sections {
        let sec = obj.section_by_index(sec_idx)?;
        let sec_data = if sec.kind() == SectionKind::UninitializedData {
            &[][..]
        } else {
            sec.data()?
        };

        for (reloc_off, reloc) in sec.relocations() {
            let patch_offset = sec_base + reloc_off;
            let (kind, addend) = translate_reloc_kind(
                &reloc,
                arch,
                format,
                sec_data,
                reloc_off as usize,
            )?;

            let (target_kind, target_index) = resolve_reloc_target(
                &obj,
                &reloc,
                &sec_map,
                is_macho,
                &mut imports,
                &mut import_map,
            )?;

            relocs.push(AotReloc {
                patch_sec,
                patch_offset,
                kind,
                target_kind,
                target_index,
                addend,
            });
        }
    }

    Ok(AotNativePayload {
        arch,
        entry_offset,
        text_bytes,
        rodata_bytes,
        data_bytes,
        imports,
        relocs,
    })
}

fn normalize_sym_name(raw: &str, is_macho: bool) -> &str {
    if is_macho {
        raw.strip_prefix('_').unwrap_or(raw)
    } else {
        raw
    }
}

fn find_entry_offset(
    obj: &object::File<'_>,
    sec_map: &HashMap<SectionIndex, (AotSec, u64, u64)>,
    is_macho: bool,
) -> anyhow::Result<u64> {
    let mut fallback: Option<u64> = None;
    for sym in obj.symbols() {
        let Ok(raw_name) = sym.name() else {
            continue;
        };
        let name = normalize_sym_name(raw_name, is_macho);
        if name != "main" && name != "er_main" {
            continue;
        }
        if let Some(sec_idx) = sym.section_index() {
            if let Some(&(AotSec::Text, base_off, sec_addr)) = sec_map.get(&sec_idx) {
                let offset = base_off + sym.address().saturating_sub(sec_addr);
                if name == "main" {
                    return Ok(offset);
                }
                fallback = Some(offset);
            }
        }
    }
    fallback.context("AOT object does not export a 'main' entry symbol in .text")
}

fn resolve_reloc_target(
    obj: &object::File<'_>,
    reloc: &Relocation,
    sec_map: &HashMap<SectionIndex, (AotSec, u64, u64)>,
    is_macho: bool,
    imports: &mut Vec<String>,
    import_map: &mut HashMap<String, u64>,
) -> anyhow::Result<(AotTargetKind, u64)> {
    match reloc.target() {
        RelocationTarget::Symbol(sym_idx) => {
            let sym = obj.symbol_by_index(sym_idx)?;
            if let Some(target_sec_idx) = sym.section_index() {
                let &(aot_sec, sec_base, sec_addr) = sec_map
                    .get(&target_sec_idx)
                    .with_context(|| format!("Relocation targets unmapped section {:?}", target_sec_idx))?;
                let sym_off = sym.address().saturating_sub(sec_addr);
                let kind = match aot_sec {
                    AotSec::Text => AotTargetKind::Text,
                    AotSec::Rodata => AotTargetKind::Rodata,
                    AotSec::Data => AotTargetKind::Data,
                };
                Ok((kind, sec_base + sym_off))
            } else {
                let raw_name = sym.name().unwrap_or("");
                let norm = normalize_sym_name(raw_name, is_macho).to_string();
                let idx = if let Some(&existing) = import_map.get(&norm) {
                    existing
                } else {
                    let next = imports.len() as u64;
                    imports.push(norm.clone());
                    import_map.insert(norm, next);
                    next
                };
                Ok((AotTargetKind::Import, idx))
            }
        }
        RelocationTarget::Section(target_sec_idx) => {
            let &(aot_sec, sec_base, _) = sec_map
                .get(&target_sec_idx)
                .with_context(|| format!("Relocation targets unmapped section {:?}", target_sec_idx))?;
            let kind = match aot_sec {
                AotSec::Text => AotTargetKind::Text,
                AotSec::Rodata => AotTargetKind::Rodata,
                AotSec::Data => AotTargetKind::Data,
            };
            Ok((kind, sec_base))
        }
        other => anyhow::bail!("Unsupported AOT object relocation target: {:?}", other),
    }
}

fn read_i32_le(data: &[u8], off: usize) -> i32 {
    if off + 4 <= data.len() {
        i32::from_le_bytes(data[off..off + 4].try_into().unwrap())
    } else {
        0
    }
}

fn read_i64_le(data: &[u8], off: usize) -> i64 {
    if off + 8 <= data.len() {
        i64::from_le_bytes(data[off..off + 8].try_into().unwrap())
    } else {
        0
    }
}

fn translate_reloc_kind(
    reloc: &Relocation,
    arch: AotArch,
    format: BinaryFormat,
    sec_data: &[u8],
    reloc_off: usize,
) -> anyhow::Result<(AotRelocKind, i64)> {
    match reloc.flags() {
        RelocationFlags::Elf { r_type } => {
            let addend = reloc.addend();
            let raw = r_type.0;
            let kind = match (arch, raw) {
                (AotArch::X86_64, 1) => AotRelocKind::Abs64,               // R_X86_64_64
                (AotArch::X86_64, 2 | 4) => AotRelocKind::Rel32,           // PC32 | PLT32
                (AotArch::X86_64, 9 | 41 | 42) => AotRelocKind::GotRel32,  // GOTPCREL | GOTPCRELX | REX_GOTPCRELX
                (AotArch::Aarch64, 257) => AotRelocKind::Abs64,            // R_AARCH64_ABS64
                (AotArch::Aarch64, 282 | 283) => AotRelocKind::Arm64Branch26, // JUMP26 | CALL26
                (AotArch::Aarch64, 275) => AotRelocKind::Arm64Adrp21,      // ADR_PREL_PG_HI21
                (AotArch::Aarch64, 277 | 278 | 284 | 285 | 286 | 299) => AotRelocKind::Arm64PageOff12,
                (AotArch::Aarch64, 311) => AotRelocKind::GotArm64Adrp21,   // ADR_GOT_PAGE
                (AotArch::Aarch64, 312) => AotRelocKind::GotArm64PageOff12, // LD64_GOT_LO12_NC
                _ => anyhow::bail!("Unsupported ELF {:?} relocation type {}", arch, raw),
            };
            Ok((kind, addend))
        }
        RelocationFlags::Coff { typ } => {
            let implicit = reloc.has_implicit_addend();
            let raw = typ.0;
            match (arch, raw) {
                // IMAGE_REL_AMD64_ADDR64 (1)
                (AotArch::X86_64, 1) => {
                    let addend = if implicit {
                        read_i64_le(sec_data, reloc_off)
                    } else {
                        reloc.addend()
                    };
                    Ok((AotRelocKind::Abs64, addend))
                }
                // IMAGE_REL_AMD64_REL32 (4) .. REL32_5 (9)
                (AotArch::X86_64, 4..=9) => {
                    let extra = (raw as i64) - 4;
                    let inline = if implicit {
                        read_i32_le(sec_data, reloc_off) as i64
                    } else {
                        reloc.addend()
                    };
                    // COFF REL32 measures from next instruction (patch_va + 4 + extra)
                    let addend = if implicit { inline - 4 - extra } else { inline };
                    Ok((AotRelocKind::Rel32, addend))
                }
                // IMAGE_REL_ARM64_BRANCH26 (3)
                (AotArch::Aarch64, 3) => Ok((AotRelocKind::Arm64Branch26, reloc.addend())),
                // IMAGE_REL_ARM64_PAGEBASE_REL21 (4)
                (AotArch::Aarch64, 4) => Ok((AotRelocKind::Arm64Adrp21, reloc.addend())),
                // IMAGE_REL_ARM64_PAGEOFFSET_12A (6) | 12L (7)
                (AotArch::Aarch64, 6 | 7) => Ok((AotRelocKind::Arm64PageOff12, reloc.addend())),
                // IMAGE_REL_ARM64_ADDR64 (14)
                (AotArch::Aarch64, 14) => {
                    let addend = if implicit {
                        read_i64_le(sec_data, reloc_off)
                    } else {
                        reloc.addend()
                    };
                    Ok((AotRelocKind::Abs64, addend))
                }
                _ => anyhow::bail!("Unsupported COFF {:?} relocation type {}", arch, raw),
            }
        }
        RelocationFlags::MachO {
            r_type,
            r_pcrel: _,
            r_length,
        } => {
            let addend = reloc.addend();
            match arch {
                AotArch::X86_64 => {
                    if r_type == object::macho::X86_64_RELOC_UNSIGNED && r_length == 3 {
                        Ok((AotRelocKind::Abs64, addend))
                    } else if (r_type == object::macho::X86_64_RELOC_SIGNED
                        || r_type == object::macho::X86_64_RELOC_BRANCH
                        || r_type == object::macho::X86_64_RELOC_SIGNED_1
                        || r_type == object::macho::X86_64_RELOC_SIGNED_2
                        || r_type == object::macho::X86_64_RELOC_SIGNED_4)
                        && r_length == 2
                    {
                        Ok((AotRelocKind::Rel32, addend))
                    } else if (r_type == object::macho::X86_64_RELOC_GOT
                        || r_type == object::macho::X86_64_RELOC_GOT_LOAD)
                        && r_length == 2
                    {
                        Ok((AotRelocKind::GotRel32, addend))
                    } else {
                        anyhow::bail!(
                            "Unsupported MachO x86_64 relocation (type={:?}, len={})",
                            r_type,
                            r_length
                        )
                    }
                }
                AotArch::Aarch64 => {
                    if r_type == object::macho::ARM64_RELOC_UNSIGNED && r_length == 3 {
                        Ok((AotRelocKind::Abs64, addend))
                    } else if r_type == object::macho::ARM64_RELOC_BRANCH26 {
                        Ok((AotRelocKind::Arm64Branch26, addend))
                    } else if r_type == object::macho::ARM64_RELOC_PAGE21 {
                        Ok((AotRelocKind::Arm64Adrp21, addend))
                    } else if r_type == object::macho::ARM64_RELOC_PAGEOFF12 {
                        Ok((AotRelocKind::Arm64PageOff12, addend))
                    } else if r_type == object::macho::ARM64_RELOC_GOT_LOAD_PAGE21 {
                        Ok((AotRelocKind::GotArm64Adrp21, addend))
                    } else if r_type == object::macho::ARM64_RELOC_GOT_LOAD_PAGEOFF12 {
                        Ok((AotRelocKind::GotArm64PageOff12, addend))
                    } else {
                        anyhow::bail!(
                            "Unsupported MachO aarch64 relocation (type={:?}, len={})",
                            r_type,
                            r_length
                        )
                    }
                }
            }
        }
        other => anyhow::bail!("Unsupported relocation flags {:?} in {:?}", other, format),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CraneliftBackend;
    use cranelift_codegen::ir::{types, AbiParam, InstBuilder, UserExternalName, UserFuncName};
    use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
    use cranelift_module::{DataDescription, Linkage, Module};
    use eronom_core::aot_payload::AotNativePayload;

    #[test]
    fn test_object_bytes_to_aot_payload_multi_target() {
        for target_opt in [None, Some("windows"), Some("macos"), Some("macos-x86_64")] {
            let mut backend = CraneliftBackend::new("payload_multi", target_opt).unwrap();
            let triple = backend.target_triple.clone();

            let intern_fid = backend
                .declare_runtime_fn("er_aot_intern_str", &[types::I64, types::I64], Some(types::I64))
                .unwrap();
            let println_fid = backend
                .declare_runtime_fn("er_aot_println_val", &[types::I64], None)
                .unwrap();

            let mut data_desc = DataDescription::new();
            data_desc.define(b"cross".to_vec().into_boxed_slice());
            let data_id = backend
                .module
                .declare_data("c_str", Linkage::Local, false, false)
                .unwrap();
            backend.module.define_data(data_id, &data_desc).unwrap();

            let mut sig = backend.module.make_signature();
            sig.returns.push(AbiParam::new(types::I64));
            let main_fid = backend
                .module
                .declare_function("main", Linkage::Export, &sig)
                .unwrap();

            let mut ctx = backend.module.make_context();
            ctx.func.signature = sig;
            ctx.func.name = UserFuncName::User(UserExternalName::new(main_fid.as_u32(), 0));
            let mut fb_ctx = FunctionBuilderContext::new();
            {
                let mut builder = FunctionBuilder::new(&mut ctx.func, &mut fb_ctx);
                let entry = builder.create_block();
                builder.switch_to_block(entry);
                builder.seal_block(entry);

                let gv = backend.module.declare_data_in_func(data_id, builder.func);
                let ptr = builder.ins().symbol_value(types::I64, gv);
                let len = builder.ins().iconst(types::I64, 5);
                let intern_ref = backend.module.declare_func_in_func(intern_fid, builder.func);
                let res = builder.ins().call(intern_ref, &[ptr, len]);
                let val = builder.inst_results(res)[0];
                let println_ref = backend.module.declare_func_in_func(println_fid, builder.func);
                builder.ins().call(println_ref, &[val]);
                let zero = builder.ins().iconst(types::I64, 0);
                builder.ins().return_(&[zero]);
                builder.finalize(backend.module.isa().frontend_config());
            }
            backend.module.define_function(main_fid, &mut ctx).unwrap();
            let obj_bytes = backend.module.finish().emit().unwrap();

            let payload = object_bytes_to_aot_payload(&obj_bytes, &triple).unwrap();
            assert!(!payload.text_bytes.is_empty());
            assert!(!payload.rodata_bytes.is_empty());
            assert!(payload.imports.contains(&"er_aot_intern_str".to_string()));
            assert!(payload.imports.contains(&"er_aot_println_val".to_string()));
            assert!(!payload.relocs.is_empty());

            let encoded = payload.encode();
            let decoded = AotNativePayload::decode(&encoded).unwrap();
            assert_eq!(decoded.imports, payload.imports);
            assert_eq!(decoded.entry_offset, payload.entry_offset);
        }
    }
}

