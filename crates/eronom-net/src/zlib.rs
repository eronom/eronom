//! Safe RAII wrappers around the vendored C `zlib` `1.4` library in `deps/zlib/`.

use std::ffi::{CStr, CString, c_int, c_uint, c_ulong};
use std::ptr::NonNull;

use crate::ffi;

/// Balanced default compression level (`6`) in `zlib`.
pub const ZLIB_DEFAULT_LEVEL: i32 = 6;

/// Maximum compression level (`9`) in `zlib`.
pub const ZLIB_MAX_LEVEL: i32 = 9;

const CHUNK_SIZE: usize = 16384;

/// Framing format for stateful `zlib` compression and decompression streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamFormat {
    /// Raw DEFLATE (RFC 1951), `windowBits = -15`.
    Deflate,
    /// Zlib wrapper (RFC 1950), `windowBits = 15`.
    Zlib,
    /// Gzip wrapper (RFC 1952), `windowBits = 31` (`15 + 16`).
    Gzip,
    /// Auto-detect Zlib or Gzip header on decompression, `windowBits = 47` (`15 + 32`).
    Auto,
}

impl StreamFormat {
    fn deflate_window_bits(self) -> Option<c_int> {
        match self {
            Self::Deflate => Some(-15),
            Self::Zlib => Some(15),
            Self::Gzip => Some(31),
            Self::Auto => None,
        }
    }

    fn inflate_window_bits(self) -> c_int {
        match self {
            Self::Deflate => -15,
            Self::Zlib => 15,
            Self::Gzip => 31,
            Self::Auto => 47,
        }
    }
}

/// Flush mode passed to [`ZlibEncoder::push`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlushMode {
    None,
    Sync,
    Full,
    Finish,
}

impl FlushMode {
    fn as_raw(self) -> c_int {
        match self {
            Self::None => ffi::Z_NO_FLUSH,
            Self::Sync => ffi::Z_SYNC_FLUSH,
            Self::Full => ffi::Z_FULL_FLUSH,
            Self::Finish => ffi::Z_FINISH,
        }
    }
}

struct GzipHeaderBacking {
    header: Box<ffi::GzHeader>,
    name_buf: Option<Vec<u8>>,
    comment_buf: Option<Vec<u8>>,
}

impl GzipHeaderBacking {
    fn new(name: Option<&str>, comment: Option<&str>, time: u32, text: bool) -> Option<Self> {
        let mut name_buf = match name {
            Some(n) => {
                let c = CString::new(n).ok()?;
                Some(c.into_bytes_with_nul())
            }
            None => None,
        };
        let mut comment_buf = match comment {
            Some(c) => {
                let cs = CString::new(c).ok()?;
                Some(cs.into_bytes_with_nul())
            }
            None => None,
        };

        let mut header = Box::new(ffi::GzHeader {
            text: if text { 1 } else { 0 },
            time: time as c_ulong,
            os: 255,
            ..ffi::GzHeader::default()
        });
        if let Some(ref mut buf) = name_buf {
            header.name = buf.as_mut_ptr();
        }
        if let Some(ref mut buf) = comment_buf {
            header.comment = buf.as_mut_ptr();
        }

        Some(Self {
            header,
            name_buf,
            comment_buf,
        })
    }

    fn header_mut_ptr(&mut self) -> *mut ffi::GzHeader {
        if let Some(ref mut buf) = self.name_buf {
            self.header.name = buf.as_mut_ptr();
        }
        if let Some(ref mut buf) = self.comment_buf {
            self.header.comment = buf.as_mut_ptr();
        }
        &mut *self.header
    }
}

/// Returns the version string reported by the vendored `zlib` C library (`"1.4"`).
pub fn zlib_version() -> &'static str {
    let ptr = unsafe { ffi::zlibVersion() };
    if ptr.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().unwrap_or("")
}

