//! HTTP `Accept-Encoding` negotiation, MIME eligibility, and encoded `ETag` helpers.

/// Selected HTTP response content-coding negotiated from a client `Accept-Encoding` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentEncoding {
    /// Zstandard (`Content-Encoding: zstd`)
    Zstd,
    /// Brotli (`Content-Encoding: br`)
    Br,
    /// Gzip (`Content-Encoding: gzip`)
    Gzip,
    /// Deflate (`Content-Encoding: deflate`)
    Deflate,
    /// Uncompressed raw representation
    Identity,
}

/// Unified stateful streaming encoder for incremental chunked HTTP compression (`zstd`, `gzip`, `deflate`).
pub enum StreamEncoder {
    Zlib(crate::zlib::ZlibEncoder),
    Zstd(crate::zstd::ZstdEncoder),
}

impl StreamEncoder {
    /// Feeds `input` into the active stream compressor using `flush` and returns emitted bytes.
    pub fn push(&mut self, input: &[u8], flush: crate::zlib::FlushMode) -> Option<Vec<u8>> {
        match self {
            Self::Zlib(enc) => enc.push(input, flush),
            Self::Zstd(enc) => enc.push(input, flush),
        }
    }

    /// Finalizes the active compressed stream or frame and returns trailing trailer bytes.
    pub fn finish(&mut self) -> Option<Vec<u8>> {
        match self {
            Self::Zlib(enc) => enc.finish(),
            Self::Zstd(enc) => enc.finish(),
        }
    }
}

impl ContentEncoding {
    /// Returns the HTTP `Content-Encoding` header value, or `None` for `Identity`.
    pub fn header_value(self) -> Option<&'static str> {
        match self {
            Self::Zstd => Some("zstd"),
            Self::Br => Some("br"),
            Self::Gzip => Some("gzip"),
            Self::Deflate => Some("deflate"),
            Self::Identity => None,
        }
    }

    /// Returns the precompressed sidecar file extension suffix without leading dot.
    pub fn sidecar_ext(self) -> Option<&'static str> {
        match self {
            Self::Zstd => Some("zst"),
            Self::Br => Some("br"),
            Self::Gzip => Some("gz"),
            Self::Deflate | Self::Identity => None,
        }
    }

    /// Returns the `ETag` variant suffix appended before the closing quote.
    pub fn etag_suffix(self) -> &'static str {
        match self {
            Self::Zstd => "-zst",
            Self::Br => "-br",
            Self::Gzip => "-gz",
            Self::Deflate => "-df",
            Self::Identity => "",
        }
    }

    /// Compresses `body` using fast runtime quality/level settings for this encoding,
    /// returning `None` for `Identity` or when compressed output is not strictly smaller.
    pub fn compress_fast(self, body: &[u8]) -> Option<Vec<u8>> {
        match self {
            Self::Zstd => crate::zstd::compress_if_smaller(body, crate::zstd::ZSTD_FAST_LEVEL),
            Self::Br => crate::brotli::compress_if_smaller(body, crate::brotli::BROTLI_FAST_QUALITY),
            Self::Gzip => crate::deflate::gzip_compress_if_smaller(
                body,
                crate::deflate::DEFLATE_FAST_LEVEL,
            ),
            Self::Deflate => crate::deflate::zlib_compress_if_smaller(
                body,
                crate::deflate::DEFLATE_FAST_LEVEL,
            ),
            Self::Identity => None,
        }
    }

    /// Creates a stateful streaming `zlib` encoder (`gzip` / `deflate`) for legacy callers.
    pub fn stream_encoder(self) -> Option<crate::zlib::ZlibEncoder> {
        match self {
            Self::Gzip => crate::zlib::ZlibEncoder::new(
                crate::zlib::StreamFormat::Gzip,
                crate::zlib::ZLIB_DEFAULT_LEVEL,
            ),
            Self::Deflate => crate::zlib::ZlibEncoder::new(
                crate::zlib::StreamFormat::Zlib,
                crate::zlib::ZLIB_DEFAULT_LEVEL,
            ),
            Self::Zstd | Self::Br | Self::Identity => None,
        }
    }

    /// Creates a unified stateful streaming encoder (`zstd`, `gzip`, `deflate`) for chunked HTTP compression.
    pub fn unified_stream_encoder(self) -> Option<StreamEncoder> {
        match self {
            Self::Zstd => {
                crate::zstd::ZstdEncoder::new(crate::zstd::ZSTD_FAST_LEVEL).map(StreamEncoder::Zstd)
            }
            Self::Gzip | Self::Deflate => self.stream_encoder().map(StreamEncoder::Zlib),
            Self::Br | Self::Identity => None,
        }
    }
}

