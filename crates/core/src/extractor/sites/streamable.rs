//! Streamable.
//!
//! Ported from `yt_dlp/extractor/streamable.py` (`StreamableIE._real_extract`):
//! `GET https://ajax.streamable.com/videos/{id}` and map `files`.
//! Status 2 means at least one file is ready; other statuses are uploads,
//! processing jobs or errors and are rejected.

use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{absolute, f64_at, text_at, u32_at, u64_at};

pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !super::host_is(&parsed, "streamable.com") {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let mut iter = segments.iter();
    let first = iter.next()?;
    let id = if first == "e" || first == "s" {
        iter.next()?
    } else {
        first
    };
    if id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        Some(id.clone())
    } else {
        None
    }
}

pub struct StreamableExtractor;

impl Extractor for StreamableExtractor {
    fn key(&self) -> &'static str {
        "streamable"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Streamable video URL: {url}")))?;
        let video = super::fetch_json(
            ctx,
            &format!("https://ajax.streamable.com/videos/{id}"),
            "Streamable video API",
        )?;
        parse_video(&video, &id, url)
    }
}

/// Map an ajax.streamable.com video object onto `Info`.
pub fn parse_video(video: &Value, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let status = u64_at(video, &["status"]).unwrap_or(0);
    if status != 2 {
        return Err(Error::NoMedia(format!(
            "Streamable video {id} is unavailable (status {status}); it may still be \
             uploading or processing"
        )));
    }

    let mut formats = Vec::new();
    if let Some(files) = video.get("files").and_then(Value::as_object) {
        for (key, info) in files {
            let Some(raw_url) = text_at(info, &["url"]) else {
                continue;
            };
            let Some(url) = absolute("https://streamable.com/", &raw_url) else {
                continue;
            };
            let ext = guess_ext(&url);
            let vcodec = text_at(info, &["input_metadata", "video_codec_name"]);
            let acodec = text_at(info, &["input_metadata", "audio_codec_name"]);
            formats.push(Format {
                format_id: key.clone(),
                url,
                ext: ext.clone(),
                protocol: "https".into(),
                vcodec,
                acodec,
                width: u32_at(info, &["width"]),
                height: u32_at(info, &["height"]),
                fps: f64_at(info, &["framerate"]).map(|fps| fps as f32),
                vbr: f64_at(info, &["bitrate"]).map(|bitrate| bitrate / 1000.0),
                filesize: u64_at(info, &["size"]),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Streamable video {id} exposes no downloadable files"
        )));
    }

    let mut info = Info::new("streamable", webpage_url);
    info.id = id.to_string();
    info.title = text_at(video, &["reddit_title"])
        .or_else(|| text_at(video, &["title"]))
        .unwrap_or_else(|| format!("Streamable video {id}"));
    info.description = text_at(video, &["description"]);
    info.uploader = text_at(video, &["owner", "user_name"]);
    info.duration = f64_at(video, &["duration"]);
    info.thumbnail = text_at(video, &["thumbnail_url"])
        .and_then(|url| absolute("https://streamable.com/", &url));
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = r#"{
      "status": 2,
      "title": "Fixture Streamable title",
      "description": "Fixture description",
      "duration": 61.516,
      "thumbnail_url": "//cdn.streamable.test/thumb.jpg",
      "owner": {"user_name": "fixture-user"},
      "files": {
        "mp4": {
          "url": "//cdn.streamable.test/video.mp4",
          "width": 1280,
          "height": 720,
          "framerate": 30,
          "bitrate": 2500000,
          "size": 1234567,
          "input_metadata": {"video_codec_name": "h264", "audio_codec_name": "aac"}
        },
        "mp4-mobile": {
          "url": "//cdn.streamable.test/video-mobile.mp4",
          "width": 640,
          "height": 360,
          "size": 456789
        }
      }
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            ("https://streamable.com/dnd1", "dnd1"),
            ("https://streamable.com/e/dnd1", "dnd1"),
            ("https://streamable.com/s/okkqk/drxjds", "okkqk"),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(video_id("https://example.com/dnd1"), None);
    }

    #[test]
    fn video_parses_formats() {
        let video: Value = serde_json::from_str(VIDEO).unwrap();
        let info = parse_video(&video, "dnd1", "https://streamable.com/dnd1").expect("info");
        assert_eq!(info.title, "Fixture Streamable title");
        assert_eq!(info.duration, Some(61.516));
        assert_eq!(info.uploader.as_deref(), Some("fixture-user"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn.streamable.test/thumb.jpg")
        );
        assert_eq!(info.formats.len(), 2);
        let best = &info.formats[0];
        assert_eq!(best.url, "https://cdn.streamable.test/video.mp4");
        assert_eq!(best.height, Some(720));
        assert_eq!(best.fps, Some(30.0));
        assert_eq!(best.vbr, Some(2500.0));
        assert_eq!(best.filesize, Some(1_234_567));
        assert_eq!(best.vcodec.as_deref(), Some("h264"));
        assert_eq!(best.acodec.as_deref(), Some("aac"));
    }

    #[test]
    fn processing_status_is_an_error() {
        let video: Value = serde_json::from_str(r#"{"status":1,"files":{}}"#).unwrap();
        let err = parse_video(&video, "x", "https://streamable.com/x").unwrap_err();
        assert!(err.to_string().contains("unavailable"));
    }
}
