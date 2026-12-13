//! Safe RAII wrappers around the vendored C `zstd` `v1.6.0` library in `deps/zstd/`.

use std::cell::RefCell;
use std::ffi::{CStr, c_int, c_uint, c_void};
use std::ptr::NonNull;

use crate::ffi;
use crate::zlib::FlushMode;

/// Fast HTTP runtime compression level (`3`, default balanced speed/ratio in `zstd`).
pub const ZSTD_FAST_LEVEL: i32 = 3;

/// High-ratio compression level (`19`) used for build-time `.zst` static sidecars.
pub const ZSTD_MAX_LEVEL: i32 = 19;

/// Minimum payload threshold before applying automatic HTTP response compression.
const MIN_COMPRESS_INPUT_BYTES: usize = 256;

const STREAM_CHUNK_SIZE: usize = 16384;
const MIN_TRAIN_DICT_BYTES: usize = 256;

struct CCtxGuard(*mut c_void);

impl Drop for CCtxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::ZSTD_freeCCtx(self.0);
            }
        }
    }
}

struct DCtxGuard(*mut c_void);

impl Drop for DCtxGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                ffi::ZSTD_freeDCtx(self.0);
            }
        }
    }
}

thread_local! {
    static THREAD_CCTX: RefCell<Option<CCtxGuard>> = const { RefCell::new(None) };
    static THREAD_DCTX: RefCell<Option<DCtxGuard>> = const { RefCell::new(None) };
}

fn with_cctx<R>(f: impl FnOnce(*mut c_void) -> R) -> Option<R> {
    THREAD_CCTX.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            let ptr = unsafe { ffi::ZSTD_createCCtx() };
            if ptr.is_null() {
                return None;
            }
            *slot = Some(CCtxGuard(ptr));
        }
        let ptr = slot.as_ref()?.0;
        Some(f(ptr))
    })
}

fn with_dctx<R>(f: impl FnOnce(*mut c_void) -> R) -> Option<R> {
    THREAD_DCTX.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            let ptr = unsafe { ffi::ZSTD_createDCtx() };
            if ptr.is_null() {
                return None;
            }
            *slot = Some(DCtxGuard(ptr));
        }
        let ptr = slot.as_ref()?.0;
        Some(f(ptr))
    })
}

fn raw_in_ptr(data: &[u8]) -> *const c_void {
    if data.is_empty() {
        NonNull::<u8>::dangling().as_ptr() as *const c_void
    } else {
        data.as_ptr() as *const c_void
    }
}

fn raw_out_ptr(data: &mut [u8]) -> *mut c_void {
    if data.is_empty() {
        NonNull::<u8>::dangling().as_ptr() as *mut c_void
    } else {
        data.as_mut_ptr() as *mut c_void
    }
}

fn clamp_level(level: i32) -> c_int {
    let min_l = unsafe { ffi::ZSTD_minCLevel() };
    let max_l = unsafe { ffi::ZSTD_maxCLevel() };
    (level as c_int).clamp(min_l, max_l)
}

fn flush_to_end_op(flush: FlushMode) -> c_int {
    match flush {
        FlushMode::None => ffi::ZSTD_E_CONTINUE,
        FlushMode::Sync | FlushMode::Full => ffi::ZSTD_E_FLUSH,
        FlushMode::Finish => ffi::ZSTD_E_END,
    }
}

/// Returns the version string reported by the vendored `zstd` C library (e.g., `"1.6.0"`).
pub fn zstd_version() -> &'static str {
    let ptr = unsafe { ffi::ZSTD_versionString() };
    if ptr.is_null() {
        return "";
    }
    unsafe { CStr::from_ptr(ptr) }.to_str().unwrap_or("")
}

/// Returns the numeric version reported by the vendored `zstd` C library (`10600` for `1.6.0`).
pub fn zstd_version_number() -> u32 {
    unsafe { ffi::ZSTD_versionNumber() as u32 }
}