fn parse_encoding_qualities(header: &str) -> (f32, f32, f32, f32) {
    let mut zstd_q: Option<f32> = None;
    let mut br_q: Option<f32> = None;
    let mut gzip_q: Option<f32> = None;
    let mut deflate_q: Option<f32> = None;
    let mut star_q: Option<f32> = None;

    for part in header.split(',') {
        let (coding, q) = parse_coding_item(part);
        if coding.eq_ignore_ascii_case("zstd") {
            zstd_q = Some(zstd_q.map_or(q, |prev| prev.max(q)));
        } else if coding.eq_ignore_ascii_case("br") {
            br_q = Some(br_q.map_or(q, |prev| prev.max(q)));
        } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
            gzip_q = Some(gzip_q.map_or(q, |prev| prev.max(q)));
        } else if coding.eq_ignore_ascii_case("deflate") {
            deflate_q = Some(deflate_q.map_or(q, |prev| prev.max(q)));
        } else if coding == "*" {
            star_q = Some(star_q.map_or(q, |prev| prev.max(q)));
        }
    }

    (
        zstd_q.or(star_q).unwrap_or(0.0),
        br_q.or(star_q).unwrap_or(0.0),
        gzip_q.or(star_q).unwrap_or(0.0),
        deflate_q.or(star_q).unwrap_or(0.0),
    )
}

fn parse_coding_item(item: &str) -> (&str, f32) {
    let mut segments = item.split(';');
    let coding = segments.next().unwrap_or("").trim();
    let mut q = 1.0f32;
    for param in segments {
        let param = param.trim();
        if let Some(q_val) = param
            .strip_prefix("q=")
            .or_else(|| param.strip_prefix("Q="))
        {
            match q_val.trim().parse::<f32>() {
                Ok(parsed) if parsed.is_finite() => q = parsed.clamp(0.0, 1.0),
                _ => q = 0.0,
            }
        }
    }
    (coding, q)
}

/// Negotiates the preferred encoding (`zstd` -> `br` -> `gzip` -> `deflate` -> `identity`) honoring HTTP `q` weights.
pub fn negotiate_content_encoding(accept_encoding: Option<&str>) -> ContentEncoding {
    let Some(header) = accept_encoding else {
        return ContentEncoding::Identity;
    };
    let (eff_zstd, eff_br, eff_gzip, eff_deflate) = parse_encoding_qualities(header);

    if eff_zstd <= 0.0 && eff_br <= 0.0 && eff_gzip <= 0.0 && eff_deflate <= 0.0 {
        ContentEncoding::Identity
    } else if eff_zstd >= eff_br && eff_zstd >= eff_gzip && eff_zstd >= eff_deflate {
        ContentEncoding::Zstd
    } else if eff_br >= eff_gzip && eff_br >= eff_deflate {
        ContentEncoding::Br
    } else if eff_gzip >= eff_deflate {
        ContentEncoding::Gzip
    } else {
        ContentEncoding::Deflate
    }
}