/// Stateful incremental `zlib` compressor (`z_stream`).
pub struct ZlibEncoder {
    strm: Box<ffi::ZStream>,
    format: StreamFormat,
    initialized: bool,
    finished: bool,
    gzip_header: Option<Box<GzipHeaderBacking>>,
}

impl ZlibEncoder {
    /// Creates a new streaming encoder for `format` (`Deflate`, `Zlib`, or `Gzip`) and `level`.
    pub fn new(format: StreamFormat, level: i32) -> Option<Self> {
        let window_bits = format.deflate_window_bits()?;
        Self::with_params(format, level, window_bits, 8, ffi::Z_DEFAULT_STRATEGY)
    }

    /// Creates a streaming encoder with explicit `window_bits`, `mem_level`, and `strategy`.
    pub fn with_params(
        format: StreamFormat,
        level: i32,
        window_bits: i32,
        mem_level: i32,
        strategy: i32,
    ) -> Option<Self> {
        let _ = format.deflate_window_bits()?;
        let clamped_level = if level < 0 {
            ffi::Z_DEFAULT_COMPRESSION
        } else {
            level.clamp(0, ZLIB_MAX_LEVEL) as c_int
        };
        let mut strm = Box::<ffi::ZStream>::default();
        let rc = unsafe {
            ffi::deflateInit2_(
                &mut *strm,
                clamped_level,
                ffi::Z_DEFLATED,
                window_bits as c_int,
                mem_level.clamp(1, 9) as c_int,
                strategy as c_int,
                ffi::ZLIB_VERSION_CSTR.as_ptr() as *const _,
                std::mem::size_of::<ffi::ZStream>() as c_int,
            )
        };
        if rc != ffi::Z_OK {
            return None;
        }
        Some(Self {
            strm,
            format,
            initialized: true,
            finished: false,
            gzip_header: None,
        })
    }

    /// Configures a preset compression dictionary before any compressed output is emitted.
    pub fn set_dictionary(&mut self, dict: &[u8]) -> bool {
        if !self.initialized || self.finished || dict.is_empty() {
            return false;
        }
        let Ok(len) = c_uint::try_from(dict.len()) else {
            return false;
        };
        let rc = unsafe { ffi::deflateSetDictionary(&mut *self.strm, dict.as_ptr(), len) };
        rc == ffi::Z_OK
    }

    /// Attaches custom gzip metadata headers (only valid for [`StreamFormat::Gzip`] before `push`).
    pub fn set_gzip_header(
        &mut self,
        name: Option<&str>,
        comment: Option<&str>,
        time: u32,
        text: bool,
    ) -> bool {
        if !self.initialized || self.finished || self.format != StreamFormat::Gzip {
            return false;
        }
        let Some(backing) = GzipHeaderBacking::new(name, comment, time, text) else {
            return false;
        };
        let mut boxed = Box::new(backing);
        let rc = unsafe { ffi::deflateSetHeader(&mut *self.strm, boxed.header_mut_ptr()) };
        if rc == ffi::Z_OK {
            self.gzip_header = Some(boxed);
            true
        } else {
            false
        }
    }

    /// Returns an upper bound on compressed output size for a single-pass `Z_FINISH` call.
    pub fn compress_bound(&mut self, input_len: usize) -> usize {
        if !self.initialized {
            return 0;
        }
        unsafe { ffi::deflateBound_z(&mut *self.strm, input_len) }
    }

