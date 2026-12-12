//! Safe wrappers around the vendored C `libdeflate` `1.27` library in `deps/libdeflate/`.

use std::cell::RefCell;
use std::ffi::c_void;
use std::ptr::NonNull;

use crate::ffi::{self, LibdeflateResult};

/// Fast HTTP runtime compression level (`6`, default balanced speed/ratio in `libdeflate`).
pub const DEFLATE_FAST_LEVEL: i32 = 6;

/// Maximum compression level (`12`) used for build-time `.gz` sidecars.
pub const DEFLATE_MAX_LEVEL: i32 = 12;

/// Minimum payload threshold before applying automatic HTTP response compression.
const MIN_COMPRESS_INPUT_BYTES: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Format {
    Deflate,
    Zlib,
    Gzip,
}

struct CompressorGuard(*mut c_void);

impl Drop for CompressorGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ffi::libdeflate_free_compressor(self.0) };
        }
    }
}

struct DecompressorGuard(*mut c_void);

impl Drop for DecompressorGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { ffi::libdeflate_free_decompressor(self.0) };
        }
    }
}

thread_local! {
    static THREAD_COMPRESSORS: RefCell<[Option<CompressorGuard>; 13]> =
        RefCell::new(std::array::from_fn(|_| None));
    static THREAD_DECOMPRESSOR: RefCell<Option<DecompressorGuard>> = const { RefCell::new(None) };
}

fn with_compressor<R>(level: i32, f: impl FnOnce(*mut c_void) -> R) -> Option<R> {
    let clamped = level.clamp(0, DEFLATE_MAX_LEVEL);
    let idx = clamped as usize;
    THREAD_COMPRESSORS.with(|slots| {
        let mut slots = slots.borrow_mut();
        if slots[idx].is_none() {
            let ptr = unsafe { ffi::libdeflate_alloc_compressor(clamped) };
            if ptr.is_null() {
                return None;
            }
            slots[idx] = Some(CompressorGuard(ptr));
        }
        let ptr = slots[idx].as_ref()?.0;
        Some(f(ptr))
    })
}