/// Negotiates the preferred incremental streaming encoding (`zstd` -> `gzip` -> `deflate` -> `identity`).
pub fn negotiate_streaming_content_encoding(accept_encoding: Option<&str>) -> ContentEncoding {
    let Some(header) = accept_encoding else {
        return ContentEncoding::Identity;
    };
    let (eff_zstd, _eff_br, eff_gzip, eff_deflate) = parse_encoding_qualities(header);

    if eff_zstd <= 0.0 && eff_gzip <= 0.0 && eff_deflate <= 0.0 {
        ContentEncoding::Identity
    } else if eff_zstd >= eff_gzip && eff_zstd >= eff_deflate {
        ContentEncoding::Zstd
    } else if eff_gzip >= eff_deflate {
        ContentEncoding::Gzip
    } else {
        ContentEncoding::Deflate
    }
}

fn prepare_streaming_headers(
    status_code: u16,
    is_head: bool,
    default_content_type: &str,
    headers: &mut Vec<(String, String)>,
) -> bool {
    let status_allows_body = !matches!(status_code, 100..=199 | 204 | 304);
    let effective_ct = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .unwrap_or(default_content_type);
    let has_encoding_or_range = headers.iter().any(|(k, _)| {
        k.eq_ignore_ascii_case("content-encoding") || k.eq_ignore_ascii_case("content-range")
    });
    let no_transform = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("cache-control") && v.to_ascii_lowercase().contains("no-transform")
    });
    if !status_allows_body
        || has_encoding_or_range
        || no_transform
        || !is_compressible_mime(effective_ct)
    {
        return false;
    }

    let has_vary_ae = headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("vary")
            && (v.trim() == "*" || v.to_ascii_lowercase().contains("accept-encoding"))
    });
    if !has_vary_ae {
        headers.push(("vary".to_string(), "Accept-Encoding".to_string()));
    }

    !is_head
}

/// Checks HTTP streaming eligibility, appends `Vary` / `Content-Encoding` headers,
/// and returns a stateful [`crate::zlib::ZlibEncoder`] when negotiated.
pub fn prepare_streaming_compression(
    status_code: u16,
    is_head: bool,
    default_content_type: &str,
    accept_encoding: Option<&str>,
    headers: &mut Vec<(String, String)>,
) -> Option<crate::zlib::ZlibEncoder> {
    if !prepare_streaming_headers(status_code, is_head, default_content_type, headers) {
        return None;
    }
    let negotiated = negotiate_streaming_content_encoding(accept_encoding);
    let enc = negotiated.stream_encoder()?;
    if let Some(enc_val) = negotiated.header_value() {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        headers.push(("content-encoding".to_string(), enc_val.to_string()));
    }
    Some(enc)
}

/// Checks HTTP streaming eligibility, appends `Vary` / `Content-Encoding` headers,
/// and returns a unified [`StreamEncoder`] (`zstd`, `gzip`, `deflate`) when negotiated.
pub fn prepare_unified_streaming_compression(
    status_code: u16,
    is_head: bool,
    default_content_type: &str,
    accept_encoding: Option<&str>,
    headers: &mut Vec<(String, String)>,
) -> Option<StreamEncoder> {
    if !prepare_streaming_headers(status_code, is_head, default_content_type, headers) {
        return None;
    }
    let negotiated = negotiate_streaming_content_encoding(accept_encoding);
    let enc = negotiated.unified_stream_encoder()?;
    if let Some(enc_val) = negotiated.header_value() {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        headers.push(("content-encoding".to_string(), enc_val.to_string()));
    }
    Some(enc)
}

fn accepts_any_coding(accept_encoding: Option<&str>, names: &[&str]) -> bool {
    let Some(header) = accept_encoding else {
        return false;
    };
    for part in header.split(',') {
        let (coding, q) = parse_coding_item(part);
        if q > 0.0 && names.iter().any(|cand| coding.eq_ignore_ascii_case(cand)) {
            return true;
        }
    }
    false
}

/// Returns `true` when `Accept-Encoding` explicitly accepts `zstd` with positive `q`.
pub fn accepts_zstd(accept_encoding: Option<&str>) -> bool {
    accepts_any_coding(accept_encoding, &["zstd"])
}