    /// Feeds `input` into the compressor using `flush` and returns all emitted bytes.
    pub fn push(&mut self, input: &[u8], flush: FlushMode) -> Option<Vec<u8>> {
        if !self.initialized {
            return None;
        }
        if self.finished {
            return if input.is_empty() && flush == FlushMode::Finish {
                Some(Vec::new())
            } else {
                None
            };
        }
        if input.is_empty() && flush == FlushMode::None {
            return Some(Vec::new());
        }

        let mut out = Vec::new();
        let mut buf = [0u8; CHUNK_SIZE];
        let mut offset = 0usize;
        let max_chunk = c_uint::MAX as usize;

        loop {
            let remaining = input.len() - offset;
            let step_len = remaining.min(max_chunk);
            let is_last_slice = offset + step_len == input.len();
            let step_flush = if is_last_slice {
                flush.as_raw()
            } else {
                ffi::Z_NO_FLUSH
            };

            self.strm.next_in = if step_len == 0 {
                NonNull::<u8>::dangling().as_ptr()
            } else {
                unsafe { input.as_ptr().add(offset) }
            };
            self.strm.avail_in = step_len as c_uint;
            offset += step_len;

            loop {
                self.strm.next_out = buf.as_mut_ptr();
                self.strm.avail_out = buf.len() as c_uint;
                let rc = unsafe { ffi::deflate(&mut *self.strm, step_flush) };
                if rc == ffi::Z_STREAM_ERROR || rc == ffi::Z_MEM_ERROR || rc == ffi::Z_DATA_ERROR {
                    return None;
                }
                let produced = buf.len() - (self.strm.avail_out as usize);
                if produced > 0 {
                    out.extend_from_slice(&buf[..produced]);
                }
                if rc == ffi::Z_STREAM_END {
                    if is_last_slice && flush == FlushMode::Finish {
                        self.finished = true;
                    }
                    break;
                }
                if rc == ffi::Z_BUF_ERROR && self.strm.avail_in == 0 && produced == 0 {
                    break;
                }
                if self.strm.avail_out > 0 && self.strm.avail_in == 0 {
                    if is_last_slice && flush == FlushMode::Finish {
                        continue;
                    }
                    break;
                }
            }

            if is_last_slice {
                break;
            }
        }

        Some(out)
    }

    /// Finalizes the compressed stream with `Z_FINISH` and returns the remaining trailer bytes.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        self.push(&[], FlushMode::Finish)
    }

    /// Resets the encoder state for reuse without reallocating internal compression tables.
    pub fn reset(&mut self) -> bool {
        if !self.initialized {
            return false;
        }
        let rc = unsafe { ffi::deflateReset(&mut *self.strm) };
        if rc != ffi::Z_OK {
            return false;
        }
        self.finished = false;
        // zlib 1.4 resets gzip headers back to defaults inside deflateReset().
        if let Some(ref mut hdr) = self.gzip_header {
            let hdr_rc = unsafe { ffi::deflateSetHeader(&mut *self.strm, hdr.header_mut_ptr()) };
            if hdr_rc != ffi::Z_OK {
                return false;
            }
        }
        true
    }

    /// Returns whether the stream has reached `Z_STREAM_END`.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Returns the running Adler-32 or CRC-32 checksum maintained in `z_stream.adler`.
    pub fn checksum(&self) -> u32 {
        self.strm.adler as u32
    }
}

impl Drop for ZlibEncoder {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                ffi::deflateEnd(&mut *self.strm);
            }
            self.initialized = false;
        }
    }
}

/// Captured gzip header metadata populated when header inspection is enabled.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GzipHeaderMetadata {
    pub text: bool,
    pub time: u32,
    pub xflags: i32,
    pub os: i32,
    pub name: Option<String>,
    pub comment: Option<String>,
    pub hcrc: bool,
    pub done: i32,
}

struct GzipReadHeaderBacking {
    header: Box<ffi::GzHeader>,
    name_buf: Vec<u8>,
    comment_buf: Vec<u8>,
}

impl GzipReadHeaderBacking {
    fn new() -> Self {
        let mut name_buf = vec![0u8; 512];
        let mut comment_buf = vec![0u8; 512];
        let header = Box::new(ffi::GzHeader {
            name: name_buf.as_mut_ptr(),
            name_max: name_buf.len() as c_uint,
            comment: comment_buf.as_mut_ptr(),
            comm_max: comment_buf.len() as c_uint,
            ..ffi::GzHeader::default()
        });
        Self {
            header,
            name_buf,
            comment_buf,
        }
    }

