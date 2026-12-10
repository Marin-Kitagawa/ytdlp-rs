//! Audius tracks.
//!
//! Ported from `yt_dlp/extractor/audius.py` (`AudiusIE._real_extract`): the
//! public API host list lives at `https://api.audius.co/`; a track page is
//! resolved with `{host}/v1/resolve?url={page}` and played through
//! `{host}/v1/tracks/{id}/stream` (which redirects to an mp3).
//!
//! Playlists (`/album/`, `/playlist/`) and profile pages are out of scope.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_ends_with, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{percent_decode, url_encode};

const HOSTS_URL: &str = "https://api.audius.co/";

pub struct AudiusExtractor;

impl Extractor for AudiusExtractor {
    fn key(&self) -> &'static str {
        "audius"
    }

    fn suitable(&self, url: &str) -> bool {
        track_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (_uploader, title) = track_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Audius track URL: {url}")))?;

        let hosts = crate::extractor::sites::fetch_json(ctx, HOSTS_URL, "Audius API hosts")?;
        let api_base = at(&hosts, &["data"])
            .and_then(Value::as_array)
            .and_then(|hosts| hosts.first())
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| Error::NoMedia("Audius returned no API hosts".to_string()))?
            .trim_end_matches('/')
            .to_string();

        let resolve_url = format!("{api_base}/v1/resolve?url={}", url_encode(url.trim()));
        let response = crate::extractor::sites::fetch_json(ctx, &resolve_url, "Audius resolve")?;
        let track = at(&response, &["data"])
            .filter(|value| value.is_object())
            .ok_or_else(|| {
                Error::NoMedia(format!(
                    "Audius could not resolve {url}: {}",
                    text_at(&response, &["message"])
                        .unwrap_or_else(|| "unexpected response".into())
                ))
            })?;
        parse_track(track, &api_base, &title, url)
    }
}

/// Split `https://audius.co/{uploader}/{title}` into its parts; album,
/// playlist and profile URLs return `None`.
fn track_parts(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "audius.co") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 2 || matches!(segments[1].as_str(), "album" | "playlist") {
        return None;
    }
    Some((percent_decode(&segments[0]), percent_decode(&segments[1])))
}

fn pick_artwork(track: &Value) -> Option<String> {
    let artwork = track.get("artwork")?.as_object()?;
    for key in ["1000x1000", "480x480", "150x150"] {
        if let Some(url) = artwork.get(key).and_then(Value::as_str) {
            return Some(url.to_string());
        }
    }
    None
}

/// Map a resolved track object onto `Info`.
pub fn parse_track(
    track: &Value,
    api_base: &str,
    fallback_title: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let id = text_at(track, &["id"])
        .ok_or_else(|| Error::NoMedia("Audius track has no id".to_string()))?;
    let title = text_at(track, &["title"]).unwrap_or_else(|| fallback_title.to_string());

    let stream_url = format!("{}/v1/tracks/{id}/stream", api_base.trim_end_matches('/'));
    let format = Format {
        format_id: "mp3".into(),
        url: stream_url,
        ext: "mp3".into(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some("mp3".into()),
        ..Default::default()
    };

    let mut info = Info::new("audius", webpage_url);
    info.id = id;
    info.title = title;
    info.description = text_at(track, &["description"]).filter(|text| !text.is_empty());
    info.uploader = text_at(track, &["user", "name"]);
    info.duration = f64_at(track, &["duration"]);
    info.thumbnail = pick_artwork(track);
    info.ext = Some("mp3".into());
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRACK: &str = r#"{
      "artwork": {
        "150x150": "https://audius-content-13.figment.io/content/QmArt/150x150.jpg",
        "480x480": "https://audius-content-13.figment.io/content/QmArt/480x480.jpg",
        "1000x1000": "https://audius-content-13.figment.io/content/QmArt/1000x1000.jpg"
      },
      "description": "Fixture description",
      "genre": "Trance",
      "id": "KKdy2",
      "title": "RADAR",
      "duration": 318,
      "play_count": 55,
      "user": {"name": "voltra", "handle": "voltra"}
    }"#;

    #[test]
    fn url_matching() {
        assert!(AudiusExtractor.suitable("https://audius.co/voltra/radar-103692"));
        assert!(AudiusExtractor.suitable("https://www.audius.co/voltra/radar-103692"));
        assert!(!AudiusExtractor.suitable("https://audius.co/voltra/album/foo-1"));
        assert!(!AudiusExtractor.suitable("https://audius.co/voltra/playlist/foo-1"));
        assert!(!AudiusExtractor.suitable("https://audius.co/voltra"));
        assert!(!AudiusExtractor.suitable("https://example.com/voltra/radar"));
    }

    #[test]
    fn parses_track() {
        let track: Value = serde_json::from_str(TRACK).unwrap();
        let info = parse_track(
            &track,
            "https://api.audius.co",
            "radar-103692",
            "https://audius.co/voltra/radar-103692",
        )
        .expect("info");
        assert_eq!(info.id, "KKdy2");
        assert_eq!(info.title, "RADAR");
        assert_eq!(info.uploader.as_deref(), Some("voltra"));
        assert_eq!(info.duration, Some(318.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://audius-content-13.figment.io/content/QmArt/1000x1000.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(
            info.formats[0].url,
            "https://api.audius.co/v1/tracks/KKdy2/stream"
        );
        assert!(info.formats[0].is_audio_only());
    }

    #[test]
    fn missing_id_is_an_error() {
        let track: Value = serde_json::from_str(r#"{"title": "x"}"#).unwrap();
        let err = parse_track(
            &track,
            "https://api.audius.co",
            "x",
            "https://audius.co/a/b",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no id"));
    }
}