/// Compresses `input` into a single `zstd` frame at `level` regardless of size.
pub fn compress(input: &[u8], level: i32) -> Option<Vec<u8>> {
    let lvl = clamp_level(level);
    let max_out = unsafe { ffi::ZSTD_compressBound(input.len()) };
    if unsafe { ffi::ZSTD_isError(max_out) } != 0 || max_out == 0 {
        return None;
    }
    with_cctx(|cctx| {
        let mut out = vec![0u8; max_out];
        let written = unsafe {
            ffi::ZSTD_compressCCtx(
                cctx,
                raw_out_ptr(&mut out),
                out.len(),
                raw_in_ptr(input),
                input.len(),
                lvl,
            )
        };
        if unsafe { ffi::ZSTD_isError(written) } != 0 {
            return None;
        }
        out.truncate(written);
        Some(out)
    })
    .flatten()
}

/// Compresses `body` using `zstd` at `level`, returning `None` if `body` is smaller than
/// 256 bytes, compression fails, or the compressed output is not strictly smaller than `body`.
pub fn compress_if_smaller(body: &[u8], level: i32) -> Option<Vec<u8>> {
    if body.len() < MIN_COMPRESS_INPUT_BYTES {
        return None;
    }
    let lvl = clamp_level(level);
    with_cctx(|cctx| {
        let mut out = vec![0u8; body.len() - 1];
        let written = unsafe {
            ffi::ZSTD_compressCCtx(
                cctx,
                raw_out_ptr(&mut out),
                out.len(),
                raw_in_ptr(body),
                body.len(),
                lvl,
            )
        };
        if unsafe { ffi::ZSTD_isError(written) } != 0 || written >= body.len() {
            return None;
        }
        out.truncate(written);
        Some(out)
    })
    .flatten()
}

fn decompress_dctx_streaming(
    dctx: *mut c_void,
    encoded: &[u8],
    initial_hint: usize,
    max_output: usize,
) -> Option<Vec<u8>> {
    if encoded.is_empty() {
        return None;
    }
    let reset_rc = unsafe { ffi::ZSTD_DCtx_reset(dctx, ffi::ZSTD_RESET_SESSION_ONLY) };
    if unsafe { ffi::ZSTD_isError(reset_rc) } != 0 {
        return None;
    }

    let mut out = Vec::with_capacity(initial_hint.min(max_output).min(1024 * 1024));
    let mut in_buf = ffi::ZstdInBuffer {
        src: raw_in_ptr(encoded),
        size: encoded.len(),
        pos: 0,
    };
    let mut scratch = vec![0u8; unsafe { ffi::ZSTD_DStreamOutSize() }.max(STREAM_CHUNK_SIZE)];
    let mut last_ret = 1usize;

    while in_buf.pos < in_buf.size || last_ret > 0 {
        let remaining_budget = max_output.saturating_sub(out.len());
        let cap = if remaining_budget > 0 {
            scratch.len().min(remaining_budget)
        } else {
            1
        };
        let mut out_buf = ffi::ZstdOutBuffer {
            dst: scratch.as_mut_ptr() as *mut c_void,
            size: cap,
            pos: 0,
        };
        let rc = unsafe { ffi::ZSTD_decompressStream(dctx, &mut out_buf, &mut in_buf) };
        if unsafe { ffi::ZSTD_isError(rc) } != 0 {
            return None;
        }
        if out_buf.pos > 0 {
            if out_buf.pos > remaining_budget {
                return None;
            }
            out.extend_from_slice(&scratch[..out_buf.pos]);
        }
        last_ret = rc;
        if in_buf.pos == in_buf.size && out_buf.pos == 0 && last_ret > 0 {
            return None;
        }
    }

    Some(out)
}

