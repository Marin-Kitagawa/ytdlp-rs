//! AltCensored mirror pages.
//!
//! Ported from `yt_dlp/extractor/altcensored.py` (`AltCensoredIE`). Upstream
//! returns a `url_transparent` result pointing at
//! `https://archive.org/details/youtube-{video_id}` and lets the archive.org
//! extractor read the item. This port performs the same mapping directly
//! against the public archive.org metadata API, so the AltCensored page itself
//! is never fetched (the site currently drops some non-browser TLS handshakes).
//!
//! Channel pages are playlists and are not handled.

use crate::extractor::sites::archiveorg::parse_metadata;
use crate::extractor::sites::{fetch_json, host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

pub struct AltCensoredExtractor;

impl Extractor for AltCensoredExtractor {
    fn key(&self) -> &'static str {
        "altcensored"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an AltCensored video URL: {url}")))?;
        let identifier = archive_identifier(&id);
        let metadata = fetch_json(
            ctx,
            &format!("https://archive.org/metadata/{identifier}"),
            "archive.org metadata API",
        )?;
        let mut info = parse_metadata(&metadata, &identifier, None, url)?;
        info.extractor = "altcensored (ytdlp-rs)".into();
        info.extractor_key = "altcensored".into();
        Ok(info)
    }
}

/// `youtube-{id}` archive.org identifier for an AltCensored video id.
pub fn archive_identifier(video_id: &str) -> String {
    format!("youtube-{video_id}")
}

/// Video id from `/watch?v={id}` or `/embed/{id}`.
fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "altcensored.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = match segments.as_slice() {
        [watch] if watch == "watch" => parsed
            .query_pairs()
            .find(|(key, _)| key == "v")
            .map(|(_, value)| value.into_owned()),
        [embed, id] if embed == "embed" => Some(id.clone()),
        _ => None,
    }?;
    (!id.is_empty()).then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const METADATA: &str = r#"{
      "metadata": {
        "identifier": "youtube-k0srjLSkga8",
        "title": "QUELLES SONT LES CONSÉQUENCES DE L'HYPERSEXUALISATION DE LA SOCIÉTÉ ?",
        "description": "Fixture description",
        "uploader": "admin@altcensored.com",
        "creator": ["Virginie Vota"]
      },
      "files": [
        {"name": "k0srjLSkga8.webm", "format": "WebM", "size": "1000", "length": "926.09", "width": "640", "height": "360"},
        {"name": "k0srjLSkga8.mp4", "format": "h.264", "size": "2000", "length": "926.09", "width": "1280", "height": "720"},
        {"name": "k0srjLSkga8_000925.jpg", "format": "Thumbnail", "size": "321"}
      ]
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.altcensored.com/watch?v=k0srjLSkga8",
            "https://altcensored.com/watch?v=abc_DEF-123",
            "https://www.altcensored.com/embed/k0srjLSkga8",
        ] {
            assert!(AltCensoredExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.altcensored.com/",
            "https://www.altcensored.com/watch",
            "https://www.altcensored.com/channel/UCFPTO55xxHqFqkzRZHu4kcw",
            "https://example.com/watch?v=k0srjLSkga8",
        ] {
            assert!(!AltCensoredExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn maps_to_archive_identifier() {
        assert_eq!(archive_identifier("k0srjLSkga8"), "youtube-k0srjLSkga8");
        assert_eq!(
            video_id("https://www.altcensored.com/watch?v=k0srjLSkga8").as_deref(),
            Some("k0srjLSkga8")
        );
        assert_eq!(
            video_id("https://www.altcensored.com/embed/abc").as_deref(),
            Some("abc")
        );
    }

    #[test]
    fn parses_archive_metadata() {
        let metadata: Value = serde_json::from_str(METADATA).unwrap();
        let info = parse_metadata(
            &metadata,
            "youtube-k0srjLSkga8",
            None,
            "https://www.altcensored.com/watch?v=k0srjLSkga8",
        )
        .expect("info");
        assert_eq!(info.id, "youtube-k0srjLSkga8");
        assert_eq!(
            info.title,
            "QUELLES SONT LES CONSÉQUENCES DE L'HYPERSEXUALISATION DE LA SOCIÉTÉ ?"
        );
        assert_eq!(info.uploader.as_deref(), Some("admin@altcensored.com"));
        assert_eq!(info.duration, Some(926.09));
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[0].height, Some(720));
    }
}
