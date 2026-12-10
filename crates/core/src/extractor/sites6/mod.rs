//! Sixth batch of site-specific extractors: video platforms and player embeds.
//!
//! Like [`crate::extractor::sites`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps the parse step in a pure
//! function so it can be tested against an inline fixture offline.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs (or
//! HLS/DASH manifests, which the engine downloads itself) are included. None of
//! them need a login, a JavaScript runtime or a hardcoded secret.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **Viqeo** (`viqeo.py`): upstream marks the extractor `_WORKING = False`.
//!   The embed page no longer carries the `SLOT_DATA` blob the extractor reads;
//!   it now ships a `window.DATA` object whose `metadata.mediaFiles` array is
//!   empty (media URLs are resolved later by the JS starter), and the
//!   `api.viqeo.tv/v1/data/startup` endpoint returns `data: null` for the
//!   shipped test ids. There is no static source of playable URLs to parse.
//! - **Plyr** (`plyr.py`): this is an embed *discovery* helper, not a single
//!   video extractor: it has no `_VALID_URL` and only yields Vimeo/YouTube URLs
//!   found in `data-plyr-*` attributes. Scanning arbitrary webpages is the
//!   generic extractor's job, so there is nothing to port as an `Extractor`.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::Extractor;
use crate::Error;

pub mod cloudflarestream;
pub mod crowdbunker;
pub mod dumpert;
pub mod embedly;
pub mod mux;
pub mod theweatherchannel;
pub mod vbox7;

/// Every extractor added by this batch. The engine registry can splice these
/// in front of the generic fallback:
///
/// ```ignore
/// for extractor in ytdlp_core::extractor::sites6::all() { ... }
/// ```
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(mux::MuxExtractor),
        Box::new(cloudflarestream::CloudflareStreamExtractor),
        Box::new(dumpert::DumpertExtractor),
        Box::new(crowdbunker::CrowdBunkerExtractor),
        Box::new(theweatherchannel::TheWeatherChannelExtractor),
        Box::new(vbox7::Vbox7Extractor),
        Box::new(embedly::EmbedlyExtractor),
    ]
}

/// A plain browser user agent for endpoints that reject the engine's default
/// one. Unlike [`crate::extractor::sites3::COMPAT_UA`] this is a full Chrome
/// string, which the CDN-backed sites in this batch expect.
pub(crate) const BROWSER_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0.0.0 Safari/537.36";

/// GET `url` with extra request headers and read the body as text.
pub(crate) fn request_text(
    ctx: &crate::extractor::Ctx,
    url: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<String, Error> {
    crate::extractor::sites::request_text(ctx, url, headers, what)
}

/// GET a JSON document with extra request headers.
pub(crate) fn fetch_json(
    ctx: &crate::extractor::Ctx,
    url: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<Value, Error> {
    crate::extractor::sites2::fetch_json(ctx, url, headers, what)
}

/// POST a JSON body and parse a JSON response.
pub(crate) fn post_json(
    ctx: &crate::extractor::Ctx,
    url: &str,
    body: &Value,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<Value, Error> {
    crate::extractor::sites2::post_json(ctx, url, body, headers, what)
}

/// `https`, or `http` for the rare plain-text endpoint.
pub(crate) fn protocol_of(url: &str) -> String {
    if url.trim_start().to_ascii_lowercase().starts_with("http://") {
        "http".into()
    } else {
        "https".into()
    }
}

/// Extension from the last path segment, or `None` when the segment has no
/// usable suffix.
pub(crate) fn url_ext(url: &str) -> Option<String> {
    crate::extractor::sites2::url_ext(url)
}

/// Everything up to and including the last `/` of a URL's path, matching
/// yt-dlp's `base_url()` (`https?://[^?#]+/`). Used by sites that build sibling
/// URLs from a media file's own directory.
pub(crate) fn base_url(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url.trim()).ok()?;
    let mut text = format!("{}://{}", parsed.scheme(), parsed.host_str()?);
    if let Some(port) = parsed.port() {
        text.push_str(&format!(":{port}"));
    }
    text.push_str(parsed.path());
    let cut = text.rfind('/')?;
    Some(text[..=cut].to_string())
}

/// Last path segment of a URL, without query or fragment.
pub(crate) fn url_basename(url: &str) -> Option<&str> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

/// Bodies of `<script type="application/ld+json">` tags, in document order.
pub fn json_ld_blocks(html: &str) -> Vec<&str> {
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(
            r#"(?is)<script[^>]*type\s*=\s*["']application/ld\+json["'][^>]*>(.*?)</script>"#,
        )
        .expect("json-ld regex")
    });
    RE.captures_iter(html)
        .filter_map(|capture| capture.get(1))
        .map(|body| body.as_str().trim())
        .collect()
}

/// First JSON-LD block that parses as an object.
pub fn json_ld(html: &str) -> Option<Value> {
    json_ld_blocks(html)
        .into_iter()
        .find_map(|block| serde_json::from_str::<Value>(block).ok())
}