/// Decompresses one or more concatenated `zstd` frames while enforcing a strict `max_output` limit.
pub fn decompress(encoded: &[u8], max_output: usize) -> Option<Vec<u8>> {
    if encoded.is_empty() {
        return None;
    }
    let content_size = unsafe { ffi::ZSTD_getFrameContentSize(raw_in_ptr(encoded), encoded.len()) };
    if content_size == ffi::ZSTD_CONTENTSIZE_ERROR {
        return None;
    }
    let initial_hint = if content_size == ffi::ZSTD_CONTENTSIZE_UNKNOWN {
        encoded.len().saturating_mul(4).min(max_output)
    } else {
        let Ok(exact) = usize::try_from(content_size) else {
            return None;
        };
        if exact > max_output {
            return None;
        }
        exact
    };

    with_dctx(|dctx| {
        let _ = unsafe { ffi::ZSTD_DCtx_loadDictionary(dctx, std::ptr::null(), 0) };
        decompress_dctx_streaming(dctx, encoded, initial_hint, max_output)
    })
    .flatten()
}

/// Compresses `input` in a single frame using `dict` at `level`.
pub fn compress_with_dict(input: &[u8], dict: &[u8], level: i32) -> Option<Vec<u8>> {
    let lvl = clamp_level(level);
    let max_out = unsafe { ffi::ZSTD_compressBound(input.len()) };
    if unsafe { ffi::ZSTD_isError(max_out) } != 0 || max_out == 0 {
        return None;
    }
    with_cctx(|cctx| {
        let _ = unsafe { ffi::ZSTD_CCtx_reset(cctx, ffi::ZSTD_RESET_SESSION_AND_PARAMETERS) };
        let mut out = vec![0u8; max_out];
        let written = unsafe {
            ffi::ZSTD_compress_usingDict(
                cctx,
                raw_out_ptr(&mut out),
                out.len(),
                raw_in_ptr(input),
                input.len(),
                raw_in_ptr(dict),
                dict.len(),
                lvl,
            )
        };
        if unsafe { ffi::ZSTD_isError(written) } != 0 {
            return None;
        }
        out.truncate(written);
        Some(out)
    })
    .flatten()
}

/// Decompresses `encoded` using `dict` while enforcing a strict `max_output` byte ceiling.
pub fn decompress_with_dict(encoded: &[u8], dict: &[u8], max_output: usize) -> Option<Vec<u8>> {
    if encoded.is_empty() {
        return None;
    }
    let content_size = unsafe { ffi::ZSTD_getFrameContentSize(raw_in_ptr(encoded), encoded.len()) };
    if content_size == ffi::ZSTD_CONTENTSIZE_ERROR {
        return None;
    }
    let initial_hint = if content_size == ffi::ZSTD_CONTENTSIZE_UNKNOWN {
        encoded.len().saturating_mul(4).min(max_output)
    } else {
        let Ok(exact) = usize::try_from(content_size) else {
            return None;
        };
        if exact > max_output {
            return None;
        }
        exact
    };

    with_dctx(|dctx| {
        let reset_rc = unsafe { ffi::ZSTD_DCtx_reset(dctx, ffi::ZSTD_RESET_SESSION_AND_PARAMETERS) };
        if unsafe { ffi::ZSTD_isError(reset_rc) } != 0 {
            return None;
        }
        let dict_rc = unsafe { ffi::ZSTD_DCtx_loadDictionary(dctx, raw_in_ptr(dict), dict.len()) };
        if unsafe { ffi::ZSTD_isError(dict_rc) } != 0 {
            return None;
        }
        let res = decompress_dctx_streaming(dctx, encoded, initial_hint, max_output);
        let _ = unsafe { ffi::ZSTD_DCtx_loadDictionary(dctx, std::ptr::null(), 0) };
        res
    })
    .flatten()
}

