//! Safe wrappers around the C Brotli `1.2.1` static library in `deps/brotli/`.

use std::ffi::c_void;
use crate::ffi;

/// Fast dynamic Brotli compression quality tailored for single-threaded HTTP latency.
pub const BROTLI_FAST_QUALITY: i32 = 4;

/// Maximum Brotli compression quality for precompressed static build sidecars.
pub const BROTLI_MAX_QUALITY: i32 = 11;

/// Default RFC 7932 sliding window parameter (`lgwin = 22`).
pub const BROTLI_DEFAULT_WINDOW: i32 = 22;

const BROTLI_MODE_GENERIC: i32 = 0;
const MIN_COMPRESS_INPUT_BYTES: usize = 256;
const BROTLI_DECODER_RESULT_SUCCESS: i32 = 1;
const BROTLI_DECODER_RESULT_NEEDS_MORE_OUTPUT: i32 = 3;

struct DecoderGuard(*mut c_void);

impl Drop for DecoderGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ffi::BrotliDecoderDestroyInstance(self.0) };
        }
    }
}

/// Returns `(encoder_version, decoder_version)` encoded as `(major << 24) | (minor << 12) | patch`.
pub fn library_versions() -> (u32, u32) {
    unsafe { (ffi::BrotliEncoderVersion(), ffi::BrotliDecoderVersion()) }
}

fn compress_inner(input: &[u8], quality: i32) -> Option<Vec<u8>> {
    let clamped_quality = quality.clamp(0, BROTLI_MAX_QUALITY);
    let max_out = unsafe { ffi::BrotliEncoderMaxCompressedSize(input.len()) };
    if max_out == 0 {
        return None;
    }

    let mut out = vec![0u8; max_out];
    let mut encoded_size = max_out;
    let in_ptr = if input.is_empty() {
        std::ptr::NonNull::<u8>::dangling().as_ptr()
    } else {
        input.as_ptr()
    };
    let ok = unsafe {
        ffi::BrotliEncoderCompress(
            clamped_quality,
            BROTLI_DEFAULT_WINDOW,
            BROTLI_MODE_GENERIC,
            input.len(),
            in_ptr,
            &mut encoded_size,
            out.as_mut_ptr(),
        )
    };

    if ok == 0 || encoded_size == 0 {
        return None;
    }

    out.truncate(encoded_size);
    Some(out)
}

/// Compresses `input` using C Brotli at the requested `quality` (`0..=11`) regardless of size.
pub fn compress(input: &[u8], quality: i32) -> Option<Vec<u8>> {
    compress_inner(input, quality)
}

/// Compresses `body` using C Brotli at the requested `quality` (`0..=11`), returning `None`
/// if `body` is smaller than 256 bytes, compression fails, or compressed output is not smaller.
pub fn compress_if_smaller(body: &[u8], quality: i32) -> Option<Vec<u8>> {
    if body.len() < MIN_COMPRESS_INPUT_BYTES {
        return None;
    }
    let out = compress_inner(body, quality)?;
    if out.len() >= body.len() {
        return None;
    }
    Some(out)
}

/// Decompresses a complete Brotli payload while enforcing a strict `max_output` byte ceiling.
pub fn decompress(encoded: &[u8], max_output: usize) -> Option<Vec<u8>> {
    let state = unsafe {
        ffi::BrotliDecoderCreateInstance(std::ptr::null(), std::ptr::null(), std::ptr::null_mut())
    };
    if state.is_null() {
        return None;
    }
    let guard = DecoderGuard(state);

    let mut out = Vec::new();
    let mut available_in = encoded.len();
    let mut next_in = encoded.as_ptr();
    let mut chunk = [0u8; 16384];

    loop {
        let mut available_out = chunk.len();
        let mut next_out = chunk.as_mut_ptr();
        let res = unsafe {
            ffi::BrotliDecoderDecompressStream(
                guard.0,
                &mut available_in,
                &mut next_in,
                &mut available_out,
                &mut next_out,
                std::ptr::null_mut(),
            )
        };

        let produced = chunk.len() - available_out;
        if out.len().saturating_add(produced) > max_output {
            return None;
        }
        out.extend_from_slice(&chunk[..produced]);

        if res == BROTLI_DECODER_RESULT_SUCCESS {
            return Some(out);
        }
        if res != BROTLI_DECODER_RESULT_NEEDS_MORE_OUTPUT {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_brotli_reports_patched_1_2_1_version() {
        let expected = (1u32 << 24) | (2u32 << 12) | 1u32;
        assert_eq!(library_versions(), (expected, expected));
    }

    #[test]
    fn test_brotli_compress_skips_tiny_and_incompressible_inputs() {
        assert!(compress_if_smaller(b"tiny payload", BROTLI_FAST_QUALITY).is_none());

        // Pseudo-random bytes should not grow or pass as "smaller"
        let mut noisy = Vec::with_capacity(512);
        let mut x: u32 = 0x1234_5678;
        for _ in 0..512 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            noisy.push((x & 0xff) as u8);
        }
        assert!(compress_if_smaller(&noisy, BROTLI_FAST_QUALITY).is_none());
    }

    #[test]
    fn test_brotli_compress_produces_smaller_payload_and_roundtrips() {
        let mut sample = String::new();
        for i in 0..40 {
            sample.push_str(&format!(
                "<section class=\"eds-card eds-p-md eds-bg-card\" data-idx=\"{}\"><h3>Card {}</h3><p>Payload item {} with varied words and markup tokens.</p></section>\n",
                i, i, i * 17
            ));
        }
        let fast = compress_if_smaller(sample.as_bytes(), BROTLI_FAST_QUALITY)
            .expect("expected fast Brotli compression to shrink HTML");
        let max = compress_if_smaller(sample.as_bytes(), BROTLI_MAX_QUALITY)
            .expect("expected max Brotli compression to shrink HTML");

        assert!(fast.len() < sample.len() / 2);
        assert!(max.len() <= fast.len());

        let decoded_fast = decompress(&fast, sample.len() + 64).expect("decode fast");
        let decoded_max = decompress(&max, sample.len() + 64).expect("decode max");
        assert_eq!(decoded_fast, sample.as_bytes());
        assert_eq!(decoded_max, sample.as_bytes());
        assert!(decompress(&max, 128).is_none(), "max_output bound must reject oversized output");
    }

    #[test]
    fn test_brotli_decoder_rejects_malformed_block_switch_safely() {
        // Malformed streams (truncated & crafted invalid block switch) must fail cleanly.
        assert!(decompress(&[0x1b, 0xff, 0x00], 1024).is_none());
        assert!(decompress(&[0xa1, 0x08, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00], 1024).is_none());
    }
}