    fn header_mut_ptr(&mut self) -> *mut ffi::GzHeader {
        self.header.name = self.name_buf.as_mut_ptr();
        self.header.name_max = self.name_buf.len() as c_uint;
        self.header.comment = self.comment_buf.as_mut_ptr();
        self.header.comm_max = self.comment_buf.len() as c_uint;
        &mut *self.header
    }

    fn to_metadata(&self) -> GzipHeaderMetadata {
        let name = if !self.header.name.is_null() {
            let nul_pos = self
                .name_buf
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(self.name_buf.len());
            Some(String::from_utf8_lossy(&self.name_buf[..nul_pos]).to_string())
        } else {
            None
        };
        let comment = if !self.header.comment.is_null() {
            let nul_pos = self
                .comment_buf
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(self.comment_buf.len());
            Some(String::from_utf8_lossy(&self.comment_buf[..nul_pos]).to_string())
        } else {
            None
        };
        GzipHeaderMetadata {
            text: self.header.text != 0,
            time: self.header.time as u32,
            xflags: self.header.xflags,
            os: self.header.os,
            name,
            comment,
            hcrc: self.header.hcrc != 0,
            done: self.header.done,
        }
    }
}

/// Stateful incremental `zlib` decompressor (`z_stream`) with bounded output enforcement.
pub struct ZlibDecoder {
    strm: Box<ffi::ZStream>,
    format: StreamFormat,
    max_output: usize,
    total_written: usize,
    initialized: bool,
    member_ended: bool,
    dictionary: Option<Vec<u8>>,
    raw_dict_applied: bool,
    gzip_header: Option<Box<GzipReadHeaderBacking>>,
}

impl ZlibDecoder {
    /// Creates a streaming decoder for `format`, enforcing a strict `max_output` byte ceiling.
    pub fn new(format: StreamFormat, max_output: usize) -> Option<Self> {
        let mut strm = Box::<ffi::ZStream>::default();
        let rc = unsafe {
            ffi::inflateInit2_(
                &mut *strm,
                format.inflate_window_bits(),
                ffi::ZLIB_VERSION_CSTR.as_ptr() as *const _,
                std::mem::size_of::<ffi::ZStream>() as c_int,
            )
        };
        if rc != ffi::Z_OK {
            return None;
        }
        Some(Self {
            strm,
            format,
            max_output,
            total_written: 0,
            initialized: true,
            member_ended: false,
            dictionary: None,
            raw_dict_applied: false,
            gzip_header: None,
        })
    }

    /// Enables capturing gzip header fields (`name`, `comment`, `time`, `text`) on `Gzip`/`Auto` streams.
    pub fn enable_gzip_header_capture(&mut self) -> bool {
        if !self.initialized || !matches!(self.format, StreamFormat::Gzip | StreamFormat::Auto) {
            return false;
        }
        let mut backing = Box::new(GzipReadHeaderBacking::new());
        let rc = unsafe { ffi::inflateGetHeader(&mut *self.strm, backing.header_mut_ptr()) };
        if rc == ffi::Z_OK {
            self.gzip_header = Some(backing);
            true
        } else {
            false
        }
    }

    /// Returns captured gzip header metadata once header parsing completes (`done == 1`).
    pub fn gzip_header(&self) -> Option<GzipHeaderMetadata> {
        let backing = self.gzip_header.as_ref()?;
        if backing.header.done == 1 {
            Some(backing.to_metadata())
        } else {
            None
        }
    }

    /// Configures a preset decompression dictionary.
    pub fn set_dictionary(&mut self, dict: &[u8]) -> bool {
        if !self.initialized || dict.is_empty() {
            return false;
        }
        let Ok(len) = c_uint::try_from(dict.len()) else {
            return false;
        };
        self.dictionary = Some(dict.to_vec());
        if self.format == StreamFormat::Deflate && !self.raw_dict_applied {
            let rc = unsafe { ffi::inflateSetDictionary(&mut *self.strm, dict.as_ptr(), len) };
            if rc != ffi::Z_OK {
                return false;
            }
            self.raw_dict_applied = true;
        }
        true
    }

