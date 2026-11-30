//! Binary wire format for relocatable Cranelift AOT machine-code payloads (`ERONOM_AOT_v1`).
//! Shared between `eronom-cranelift` (serializer) and `eronom-gc-stub` (loader).

pub const AOT_PAYLOAD_MAGIC: &[u8; 16] = b"ERONOM_AOT_v1\0\0\0";

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AotArch {
    X86_64 = 1,
    Aarch64 = 2,
}

impl AotArch {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::X86_64),
            2 => Some(Self::Aarch64),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AotSec {
    Text = 0,
    Rodata = 1,
    Data = 2,
}

impl AotSec {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Text),
            1 => Some(Self::Rodata),
            2 => Some(Self::Data),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AotTargetKind {
    Text = 0,
    Rodata = 1,
    Data = 2,
    Import = 3,
}

impl AotTargetKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Text),
            1 => Some(Self::Rodata),
            2 => Some(Self::Data),
            3 => Some(Self::Import),
            _ => None,
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AotRelocKind {
    Abs64 = 1,
    Rel32 = 2,
    GotRel32 = 3,
    Arm64Branch26 = 4,
    Arm64Adrp21 = 5,
    Arm64PageOff12 = 6,
    GotArm64Adrp21 = 7,
    GotArm64PageOff12 = 8,
}

impl AotRelocKind {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Abs64),
            2 => Some(Self::Rel32),
            3 => Some(Self::GotRel32),
            4 => Some(Self::Arm64Branch26),
            5 => Some(Self::Arm64Adrp21),
            6 => Some(Self::Arm64PageOff12),
            7 => Some(Self::GotArm64Adrp21),
            8 => Some(Self::GotArm64PageOff12),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AotReloc {
    pub patch_sec: AotSec,
    pub patch_offset: u64,
    pub kind: AotRelocKind,
    pub target_kind: AotTargetKind,
    pub target_index: u64,
    pub addend: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AotNativePayload {
    pub arch: AotArch,
    pub entry_offset: u64,
    pub text_bytes: Vec<u8>,
    pub rodata_bytes: Vec<u8>,
    pub data_bytes: Vec<u8>,
    pub imports: Vec<String>,
    pub relocs: Vec<AotReloc>,
}

struct Cursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        if self.pos >= self.bytes.len() {
            return Err("Unexpected EOF reading u8".into());
        }
        let v = self.bytes[self.pos];
        self.pos += 1;
        Ok(v)
    }

    fn read_u32(&mut self) -> Result<u32, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("Unexpected EOF reading u32".into());
        }
        let v = u32::from_le_bytes(self.bytes[self.pos..self.pos + 4].try_into().unwrap());
        self.pos += 4;
        Ok(v)
    }

    fn read_u64(&mut self) -> Result<u64, String> {
        if self.pos + 8 > self.bytes.len() {
            return Err("Unexpected EOF reading u64".into());
        }
        let v = u64::from_le_bytes(self.bytes[self.pos..self.pos + 8].try_into().unwrap());
        self.pos += 8;
        Ok(v)
    }

    fn read_i64(&mut self) -> Result<i64, String> {
        Ok(self.read_u64()? as i64)
    }

    fn read_bytes(&mut self, len: usize) -> Result<Vec<u8>, String> {
        if self.pos + len > self.bytes.len() {
            return Err("Unexpected EOF reading byte slice".into());
        }
        let out = self.bytes[self.pos..self.pos + len].to_vec();
        self.pos += len;
        Ok(out)
    }
}

