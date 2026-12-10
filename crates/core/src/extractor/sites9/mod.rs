//! Ninth batch of site-specific extractors: mixed platforms that expose a
//! plain HTML page or JSON endpoint.
//!
//! Every module ports one upstream yt-dlp extractor (cited in the module
//! header) and keeps the parse step in a pure function so it can be tested
//! against an inline fixture offline. HLS/DASH manifests become one format
//! (`m3u8_native` / `http_dash_segments`), matching the engine's manifest
//! reader.
//!
//! Batch notes - candidates read upstream and deliberately skipped:
//!
//! - **3Speak** (`threespeak.py`): the watch page is now a SvelteKit app with
//!   no embedded `JSON.parse(...)` payload or `ogvideo`; the replacements are
//!   the Hive post RPC plus an authenticated `checker.3speak.tv/api/watch`
//!   endpoint (401 without a token).
//! - **Xinpianchang** (`xinpianchang.py`): the site answers datacenter requests
//!   with a JavaScript WAF challenge, so `__NEXT_DATA__` never arrives.
//! - **Telecaribe** (`telecaribe.py`): `play.telecaribe.co` no longer resolves.
//! - **1News multi-video articles** (`onenewsnz.py`): upstream returns a
//!   playlist of Brightcove/YouTube entries; the `Info` model is single-video,
//!   so only articles with exactly one video are delegated.
//!
//! Two ports were validated offline only because the live page is blocked from
//! this network (Cloudflare on Pinkbike, Varnish on GB News); see the module
//! headers for the exact probe result.
//!
//! Integration note: Dropbox shared links end in a media extension
//! (`....mp4?dl=0`), so [`dropbox::DropboxExtractor`] must be tried **before**
//! `DirectExtractor`. Otherwise the direct-media extractor returns the HTML
//! page as if it were a video file.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::Extractor;

pub mod dropbox;
pub mod gbnews;
pub mod germanupa;
pub mod onenewsnz;
pub mod pinkbike;
pub mod sapo;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(sapo::SapoExtractor),
        Box::new(dropbox::DropboxExtractor),
        Box::new(gbnews::GbNewsExtractor),
        Box::new(onenewsnz::OneNewsNzExtractor),
        Box::new(germanupa::GermanupaExtractor),
        Box::new(pinkbike::PinkbikeExtractor),
    ]
}

/// Decode UTF-8 while dropping invalid byte sequences, matching Python's
/// `bytes.decode('utf-8', 'ignore')`. `String::from_utf8_lossy` would insert
/// U+FFFD instead and shift the byte stream that the embed regexes rely on.
pub(crate) fn utf8_lossy_ignore(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match std::str::from_utf8(rest) {
            Ok(text) => {
                out.push_str(text);
                break;
            }
            Err(err) => {
                let valid = err.valid_up_to();
                if let Ok(text) = std::str::from_utf8(&rest[..valid]) {
                    out.push_str(text);
                }
                let skip = err.error_len().unwrap_or(rest.len() - valid);
                rest = &rest[valid + skip..];
                if rest.is_empty() {
                    break;
                }
            }
        }
    }
    out
}

/// Decode standard (not URL-safe) base64, ignoring ASCII whitespace. `None`
/// for malformed input, including a truncated group.
pub(crate) fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let mut out = Vec::with_capacity(input.len() / 4 * 3);
    let mut block = [0u8; 4];
    let mut filled = 0usize;
    let mut padding = 0usize;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            padding += 1;
            block[filled] = 0;
            filled += 1;
        } else {
            if padding > 0 {
                return None;
            }
            block[filled] = value(byte)?;
            filled += 1;
        }
        if filled == 4 {
            out.push((block[0] << 2) | (block[1] >> 4));
            if padding < 2 {
                out.push((block[1] << 4) | (block[2] >> 2));
            }
            if padding < 1 {
                out.push((block[2] << 6) | block[3]);
            }
            filled = 0;
            if padding > 0 {
                break;
            }
        }
    }
    if filled != 0 {
        return None;
    }
    Some(out)
}

static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)([A-Za-z_:][-A-Za-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+))"#)
        .expect("HTML attribute regex")
});

/// Value of one HTML attribute in a tag string (quoted or bare).
pub(crate) fn attribute(tag: &str, name: &str) -> Option<String> {
    for capture in ATTR_RE.captures_iter(tag) {
        if capture.get(1)?.as_str().eq_ignore_ascii_case(name) {
            let value = capture
                .get(2)
                .or_else(|| capture.get(3))
                .or_else(|| capture.get(4))?;
            return Some(decode_entities(value.as_str()));
        }
    }
    None
}

static TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<[^>]+>").expect("tag regex"));

/// Every tag in `html`, in document order.
pub(crate) fn tags(html: &str) -> Vec<&str> {
    TAG_RE.find_iter(html).map(|m| m.as_str()).collect()
}