/// Decode a JavaScript string literal body (the text between the quotes).
/// Handles the escapes a server-rendered JSON blob uses: `\"`, `\\`, `\/`,
/// `\n`, `\r`, `\t`, `\b`, `\f` and `\uXXXX` (surrogate pairs included).
pub fn js_string_unescape(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000c}'),
            Some('v') => out.push('\u{000b}'),
            Some('0') => out.push('\0'),
            Some('u') => {
                let hex: String = chars.by_ref().take(4).collect();
                if let Some(code) = u32::from_str_radix(&hex, 16).ok() {
                    if (0xD800..=0xDBFF).contains(&code) {
                        // High surrogate: combine with a following `\uXXXX`.
                        let saved: String = chars.clone().take(2).collect();
                        if saved == "\\u" {
                            for _ in 0..2 {
                                chars.next();
                            }
                            let low_hex: String = chars.by_ref().take(4).collect();
                            if let Some(low) = u32::from_str_radix(&low_hex, 16).ok() {
                                let combined = 0x1_0000 + ((code - 0xD800) << 10) + (low - 0xDC00);
                                if let Some(decoded) = char::from_u32(combined) {
                                    out.push(decoded);
                                    continue;
                                }
                            }
                        }
                        out.push('\u{fffd}');
                    } else if let Some(decoded) = char::from_u32(code) {
                        out.push(decoded);
                    }
                }
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Read one quoted JavaScript string starting at `start` (the quote byte) and
/// return the unescaped contents plus the index just past the closing quote.
fn scan_js_string(text: &str, start: usize) -> Option<(String, usize)> {
    let bytes = text.as_bytes();
    let quote = *bytes.get(start)?;
    if quote != b'"' && quote != b'\'' {
        return None;
    }
    let mut raw = String::new();
    let mut index = start + 1;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\\' {
            let next = *bytes.get(index + 1)?;
            raw.push('\\');
            raw.push(next as char);
            index += 2;
            continue;
        }
        if byte == quote {
            return Some((js_string_unescape(&raw), index + 1));
        }
        // Copy one UTF-8 character.
        let rest = &text[index..];
        let ch = rest.chars().next()?;
        raw.push(ch);
        index += ch.len_utf8();
    }
    None
}

/// Server-rendered Next.js pages wrap the preloaded state in
/// `JSON.parse("...")`. Return the first such literal that parses as JSON and
/// carries a `state` object.
pub fn embedded_state(html: &str) -> Option<Value> {
    let needle = "JSON.parse(";
    let mut from = 0;
    while let Some(found) = html[from..].find(needle) {
        let literal_start = from + found + needle.len();
        // Skip whitespace and newlines before the opening quote.
        let mut start = literal_start;
        let bytes = html.as_bytes();
        while start < bytes.len() && bytes[start].is_ascii_whitespace() {
            start += 1;
        }
        if let Some((decoded, _)) = scan_js_string(html, start) {
            if let Ok(value) = serde_json::from_str::<Value>(&decoded) {
                if value.get("state").map(Value::is_object).unwrap_or(false) {
                    return Some(value);
                }
            }
        }
        from = literal_start;
        if from >= html.len() {
            break;
        }
    }
    None
}

/// Decode base64url with optional padding. `None` on characters outside the
/// alphabet.
pub fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1u32 << bits) - 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_non_empty_and_unique() {
        let extractors = all();
        assert!(extractors.len() >= 7);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        assert!(keys.contains(&"mux"));
        assert!(keys.contains(&"embedly"));
    }

    #[test]
    fn unescapes_javascript_strings() {
        assert_eq!(js_string_unescape(r#"{\"a\":\"b\\c\"}"#), r#"{"a":"b\c"}"#);
        assert_eq!(js_string_unescape(r"line\nnext"), "line\nnext");
        assert_eq!(js_string_unescape(r"\u00e9"), "é");
        assert_eq!(js_string_unescape(r"\ud83d\ude00"), "😀");
    }

    #[test]
    fn reads_embedded_next_state() {
        let html = r#"<script>window.__X=1</script><script>!function(){JSON.parse(
  "{\"user\":null,\"state\":{\"k\":{\"data\":{\"items\":[]}}}}")
}()</script>"#;
        let value = embedded_state(html).expect("state");
        assert!(value["state"].is_object());
        assert!(embedded_state("<html></html>").is_none());
    }

    #[test]
    fn json_ld_blocks_skip_broken_scripts() {
        let html = r#"<script type="application/ld+json">{bad}</script>
            <script type='application/ld+json'>{"name":"ok"}</script>"#;
        assert_eq!(json_ld_blocks(html).len(), 2);
        assert_eq!(json_ld(html).unwrap()["name"], "ok");
    }

    #[test]
    fn base64url_and_url_parts() {
        assert_eq!(
            base64url_decode("eyJhIjoxfQ").as_deref(),
            Some(br#"{"a":1}"#.as_slice())
        );
        assert_eq!(
            base_url("https://v.w-x.co/a/b/file.mp4?x=1").as_deref(),
            Some("https://v.w-x.co/a/b/")
        );
        assert_eq!(url_basename("https://v.w-x.co/a/b.mp4?x=1"), Some("b.mp4"));
        assert_eq!(
            url_ext("https://x.test/a.M3U8?x=1").as_deref(),
            Some("m3u8")
        );
        assert_eq!(protocol_of("http://x.test/a"), "http");
        assert_eq!(protocol_of("https://x.test/a"), "https");
    }
}
