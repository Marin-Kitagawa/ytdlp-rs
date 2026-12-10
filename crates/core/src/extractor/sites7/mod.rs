//! Seventh batch of site-specific extractors: European and regional
//! broadcasters and newsrooms.
//!
//! Every module ports the request shape and field mapping of one upstream
//! yt-dlp extractor (cited in the module header) and keeps the parse step in a
//! pure function so it can be tested against an inline fixture offline.
//!
//! Batch notes - candidates that were read upstream and deliberately skipped:
//!
//! - **RTL2** (`rtl2.py`): upstream marks the extractor `_WORKING = False`; the
//!   page no longer carries a `vico_id`/`vivi_id` pair and the
//!   `service.rtl2.de/api-player-vipo/video.php` endpoint has been retired.
//! - **NZ On Screen** (`nzonscreen.py`): the site was rewritten on Next.js and
//!   no longer exposes `data-video-config`. Playback moved to a Brightcove
//!   player whose published policy key is the literal string `none`, so the
//!   Playback API answers 401; a signed token is issued by the site backend.
//! - **Mirror.co.uk** (`mirrorcouk.py`): the article page is client-rendered
//!   and the old `div.json-placeholder` JSON blob is gone. The player is
//!   Primis/JW Player configured from a private API, and the page answers 403
//!   unless the request carries a Safari user agent.
//!
//! Star TV (`startv.py`) has also been rewritten on Next.js. The player is
//! still the DYG player, so the port reads the episode reference from the RSC
//! payload and calls the same public `dygvideo` API the player uses.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::Extractor;

pub mod cnbc;
pub mod expressen;
pub mod mediaworksnz;
pub mod srmediathek;
pub mod startv;
pub mod tv2hu;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(srmediathek::SrfMediathekExtractor),
        Box::new(tv2hu::Tv2HuExtractor),
        Box::new(startv::StarTvExtractor),
        Box::new(expressen::ExpressenExtractor),
        Box::new(cnbc::CnbcExtractor),
        Box::new(mediaworksnz::MediaWorksNzExtractor),
    ]
}

static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)\b([A-Za-z0-9_:.-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
        .expect("html attribute regex")
});

static META_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("meta tag regex"));

/// First value of an HTML attribute anywhere in `html`. Attribute names are
/// matched case-insensitively; both quote styles are accepted.
pub(crate) fn html_attr(html: &str, name: &str) -> Option<String> {
    for captures in ATTR_RE.captures_iter(html) {
        let matched_name = captures.get(1)?.as_str();
        if matched_name.eq_ignore_ascii_case(name) {
            return captures
                .get(2)
                .or_else(|| captures.get(3))
                .map(|value| value.as_str().to_string());
        }
    }
    None
}

/// `<meta property="..." content="...">` (or `name=`), independent of the
/// attribute order.
pub(crate) fn meta_content(html: &str, key: &str) -> Option<String> {
    for tag in META_RE.find_iter(html) {
        let tag = tag.as_str();
        let name = html_attr(tag, "property").or_else(|| html_attr(tag, "name"));
        if name
            .as_deref()
            .map(|name| name.eq_ignore_ascii_case(key))
            .unwrap_or(false)
        {
            return html_attr(tag, "content");
        }
    }
    None
}

/// Extension from the last path segment, or `default` when the segment has no
/// usable suffix.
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

/// Percent-encode one path (slashes are preserved). TV2Play slugs are normally
/// ASCII, but the search endpoint also accepts accented Hungarian characters.
pub(crate) fn encode_path(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Make a protocol-relative media URL absolute.
pub(crate) fn normalize_media_url(url: &str) -> String {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else {
        url.to_string()
    }
}

/// One manifest format for an HLS/DASH playlist, as the engine expects.
pub(crate) fn manifest_format(
    format_id: &str,
    url: &str,
    protocol: &str,
    vcodec: Option<&str>,
    acodec: Option<&str>,
) -> crate::model::Format {
    crate::model::Format {
        format_id: format_id.to_string(),
        url: url.to_string(),
        ext: "mp4".to_string(),
        protocol: protocol.to_string(),
        vcodec: vcodec.map(str::to_string),
        acodec: acodec.map(str::to_string),
        ..Default::default()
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
        assert!(keys.contains(&"sr:mediathek"));
        assert!(keys.contains(&"startv"));
    }

    #[test]
    fn attribute_lookup_handles_order_and_quotes() {
        let html = r#"<meta content="A &amp; B" name="og:title"><div data-x='v"1'>"#;
        assert_eq!(meta_content(html, "og:title").as_deref(), Some("A &amp; B"));
        assert_eq!(html_attr(html, "data-x").as_deref(), Some("v\"1"));
        assert_eq!(html_attr(html, "missing"), None);
    }

    #[test]
    fn media_extension_and_path_encoding() {
        assert_eq!(media_ext("https://x.test/a.MP4?x=1", "m3u8"), "mp4");
        assert_eq!(media_ext("https://x.test/stream", "m3u8"), "m3u8");
        assert_eq!(encode_path("a b/ár"), "a%20b/%C3%A1r");
        assert_eq!(
            normalize_media_url("//cdn.test/x.m3u8"),
            "https://cdn.test/x.m3u8"
        );
    }
}