/// Content of the first `<meta>` tag whose `property` or `name` equals `key`.
pub(crate) fn meta_content(html: &str, key: &str) -> Option<String> {
    for tag in tags(html) {
        if !tag.starts_with("<meta") {
            continue;
        }
        let label = attribute(tag, "property").or_else(|| attribute(tag, "name"));
        if label.as_deref() == Some(key) {
            if let Some(content) = attribute(tag, "content") {
                return Some(content);
            }
        }
    }
    None
}

/// Decode named and numeric HTML/XML entities. Unlike a full HTML parser this
/// only handles the shapes that appear in page metadata and RSS bodies.
pub(crate) fn decode_entities(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find(';').filter(|end| *end <= 10) else {
            out.push('&');
            rest = after;
            continue;
        };
        let entity = &after[..end];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => {
                if let Some(hex) = entity
                    .strip_prefix("#x")
                    .or_else(|| entity.strip_prefix("#X"))
                {
                    u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)
                } else if let Some(dec) = entity.strip_prefix('#') {
                    dec.parse::<u32>().ok().and_then(char::from_u32)
                } else {
                    None
                }
            }
        };
        match decoded {
            Some(ch) => out.push(ch),
            None => {
                out.push('&');
                out.push_str(entity);
                out.push(';');
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// Text of the first `<tag>...</tag>` pair, entity-decoded and trimmed.
pub(crate) fn tag_text(xml: &str, tag: &str) -> Option<String> {
    let pattern = format!(
        r"(?s)<{}\b[^>]*>(.*?)</{}>",
        regex::escape(tag),
        regex::escape(tag)
    );
    let regex = Regex::new(&pattern).ok()?;
    let capture = regex.captures(xml)?;
    let text = decode_entities(capture.get(1)?.as_str());
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn escape(value: &str) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("value", value);
    serializer
        .finish()
        .strip_prefix("value=")
        .unwrap_or_default()
        .to_string()
}

/// Build a query string from pairs, percent-encoding each value.
pub(crate) fn query(pairs: &[(&str, &str)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| format!("{}={}", escape(key), escape(value)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Decode `%XX` escapes (but not `+`) in one URL path segment.
pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Lowercase extension from a URL path, or `default` when there is none.
pub(crate) fn media_ext(url: &str, default: &str) -> String {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| default.to_string())
}

/// `Some` when a JSON value is a non-empty string, else `None`.
pub(crate) fn json_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_ignores_invalid_bytes() {
        // 0x7f is valid, 0xff is not; Python's errors='ignore' drops the latter.
        assert_eq!(utf8_lossy_ignore(b"a\xffb"), "ab");
        assert_eq!(utf8_lossy_ignore("é".as_bytes()), "é");
        assert_eq!(utf8_lossy_ignore(b"\n\x03https"), "\n\u{3}https");
    }

    #[test]
    fn base64_round_trip() {
        assert_eq!(base64_decode("aGVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode("aGVsbG8h").unwrap(), b"hello!");
        assert_eq!(base64_decode("").unwrap(), b"");
        assert!(base64_decode("a").is_none());
        assert!(base64_decode("no*pe").is_none());
    }

    #[test]
    fn attribute_values_cover_quote_styles() {
        let tag =
            r#"<div class="simplestream" data-uvid='abc' data-key=plain data-env="production">"#;
        assert_eq!(attribute(tag, "class").as_deref(), Some("simplestream"));
        assert_eq!(attribute(tag, "data-uvid").as_deref(), Some("abc"));
        assert_eq!(attribute(tag, "data-key").as_deref(), Some("plain"));
        assert_eq!(attribute(tag, "data-env").as_deref(), Some("production"));
        assert_eq!(attribute(tag, "missing"), None);
    }

    #[test]
    fn meta_lookup_is_order_independent() {
        let html = r#"<meta content="Title" property="og:title"><meta name="og:image" content="https://x/i.jpg">"#;
        assert_eq!(meta_content(html, "og:title").as_deref(), Some("Title"));
        assert_eq!(
            meta_content(html, "og:image").as_deref(),
            Some("https://x/i.jpg")
        );
        assert_eq!(meta_content(html, "og:description"), None);
    }

    #[test]
    fn entities_decode_named_and_numeric() {
        assert_eq!(decode_entities("a &amp; b"), "a & b");
        assert_eq!(decode_entities("&#39;x&#x27;"), "'x'");
        assert_eq!(decode_entities("100 &euro;"), "100 &euro;");
        assert_eq!(decode_entities("&"), "&");
    }

    #[test]
    fn tagged_text_is_scoped_and_trimmed() {
        let xml = "<item><title>A &amp; B</title><sapo:author>me</sapo:author></item>";
        assert_eq!(tag_text(xml, "title").as_deref(), Some("A & B"));
        assert_eq!(tag_text(xml, "sapo:author").as_deref(), Some("me"));
        assert_eq!(tag_text(xml, "missing"), None);
    }
}
