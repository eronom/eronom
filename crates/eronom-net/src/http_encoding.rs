//! HTTP `Accept-Encoding` negotiation, MIME eligibility, and encoded `ETag` helpers.

/// Selected HTTP response content-coding negotiated from a client `Accept-Encoding` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentEncoding {
    /// Brotli (`Content-Encoding: br`)
    Br,
    /// Gzip (`Content-Encoding: gzip`)
    Gzip,
    /// Deflate (`Content-Encoding: deflate`)
    Deflate,
    /// Uncompressed raw representation
    Identity,
}

impl ContentEncoding {
    /// Returns the HTTP `Content-Encoding` header value, or `None` for `Identity`.
    pub fn header_value(self) -> Option<&'static str> {
        match self {
            Self::Br => Some("br"),
            Self::Gzip => Some("gzip"),
            Self::Deflate => Some("deflate"),
            Self::Identity => None,
        }
    }

    /// Returns the precompressed sidecar file extension suffix without leading dot.
    pub fn sidecar_ext(self) -> Option<&'static str> {
        match self {
            Self::Br => Some("br"),
            Self::Gzip => Some("gz"),
            Self::Deflate | Self::Identity => None,
        }
    }

    /// Returns the `ETag` variant suffix appended before the closing quote.
    pub fn etag_suffix(self) -> &'static str {
        match self {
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

/// Negotiates the preferred encoding (`br` -> `gzip` -> `deflate` -> `identity`) honoring HTTP `q` weights.
pub fn negotiate_content_encoding(accept_encoding: Option<&str>) -> ContentEncoding {
    let Some(header) = accept_encoding else {
        return ContentEncoding::Identity;
    };

    let mut br_q: Option<f32> = None;
    let mut gzip_q: Option<f32> = None;
    let mut deflate_q: Option<f32> = None;
    let mut star_q: Option<f32> = None;

    for part in header.split(',') {
        let (coding, q) = parse_coding_item(part);
        if coding.eq_ignore_ascii_case("br") {
            br_q = Some(br_q.map_or(q, |prev| prev.max(q)));
        } else if coding.eq_ignore_ascii_case("gzip") || coding.eq_ignore_ascii_case("x-gzip") {
            gzip_q = Some(gzip_q.map_or(q, |prev| prev.max(q)));
        } else if coding.eq_ignore_ascii_case("deflate") {
            deflate_q = Some(deflate_q.map_or(q, |prev| prev.max(q)));
        } else if coding == "*" {
            star_q = Some(star_q.map_or(q, |prev| prev.max(q)));
        }
    }

    let eff_br = br_q.or(star_q).unwrap_or(0.0);
    let eff_gzip = gzip_q.or(star_q).unwrap_or(0.0);
    let eff_deflate = deflate_q.or(star_q).unwrap_or(0.0);

    if eff_br <= 0.0 && eff_gzip <= 0.0 && eff_deflate <= 0.0 {
        ContentEncoding::Identity
    } else if eff_br >= eff_gzip && eff_br >= eff_deflate {
        ContentEncoding::Br
    } else if eff_gzip >= eff_deflate {
        ContentEncoding::Gzip
    } else {
        ContentEncoding::Deflate
    }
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
    fn test_negotiate_content_encoding_prioritizes_br_and_q_values() {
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
            negotiate_content_encoding(Some("br;q=0, gzip;q=0, *;q=0.5")),
            ContentEncoding::Deflate
        );
        assert_eq!(
            negotiate_content_encoding(Some("br;q=0, gzip;q=0, deflate;q=0")),
            ContentEncoding::Identity
        );
        assert!(accepts_deflate(Some("gzip, deflate")));
        assert!(!accepts_deflate(Some("deflate;q=0, gzip")));
        assert_eq!(negotiate_content_encoding(None), ContentEncoding::Identity);
    }

    #[test]
    fn test_make_encoded_etag_preserves_quotes_and_suffix() {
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
}
