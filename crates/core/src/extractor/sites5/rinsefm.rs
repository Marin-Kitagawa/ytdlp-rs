//! Rinse FM episode pages.
//!
//! Ported from `yt_dlp/extractor/rinsefm.py` (`RinseFMIE._real_extract`): the
//! public API at `https://rinse.fm/api/query/v1/episodes/{id}` returns one
//! `entry` with the episode title, mp3 `fileUrl`, artwork filename and slug.
//!
//! Show pages (`/shows/{id}`) are playlists and are out of scope.

use serde_json::Value;

use crate::extractor::sites::{at, host_is, path_segments, text_at};
use crate::extractor::sites3::media_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::audio_codec;

const API_BASE: &str = "https://rinse.fm/api/query/v1";

pub struct RinseFmExtractor;

impl Extractor for RinseFmExtractor {
    fn key(&self) -> &'static str {
        "rinsefm"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_slug(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let slug = episode_slug(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Rinse FM episode URL: {url}")))?;
        let api_url = format!("{API_BASE}/episodes/{slug}");
        let data = crate::extractor::sites::fetch_json(ctx, &api_url, "Rinse FM episode API")?;
        let entry = at(&data, &["entry"])
            .filter(|entry| entry.is_object())
            .ok_or_else(|| {
                Error::NoMedia(format!("Rinse FM returned no entry for episode {slug}"))
            })?;
        parse_entry(entry, &slug, url)
    }
}

/// `https://(www.)rinse.fm/episodes/{slug}`; the slug never spans a slash.
fn episode_slug(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "rinse.fm") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 2 || segments[0] != "episodes" {
        return None;
    }
    Some(segments[1].clone())
}

/// Map one API `entry` onto `Info`.
pub fn parse_entry(entry: &Value, slug: &str, webpage_url: &str) -> Result<Info, Error> {
    let media_url = text_at(entry, &["fileUrl"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Rinse FM episode {slug} has no fileUrl (it may be a video-only show)"
            ))
        })?;
    let ext = media_ext(&media_url, "mp3");

    let thumbnail = at(entry, &["featuredImage"])
        .and_then(Value::as_array)
        .and_then(|images| images.first())
        .and_then(|image| text_at(image, &["filename"]))
        .filter(|filename| !filename.is_empty())
        .map(|filename| format!("https://rinse.imgix.net/media/{filename}"));

    let page_url = text_at(entry, &["slug"])
        .filter(|slug| !slug.is_empty())
        .map(|slug| format!("https://rinse.fm/episodes/{slug}"))
        .unwrap_or_else(|| webpage_url.to_string());

    let format = Format {
        format_id: ext.clone(),
        url: media_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(audio_codec(&ext)),
        ..Default::default()
    };

    let mut info = Info::new("rinsefm", &page_url);
    info.id = text_at(entry, &["id"]).unwrap_or_else(|| slug.to_string());
    info.title = text_at(entry, &["title"]).unwrap_or_else(|| slug.to_string());
    info.description = text_at(entry, &["description"]).filter(|text| !text.is_empty());
    info.thumbnail = thumbnail;
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = r#"{
      "entry": {
        "id": "1536535",
        "slug": "club-glow-15-12-2023-2000",
        "featuredImage": [{
          "filename": "Borai-Club-Glow-Dec-15th-Original-Boris-English.jpg",
          "width": 1358,
          "height": 2048
        }],
        "title": "Club Glow - 15/12/2023 - 20:00",
        "description": null,
        "episodeDate": "2023-12-15T00:00:00+00:00",
        "episodeLength": 60,
        "fileUrl": "https://replay.rinse.fm/uk/ClubGlow151223.mp3"
      }
    }"#;

    #[test]
    fn url_matching() {
        assert!(RinseFmExtractor.suitable("https://rinse.fm/episodes/club-glow-15-12-2023-2000/"));
        assert!(RinseFmExtractor.suitable("https://www.rinse.fm/episodes/esk"));
        assert!(!RinseFmExtractor.suitable("https://rinse.fm/shows/resources/"));
        assert!(!RinseFmExtractor.suitable("https://rinse.fm/episodes/"));
        assert!(!RinseFmExtractor.suitable("https://example.com/episodes/club-glow"));
    }

    #[test]
    fn parses_entry() {
        let data: Value = serde_json::from_str(DATA).unwrap();
        let entry = at(&data, &["entry"]).unwrap();
        let info = parse_entry(
            entry,
            "club-glow-15-12-2023-2000",
            "https://rinse.fm/episodes/club-glow-15-12-2023-2000/",
        )
        .expect("info");
        assert_eq!(info.id, "1536535");
        assert_eq!(info.title, "Club Glow - 15/12/2023 - 20:00");
        assert_eq!(
            info.thumbnail.as_deref(),
            Some(
                "https://rinse.imgix.net/media/Borai-Club-Glow-Dec-15th-Original-Boris-English.jpg"
            )
        );
        assert_eq!(
            info.webpage_url,
            "https://rinse.fm/episodes/club-glow-15-12-2023-2000"
        );
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.url, "https://replay.rinse.fm/uk/ClubGlow151223.mp3");
        assert_eq!(format.ext, "mp3");
        assert!(format.is_audio_only());
    }

    #[test]
    fn missing_file_url_is_an_error() {
        let data: Value = serde_json::from_str(r#"{"entry": {"id": "1", "title": "x"}}"#).unwrap();
        let entry = at(&data, &["entry"]).unwrap();
        let err = parse_entry(entry, "x", "https://rinse.fm/episodes/x").unwrap_err();
        assert!(err.to_string().contains("no fileUrl"));
    }
}
