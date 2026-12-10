//! egghead.io lessons.
//!
//! Ported from `yt_dlp/extractor/egghead.py` (`EggheadLessonIE._real_extract`).
//! The public lesson JSON at `app.egghead.io/api/v1/lessons/{slug}` carries the
//! title, summary, duration, thumbnail and a `media_urls` map with the current
//! Mux HLS manifest and a DASH manifest.
//!
//! `EggheadCourseIE` is a playlist and therefore not ported; course URLs are
//! rejected so they fall through to the generic extractor.

use serde_json::Value;

use crate::extractor::sites::{path_segments, text_at};
use crate::extractor::sites16::{decode_entities, ext_from_url, get_json, manifest_format};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

pub struct EggheadLessonExtractor;

impl Extractor for EggheadLessonExtractor {
    fn key(&self) -> &'static str {
        "egghead:lesson"
    }

    fn suitable(&self, url: &str) -> bool {
        lesson_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = lesson_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an egghead lesson URL: {url}")))?;
        let api_url = format!("https://app.egghead.io/api/v1/lessons/{display_id}");
        let lesson = get_json(ctx, &api_url, &[], "egghead lesson JSON")?;
        parse_lesson(&lesson, &display_id, url)
    }
}

/// Lesson slug from `/lessons/{slug}` and `/api/v1/lessons/{slug}`.
pub fn lesson_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "egghead.io" && host != "app.egghead.io" {
        return None;
    }
    let segments = path_segments(&parsed);
    let position = segments.iter().position(|segment| segment == "lessons")?;
    if position > 2 {
        return None;
    }
    if !segments[..position]
        .iter()
        .all(|segment| matches!(segment.as_str(), "api" | "v1"))
    {
        return None;
    }
    let id = segments.get(position + 1)?;
    (!id.is_empty()).then(|| id.clone())
}

/// Map the lesson JSON onto `Info`.
pub fn parse_lesson(lesson: &Value, display_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let id = text_at(lesson, &["id"])
        .ok_or_else(|| Error::NoMedia(format!("egghead lesson {display_id} has no `id`")))?;

    let mut formats = Vec::new();
    if let Some(url) = lesson
        .get("media_urls")
        .and_then(|value| value.get("hls_url"))
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("http"))
    {
        formats.push(manifest_format("hls", url, "m3u8_native", "mp4"));
    }
    if let Some(url) = lesson
        .get("media_urls")
        .and_then(|value| value.get("dash_url"))
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("http"))
    {
        formats.push(manifest_format("dash", url, "http_dash_segments", "mp4"));
    }
    if let Some(media_urls) = lesson.get("media_urls").and_then(Value::as_object) {
        for (name, value) in media_urls {
            if name == "hls_url" || name == "dash_url" {
                continue;
            }
            let Some(url) = value.as_str().filter(|url| url.starts_with("http")) else {
                continue;
            };
            formats.push(Format {
                format_id: name.clone(),
                url: url.to_string(),
                ext: ext_from_url(url, "mp4"),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "egghead lesson {display_id} exposes no media URL"
        )));
    }

    let mut info = Info::new("egghead:lesson", webpage_url);
    info.id = id;
    info.title = text_at(lesson, &["title"])
        .map(|title| decode_entities(&title))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| display_id.to_string());
    info.description = text_at(lesson, &["summary"]).filter(|text| !text.trim().is_empty());
    info.duration = lesson.get("duration").and_then(Value::as_f64);
    info.thumbnail = text_at(lesson, &["thumb_nail"])
        .or_else(|| text_at(lesson, &["thumbnail"]))
        .filter(|url| url.starts_with("http"));
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LESSON: &str = r#"{
      "id": 1196,
      "slug": "javascript-linear-data-flow-with-container-style-types-box",
      "title": "Create linear data flow with container style types (Box)",
      "state": "published",
      "summary": "We'll examine how to unnest function calls.",
      "duration": 304,
      "plays_count": 0,
      "published_at": "2016-12-09T09:19:28.528-06:00",
      "thumb_nail": "https://dcv19h61vib2d.cloudfront.net/thumbs/egghead-linear-data-flow-with-box/egghead-linear-data-flow-with-box.jpg",
      "tag_list": ["javascript", "free"],
      "media_urls": {
        "hls_url": "https://stream.mux.com/02vfjVHw026dHlvrZZ7lxiJhUxfcM2NCY00lVcTynh1MuE.m3u8",
        "dash_url": "https://d2c5owlt6rorc3.cloudfront.net/javascript-linear-data-flow.mpd"
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://egghead.io/lessons/javascript-linear-data-flow-with-container-style-types-box",
            "https://app.egghead.io/lessons/javascript-linear-data-flow-with-container-style-types-box",
            "https://egghead.io/api/v1/lessons/react-add-redux-to-a-react-application",
            "https://egghead.io/lessons/abc?x=1",
        ] {
            assert!(EggheadLessonExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://egghead.io/courses/professor-frisby-introduces-composable-functional-javascript",
            "https://egghead.io/",
            "https://egghead.io/lessons/",
            "https://example.com/lessons/javascript-linear-data-flow",
            "https://egghead.io/talks/lessons/x",
        ] {
            assert!(!EggheadLessonExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_lesson_and_manifests() {
        let lesson: Value = serde_json::from_str(LESSON).unwrap();
        let info = parse_lesson(
            &lesson,
            "javascript-linear-data-flow-with-container-style-types-box",
            "https://egghead.io/lessons/javascript-linear-data-flow-with-container-style-types-box",
        )
        .expect("info");
        assert_eq!(info.id, "1196");
        assert_eq!(
            info.title,
            "Create linear data flow with container style types (Box)"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("We'll examine how to unnest function calls.")
        );
        assert_eq!(info.duration, Some(304.0));
        assert!(info.thumbnail.as_deref().unwrap().ends_with(".jpg"));
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].format_id, "hls");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[1].format_id, "dash");
        assert_eq!(info.formats[1].protocol, "http_dash_segments");
    }

    #[test]
    fn missing_media_is_an_error() {
        let lesson: Value = serde_json::from_str(r#"{"id": 1, "title": "x"}"#).unwrap();
        let err = parse_lesson(&lesson, "x", "https://egghead.io/lessons/x").unwrap_err();
        assert!(err.to_string().contains("no media URL"));
    }
}
