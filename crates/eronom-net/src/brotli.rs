//! Safe wrapper around the encoder-only C Brotli static library in `deps/brotli/`.

use crate::ffi;

/// Fast dynamic Brotli compression quality tailored for single-threaded HTTP latency.
pub const BROTLI_FAST_QUALITY: i32 = 4;

/// Maximum Brotli compression quality for precompressed static build sidecars.
pub const BROTLI_MAX_QUALITY: i32 = 11;

/// Default RFC 7932 sliding window parameter (`lgwin = 22`).
pub const BROTLI_DEFAULT_WINDOW: i32 = 22;

const BROTLI_MODE_GENERIC: i32 = 0;
const MIN_COMPRESS_INPUT_BYTES: usize = 256;

/// Compresses `body` using C Brotli at the requested `quality` (`0..=11`), returning `None`
/// if `body` is smaller than 256 bytes, compression fails, or compressed output is not smaller.
pub fn compress_if_smaller(body: &[u8], quality: i32) -> Option<Vec<u8>> {
    if body.len() < MIN_COMPRESS_INPUT_BYTES {
        return None;
    }

    let clamped_quality = quality.clamp(0, BROTLI_MAX_QUALITY);
    let max_out = unsafe { ffi::BrotliEncoderMaxCompressedSize(body.len()) };
    if max_out == 0 {
        return None;
    }

    let mut out = vec![0u8; max_out];
    let mut encoded_size = max_out;
    let ok = unsafe {
        ffi::BrotliEncoderCompress(
            clamped_quality,
            BROTLI_DEFAULT_WINDOW,
            BROTLI_MODE_GENERIC,
            body.len(),
            body.as_ptr(),
            &mut encoded_size,
            out.as_mut_ptr(),
        )
    };

    if ok == 0 || encoded_size == 0 || encoded_size >= body.len() {
        return None;
    }

    out.truncate(encoded_size);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn test_brotli_compress_produces_smaller_payload_for_text_fast_and_max() {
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
    }
}