/// Trains a `zstd` dictionary from `samples` up to `max_dict_bytes` (minimum 256 bytes).
pub fn train_dictionary(samples: &[&[u8]], max_dict_bytes: usize) -> Option<Vec<u8>> {
    if samples.is_empty() || max_dict_bytes < MIN_TRAIN_DICT_BYTES {
        return None;
    }
    let total_bytes: usize = samples.iter().map(|s| s.len()).sum();
    if total_bytes == 0 {
        return None;
    }
    let mut flat = Vec::with_capacity(total_bytes);
    let mut sizes = Vec::with_capacity(samples.len());
    for s in samples {
        if !s.is_empty() {
            flat.extend_from_slice(s);
            sizes.push(s.len());
        }
    }
    let Ok(nb_samples) = c_uint::try_from(sizes.len()) else {
        return None;
    };
    if nb_samples == 0 {
        return None;
    }

    let mut dict_buf = vec![0u8; max_dict_bytes];
    let rc = unsafe {
        ffi::ZDICT_trainFromBuffer(
            raw_out_ptr(&mut dict_buf),
            dict_buf.len(),
            raw_in_ptr(&flat),
            sizes.as_ptr(),
            nb_samples,
        )
    };
    if unsafe { ffi::ZDICT_isError(rc) } != 0 {
        return None;
    }
    dict_buf.truncate(rc);
    Some(dict_buf)
}

/// Stateful incremental `zstd` compressor (`ZSTD_CCtx` + `ZSTD_compressStream2`).
pub struct ZstdEncoder {
    cctx: *mut c_void,
    level: c_int,
    started: bool,
    finished: bool,
}

impl ZstdEncoder {
    /// Creates a new streaming `zstd` compressor at `level`.
    pub fn new(level: i32) -> Option<Self> {
        let cctx = unsafe { ffi::ZSTD_createCCtx() };
        if cctx.is_null() {
            return None;
        }
        let lvl = clamp_level(level);
        let rc = unsafe { ffi::ZSTD_CCtx_setParameter(cctx, ffi::ZSTD_C_COMPRESSION_LEVEL, lvl) };
        if unsafe { ffi::ZSTD_isError(rc) } != 0 {
            unsafe {
                ffi::ZSTD_freeCCtx(cctx);
            }
            return None;
        }
        Some(Self {
            cctx,
            level: lvl,
            started: false,
            finished: false,
        })
    }

    /// Configures a compression dictionary before streaming starts.
    pub fn set_dictionary(&mut self, dict: &[u8]) -> bool {
        if self.cctx.is_null() || self.started || self.finished || dict.is_empty() {
            return false;
        }
        let rc = unsafe {
            ffi::ZSTD_CCtx_loadDictionary(self.cctx, raw_in_ptr(dict), dict.len())
        };
        unsafe { ffi::ZSTD_isError(rc) == 0 }
    }

    /// Feeds `input` into the compressor using `flush` and returns all emitted bytes.
    pub fn push(&mut self, input: &[u8], flush: FlushMode) -> Option<Vec<u8>> {
        if self.cctx.is_null() {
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

        self.started = true;
        let end_op = flush_to_end_op(flush);
        let out_chunk = unsafe { ffi::ZSTD_CStreamOutSize() }.max(STREAM_CHUNK_SIZE);
        let mut scratch = vec![0u8; out_chunk];
        let mut out = Vec::new();
        let mut in_buf = ffi::ZstdInBuffer {
            src: raw_in_ptr(input),
            size: input.len(),
            pos: 0,
        };

        loop {
            let mut out_buf = ffi::ZstdOutBuffer {
                dst: scratch.as_mut_ptr() as *mut c_void,
                size: scratch.len(),
                pos: 0,
            };
            let remaining = unsafe {
                ffi::ZSTD_compressStream2(self.cctx, &mut out_buf, &mut in_buf, end_op)
            };
            if unsafe { ffi::ZSTD_isError(remaining) } != 0 {
                return None;
            }
            if out_buf.pos > 0 {
                out.extend_from_slice(&scratch[..out_buf.pos]);
            }
            let input_done = in_buf.pos == in_buf.size;
            if input_done
                && ((flush == FlushMode::None && out_buf.pos < out_buf.size) || remaining == 0)
            {
                if flush == FlushMode::Finish && remaining == 0 {
                    self.finished = true;
                }
                break;
            }
        }

        Some(out)
    }

    /// Finalizes the current `zstd` frame with `ZSTD_e_end` and flushes remaining trailer bytes.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        self.push(&[], FlushMode::Finish)
    }

