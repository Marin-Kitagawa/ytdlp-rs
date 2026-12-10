//! Eighth batch of site-specific extractors: image/art communities, event
//! portals and a news video site.
//!
//! Every module ports one upstream yt-dlp extractor (cited in the module
//! header) and keeps the parse step in a pure function so it can be tested
//! against an inline fixture offline. HLS manifests become one
//! `m3u8_native` format; the engine downloads the segments itself.
//!
//! Batch notes - candidates that were read upstream and deliberately skipped:
//!
//! - **Sina** (`sina.py`): the `h5play` metadata endpoint still answers, but
//!   both media resolvers are gone - `api.ivideo.sina.com.cn/v_play_ipad.php`
//!   returns `400 Access denied` and `ask.ivideo.sina.com.cn` no longer
//!   resolves. Shipping it would only produce dead URLs.
//! - **Scrolller** (`scrolller.py`): the private GraphQL endpoint is gone and
//!   the HTML page (plus its `?_rsc=` flight request) is behind a Cloudflare
//!   managed challenge that answers 403 to `ureq`; the media itself is only
//!   reachable after the challenge. Not portable with this HTTP stack.
//! - **Laracasts** (`laracasts.py`): the page exposes a Cloudflare playback
//!   manifest, but playback is gated by a per-video `lc_video_auth` cookie set
//!   on a path-scoped domain. The downloader fetches with a fresh agent and
//!   does not replay the extractor cookie jar, so the manifest answers 403.
//!
//! Flickr is included: the beacon key alone is rejected (502) but works once
//! the photo page's cookies are in the context jar, which is why the module
//! fetches the page before the API.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::Extractor;
use crate::Error;

pub mod dailywire;
pub mod flickr;
pub mod gopro;
pub mod on24;
pub mod piapro;
pub mod udn;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(on24::On24Extractor),
        Box::new(dailywire::DailyWireExtractor),
        Box::new(flickr::FlickrExtractor),
        Box::new(gopro::GoProExtractor),
        Box::new(piapro::PiaproExtractor),
        Box::new(udn::UdnExtractor),
    ]
}

/// GET a page or endpoint and read the body as text.
pub(crate) fn request_text(
    ctx: &crate::extractor::Ctx,
    url: &str,
    what: &str,
) -> Result<String, Error> {
    crate::extractor::sites::request_text(ctx, url, &[], what)
}

/// GET a JSON document.
pub(crate) fn fetch_json(
    ctx: &crate::extractor::Ctx,
    url: &str,
    what: &str,
) -> Result<serde_json::Value, Error> {
    crate::extractor::sites::fetch_json(ctx, url, what)
}

/// GET a page with the context's cookie jar, absorbing `Set-Cookie` headers.
pub(crate) fn request_text_cookies(
    ctx: &crate::extractor::Ctx,
    url: &str,
    what: &str,
) -> Result<String, Error> {
    let response = ctx
        .request(url)
        .get()
        .map_err(|err| Error::NoMedia(format!("{what}: request for {url} failed: {err}")))?;
    response
        .into_string()
        .map_err(|err| Error::NoMedia(format!("{what}: could not read the response body: {err}")))
}

/// GET a JSON document with the context's cookie jar.
pub(crate) fn fetch_json_cookies(
    ctx: &crate::extractor::Ctx,
    url: &str,
    what: &str,
) -> Result<serde_json::Value, Error> {
    let body = request_text_cookies(ctx, url, what)?;
    serde_json::from_str(&body)
        .map_err(|err| Error::NoMedia(format!("{what}: unexpected JSON at {url}: {err}")))
}

/// Decode unpadded base64url (the encoding used inside JSON Web Tokens).
///
/// `-`/`_` map to the URL-safe alphabet and `+`/`/` are accepted as well so a
/// caller can pass a plain base64 fragment by mistake without failing.
pub(crate) fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut accumulator: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        if byte == b'=' {
            break;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        };
        accumulator = (accumulator << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((accumulator >> bits) as u8);
            accumulator &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Extension named by a media URL, falling back to `default`.
pub(crate) fn media_ext(url: &str, default: &str) -> String {
    let ext = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| default.to_string());
    ext
}

/// Parse a human-readable size (`5.8MB`, `1,234 KB`, `900 B`) into bytes.
pub(crate) fn parse_size(raw: &str) -> Option<u64> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !ch.is_whitespace() && *ch != ',')
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let split = cleaned
        .find(|ch: char| ch.is_ascii_alphabetic())
        .unwrap_or(cleaned.len());
    let (number, unit) = cleaned.split_at(split);
    let value: f64 = number.parse().ok()?;
    if !value.is_finite() || value < 0.0 {
        return None;
    }
    let multiplier = match unit.to_ascii_uppercase().as_str() {
        "" | "B" => 1.0,
        "KB" => 1024.0,
        "MB" => 1024.0 * 1024.0,
        "GB" => 1024.0 * 1024.0 * 1024.0,
        "TB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return None,
    };
    Some((value * multiplier).round() as u64)
}

/// Decode the escapes that appear inside single-quoted JavaScript strings.
pub(crate) fn unescape_js_single(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

static META_OG_IMAGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<meta[^>]+(?:property|name)="(?:og|twitter):image"[^>]+content="([^"]+)""#)
        .expect("og:image regex")
});

static META_OG_IMAGE_REVERSED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<meta[^>]+content="([^"]+)"[^>]+(?:property|name)="(?:og|twitter):image""#)
        .expect("og:image reversed regex")
});

/// Find a `<meta property="og:image">` (or `twitter:image`) content value.
pub(crate) fn meta_image(html: &str) -> Option<String> {
    META_OG_IMAGE_RE
        .captures(html)
        .or_else(|| META_OG_IMAGE_REVERSED_RE.captures(html))
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert!(extractors.len() >= 6);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        for key in ["on24", "dailywire", "flickr", "gopro", "piapro", "udn"] {
            assert!(keys.contains(&key), "missing {key}");
        }
    }

    #[test]
    fn base64url_decodes_jwt_payload() {
        let payload = "eyJtZWRpdW1faWQiOiIxOTY0ODQ5NzQ5MzU4MDE5ODUzIn0";
        let decoded = base64url_decode(payload).expect("base64url");
        assert_eq!(
            String::from_utf8(decoded).unwrap(),
            r#"{"medium_id":"1964849749358019853"}"#
        );
        assert!(base64url_decode("!!!").is_none());
    }

    #[test]
    fn size_units() {
        assert_eq!(parse_size("5.8MB"), Some(6_081_741));
        assert_eq!(parse_size("1,234 KB"), Some(1_263_616));
        assert_eq!(parse_size("900 B"), Some(900));
        assert_eq!(parse_size("12"), Some(12));
        assert_eq!(parse_size("large"), None);
    }

    #[test]
    fn js_single_quote_escapes() {
        assert_eq!(unescape_js_single(r"a\'b\nc"), "a'b\nc");
    }

    #[test]
    fn meta_image_reads_both_attribute_orders() {
        let forward = r#"<meta property="og:image" content="https://x/y.jpg">"#;
        let reversed = r#"<meta content="https://x/z.jpg" name="twitter:image">"#;
        assert_eq!(meta_image(forward).as_deref(), Some("https://x/y.jpg"));
        assert_eq!(meta_image(reversed).as_deref(), Some("https://x/z.jpg"));
    }
}
