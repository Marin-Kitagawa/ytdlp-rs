//! Second batch of site-specific extractors: hosted video platforms and
//! player embeds that answer with plain JSON.
//!
//! Every module ports the request shape and field mapping of one upstream
//! yt-dlp extractor (cited in the module header) and keeps the parse step in a
//! pure function so it can be tested against an inline fixture offline.
//!
//! Only public metadata endpoints are used: Loom GraphQL, Wistia embed JSON,
//! Vidyard player JSON, Brightcove Playback API, JW Platform media JSON,
//! Kaltura `multirequest`, SproutVideo's embedded player blob and the VideoPress
//! REST API. None of them need a login, a JS runtime or a hardcoded secret.
//!
//! HLS/DASH manifest URLs are emitted as formats (`m3u8_native` /
//! `http_dash_segments`, `ext = mp4`); enumerating their variants is left to
//! the manifest reader.

use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::Error;

pub mod brightcove;
pub mod jwplatform;
pub mod kaltura;
pub mod loom;
pub mod sproutvideo;
pub mod videopress;
pub mod vidyard;
pub mod wistia;

/// Every extractor added by this batch. The engine registry can splice these
/// in front of the generic fallback:
///
/// ```ignore
/// for extractor in ytdlp_core::extractor::sites2::all() { ... }
/// ```
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(loom::LoomExtractor),
        Box::new(wistia::WistiaExtractor),
        Box::new(vidyard::VidyardExtractor),
        Box::new(brightcove::BrightcoveExtractor),
        Box::new(jwplatform::JwPlatformExtractor),
        Box::new(kaltura::KalturaExtractor),
        Box::new(sproutvideo::SproutVideoExtractor),
        Box::new(videopress::VideoPressExtractor),
    ]
}

/// GET `url` with extra request headers and read the body as text.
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

/// GET a JSON document with extra request headers.
pub(crate) fn fetch_json(
    ctx: &Ctx,
    url: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<Value, Error> {
    let body = request_text(ctx, url, headers, what)?;
    serde_json::from_str(&body)
        .map_err(|err| Error::NoMedia(format!("{what}: unexpected JSON at {url}: {err}")))
}

/// GET a JSON document, returning `None` on any network or parse failure.
/// Used for best-effort discovery requests (Brightcove config, Vidyard extra
/// metadata) where a second source of the same data exists.
pub(crate) fn fetch_json_opt(
    ctx: &Ctx,
    url: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Option<Value> {
    let body = request_text(ctx, url, headers, what).ok()?;
    serde_json::from_str(&body).ok()
}

/// POST a JSON body with extra request headers and parse a JSON response.
pub(crate) fn post_json(
    ctx: &Ctx,
    url: &str,
    body: &Value,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<Value, Error> {
    let payload = serde_json::to_string(body)
        .map_err(|err| Error::NoMedia(format!("{what}: could not encode the request: {err}")))?;
    let mut request = ctx.agent.post(url).set("Content-Type", "application/json");
    for (name, value) in headers {
        request = request.set(name, value);
    }
    let response = request
        .send_string(&payload)
        .map_err(|err| Error::NoMedia(format!("{what}: request for {url} failed: {err}")))?;
    let text = response.into_string().map_err(|err| {
        Error::NoMedia(format!("{what}: could not read the response body: {err}"))
    })?;
    serde_json::from_str(&text)
        .map_err(|err| Error::NoMedia(format!("{what}: unexpected JSON at {url}: {err}")))
}

/// Extension from the last path segment, or `None` when the segment has no
/// usable suffix. Unlike `direct::guess_ext` this preserves `bin`, which Wistia
/// uses for assets whose real container is announced separately.
pub(crate) fn url_ext(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next()?;
    let (_, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    let usable =
        !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric());
    usable.then_some(ext)
}

/// Map a player label such as `1080p`, `720p60`, `1920x1080` or `4k` onto a
/// `(width, height)` pair. Unknown / non-numeric labels yield `(None, None)`.
pub(crate) fn parse_resolution(label: &str) -> (Option<u32>, Option<u32>) {
    let lower = label.trim().to_ascii_lowercase();
    if let Some((width, height)) = lower.split_once('x') {
        let width = width.trim().parse::<u32>().ok().filter(|value| *value > 0);
        let height = height
            .trim()
            .trim_end_matches(|c: char| !c.is_ascii_digit())
            .parse::<u32>()
            .ok()
            .filter(|value| *value > 0);
        return (width, height);
    }
    let digits: String = lower
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let height = digits
        .parse::<u32>()
        .ok()
        .filter(|value| (1..=4320).contains(value));
    (None, height)
}

/// Decode standard or URL-safe base64, ignoring whitespace. `None` on any
/// character outside the alphabet.
pub(crate) fn base64_decode(input: &str) -> Option<Vec<u8>> {
    let mut output = Vec::with_capacity(input.len() * 3 / 4);
    let mut buffer: u32 = 0;
    let mut bits: u32 = 0;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            b'\r' | b'\n' | b' ' | b'\t' => continue,
            _ => return None,
        } as u32;
        buffer = (buffer << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1u32 << bits) - 1;
        }
    }
    Some(output)
}

/// Scheme-relative URLs in JSON are common; resolve them against a site root.
pub(crate) fn absolute_or_raw(root: &str, raw: &str) -> String {
    crate::extractor::sites::absolute(root, raw).unwrap_or_else(|| raw.to_string())
}

/// Percent-encode one query component (RFC 3986 unreserved set kept).
pub(crate) fn encode_query_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Build `?a=1&b=2` from already-decoded pairs.
pub(crate) fn encode_query(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(key, value)| {
            format!(
                "{}={}",
                encode_query_component(key),
                encode_query_component(value)
            )
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trip_shapes() {
        assert_eq!(
            base64_decode("aGVsbG8=").as_deref(),
            Some(b"hello".as_slice())
        );
        assert_eq!(
            base64_decode("eyJhIjoxfQ==").as_deref(),
            Some(br#"{"a":1}"#.as_slice())
        );
        // URL-safe alphabet and embedded whitespace.
        assert_eq!(base64_decode("a-b_").map(|b| b.len()), Some(3));
        assert!(base64_decode("not base64!").is_none());
    }

    #[test]
    fn resolution_labels() {
        assert_eq!(parse_resolution("1080p"), (None, Some(1080)));
        assert_eq!(parse_resolution("720p60"), (None, Some(720)));
        assert_eq!(parse_resolution("1920x1080"), (Some(1920), Some(1080)));
        assert_eq!(parse_resolution("auto"), (None, None));
    }

    #[test]
    fn url_extension_preserves_bin() {
        assert_eq!(
            url_ext("https://x.test/a/b.mp4?x=1").as_deref(),
            Some("mp4")
        );
        assert_eq!(url_ext("https://x.test/a/b.bin").as_deref(), Some("bin"));
        assert_eq!(url_ext("https://x.test/a/b"), None);
    }

    #[test]
    fn registry_is_non_empty_and_unique() {
        let extractors = all();
        assert!(extractors.len() >= 8);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        assert!(keys.contains(&"loom"));
        assert!(keys.contains(&"brightcove"));
    }
}