    /// Resets the encoder session for reuse while preserving compression parameters and any loaded dictionary.
    pub fn reset(&mut self) -> bool {
        if self.cctx.is_null() {
            return false;
        }
        let rc = unsafe { ffi::ZSTD_CCtx_reset(self.cctx, ffi::ZSTD_RESET_SESSION_ONLY) };
        if unsafe { ffi::ZSTD_isError(rc) } != 0 {
            return false;
        }
        let lvl_rc = unsafe {
            ffi::ZSTD_CCtx_setParameter(self.cctx, ffi::ZSTD_C_COMPRESSION_LEVEL, self.level)
        };
        if unsafe { ffi::ZSTD_isError(lvl_rc) } != 0 {
            return false;
        }
        self.started = false;
        self.finished = false;
        true
    }

    /// Clears sticky parameters/dictionary and resets session state when switching dictionaries.
    pub fn reset_with_dictionary(&mut self, dict: Option<&[u8]>) -> bool {
        if self.cctx.is_null() {
            return false;
        }
        let rc = unsafe {
            ffi::ZSTD_CCtx_reset(self.cctx, ffi::ZSTD_RESET_SESSION_AND_PARAMETERS)
        };
        if unsafe { ffi::ZSTD_isError(rc) } != 0 {
            return false;
        }
        let lvl_rc = unsafe {
            ffi::ZSTD_CCtx_setParameter(self.cctx, ffi::ZSTD_C_COMPRESSION_LEVEL, self.level)
        };
        if unsafe { ffi::ZSTD_isError(lvl_rc) } != 0 {
            return false;
        }
        self.started = false;
        self.finished = false;
        if let Some(d) = dict {
            self.set_dictionary(d)
        } else {
            true
        }
    }

    /// Returns whether the active frame has been finalized via `finish()`.
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

impl Drop for ZstdEncoder {
    fn drop(&mut self) {
        if !self.cctx.is_null() {
            unsafe {
                ffi::ZSTD_freeCCtx(self.cctx);
            }
            self.cctx = std::ptr::null_mut();
        }
    }
}

/// Stateful incremental `zstd` decompressor (`ZSTD_DCtx` + `ZSTD_decompressStream`).
pub struct ZstdDecoder {
    dctx: *mut c_void,
    max_output: usize,
    total_written: usize,
    saw_input: bool,
    frame_complete: bool,
}

impl ZstdDecoder {
    /// Creates a streaming `zstd` decompressor enforcing a strict `max_output` byte ceiling.
    pub fn new(max_output: usize) -> Option<Self> {
        let dctx = unsafe { ffi::ZSTD_createDCtx() };
        if dctx.is_null() {
            return None;
        }
        Some(Self {
            dctx,
            max_output,
            total_written: 0,
            saw_input: false,
            frame_complete: false,
        })
    }

    /// Configures a decompression dictionary.
    pub fn set_dictionary(&mut self, dict: &[u8]) -> bool {
        if self.dctx.is_null() || dict.is_empty() {
            return false;
        }
        let rc = unsafe {
            ffi::ZSTD_DCtx_loadDictionary(self.dctx, raw_in_ptr(dict), dict.len())
        };
        unsafe { ffi::ZSTD_isError(rc) == 0 }
    }

