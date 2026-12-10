//! hearthis.at tracks.
//!
//! Ported from `yt_dlp/extractor/hearthisat.py` (`HearThisAtIE._real_extract`):
//! replacing the page host with `api-v2.hearthis.at` and requesting the same
//! path returns one JSON track with a streaming mp3 and an optional download.

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_ends_with, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::media_ext;

pub struct HearthisExtractor;

impl Extractor for HearthisExtractor {
    fn key(&self) -> &'static str {
        "hearthisat"
    }

    fn suitable(&self, url: &str) -> bool {
        api_path(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let api_url = api_path(url)
            .ok_or_else(|| Error::NoMedia(format!("not a hearthis.at track URL: {url}")))?;
        let data = crate::extractor::sites::fetch_json(ctx, &api_url, "hearthis.at API")?;
        parse_track(&data, url)
    }
}

/// Build the API URL for a track page, preserving the path and query.
fn api_path(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "hearthis.at") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 2 {
        return None;
    }
    let mut api_url = format!("https://api-v2.hearthis.at/{}", segments.join("/"));
    if let Some(query) = parsed.query().filter(|query| !query.is_empty()) {
        api_url.push('?');
        api_url.push_str(query);
    }
    Some(api_url)
}

/// Map one hearthis.at API track onto `Info`.
pub fn parse_track(data: &Value, webpage_url: &str) -> Result<Info, Error> {
    let id = text_at(data, &["id"])
        .ok_or_else(|| Error::NoMedia("hearthis.at track has no id".to_string()))?;

    let mut formats = Vec::new();
    if let Some(stream_url) = text_at(data, &["stream_url"]).filter(|url| url.starts_with("http")) {
        formats.push(Format {
            format_id: "mp3".into(),
            url: stream_url,
            ext: "mp3".into(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: Some("mp3".into()),
            ..Default::default()
        });
    }
    if let Some(download_url) =
        text_at(data, &["download_url"]).filter(|url| url.starts_with("http"))
    {
        let filename = text_at(data, &["download_filename"]).unwrap_or_default();
        let ext = media_ext(&filename, "mp3");
        formats.push(Format {
            format_id: ext.clone(),
            url: download_url,
            ext: ext.clone(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: Some(ext),
            format_note: Some("download".into()),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "hearthis.at track {id} exposes no audio files"
        )));
    }

    let artist = text_at(data, &["user", "username"]).or_else(|| text_at(data, &["username"]));
    let track_title = text_at(data, &["title"]).unwrap_or_else(|| id.clone());
    let title = artist
        .as_ref()
        .map(|artist| format!("{artist} - {track_title}"))
        .unwrap_or(track_title);

    let mut info = Info::new("hearthisat", webpage_url);
    info.id = id;
    info.title = title;
    info.description = text_at(data, &["description"]).filter(|text| !text.is_empty());
    info.uploader = artist;
    info.duration = f64_at(data, &["duration"]);
    info.thumbnail = text_at(data, &["artwork_url"]).or_else(|| text_at(data, &["thumb"]));
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = r#"{
      "id": "150939",
      "created_at": "2015-01-18 07:55:34",
      "release_timestamp": 1421564134,
      "duration": "70",
      "user": {"username": "Moofi", "permalink": "moofi"},
      "title": "Dr. Kreep",
      "description": "Fixture description",
      "genre": "Experimental",
      "artwork_url": "https://img.hearthis.at/p/e/e/_/uploads/34080/image_track/150939/fixture.jpg",
      "stream_url": "https://hearthis.app/moofi/dr-kreep/listen/?s=uUA",
      "download_url": "https://hearthis.app/moofi/dr-kreep/download/?secret=Oc6sA",
      "download_filename": "Dr. Kreep.wav"
    }"#;

    #[test]
    fn url_matching() {
        assert!(HearthisExtractor.suitable("https://hearthis.at/moofi/dr-kreep"));
        assert!(HearthisExtractor.suitable("https://www.hearthis.at/moofi/dr-kreep/"));
        assert!(!HearthisExtractor.suitable("https://hearthis.at/moofi"));
        assert!(!HearthisExtractor.suitable("https://example.com/moofi/dr-kreep"));
    }

    #[test]
    fn builds_api_url() {
        assert_eq!(
            api_path("https://hearthis.at/moofi/dr-kreep/").as_deref(),
            Some("https://api-v2.hearthis.at/moofi/dr-kreep")
        );
        assert_eq!(
            api_path("https://www.hearthis.at/tindalos/track/eQd/").as_deref(),
            Some("https://api-v2.hearthis.at/tindalos/track/eQd")
        );
    }

    #[test]
    fn parses_track_and_download() {
        let data: Value = serde_json::from_str(DATA).unwrap();
        let info = parse_track(&data, "https://hearthis.at/moofi/dr-kreep").expect("info");
        assert_eq!(info.id, "150939");
        assert_eq!(info.title, "Moofi - Dr. Kreep");
        assert_eq!(info.uploader.as_deref(), Some("Moofi"));
        assert_eq!(info.duration, Some(70.0));
        assert_eq!(info.formats.len(), 2);
        let stream = info
            .formats
            .iter()
            .find(|format| format.format_id == "mp3")
            .unwrap();
        assert!(stream.is_audio_only());
        let download = info
            .formats
            .iter()
            .find(|format| format.format_id == "wav")
            .unwrap();
        assert_eq!(download.ext, "wav");
        assert!(download.url.contains("/download/"));
    }
}