fn with_decompressor<R>(f: impl FnOnce(*mut c_void) -> R) -> Option<R> {
    THREAD_DECOMPRESSOR.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            let ptr = unsafe { ffi::libdeflate_alloc_decompressor() };
            if ptr.is_null() {
                return None;
            }
            *slot = Some(DecompressorGuard(ptr));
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

fn compress_bound(comp: *mut c_void, len: usize, fmt: Format) -> usize {
    unsafe {
        match fmt {
            Format::Deflate => ffi::libdeflate_deflate_compress_bound(comp, len),
            Format::Zlib => ffi::libdeflate_zlib_compress_bound(comp, len),
            Format::Gzip => ffi::libdeflate_gzip_compress_bound(comp, len),
        }
    }
}

fn compress_into(comp: *mut c_void, input: &[u8], out: &mut [u8], fmt: Format) -> usize {
    let in_ptr = raw_in_ptr(input);
    let out_ptr = if out.is_empty() {
        NonNull::<u8>::dangling().as_ptr() as *mut c_void
    } else {
        out.as_mut_ptr() as *mut c_void
    };
    unsafe {
        match fmt {
            Format::Deflate => {
                ffi::libdeflate_deflate_compress(comp, in_ptr, input.len(), out_ptr, out.len())
            }
            Format::Zlib => {
                ffi::libdeflate_zlib_compress(comp, in_ptr, input.len(), out_ptr, out.len())
            }
            Format::Gzip => {
                ffi::libdeflate_gzip_compress(comp, in_ptr, input.len(), out_ptr, out.len())
            }
        }
    }
}

fn compress_with_format(input: &[u8], level: i32, fmt: Format) -> Option<Vec<u8>> {
    with_compressor(level, |comp| {
        let max_out = compress_bound(comp, input.len(), fmt);
        if max_out == 0 {
            return None;
        }
        let mut out = vec![0u8; max_out];
        let written = compress_into(comp, input, &mut out, fmt);
        if written == 0 {
            return None;
        }
        out.truncate(written);
        Some(out)
    })
    .flatten()
}

fn compress_if_smaller_with_format(body: &[u8], level: i32, fmt: Format) -> Option<Vec<u8>> {
    if body.len() < MIN_COMPRESS_INPUT_BYTES {
        return None;
    }
    with_compressor(level, |comp| {
        // Passing `body.len() - 1` avoids allocating worst-case bounds and lets libdeflate
        // return 0 immediately if the compressed output cannot strictly shrink `body`.
        let mut out = vec![0u8; body.len() - 1];
        let written = compress_into(comp, body, &mut out, fmt);
        if written == 0 || written >= body.len() {
            return None;
        }
        out.truncate(written);
        Some(out)
    })
    .flatten()
}

fn decompress_single_member(
    decomp: *mut c_void,
    encoded: &[u8],
    out: &mut Vec<u8>,
    fmt: Format,
) -> (LibdeflateResult, usize, usize) {
    let in_ptr = raw_in_ptr(encoded);
    let out_ptr = if out.is_empty() {
        NonNull::<u8>::dangling().as_ptr() as *mut c_void
    } else {
        out.as_mut_ptr() as *mut c_void
    };
    let mut actual_in = encoded.len();
    let mut actual_out = 0usize;
    let res = unsafe {
        match fmt {
            Format::Deflate => ffi::libdeflate_deflate_decompress(
                decomp,
                in_ptr,
                encoded.len(),
                out_ptr,
                out.len(),
                &mut actual_out,
            ),
            Format::Zlib => ffi::libdeflate_zlib_decompress(
                decomp,
                in_ptr,
                encoded.len(),
                out_ptr,
                out.len(),
                &mut actual_out,
            ),
            Format::Gzip => ffi::libdeflate_gzip_decompress_ex(
                decomp,
                in_ptr,
                encoded.len(),
                out_ptr,
                out.len(),
                &mut actual_in,
                &mut actual_out,
            ),
        }
    };
    (res, actual_in, actual_out)
}

fn decompress_with_grow(
    decomp: *mut c_void,
    encoded: &[u8],
    initial_cap: usize,
    max_output: usize,
    fmt: Format,
) -> Option<(Vec<u8>, usize)> {
    let mut cap = initial_cap.min(max_output);
    let mut buf = vec![0u8; cap];
    loop {
        let (res, consumed, written) = decompress_single_member(decomp, encoded, &mut buf, fmt);
        match res {
            LibdeflateResult::Success => {
                buf.truncate(written);
                return Some((buf, consumed));
            }
            LibdeflateResult::InsufficientSpace => {
                if cap >= max_output {
                    return None;
                }
                let next_cap = if cap == 0 {
                    64.min(max_output)
                } else {
                    cap.saturating_mul(2).min(max_output)
                };
                if next_cap <= cap {
                    return None;
                }
                cap = next_cap;
                buf.resize(cap, 0);
            }
            LibdeflateResult::BadData | LibdeflateResult::ShortOutput => return None,
        }
    }
}

fn gzip_isize_hint(member: &[u8], budget: usize) -> usize {
    if member.len() >= 18 {
        let n = member.len();
        let isize_val = u32::from_le_bytes([
            member[n - 4],
            member[n - 3],
            member[n - 2],
            member[n - 1],
        ]) as usize;
        if isize_val > 0 {
            return isize_val.min(budget);
        }
    }
    member.len().saturating_mul(4).clamp(64.min(budget), budget.max(1)).min(budget)
}

fn decompress_with_format(encoded: &[u8], max_output: usize, fmt: Format) -> Option<Vec<u8>> {
    if encoded.is_empty() {
        return None;
    }

    with_decompressor(|decomp| {
        if fmt != Format::Gzip {
            let init = if max_output == 0 {
                0
            } else {
                encoded
                    .len()
                    .saturating_mul(4)
                    .clamp(64.min(max_output), max_output)
            };
            return decompress_with_grow(decomp, encoded, init, max_output, fmt)
                .map(|(buf, _)| buf);
        }

        // Support single-member and concatenated multi-member gzip streams cleanly.
        let mut combined = Vec::new();
        let mut offset = 0usize;
        while offset < encoded.len() {
            let remaining = &encoded[offset..];
            let budget = max_output.saturating_sub(combined.len());
            let hint = if budget == 0 {
                0
            } else {
                gzip_isize_hint(remaining, budget)
            };
            let (member_out, consumed) =
                decompress_with_grow(decomp, remaining, hint, budget, Format::Gzip)?;
            if consumed == 0 {
                return None;
            }
            if offset == 0 && consumed == remaining.len() {
                return Some(member_out);
            }
            combined.extend_from_slice(&member_out);
            offset += consumed;
        }
        Some(combined)
    })
    .flatten()
}

/// Compresses `input` into a raw DEFLATE (RFC 1951) buffer at `level` (`0..=12`).
pub fn deflate_compress(input: &[u8], level: i32) -> Option<Vec<u8>> {
    compress_with_format(input, level, Format::Deflate)
}

/// Compresses `body` using raw DEFLATE if `body.len() >= 256` and output is strictly smaller.
pub fn deflate_compress_if_smaller(body: &[u8], level: i32) -> Option<Vec<u8>> {
    compress_if_smaller_with_format(body, level, Format::Deflate)
}

/// Decompresses a raw DEFLATE stream while enforcing a strict `max_output` byte ceiling.
pub fn deflate_decompress(encoded: &[u8], max_output: usize) -> Option<Vec<u8>> {
    decompress_with_format(encoded, max_output, Format::Deflate)
}

/// Compresses `input` into a zlib-wrapped (RFC 1950) buffer at `level` (`0..=12`).
pub fn zlib_compress(input: &[u8], level: i32) -> Option<Vec<u8>> {
    compress_with_format(input, level, Format::Zlib)
}

/// Compresses `body` using zlib framing if `body.len() >= 256` and output is strictly smaller.
pub fn zlib_compress_if_smaller(body: &[u8], level: i32) -> Option<Vec<u8>> {
    compress_if_smaller_with_format(body, level, Format::Zlib)
}

/// Decompresses a zlib-wrapped stream while enforcing a strict `max_output` byte ceiling.
pub fn zlib_decompress(encoded: &[u8], max_output: usize) -> Option<Vec<u8>> {
    decompress_with_format(encoded, max_output, Format::Zlib)
}

/// Compresses `input` into a gzip-wrapped (RFC 1952) buffer at `level` (`0..=12`).
pub fn gzip_compress(input: &[u8], level: i32) -> Option<Vec<u8>> {
    compress_with_format(input, level, Format::Gzip)
}

/// Compresses `body` using gzip framing if `body.len() >= 256` and output is strictly smaller.
pub fn gzip_compress_if_smaller(body: &[u8], level: i32) -> Option<Vec<u8>> {
    compress_if_smaller_with_format(body, level, Format::Gzip)
}

/// Decompresses a single or multi-member gzip stream while enforcing a strict `max_output` byte ceiling.
pub fn gzip_decompress(encoded: &[u8], max_output: usize) -> Option<Vec<u8>> {
    decompress_with_format(encoded, max_output, Format::Gzip)
}

/// Updates an IEEE 802.3 CRC-32 checksum (pass `seed = 0` when starting).
pub fn crc32(seed: u32, data: &[u8]) -> u32 {
    unsafe { ffi::libdeflate_crc32(seed, raw_in_ptr(data), data.len()) }
}

/// Updates an Adler-32 checksum (pass `seed = 1` when starting).
pub fn adler32(seed: u32, data: &[u8]) -> u32 {
    unsafe { ffi::libdeflate_adler32(seed, raw_in_ptr(data), data.len()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_html() -> String {
        let mut sample = String::new();
        for i in 0..40 {
            sample.push_str(&format!(
                "<section class=\"eds-card eds-p-md eds-bg-card\" data-idx=\"{}\"><h3>Card {}</h3><p>Payload item {} with varied words and markup tokens.</p></section>\n",
                i, i, i * 17
            ));
        }
        sample
    }

    #[test]
    fn test_deflate_skips_tiny_and_incompressible_inputs() {
        assert!(gzip_compress_if_smaller(b"tiny payload", DEFLATE_FAST_LEVEL).is_none());
        assert!(zlib_compress_if_smaller(b"tiny payload", DEFLATE_FAST_LEVEL).is_none());
        assert!(deflate_compress_if_smaller(b"tiny payload", DEFLATE_FAST_LEVEL).is_none());

        let mut noisy = Vec::with_capacity(512);
        let mut x: u32 = 0x1234_5678;
        for _ in 0..512 {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            noisy.push((x & 0xff) as u8);
        }
        assert!(gzip_compress_if_smaller(&noisy, DEFLATE_FAST_LEVEL).is_none());
        assert!(zlib_compress_if_smaller(&noisy, DEFLATE_FAST_LEVEL).is_none());
        assert!(deflate_compress_if_smaller(&noisy, DEFLATE_FAST_LEVEL).is_none());
    }

    #[test]
    fn test_gzip_zlib_and_deflate_roundtrip_fast_and_max() {
        let sample = sample_html();
        let bytes = sample.as_bytes();

        let gz_fast = gzip_compress_if_smaller(bytes, DEFLATE_FAST_LEVEL).expect("gzip fast");
        let gz_max = gzip_compress_if_smaller(bytes, DEFLATE_MAX_LEVEL).expect("gzip max");
        assert_eq!(&gz_fast[..3], &[0x1f, 0x8b, 0x08]);
        assert!(gz_fast.len() < bytes.len() / 2);
        assert!(gz_max.len() <= gz_fast.len());
        assert_eq!(gzip_decompress(&gz_fast, bytes.len() + 64).as_deref(), Some(bytes));
        assert_eq!(gzip_decompress(&gz_max, bytes.len() + 64).as_deref(), Some(bytes));
        assert!(gzip_decompress(&gz_max, 128).is_none(), "max_output cap must reject oversized gzip output");

        let zl_fast = zlib_compress_if_smaller(bytes, DEFLATE_FAST_LEVEL).expect("zlib fast");
        assert_eq!(zlib_decompress(&zl_fast, bytes.len() + 64).as_deref(), Some(bytes));
        assert!(zlib_decompress(&zl_fast, 128).is_none());

        let df_fast = deflate_compress_if_smaller(bytes, DEFLATE_FAST_LEVEL).expect("deflate fast");
        assert_eq!(deflate_decompress(&df_fast, bytes.len() + 64).as_deref(), Some(bytes));
        assert!(deflate_decompress(&df_fast, 128).is_none());
    }

    #[test]
    fn test_gzip_supports_empty_and_multi_member_streams() {
        let empty_gz = gzip_compress(b"", DEFLATE_FAST_LEVEL).expect("empty gzip");
        assert_eq!(gzip_decompress(&empty_gz, 0).as_deref(), Some(&b""[..]));
        assert_eq!(gzip_decompress(&empty_gz, 64).as_deref(), Some(&b""[..]));

        let part1 = gzip_compress(b"hello ", DEFLATE_FAST_LEVEL).expect("part1");
        let part2 = gzip_compress(b"libdeflate!", DEFLATE_FAST_LEVEL).expect("part2");
        let mut combined = Vec::with_capacity(part1.len() + part2.len());
        combined.extend_from_slice(&part1);
        combined.extend_from_slice(&part2);
        assert_eq!(
            gzip_decompress(&combined, 1024).as_deref(),
            Some(&b"hello libdeflate!"[..])
        );
    }

    #[test]
    fn test_decompress_rejects_malformed_streams_safely() {
        assert!(gzip_decompress(&[], 1024).is_none());
        assert!(gzip_decompress(&[0x1f, 0x8b, 0x08, 0x00, 0xff], 1024).is_none());
        assert!(zlib_decompress(&[0x78, 0x9c, 0xff, 0xff], 1024).is_none());
        assert!(deflate_decompress(&[0xff, 0xff, 0x00], 1024).is_none());
    }

    #[test]
    fn test_crc32_and_adler32_vectors() {
        assert_eq!(crc32(0, b"123456789"), 0xCBF4_3926);
        assert_eq!(adler32(1, b"Wikipedia"), 0x11E6_0398);
    }
}