    /// Feeds compressed `input` bytes into the decoder and returns newly decompressed bytes.
    pub fn push(&mut self, input: &[u8]) -> Option<Vec<u8>> {
        if self.dctx.is_null() {
            return None;
        }
        if input.is_empty() {
            return Some(Vec::new());
        }
        self.saw_input = true;

        let out_chunk = unsafe { ffi::ZSTD_DStreamOutSize() }.max(STREAM_CHUNK_SIZE);
        let mut scratch = vec![0u8; out_chunk];
        let mut out = Vec::new();
        let mut in_buf = ffi::ZstdInBuffer {
            src: raw_in_ptr(input),
            size: input.len(),
            pos: 0,
        };
        let mut need_flush = false;

        while in_buf.pos < in_buf.size || need_flush {
            let remaining_budget = self.max_output.saturating_sub(self.total_written);
            let cap = if remaining_budget > 0 {
                scratch.len().min(remaining_budget)
            } else {
                1
            };
            let mut out_buf = ffi::ZstdOutBuffer {
                dst: scratch.as_mut_ptr() as *mut c_void,
                size: cap,
                pos: 0,
            };
            let rc = unsafe { ffi::ZSTD_decompressStream(self.dctx, &mut out_buf, &mut in_buf) };
            if unsafe { ffi::ZSTD_isError(rc) } != 0 {
                return None;
            }
            if out_buf.pos > 0 {
                if out_buf.pos > remaining_budget {
                    return None;
                }
                self.total_written = self.total_written.checked_add(out_buf.pos)?;
                out.extend_from_slice(&scratch[..out_buf.pos]);
            }
            self.frame_complete = rc == 0;
            need_flush = rc > 0 && out_buf.pos == cap;
        }

        Some(out)
    }

    /// Verifies that all pushed frames reached a clean `zstd` frame boundary.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        if !self.dctx.is_null() && self.saw_input && self.frame_complete {
            Some(Vec::new())
        } else {
            None
        }
    }

    /// Resets the decoder session for reuse, optionally loading `next_dict`.
    pub fn reset(&mut self, next_dict: Option<&[u8]>) -> bool {
        if self.dctx.is_null() {
            return false;
        }
        let directive = if next_dict.is_some() {
            ffi::ZSTD_RESET_SESSION_AND_PARAMETERS
        } else {
            ffi::ZSTD_RESET_SESSION_ONLY
        };
        let rc = unsafe { ffi::ZSTD_DCtx_reset(self.dctx, directive) };
        if unsafe { ffi::ZSTD_isError(rc) } != 0 {
            return false;
        }
        self.total_written = 0;
        self.saw_input = false;
        self.frame_complete = false;
        if let Some(d) = next_dict {
            self.set_dictionary(d)
        } else {
            true
        }
    }
}

