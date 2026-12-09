//! Coub.
//!
//! Ported from `yt_dlp/extractor/coub.py` (`CoubIE._real_extract`):
//! `GET https://coub.com/api/v2/coubs/{id}.json`. `file_versions.html5.video`
//! and `html5.audio` are separate streams (upstream marks the absent one with
//! `none`), plus optional `iphone` and `mobile` conveniences.

use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{f64_at, fetch_json, text_at, u64_at};

pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !super::host_is(&parsed, "coub.com") {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let first = segments.first()?.as_str();
    if !matches!(first, "view" | "embed" | "coubs") {
        return None;
    }
    let id = segments.get(1)?;
    if !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_ascii_lowercase())
    {
        Some(id.clone())
    } else {
        None
    }
}

pub struct CoubExtractor;

impl Extractor for CoubExtractor {
    fn key(&self) -> &'static str {
        "coub"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a Coub video URL: {url}")))?;
        let coub = fetch_json(
            ctx,
            &format!("https://coub.com/api/v2/coubs/{id}.json"),
            "Coub API",
        )?;
        parse_coub(&coub, &id, url)
    }
}

/// Map a Coub API object onto `Info`.
pub fn parse_coub(coub: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    if let Some(error) = text_at(coub, &["error"]) {
        return Err(Error::NoMedia(format!("Coub says: {error}")));
    }

    let mut formats = Vec::new();
    if let Some(html5) = coub
        .get("file_versions")
        .and_then(|versions| versions.get("html5"))
    {
        for (kind, entries) in html5.as_object().into_iter().flatten() {
            if kind != "video" && kind != "audio" {
                continue;
            }
            let Some(items) = entries.as_object() else {
                continue;
            };
            for (quality, item) in items {
                let Some(url) = text_at(item, &["url"]) else {
                    continue;
                };
                let audio = kind == "audio";
                formats.push(Format {
                    format_id: format!("html5-{kind}-{quality}"),
                    url: url.clone(),
                    ext: guess_ext(&url),
                    protocol: "https".into(),
                    vcodec: audio.then(|| "none".to_string()),
                    acodec: (!audio).then(|| "none".to_string()),
                    filesize: u64_at(item, &["size"]),
                    ..Default::default()
                });
            }
        }
    }

    if let Some(versions) = coub.get("file_versions") {
        if let Some(url) = text_at(versions, &["iphone", "url"]) {
            formats.push(Format {
                format_id: "iphone".into(),
                url: url.clone(),
                ext: guess_ext(&url),
                protocol: "https".into(),
                ..Default::default()
            });
        }
        if let Some(url) = text_at(versions, &["mobile", "audio_url"]) {
            formats.push(Format {
                format_id: "mobile-audio".into(),
                url: url.clone(),
                ext: guess_ext(&url),
                protocol: "https".into(),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Coub video {fallback_id} has no file versions (the API returned an empty player)"
        )));
    }

    formats.sort_by(|a, b| {
        let key = |format: &Format| {
            (
                if format.has_video() { 0u8 } else { 1u8 },
                format.filesize.unwrap_or(0),
            )
        };
        key(a).cmp(&key(b))
    });

    let mut info = Info::new("coub", webpage_url);
    info.id = text_at(coub, &["id"]).unwrap_or_else(|| fallback_id.to_string());
    info.title = text_at(coub, &["title"]).unwrap_or_else(|| format!("Coub {fallback_id}"));
    info.uploader = text_at(coub, &["channel", "title"]);
    info.duration = f64_at(coub, &["duration"]);
    info.thumbnail = text_at(coub, &["picture"]);
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const COUB: &str = r#"{
      "id": "5u5n1",
      "title": "Fixture Coub title",
      "duration": 4.6,
      "picture": "https://coub.test/fixture.jpg",
      "channel": {"title": "Fixture Channel", "permalink": "fixture"},
      "file_versions": {
        "html5": {
          "video": {
            "high": {"url": "https://coub.test/fixture_high.mp4", "size": 123456},
            "med": {"url": "https://coub.test/fixture_med.mp4", "size": 45678}
          },
          "audio": {
            "high": {"url": "https://coub.test/fixture_high.m4a", "size": 1234}
          }
        },
        "iphone": {"url": "https://coub.test/fixture_iphone.mp4"},
        "mobile": {"audio_url": "https://coub.test/fixture_mobile.m4a"}
      }
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            ("https://coub.com/view/5u5n1", "5u5n1"),
            ("https://coub.com/embed/7w5a4", "7w5a4"),
            ("https://coub.com/coubs/237d5l5h", "237d5l5h"),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(video_id("https://coub.com/view/5U5N1"), None);
        assert_eq!(video_id("https://example.com/view/5u5n1"), None);
    }

    #[test]
    fn coub_parses_versions() {
        let coub: Value = serde_json::from_str(COUB).unwrap();
        let info = parse_coub(&coub, "5u5n1", "https://coub.com/view/5u5n1").expect("info");
        assert_eq!(info.title, "Fixture Coub title");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Channel"));
        assert_eq!(info.duration, Some(4.6));
        assert_eq!(info.formats.len(), 5);
        let high = info
            .formats
            .iter()
            .find(|format| format.format_id == "html5-video-high")
            .unwrap();
        assert_eq!(high.filesize, Some(123456));
        assert!(high.is_video_only());
        let audio = info
            .formats
            .iter()
            .find(|format| format.format_id == "html5-audio-high")
            .unwrap();
        assert!(audio.is_audio_only());
        assert_eq!(audio.ext, "m4a");
    }

    #[test]
    fn api_error_is_an_error() {
        let coub: Value = serde_json::from_str(r#"{"error":"not found"}"#).unwrap();
        let err = parse_coub(&coub, "x", "https://coub.com/view/x").unwrap_err();
        assert!(err.to_string().contains("not found"));
    }
}