impl AotNativePayload {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            64 + self.text_bytes.len() + self.rodata_bytes.len() + self.data_bytes.len(),
        );
        out.extend_from_slice(&1u32.to_le_bytes()); // format version 1
        out.push(self.arch as u8);
        out.extend_from_slice(&self.entry_offset.to_le_bytes());

        out.extend_from_slice(&(self.text_bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.text_bytes);

        out.extend_from_slice(&(self.rodata_bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.rodata_bytes);

        out.extend_from_slice(&(self.data_bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(&self.data_bytes);

        out.extend_from_slice(&(self.imports.len() as u32).to_le_bytes());
        for sym in &self.imports {
            let sb = sym.as_bytes();
            out.extend_from_slice(&(sb.len() as u32).to_le_bytes());
            out.extend_from_slice(sb);
        }

        out.extend_from_slice(&(self.relocs.len() as u32).to_le_bytes());
        for rel in &self.relocs {
            out.push(rel.patch_sec as u8);
            out.push(rel.kind as u8);
            out.push(rel.target_kind as u8);
            out.extend_from_slice(&rel.patch_offset.to_le_bytes());
            out.extend_from_slice(&rel.target_index.to_le_bytes());
            out.extend_from_slice(&rel.addend.to_le_bytes());
        }

        out
    }

    pub fn decode(data: &[u8]) -> Result<Self, String> {
        let mut c = Cursor::new(data);
        let version = c.read_u32()?;
        if version != 1 {
            return Err(format!("Unsupported AOT payload version: {}", version));
        }
        let arch = AotArch::from_u8(c.read_u8()?)
            .ok_or_else(|| "Invalid AOT payload architecture".to_string())?;
        let entry_offset = c.read_u64()?;

        let text_len = c.read_u64()? as usize;
        let text_bytes = c.read_bytes(text_len)?;

        let rodata_len = c.read_u64()? as usize;
        let rodata_bytes = c.read_bytes(rodata_len)?;

        let data_len = c.read_u64()? as usize;
        let data_bytes = c.read_bytes(data_len)?;

        let import_count = c.read_u32()? as usize;
        let mut imports = Vec::with_capacity(import_count);
        for _ in 0..import_count {
            let slen = c.read_u32()? as usize;
            let sb = c.read_bytes(slen)?;
            let name = String::from_utf8(sb).map_err(|e| format!("Invalid UTF-8 import: {}", e))?;
            imports.push(name);
        }

        let reloc_count = c.read_u32()? as usize;
        let mut relocs = Vec::with_capacity(reloc_count);
        for _ in 0..reloc_count {
            let patch_sec = AotSec::from_u8(c.read_u8()?)
                .ok_or_else(|| "Invalid relocation patch section".to_string())?;
            let kind = AotRelocKind::from_u8(c.read_u8()?)
                .ok_or_else(|| "Invalid relocation kind".to_string())?;
            let target_kind = AotTargetKind::from_u8(c.read_u8()?)
                .ok_or_else(|| "Invalid relocation target kind".to_string())?;
            let patch_offset = c.read_u64()?;
            let target_index = c.read_u64()?;
            let addend = c.read_i64()?;
            relocs.push(AotReloc {
                patch_sec,
                patch_offset,
                kind,
                target_kind,
                target_index,
                addend,
            });
        }

        Ok(Self {
            arch,
            entry_offset,
            text_bytes,
            rodata_bytes,
            data_bytes,
            imports,
            relocs,
        })
    }

    /// Wraps encoded payload bytes with trailing length and `ERONOM_AOT_v1` footer for stub packaging.
    pub fn append_to_stub(&self, stub_bytes: &[u8]) -> Vec<u8> {
        let encoded = self.encode();
        let len_bytes = (encoded.len() as u64).to_le_bytes();
        let mut out = Vec::with_capacity(stub_bytes.len() + encoded.len() + 24);
        out.extend_from_slice(stub_bytes);
        out.extend_from_slice(&encoded);
        out.extend_from_slice(&len_bytes);
        out.extend_from_slice(AOT_PAYLOAD_MAGIC);
        out
    }

    /// Reads an embedded `AotNativePayload` from the footer of an executable image, if present.
    pub fn extract_from_executable_bytes(exe_bytes: &[u8]) -> Result<Option<Self>, String> {
        if exe_bytes.len() < 24 {
            return Ok(None);
        }
        let magic_start = exe_bytes.len() - 16;
        if &exe_bytes[magic_start..] != AOT_PAYLOAD_MAGIC {
            return Ok(None);
        }
        let len_start = magic_start - 8;
        let payload_len =
            u64::from_le_bytes(exe_bytes[len_start..magic_start].try_into().unwrap()) as usize;
        if payload_len > len_start {
            return Err("Corrupted AOT payload length in executable footer".into());
        }
        let payload_start = len_start - payload_len;
        let payload = Self::decode(&exe_bytes[payload_start..len_start])?;
        Ok(Some(payload))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_aot_payload_roundtrip_and_stub_footer() {
        let payload = AotNativePayload {
            arch: AotArch::X86_64,
            entry_offset: 16,
            text_bytes: vec![0x48, 0x31, 0xc0, 0xc3],
            rodata_bytes: b"hello\0".to_vec(),
            data_bytes: vec![0u8; 16],
            imports: vec!["er_aot_init".into(), "er_aot_println_val".into()],
            relocs: vec![AotReloc {
                patch_sec: AotSec::Text,
                patch_offset: 8,
                kind: AotRelocKind::Rel32,
                target_kind: AotTargetKind::Import,
                target_index: 1,
                addend: -4,
            }],
        };

        let stub = b"FAKE_STUB_HEADER";
        let image = payload.append_to_stub(stub);
        let decoded = AotNativePayload::extract_from_executable_bytes(&image)
            .expect("footer decode should succeed")
            .expect("payload should be present");
        assert_eq!(decoded, payload);
        assert!(
            AotNativePayload::extract_from_executable_bytes(stub)
                .unwrap()
                .is_none()
        );
    }
}

