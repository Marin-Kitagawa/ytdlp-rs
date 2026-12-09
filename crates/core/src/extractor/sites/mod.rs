//! Site-specific extractors that need no login and no JavaScript runtime.
//!
//! Every module ports the request shape and field mapping of one upstream
//! yt-dlp extractor (cited in the module header) and keeps the parse step in a
//! pure function so it can be tested against an inline fixture offline.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs are
//! included. Signatures, PO tokens, DRM and sites that require JS execution are
//! deliberately out of scope.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::Error;

pub mod archiveorg;
pub mod bandcamp;
pub mod bitchute;
pub mod coub;
pub mod dailymotion;
pub mod imgur;
pub mod newgrounds;
pub mod peertube;
pub mod reddit;
pub mod rumble;
pub mod streamable;
pub mod vimeo;

/// Every site extractor added by this module. The engine registry can splice
/// these in front of the generic fallback:
///
/// ```ignore
/// for extractor in ytdlp_core::extractor::sites::all() { ... }
/// ```
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(vimeo::VimeoExtractor),
        Box::new(dailymotion::DailymotionExtractor),
        Box::new(streamable::StreamableExtractor),
        Box::new(imgur::ImgurExtractor),
        Box::new(archiveorg::ArchiveOrgExtractor),
        Box::new(peertube::PeerTubeExtractor),
        Box::new(bandcamp::BandcampExtractor),
        Box::new(rumble::RumbleExtractor),
        Box::new(bitchute::BitChuteExtractor),
        Box::new(newgrounds::NewgroundsExtractor),
        Box::new(reddit::RedditExtractor),
        Box::new(coub::CoubExtractor),
    ]
}

/// GET `url` with a few extra request headers and read the body as text.
pub(crate) fn request_text(
    ctx: &Ctx,
    url: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<String, Error> {
    let mut request = ctx.agent.get(url);
    for (name, value) in headers {
        request = request.set(name, value);
    }
    let response = request
        .call()
        .map_err(|err| Error::NoMedia(format!("{what}: request for {url} failed: {err}")))?;
    response
        .into_string()
        .map_err(|err| Error::NoMedia(format!("{what}: could not read the response body: {err}")))
}

/// GET a JSON document.
pub(crate) fn fetch_json(ctx: &Ctx, url: &str, what: &str) -> Result<Value, Error> {
    let body = request_text(ctx, url, &[("Accept", "application/json")], what)?;
    serde_json::from_str(&body)
        .map_err(|err| Error::NoMedia(format!("{what}: unexpected JSON at {url}: {err}")))
}

/// POST a JSON body and parse a JSON response.
pub(crate) fn post_json(ctx: &Ctx, url: &str, body: &str, what: &str) -> Result<Value, Error> {
    let response = ctx
        .agent
        .post(url)
        .set("Accept", "application/json")
        .set("Content-Type", "application/json")
        .send_string(body)
        .map_err(|err| Error::NoMedia(format!("{what}: request for {url} failed: {err}")))?;
    let text = response.into_string().map_err(|err| {
        Error::NoMedia(format!("{what}: could not read the response body: {err}"))
    })?;
    serde_json::from_str(&text)
        .map_err(|err| Error::NoMedia(format!("{what}: unexpected JSON at {url}: {err}")))
}

/// Walk a JSON path of object keys.
pub(crate) fn at<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = root;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

/// String (or stringified number) at a JSON path.
pub(crate) fn text_at(root: &Value, path: &[&str]) -> Option<String> {
    at(root, path).and_then(|value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    })
}

/// Number (or numeric string) at a JSON path.
pub(crate) fn f64_at(root: &Value, path: &[&str]) -> Option<f64> {
    match at(root, path)? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

pub(crate) fn u64_at(root: &Value, path: &[&str]) -> Option<u64> {
    f64_at(root, path)
        .and_then(|value| (value.is_finite() && value >= 0.0).then_some(value.round() as u64))
}

pub(crate) fn u32_at(root: &Value, path: &[&str]) -> Option<u32> {
    u64_at(root, path).and_then(|value| u32::try_from(value).ok())
}

/// First element of a JSON array at `path`.
/// Slice out the balanced JSON object starting at byte `start` (which must point
/// at `{`). Layers like `vimeo.config = {...};` put valid JSON next to code, so
/// a brace scanner is more reliable than a regex.
pub(crate) fn json_object_at(text: &str, start: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    if bytes.get(start).copied()? != b'{' {
        return None;
    }
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (offset, &byte) in bytes[start..].iter().enumerate() {
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            b'{' => depth += 1,
            b'}' => {
                if depth == 0 {
                    return None;
                }
                depth -= 1;
                if depth == 0 {
                    return text.get(start..start + offset + 1);
                }
            }
            _ => {}
        }
    }
    None
}