    fn allows_concatenated_members(&self) -> bool {
        matches!(self.format, StreamFormat::Gzip | StreamFormat::Auto)
    }

    /// Feeds compressed `input` bytes into the decoder and returns newly decompressed bytes.
    pub fn push(&mut self, input: &[u8]) -> Option<Vec<u8>> {
        if !self.initialized {
            return None;
        }
        if input.is_empty() {
            return Some(Vec::new());
        }

        if self.member_ended {
            if self.allows_concatenated_members() {
                if !self.reset_internal() {
                    return None;
                }
            } else {
                return None;
            }
        }

        let mut out = Vec::new();
        let mut buf = [0u8; CHUNK_SIZE];
        let mut offset = 0usize;
        let max_chunk = c_uint::MAX as usize;

        while offset < input.len() {
            let step_len = (input.len() - offset).min(max_chunk);
            self.strm.next_in = unsafe { input.as_ptr().add(offset) };
            self.strm.avail_in = step_len as c_uint;
            offset += step_len;

            loop {
                self.strm.next_out = buf.as_mut_ptr();
                self.strm.avail_out = buf.len() as c_uint;
                let rc = unsafe { ffi::inflate(&mut *self.strm, ffi::Z_NO_FLUSH) };

                let produced = buf.len() - (self.strm.avail_out as usize);
                if produced > 0 {
                    let next_total = self.total_written.checked_add(produced)?;
                    if next_total > self.max_output {
                        return None;
                    }
                    self.total_written = next_total;
                    out.extend_from_slice(&buf[..produced]);
                }

                if rc == ffi::Z_NEED_DICT {
                    let Some(ref dict) = self.dictionary else {
                        return None;
                    };
                    let Ok(dict_len) = c_uint::try_from(dict.len()) else {
                        return None;
                    };
                    let drc = unsafe {
                        ffi::inflateSetDictionary(&mut *self.strm, dict.as_ptr(), dict_len)
                    };
                    if drc != ffi::Z_OK {
                        return None;
                    }
                    continue;
                }

                if rc == ffi::Z_STREAM_END {
                    self.member_ended = true;
                    if self.strm.avail_in > 0 {
                        if self.allows_concatenated_members() {
                            if !self.reset_internal() {
                                return None;
                            }
                            continue;
                        }
                        return None;
                    }
                    break;
                }

                if rc == ffi::Z_DATA_ERROR
                    || rc == ffi::Z_MEM_ERROR
                    || rc == ffi::Z_STREAM_ERROR
                    || rc == ffi::Z_VERSION_ERROR
                {
                    return None;
                }

                if rc == ffi::Z_BUF_ERROR && self.strm.avail_in == 0 && produced == 0 {
                    break;
                }

                if self.strm.avail_out > 0 && self.strm.avail_in == 0 {
                    break;
                }
            }
        }

        Some(out)
    }