/// Returns `true` when `Accept-Encoding` explicitly accepts `gzip`/`x-gzip` with positive `q`.
pub fn accepts_gzip(accept_encoding: Option<&str>) -> bool {
    accepts_any_coding(accept_encoding, &["gzip", "x-gzip"])
}

/// Returns `true` when `Accept-Encoding` explicitly accepts `deflate` with positive `q`.
pub fn accepts_deflate(accept_encoding: Option<&str>) -> bool {
    accepts_any_coding(accept_encoding, &["deflate"])
}

/// Returns `true` for textual, script, stylesheet, structured, SVG, and WASM MIME types.
pub fn is_compressible_mime(content_type: &str) -> bool {
    let media_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media_type.starts_with("text/")
        || matches!(
            media_type.as_str(),
            "application/javascript"
                | "application/x-javascript"
                | "application/json"
                | "application/xml"
                | "application/xhtml+xml"
                | "application/rss+xml"
                | "application/atom+xml"
                | "application/wasm"
                | "image/svg+xml"
        )
        || media_type.ends_with("+json")
        || media_type.ends_with("+xml")
}

/// Returns the variant-tagged `ETag` string corresponding to `encoding`.
pub fn make_encoded_etag(etag: &str, encoding: ContentEncoding) -> String {
    let suffix = encoding.etag_suffix();
    if suffix.is_empty() {
        return etag.to_string();
    }
    if let Some(stripped) = etag.strip_suffix('"') {
        format!("{}{}\"", stripped, suffix)
    } else {
        format!("{}{}", etag, suffix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_negotiate_content_encoding_prioritizes_zstd_br_and_q_values() {
        assert_eq!(
            negotiate_content_encoding(Some("gzip, deflate, br, zstd")),
            ContentEncoding::Zstd
        );
        assert_eq!(
            negotiate_content_encoding(Some("zstd;q=0.5, br;q=0.9, gzip;q=0.8")),
            ContentEncoding::Br
        );
        assert_eq!(
            negotiate_content_encoding(Some("gzip, deflate, br")),
            ContentEncoding::Br
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0.5, gzip;q=0.9")),
            ContentEncoding::Gzip
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0, gzip;q=0.8")),
            ContentEncoding::Gzip
        );
        assert_eq!(
            negotiate_content_encoding(Some("gzip, deflate")),
            ContentEncoding::Gzip
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0, *;q=0.5")),
            ContentEncoding::Zstd
        );
        assert_eq!(
            negotiate_content_encoding(Some("zstd;q=0, br;q=0, *;q=0.5")),
            ContentEncoding::Gzip
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0, gzip;q=0")),
            ContentEncoding::Identity
        );
        assert_eq!(
            negotiate_content_encoding(Some("deflate")),
            ContentEncoding::Deflate
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0.2, gzip;q=0.4, deflate;q=0.9")),
            ContentEncoding::Deflate
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0, gzip;q=0, deflate;q=0.7")),
            ContentEncoding::Deflate
        );
        assert_eq!(
            negotiate_content_encoding(Some("zstd;q=0, br;q=0, gzip;q=0, *;q=0.5")),
            ContentEncoding::Deflate
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0, gzip;q=0, deflate;q=0")),
            ContentEncoding::Identity
        );
        assert!(accepts_zstd(Some("gzip, deflate, br, zstd")));
        assert!(!accepts_zstd(Some("zstd;q=0, br")));
        assert!(accepts_deflate(Some("gzip, deflate")));
        assert!(!accepts_deflate(Some("deflate;q=0, gzip")));
        assert_eq!(negotiate_content_encoding(None), ContentEncoding::Identity);
    }

    #[test]
    fn test_make_encoded_etag_preserves_quotes_and_suffix() {
        assert_eq!(
            make_encoded_etag("\"123-456\"", ContentEncoding::Zstd),
            "\"123-456-zst\""
        );
        assert_eq!(
            make_encoded_etag("\"123-456\"", ContentEncoding::Br),
            "\"123-456-br\""
        );
        assert_eq!(
            make_encoded_etag("\"123-456\"", ContentEncoding::Gzip),
            "\"123-456-gz\""
        );
        assert_eq!(
            make_encoded_etag("\"123-456\"", ContentEncoding::Deflate),
            "\"123-456-df\""
        );
        assert_eq!(
            make_encoded_etag("\"123-456\"", ContentEncoding::Identity),
            "\"123-456\""
        );
    }

    #[test]
    fn test_negotiate_streaming_and_prepare_compression() {
        assert_eq!(
            negotiate_streaming_content_encoding(Some("gzip, deflate, br, zstd")),
            ContentEncoding::Zstd
        );
        assert_eq!(
            negotiate_streaming_content_encoding(Some("zstd;q=0.4, gzip;q=0.9")),
            ContentEncoding::Gzip
        );
        assert_eq!(
            negotiate_streaming_content_encoding(Some("gzip, deflate, br")),
            ContentEncoding::Gzip
        );
        assert_eq!(
            negotiate_streaming_content_encoding(Some("br;q=1.0, deflate;q=0.9, gzip;q=0.5")),
            ContentEncoding::Deflate
        );
        assert_eq!(
            negotiate_streaming_content_encoding(Some("br, gzip;q=0, deflate;q=0")),
            ContentEncoding::Identity
        );

        let mut hdrs_zst = vec![
            ("content-type".to_string(), "text/html; charset=utf-8".to_string()),
            ("content-length".to_string(), "999".to_string()),
        ];
        let mut enc_zst = prepare_unified_streaming_compression(
            200,
            false,
            "text/html; charset=utf-8",
            Some("gzip, deflate, br, zstd"),
            &mut hdrs_zst,
        )
        .expect("zstd stream encoder");
        assert!(hdrs_zst.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-encoding") && v == "zstd"));
        assert!(!hdrs_zst.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length")));
        let mut zst_wire = enc_zst
            .push(b"Streaming zstd payload repeated! ", crate::zlib::FlushMode::Sync)
            .unwrap();
        zst_wire.extend_from_slice(&enc_zst.finish().unwrap());
        assert_eq!(
            crate::zstd::decompress(&zst_wire, 1024).as_deref(),
            Some(b"Streaming zstd payload repeated! ".as_slice())
        );

        let mut hdrs = vec![
            ("content-type".to_string(), "text/html; charset=utf-8".to_string()),
            ("content-length".to_string(), "999".to_string()),
        ];
        let enc = prepare_streaming_compression(
            200,
            false,
            "text/html; charset=utf-8",
            Some("gzip, deflate, br"),
            &mut hdrs,
        );
        assert!(enc.is_some());
        assert!(hdrs.iter().any(|(k, v)| k.eq_ignore_ascii_case("content-encoding") && v == "gzip"));
        assert!(hdrs.iter().any(|(k, v)| k.eq_ignore_ascii_case("vary") && v == "Accept-Encoding"));
        assert!(!hdrs.iter().any(|(k, _)| k.eq_ignore_ascii_case("content-length")));

        let mut head_hdrs = vec![("content-type".to_string(), "text/plain".to_string())];
        assert!(
            prepare_streaming_compression(200, true, "text/plain", Some("gzip"), &mut head_hdrs)
                .is_none()
        );

        let mut no_tx_hdrs = vec![
            ("content-type".to_string(), "text/plain".to_string()),
            ("cache-control".to_string(), "no-transform".to_string()),
        ];
        assert!(
            prepare_streaming_compression(200, false, "text/plain", Some("gzip"), &mut no_tx_hdrs)
                .is_none()
        );

        let mut png_hdrs = vec![("content-type".to_string(), "image/png".to_string())];
        assert!(
            prepare_streaming_compression(200, false, "image/png", Some("gzip"), &mut png_hdrs)
                .is_none()
        );
    }
}
