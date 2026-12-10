//! Fourth batch of site-specific extractors: embeddable players and portal
//! video.
//!
//! Every module ports one upstream yt-dlp extractor (cited in the module
//! header) and keeps HTTP-independent parsing in pure functions so it can be
//! tested against an inline fixture.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **MySpass** (`myspass.py`): the extractor reads
//!   `/myspass/includes/apps/video/getvideometadataxml.php`, which now answers
//!   404. The site has been rebuilt as a Next.js app whose video data is fetched
//!   client-side from an undocumented API, so the upstream flow no longer exists.
//! - **20min** (`twentymin.py`): `api.20min.ch/video/{id}/show` answers 404 and
//!   `podcast.20min-tv.ch` no longer resolves; upstream already marks the
//!   extractor `_WORKING = False`.
//! - **Toypics** (`toypics.py`): `videos.toypics.net` returns 404 for video pages
//!   and a backend error for the homepage; upstream marks both extractors
//!   `_WORKING = False`.
//! - **JOJ** (`joj.py`): `media.joj.sk` is behind a Cloudflare challenge (403
//!   "Just a moment..."), so no page or XML service can be fetched without a
//!   browser/JS runtime.
//! - **TVN24** (`tvn24.py`): article pages answer a 403 bot page and no longer
//!   carry the `data-quality` / `data-share-params` attributes the extractor
//!   reads; upstream marks it `_WORKING = False`.
//! - **Holodex playlists** (`holodex.py`): `/api/v2/playlist/{id}` answers 403
//!   without an API key, and the media model has no playlist entries. The watch
//!   URL family, which upstream resolves to YouTube, is ported.
//!
//! Only endpoints that answer with plain JSON/XML/HTML and direct media URLs (or
//! HLS manifests, which the engine downloads itself) are included. Signatures,
//! tokens, DRM and sites that require JavaScript execution are out of scope.

use regex::Regex;

use crate::extractor::sites::html_unescape;
use crate::extractor::Extractor;

pub mod apa;
pub mod boxcast;
pub mod holodex;
pub mod webcaster;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(apa::ApaExtractor),
        Box::new(boxcast::BoxcastExtractor),
        Box::new(webcaster::WebcasterExtractor),
        Box::new(webcaster::WebcasterFeedExtractor),
        Box::new(holodex::HolodexExtractor),
    ]
}

/// Text content of the first `<tag>` element in a small XML document.
///
/// `tag` is always a literal in this module, so building the expression per
/// call is cheap enough and keeps the XML helpers free of a shared lazy table.
pub(crate) fn xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let pattern = format!(r"(?s)<{tag}(?:\s[^>]*)?>(.*?)</{tag}>");
    let regex = Regex::new(&pattern).ok()?;
    let raw = regex.captures(xml)?.get(1)?.as_str();
    Some(xml_text(raw))
}

/// Normalise XML character data: unwrap CDATA, decode entities and trim.
pub(crate) fn xml_text(raw: &str) -> String {
    let raw = raw.trim();
    let raw = raw
        .strip_prefix("<![CDATA[")
        .and_then(|rest| rest.strip_suffix("]]>"))
        .unwrap_or(raw);
    html_unescape(raw.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert_eq!(extractors.len(), 5);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        assert!(keys.contains(&"apa"));
        assert!(keys.contains(&"boxcast"));
        assert!(keys.contains(&"webcaster"));
        assert!(keys.contains(&"holodex"));
    }

    #[test]
    fn xml_text_handles_cdata_and_entities() {
        let xml = r#"<r><event_name><![CDATA[Rock &amp; Roll]]></event_name></r>"#;
        assert_eq!(
            xml_tag_text(xml, "event_name").as_deref(),
            Some("Rock & Roll")
        );
        assert_eq!(
            xml_tag_text("<r><image> a &amp; b </image></r>", "image").as_deref(),
            Some("a & b")
        );
        assert_eq!(xml_tag_text("<r></r>", "image"), None);
    }
}