    /// Verifies that the stream reached a clean trailer/end boundary and flushes remaining output.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        if !self.initialized {
            return None;
        }
        if self.member_ended {
            return Some(Vec::new());
        }

        let mut out = Vec::new();
        let mut buf = [0u8; CHUNK_SIZE];
        self.strm.next_in = NonNull::<u8>::dangling().as_ptr();
        self.strm.avail_in = 0;

        loop {
            self.strm.next_out = buf.as_mut_ptr();
            self.strm.avail_out = buf.len() as c_uint;
            let rc = unsafe { ffi::inflate(&mut *self.strm, ffi::Z_FINISH) };
            let produced = buf.len() - (self.strm.avail_out as usize);
            if produced > 0 {
                let next_total = self.total_written.checked_add(produced)?;
                if next_total > self.max_output {
                    return None;
                }
                self.total_written = next_total;
                out.extend_from_slice(&buf[..produced]);
            }
            if rc == ffi::Z_STREAM_END {
                self.member_ended = true;
                return Some(out);
            }
            if rc == ffi::Z_OK && self.strm.avail_out == 0 {
                continue;
            }
            return None;
        }
    }

    fn reset_internal(&mut self) -> bool {
        let rc = unsafe { ffi::inflateReset(&mut *self.strm) };
        if rc != ffi::Z_OK {
            return false;
        }
        self.member_ended = false;
        self.raw_dict_applied = false;
        if let Some(ref mut hdr) = self.gzip_header {
            let hrc = unsafe { ffi::inflateGetHeader(&mut *self.strm, hdr.header_mut_ptr()) };
            if hrc != ffi::Z_OK {
                return false;
            }
        }
        if self.format == StreamFormat::Deflate {
            if let Some(ref dict) = self.dictionary {
                if let Ok(len) = c_uint::try_from(dict.len()) {
                    let drc = unsafe {
                        ffi::inflateSetDictionary(&mut *self.strm, dict.as_ptr(), len)
                    };
                    if drc != ffi::Z_OK {
                        return false;
                    }
                    self.raw_dict_applied = true;
                }
            }
        }
        true
    }

    /// Resets the decoder for reuse, resetting output byte counters and optional dictionary.
    pub fn reset(&mut self, dictionary: Option<&[u8]>) -> bool {
        if !self.initialized {
            return false;
        }
        if let Some(dict) = dictionary {
            if dict.is_empty() {
                self.dictionary = None;
            } else {
                self.dictionary = Some(dict.to_vec());
            }
        }
        self.total_written = 0;
        self.reset_internal()
    }

    /// Returns `true` when the stream has reached `Z_STREAM_END`.
    pub fn is_finished(&self) -> bool {
        self.member_ended
    }

    /// Returns total uncompressed bytes emitted across all `push`/`finish` calls since reset.
    pub fn total_written(&self) -> usize {
        self.total_written
    }
}

impl Drop for ZlibDecoder {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                ffi::inflateEnd(&mut *self.strm);
            }
            self.initialized = false;
        }
    }
}

/// Compresses `input` in a single streaming pass using `format` and `level`.
pub fn compress_stream_oneshot(input: &[u8], format: StreamFormat, level: i32) -> Option<Vec<u8>> {
    let mut enc = ZlibEncoder::new(format, level)?;
    enc.push(input, FlushMode::Finish)
}

/// Decompresses `encoded` using `format` while enforcing `max_output`.
pub fn decompress_stream_oneshot(
    encoded: &[u8],
    format: StreamFormat,
    max_output: usize,
) -> Option<Vec<u8>> {
    if encoded.is_empty() {
        return None;
    }
    let mut dec = ZlibDecoder::new(format, max_output)?;
    let mut out = dec.push(encoded)?;
    let tail = dec.finish()?;
    out.extend_from_slice(&tail);
    Some(out)
}

/// Compresses `input` with a preset `dictionary` (`Deflate` or `Zlib` format).
pub fn compress_with_dict(
    input: &[u8],
    dictionary: &[u8],
    format: StreamFormat,
    level: i32,
) -> Option<Vec<u8>> {
    if !matches!(format, StreamFormat::Deflate | StreamFormat::Zlib) {
        return None;
    }
    let mut enc = ZlibEncoder::new(format, level)?;
    if !dictionary.is_empty() && !enc.set_dictionary(dictionary) {
        return None;
    }
    enc.push(input, FlushMode::Finish)
}