/// Compare a URL with a site host, ignoring `www.` and case.
pub(crate) fn host_is(url: &url::Url, expected: &str) -> bool {
    url.host_str()
        .map(|host| {
            let host = host.to_ascii_lowercase();
            host.strip_prefix("www.").unwrap_or(&host) == expected
        })
        .unwrap_or(false)
}

pub(crate) fn host_ends_with(url: &url::Url, suffix: &str) -> bool {
    url.host_str()
        .map(|host| {
            let host = host.to_ascii_lowercase();
            let host = host.strip_prefix("www.").unwrap_or(&host);
            host == suffix || host.ends_with(&format!(".{suffix}"))
        })
        .unwrap_or(false)
}

/// Non-empty path segments of a URL.
pub(crate) fn path_segments(url: &url::Url) -> Vec<String> {
    url.path_segments()
        .map(|segments| {
            segments
                .filter(|segment| !segment.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn html_unescape(input: &str) -> String {
    input
        .replace("&quot;", "\"")
        .replace("&#34;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

static TAG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?s)<[^>]+>").expect("tag regex"));

pub(crate) fn strip_html(input: &str) -> String {
    let unescaped = html_unescape(input);
    TAG_RE
        .replace_all(&unescaped, " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Resolve `href` against `base`; `None` for empty or unparseable values.
pub(crate) fn absolute(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() {
        return None;
    }
    url::Url::parse(base)
        .ok()?
        .join(href)
        .ok()
        .map(|url| url.to_string())
}

/// Percent-encode one path (slashes are preserved), used for archive.org file
/// names which may contain spaces and punctuation.
pub(crate) fn percent_encode_path(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for byte in name.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Parse the duration shapes both media APIs and HTML metadata use:
/// `123.4`, `2:03`, `1:02:03` and ISO 8601 `PT1H2M3.5S`.
pub(crate) fn parse_duration(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    let iso = text
        .strip_prefix("PT")
        .or_else(|| text.strip_prefix("pt"))
        .or_else(|| text.strip_prefix("P"))
        .or_else(|| text.strip_prefix("p"));
    if let Some(rest) = iso {
        if rest.contains('H') || rest.contains('M') || rest.contains('S') {
            let mut total = 0.0;
            let mut number = String::new();
            for ch in rest.chars() {
                if ch.is_ascii_digit() || ch == '.' {
                    number.push(ch);
                } else {
                    let value: f64 = number.parse().ok()?;
                    match ch.to_ascii_uppercase() {
                        'H' => total += value * 3600.0,
                        'M' => total += value * 60.0,
                        'S' => total += value,
                        _ => return None,
                    }
                    number.clear();
                }
            }
            if !number.is_empty() {
                total += number.parse::<f64>().ok()?;
            }
            return Some(total);
        }
    }
    if text.contains(':') {
        let mut total = 0.0;
        for part in text.split(':') {
            total = total * 60.0 + part.parse::<f64>().ok()?;
        }
        return Some(total);
    }
    text.parse().ok()
}

/// Pretty-print a JSON value inside an error message without dumping the whole
/// document.
pub(crate) fn snippet(value: &Value) -> String {
    let text = value.to_string();
    text.chars().take(160).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_object_scanner_handles_nested_strings() {
        let text = r#"var x = {"a": {"b": "}{"}, "c": [1,2]}; more"#;
        let start = text.find('{').unwrap();
        let object = json_object_at(text, start).expect("balanced object");
        assert_eq!(object, r#"{"a": {"b": "}{"}, "c": [1,2]}"#);
        assert!(json_object_at("no object", 0).is_none());
    }

    #[test]
    fn duration_shapes() {
        assert_eq!(parse_duration("123.4"), Some(123.4));
        assert_eq!(parse_duration("2:03"), Some(123.0));
        assert_eq!(parse_duration("1:02:03"), Some(3723.0));
        assert_eq!(parse_duration("PT1H2M3S"), Some(3723.0));
        assert_eq!(parse_duration("PT16S"), Some(16.0));
        assert_eq!(parse_duration("nope"), None);
    }

    #[test]
    fn path_encoding_keeps_slashes() {
        assert_eq!(percent_encode_path("a b/c.mp3"), "a%20b/c.mp3");
        assert_eq!(percent_encode_path("(x)&y.mp4"), "%28x%29%26y.mp4");
    }

    #[test]
    fn registry_is_non_empty_and_unique() {
        let extractors = all();
        assert!(extractors.len() >= 10);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        assert!(keys.contains(&"vimeo"));
        assert!(keys.contains(&"reddit"));
    }
}