impl Drop for ZstdDecoder {
    fn drop(&mut self) {
        if !self.dctx.is_null() {
            unsafe {
                ffi::ZSTD_freeDCtx(self.dctx);
            }
            self.dctx = std::ptr::null_mut();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_zstd_reports_v1_6_0_version() {
        assert_eq!(zstd_version(), "1.6.0");
        assert_eq!(zstd_version_number(), 10600);
    }

    #[test]
    fn test_zstd_oneshot_and_compress_if_smaller_roundtrip() {
        let sample = "Eronom zstd v1.6.0 payload repeated for high-speed compression! ".repeat(16);
        let fast = compress_if_smaller(sample.as_bytes(), ZSTD_FAST_LEVEL).expect("fast zstd");
        assert!(fast.len() < sample.len());
        assert_eq!(
            decompress(&fast, sample.len() + 64).as_deref(),
            Some(sample.as_bytes())
        );

        let max = compress_if_smaller(sample.as_bytes(), ZSTD_MAX_LEVEL).expect("max zstd");
        assert!(max.len() <= fast.len());
        assert_eq!(
            decompress(&max, sample.len() + 64).as_deref(),
            Some(sample.as_bytes())
        );

        let empty_frame = compress(b"", ZSTD_FAST_LEVEL).expect("empty frame");
        assert_eq!(decompress(&empty_frame, 0).as_deref(), Some(b"".as_slice()));
    }

    #[test]
    fn test_zstd_skips_tiny_and_incompressible_and_rejects_oversize_or_corrupt() {
        assert!(compress_if_smaller(b"tiny payload", ZSTD_FAST_LEVEL).is_none());

        let mut noisy = Vec::with_capacity(512);
        let mut x: u32 = 0x9e37_79b9;
        for _ in 0..512 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            noisy.push((x & 0xff) as u8);
        }
        assert!(compress_if_smaller(&noisy, ZSTD_FAST_LEVEL).is_none());

        let payload = b"0123456789".repeat(20);
        let encoded = compress(&payload, ZSTD_FAST_LEVEL).expect("compress");
        assert!(decompress(&encoded, payload.len() - 1).is_none());
        assert_eq!(
            decompress(&encoded, payload.len()).as_deref(),
            Some(payload.as_slice())
        );
        assert!(decompress(b"", 1024).is_none());
        assert!(decompress(&[0x28, 0xb5, 0x2f, 0xfd, 0xff, 0xff], 1024).is_none());
        assert!(decompress(&encoded[..encoded.len() - 2], 1024).is_none());
    }

    #[test]
    fn test_zstd_streaming_multiframe_and_dictionary_roundtrip() {
        let mut enc = ZstdEncoder::new(ZSTD_FAST_LEVEL).expect("encoder");
        let mut wire = Vec::new();
        wire.extend_from_slice(&enc.push(b"chunk-one-", FlushMode::Sync).unwrap());
        wire.extend_from_slice(&enc.push(b"chunk-two", FlushMode::None).unwrap());
        wire.extend_from_slice(&enc.finish().unwrap());
        assert!(enc.is_finished());

        let mut dec = ZstdDecoder::new(1024).expect("decoder");
        let mut out = Vec::new();
        for byte_chunk in wire.chunks(5) {
            out.extend_from_slice(&dec.push(byte_chunk).unwrap());
        }
        out.extend_from_slice(&dec.finish().unwrap());
        assert_eq!(out, b"chunk-one-chunk-two");

        // Multi-frame concatenation
        let f1 = compress(b"frame-1-", 3).unwrap();
        let f2 = compress(b"frame-2", 6).unwrap();
        let mut multi = Vec::with_capacity(f1.len() + f2.len());
        multi.extend_from_slice(&f1);
        multi.extend_from_slice(&f2);
        assert_eq!(decompress(&multi, 1024).as_deref(), Some(b"frame-1-frame-2".as_slice()));

        // Raw & trained dictionary roundtrip
        let samples_owned: Vec<Vec<u8>> = (0..128)
            .map(|i| {
                format!(
                    "{{\"service\":\"eronom\",\"endpoint\":\"/api/items/{i}\",\"status\":\"ok\",\"codec\":\"zstd\"}}"
                )
                .into_bytes()
            })
            .collect();
        let sample_refs: Vec<&[u8]> = samples_owned.iter().map(Vec::as_slice).collect();
        let trained = train_dictionary(&sample_refs, 1024).expect("train dict");
        let target = br#"{"service":"eronom","endpoint":"/api/items/999","status":"ok","codec":"zstd"}"#;
        let dict_wire = compress_with_dict(target, &trained, 6).expect("dict compress");
        assert_eq!(
            decompress_with_dict(&dict_wire, &trained, 1024).as_deref(),
            Some(target.as_slice())
        );

        assert!(enc.reset_with_dictionary(Some(&trained)));
        let mut dict_stream_wire = enc.push(target, FlushMode::Finish).unwrap();
        dict_stream_wire.extend_from_slice(&enc.finish().unwrap());
        assert!(dec.reset(Some(&trained)));
        let mut dict_stream_out = dec.push(&dict_stream_wire).unwrap();
        dict_stream_out.extend_from_slice(&dec.finish().unwrap());
        assert_eq!(dict_stream_out, target);
    }
}
