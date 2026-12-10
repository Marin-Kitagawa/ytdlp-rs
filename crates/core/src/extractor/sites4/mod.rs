//! Fourth batch of site extractors: news broadcasters and publishers.
//!
//! Like the earlier batches, every module ports one upstream yt-dlp extractor
//! (cited in the module header) and keeps the parse step in a pure function so
//! it can be tested against an inline fixture offline.
//!
//! Three upstream files describe sites that are no longer portably extractable
//! and are deliberately skipped; the reasons are recorded in the batch report
//! (`ndtv.py`, `huffpost.py`, `mediaite.py`). The modules here follow the
//! sites' current public HTML/JSON instead: DW's JSON-LD, TRT World's embedded
//! JSON-LD, El País's JSON-LD, Democracy Now's `text/json` block, archive.org
//! metadata for AltCensored and BuzzFeed's embedded YouTube player. DW's old
//! hidden-input flow is replaced by the JSON-LD / app-state fields the current
//! pages publish.
//!
//! HLS manifest URLs are emitted as one format (`m3u8_native`, `ext = mp4`);
//! enumerating their variants is left to the manifest reader.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **NDTV** (`ndtv.py`): every subdomain (`www`, `khabar`, `movies`, `auto`,
//!   `sports`, `doctor`, ...) answers Cloudflare 403 to a plain HTTP client;
//!   upstream already marks the extractor `_WORKING = False`.
//! - **HuffPost** (`huffpost.py`): the extractor targets the retired HuffPost
//!   Live service; `live.huffingtonpost.com` now redirects to a generic
//!   `huffpost.com/section/video` page with no segment API.
//! - **Mediaite** (`mediaite.py`): article, AMP and `wp-json` endpoints all
//!   return a Cloudflare managed challenge. The RSS feed exposes JW Player ids
//!   only for the handful of currently syndicated posts, so it cannot resolve
//!   arbitrary article URLs without fabricating ids.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::Extractor;

pub mod altcensored;
pub mod buzzfeed;
pub mod democracynow;
pub mod dw;
pub mod elpais;
pub mod trtworld;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(dw::DwExtractor),
        Box::new(trtworld::TrtWorldExtractor),
        Box::new(democracynow::DemocracyNowExtractor),
        Box::new(elpais::ElPaisExtractor),
        Box::new(altcensored::AltCensoredExtractor),
        Box::new(buzzfeed::BuzzFeedExtractor),
    ]
}

/// Extension named by a media URL, falling back to `default`.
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

/// Parse the ISO 8601 durations used by the publishers in this batch.
///
/// Handles both the usual `PT3M14S` and the day-prefixed
/// `P00DT00H00M46S` shape El País emits. A plain number or `MM:SS` string is
/// delegated to the shared parser.
pub(crate) fn parse_iso_duration(raw: &str) -> Option<f64> {
    let text = raw.trim();
    if text.is_empty() {
        return None;
    }
    if !text.starts_with('P') && !text.starts_with('p') {
        return crate::extractor::sites::parse_duration(text);
    }

    let mut total = 0.0;
    let mut number = String::new();
    let mut in_time = false;
    for ch in text.chars().skip(1) {
        match ch {
            '0'..='9' | '.' => number.push(ch),
            ',' => number.push('.'),
            'T' | 't' => in_time = true,
            'D' | 'd' => {
                total += number.parse::<f64>().ok()? * 86_400.0;
                number.clear();
            }
            'H' | 'h' => {
                total += number.parse::<f64>().ok()? * 3_600.0;
                number.clear();
            }
            'M' | 'm' => {
                if !in_time {
                    return None;
                }
                total += number.parse::<f64>().ok()? * 60.0;
                number.clear();
            }
            'S' | 's' => {
                total += number.parse::<f64>().ok()?;
                number.clear();
            }
            _ => return None,
        }
    }
    Some(total)
}

static VIDEO_TYPE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#""@type"\s*:\s*(?:\[\s*)?"VideoObject""#).expect("VideoObject type regex")
});

/// First `VideoObject` object found in a JSON-LD block.
///
/// The object may be the top-level JSON-LD value (DW, TRT) or nested under a
/// `video` key (El País). Finding the nearest `{` before the `@type` key keeps
/// both shapes working without parsing the surrounding JSON-LD document.
pub(crate) fn video_object(html: &str) -> Option<Value> {
    let marker = VIDEO_TYPE_RE.find(html)?;
    let start = html.get(..marker.start())?.rfind('{')?;
    let object = crate::extractor::sites::json_object_at(html, start)?;
    serde_json::from_str(object).ok()
}