/// Decompresses `encoded` using a preset `dictionary` (`Deflate` or `Zlib` format) within `max_output`.
pub fn decompress_with_dict(
    encoded: &[u8],
    dictionary: &[u8],
    format: StreamFormat,
    max_output: usize,
) -> Option<Vec<u8>> {
    if encoded.is_empty() || !matches!(format, StreamFormat::Deflate | StreamFormat::Zlib) {
        return None;
    }
    let mut dec = ZlibDecoder::new(format, max_output)?;
    if !dictionary.is_empty() && !dec.set_dictionary(dictionary) {
        return None;
    }
    let mut out = dec.push(encoded)?;
    let tail = dec.finish()?;
    out.extend_from_slice(&tail);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_zlib_version_is_1_4() {
        assert_eq!(zlib_version(), "1.4");
    }

    #[test]
    fn test_streaming_incremental_roundtrips_all_formats() {
        let payload = b"Eronom streaming zlib 1.4 verification payload repeated across multiple chunks! ".repeat(24);
        for fmt in [StreamFormat::Deflate, StreamFormat::Zlib, StreamFormat::Gzip] {
            let mut enc = ZlibEncoder::new(fmt, ZLIB_DEFAULT_LEVEL).expect("create encoder");
            let mut compressed = Vec::new();
            for chunk in payload.chunks(37) {
                compressed.extend_from_slice(&enc.push(chunk, FlushMode::Sync).expect("push"));
            }
            compressed.extend_from_slice(&enc.finish().expect("finish"));
            assert!(enc.is_finished());

            let mut dec = ZlibDecoder::new(fmt, payload.len() + 128).expect("create decoder");
            let mut decoded = Vec::new();
            for chunk in compressed.chunks(19) {
                decoded.extend_from_slice(&dec.push(chunk).expect("decode push"));
            }
            decoded.extend_from_slice(&dec.finish().expect("decode finish"));
            assert!(dec.is_finished());
            assert_eq!(decoded, payload);
        }
    }

    #[test]
    fn test_raw_deflate_exact_output_boundary_returns_stream_end_in_1_4() {
        let input = b"Exact output buffer boundary check for zlib 1.4 raw deflate Z_STREAM_END!";
        let compressed =
            compress_stream_oneshot(input, StreamFormat::Deflate, ZLIB_DEFAULT_LEVEL).unwrap();

        // Direct FFI test with exact compressed byte size as avail_out to verify zlib 1.4 Z_STREAM_END.
        let mut strm = ffi::ZStream::default();
        let rc = unsafe {
            ffi::deflateInit2_(
                &mut strm,
                ZLIB_DEFAULT_LEVEL,
                ffi::Z_DEFLATED,
                -15,
                8,
                ffi::Z_DEFAULT_STRATEGY,
                ffi::ZLIB_VERSION_CSTR.as_ptr() as *const _,
                std::mem::size_of::<ffi::ZStream>() as c_int,
            )
        };
        assert_eq!(rc, ffi::Z_OK);

        let mut exact_out = vec![0u8; compressed.len()];
        strm.next_in = input.as_ptr();
        strm.avail_in = input.len() as c_uint;
        strm.next_out = exact_out.as_mut_ptr();
        strm.avail_out = exact_out.len() as c_uint;
        let finish_rc = unsafe { ffi::deflate(&mut strm, ffi::Z_FINISH) };
        unsafe { ffi::deflateEnd(&mut strm) };

        assert_eq!(finish_rc, ffi::Z_STREAM_END);
        assert_eq!(exact_out, compressed);

        let restored =
            decompress_stream_oneshot(&exact_out, StreamFormat::Deflate, input.len() + 16).unwrap();
        assert_eq!(restored, input);
    }

    #[test]
    fn test_multi_member_gzip_across_chunks_and_max_output_cap() {
        let part1 = compress_stream_oneshot(b"first member ", StreamFormat::Gzip, 6).unwrap();
        let part2 = compress_stream_oneshot(b"second member", StreamFormat::Gzip, 9).unwrap();
        let mut combined = Vec::with_capacity(part1.len() + part2.len());
        combined.extend_from_slice(&part1);
        combined.extend_from_slice(&part2);

        let mut dec = ZlibDecoder::new(StreamFormat::Gzip, 256).unwrap();
        let mut out = Vec::new();
        for chunk in combined.chunks(5) {
            out.extend_from_slice(&dec.push(chunk).unwrap());
        }
        out.extend_from_slice(&dec.finish().unwrap());
        assert_eq!(out, b"first member second member");

        assert!(decompress_stream_oneshot(&combined, StreamFormat::Gzip, 10).is_none());
    }

    #[test]
    fn test_preset_dictionary_and_gzip_header_roundtrip() {
        let dict = b"{\"status\":\"ok\",\"service\":\"eronom\",\"version\":";
        let payload = b"{\"status\":\"ok\",\"service\":\"eronom\",\"version\":14}";

        let compressed_zl =
            compress_with_dict(payload, dict, StreamFormat::Zlib, 6).expect("dict zlib compress");
        let plain_zl =
            compress_stream_oneshot(payload, StreamFormat::Zlib, 6).expect("plain zlib compress");
        assert!(compressed_zl.len() < plain_zl.len());
        assert!(decompress_with_dict(&compressed_zl, b"wrong-dict", StreamFormat::Zlib, 256).is_none());
        assert_eq!(
            decompress_with_dict(&compressed_zl, dict, StreamFormat::Zlib, 256).as_deref(),
            Some(&payload[..])
        );

        let compressed_df =
            compress_with_dict(payload, dict, StreamFormat::Deflate, 6).expect("dict raw compress");
        assert_eq!(
            decompress_with_dict(&compressed_df, dict, StreamFormat::Deflate, 256).as_deref(),
            Some(&payload[..])
        );

        let mut enc = ZlibEncoder::new(StreamFormat::Gzip, 6).unwrap();
        assert!(enc.set_gzip_header(Some("payload.txt"), Some("eronom-test"), 1700000000, true));
        let gz = enc.push(payload, FlushMode::Finish).unwrap();

        let mut dec = ZlibDecoder::new(StreamFormat::Gzip, 256).unwrap();
        assert!(dec.enable_gzip_header_capture());
        let mut decoded = dec.push(&gz).unwrap();
        decoded.extend_from_slice(&dec.finish().unwrap());
        assert_eq!(decoded, payload);
        let hdr = dec.gzip_header().expect("captured gzip header");
        assert_eq!(hdr.name.as_deref(), Some("payload.txt"));
        assert_eq!(hdr.comment.as_deref(), Some("eronom-test"));
        assert_eq!(hdr.time, 1700000000);
        assert!(hdr.text);

        // Verify reset() preserves configured header across resets (zlib 1.4 re-applies header).
        assert!(enc.reset());
        let gz2 = enc.push(payload, FlushMode::Finish).unwrap();
        assert!(dec.reset(None));
        let mut decoded2 = dec.push(&gz2).unwrap();
        decoded2.extend_from_slice(&dec.finish().unwrap());
        assert_eq!(decoded2, payload);
        let hdr2 = dec.gzip_header().expect("re-applied gzip header");
        assert_eq!(hdr2.name.as_deref(), Some("payload.txt"));
    }

    #[test]
    fn test_truncated_and_malformed_streams_fail_cleanly() {
        let valid_gz = compress_stream_oneshot(b"hello world", StreamFormat::Gzip, 6).unwrap();
        assert!(decompress_stream_oneshot(&valid_gz[..valid_gz.len() - 4], StreamFormat::Gzip, 256).is_none());
        assert!(decompress_stream_oneshot(&[0x1f, 0x8b, 0x08, 0xff], StreamFormat::Gzip, 256).is_none());
        assert!(decompress_stream_oneshot(&[0x78, 0x9c, 0xff, 0xff], StreamFormat::Zlib, 256).is_none());
        assert!(decompress_stream_oneshot(&[], StreamFormat::Deflate, 256).is_none());
    }
}