static JSON_ESCAPE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"\\(["\\/bfnrt])"#).expect("JSON escape regex"));

/// Undo the JSON string escapes used inside Next.js RSC payloads.
pub(crate) fn json_unescape(input: &str) -> String {
    JSON_ESCAPE_RE
        .replace_all(input, |captures: &regex::Captures| {
            match captures.get(1).map(|value| value.as_str()) {
                Some("\"") => "\"".to_string(),
                Some("\\") => "\\".to_string(),
                Some("/") => "/".to_string(),
                Some("b") => "\u{8}".to_string(),
                Some("f") => "\u{c}".to_string(),
                Some("n") => "\n".to_string(),
                Some("r") => "\r".to_string(),
                Some("t") => "\t".to_string(),
                _ => captures[0].to_string(),
            }
        })
        .into_owned()
}

/// One `og:`/`twitter:` style `<meta>` value, accepting either attribute order.
pub(crate) fn meta_content(html: &str, property: &str) -> Option<String> {
    let pattern = format!(
        r#"(?is)<meta[^>]+(?:property|name)=["']{}["'][^>]+content=["']([^"']*)["']"#,
        regex::escape(property)
    );
    let reversed = format!(
        r#"(?is)<meta[^>]+content=["']([^"']*)["'][^>]+(?:property|name)=["']{}["']"#,
        regex::escape(property)
    );
    Regex::new(&pattern)
        .ok()
        .and_then(|regex| regex.captures(html))
        .or_else(|| {
            Regex::new(&reversed)
                .ok()
                .and_then(|regex| regex.captures(html))
        })
        .and_then(|captures| captures.get(1))
        .map(|value| crate::extractor::sites::html_unescape(value.as_str()))
        .filter(|value| !value.is_empty())
}

/// First string of a JSON value that may be either a string or an array.
pub(crate) fn first_url(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => items
            .iter()
            .find_map(|item| item.as_str().map(str::to_string)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert_eq!(extractors.len(), 6);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        for key in [
            "dw",
            "trtworld",
            "democracynow",
            "elpais",
            "altcensored",
            "buzzfeed",
        ] {
            assert!(keys.contains(&key), "{key}");
        }
    }

    #[test]
    fn iso_durations() {
        assert_eq!(parse_iso_duration("PT3M14S"), Some(194.0));
        assert_eq!(parse_iso_duration("P00DT00H00M46S"), Some(46.0));
        assert_eq!(parse_iso_duration("PT1H2M3.5S"), Some(3723.5));
        assert_eq!(parse_iso_duration("2:03"), Some(123.0));
        assert_eq!(parse_iso_duration("nope"), None);
    }

    #[test]
    fn finds_nested_video_object() {
        let html = r#"<script type="application/ld+json">{"publisher":{"name":"EP"},"video":{"@type":"VideoObject","name":"Nested","contentUrl":"https://x.test/a.mp4"}}</script>"#;
        let object = video_object(html).expect("video object");
        assert_eq!(object.get("name").and_then(Value::as_str), Some("Nested"));
        assert_eq!(
            object.get("contentUrl").and_then(Value::as_str),
            Some("https://x.test/a.mp4")
        );
    }

    #[test]
    fn json_unescape_handles_rsc_quotes() {
        assert_eq!(json_unescape(r#"{"a":"b"}"#), r#"{"a":"b"}"#);
        assert_eq!(json_unescape(r#"{\"a\":\"b\"}"#), r#"{"a":"b"}"#);
    }

    #[test]
    fn meta_content_accepts_both_orders() {
        assert_eq!(
            meta_content(
                r#"<meta property="og:title" content="A &amp; B">"#,
                "og:title"
            )
            .as_deref(),
            Some("A & B")
        );
        assert_eq!(
            meta_content(r#"<meta content="C" name="og:title">"#, "og:title").as_deref(),
            Some("C")
        );
    }

    #[test]
    fn extension_detection() {
        assert_eq!(media_ext("https://x.test/a.M4A?x=1", "mp3"), "m4a");
        assert_eq!(media_ext("https://x.test/stream", "mp3"), "mp3");
    }
}
