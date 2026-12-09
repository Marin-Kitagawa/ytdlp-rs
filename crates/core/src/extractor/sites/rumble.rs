//! Rumble.
//!
//! Ported from `yt_dlp/extractor/rumble.py` (`RumbleEmbedIE._real_extract` and
//! `RumbleIE._real_extract`): `GET https://rumble.com/embedJS/u3/` with
//! `request=video&ver=2&v={id}`. The `ua` object groups direct files by kind
//! (`mp4`, `webm`, `audio`, `timeline`, `hls`); HLS/tar entries are skipped
//! because manifests are not enumerated by this engine.

use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{absolute, f64_at, fetch_json, html_unescape, text_at, u32_at, u64_at};

pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !super::host_is(&parsed, "rumble.com") {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let first = segments.first()?.as_str();
    if first == "embed" {
        let id = segments.get(1)?;
        // Embed URLs may be `{prefix}.{id}`.
        return Some(id.rsplit('.').next()?.to_string());
    }
    if first.starts_with('v') && first != "videos" {
        let id = first.trim_end_matches(".html");
        if id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.' || c == '_')
        {
            return Some(id.to_string());
        }
    }
    None
}

pub struct RumbleExtractor;

impl Extractor for RumbleExtractor {
    fn key(&self) -> &'static str {
        "rumble"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Rumble video URL: {url}")))?;
        let video = fetch_json(
            ctx,
            &format!("https://rumble.com/embedJS/u3/?request=video&ver=2&v={id}"),
            "Rumble embed API",
        )?;
        parse_video(&video, &id, url)
    }
}

/// Map a Rumble embedJS document onto `Info`.
pub fn parse_video(video: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut formats = Vec::new();
    if let Some(groups) = video.get("ua").and_then(Value::as_object) {
        for (kind, value) in groups {
            if kind == "hls" || kind == "tar" {
                continue;
            }
            walk_formats(kind, value, video, None, &mut formats);
        }
    }

    if formats.is_empty() {
        let message = text_at(video, &["sys", "msg"])
            .unwrap_or_else(|| "the embed API returned no direct media URLs".to_string());
        return Err(Error::NoMedia(format!(
            "Rumble video {fallback_id}: {message}"
        )));
    }

    formats.sort_by(|a, b| {
        let key = |format: &Format| {
            (
                if format.has_video() { 0u8 } else { 1u8 },
                format.height.unwrap_or(0),
                (format.tbr.unwrap_or(0.0) * 100.0) as i64,
            )
        };
        key(a).cmp(&key(b))
    });

    let id = text_at(video, &["v"]).unwrap_or_else(|| fallback_id.to_string());
    let thumbnail = text_at(video, &["i"]).or_else(|| {
        video
            .get("t")
            .and_then(Value::as_array)
            .and_then(|items| items.last())
            .and_then(|item| text_at(item, &["i"]))
    });
    let author = text_at(video, &["author", "name"]);

    let mut info = Info::new("rumble", webpage_url);
    info.id = id;
    info.title = text_at(video, &["title"])
        .map(|title| html_unescape(&title))
        .unwrap_or_else(|| format!("Rumble video {fallback_id}"));
    info.uploader = author.clone();
    info.duration =
        f64_at(video, &["duration"]).or_else(|| u64_at(video, &["duration"]).map(|d| d as f64));
    info.thumbnail = thumbnail;
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

fn walk_formats(
    kind: &str,
    value: &Value,
    video: &Value,
    height_hint: Option<u32>,
    out: &mut Vec<Format>,
) {
    if value.get("url").and_then(Value::as_str).is_some() {
        push_format(kind, value, video, height_hint, out);
        return;
    }
    if let Some(object) = value.as_object() {
        for (key, child) in object {
            let hint = key.parse::<u32>().ok().or(height_hint);
            if child.get("url").and_then(Value::as_str).is_some() {
                push_format(kind, child, video, hint, out);
            } else if child.is_object() || child.is_array() {
                walk_formats(kind, child, video, hint, out);
            }
        }
    } else if let Some(items) = value.as_array() {
        for child in items {
            walk_formats(kind, child, video, height_hint, out);
        }
    }
}

fn push_format(
    kind: &str,
    entry: &Value,
    video: &Value,
    height_hint: Option<u32>,
    out: &mut Vec<Format>,
) {
    let Some(raw_url) = text_at(entry, &["url"]) else {
        return;
    };
    let Some(url) = absolute("https://rumble.com/", &raw_url) else {
        return;
    };
    let height = u32_at(entry, &["meta", "h"]).or(height_hint);
    let audio = kind == "audio";
    let timeline = kind == "timeline";
    let format_id = match height {
        Some(height) if !audio => format!("{kind}-{height}p"),
        _ => kind.to_string(),
    };
    out.push(Format {
        format_id,
        url,
        ext: guess_ext(&raw_url),
        protocol: "https".into(),
        vcodec: audio.then(|| "none".to_string()),
        acodec: timeline.then(|| "none".to_string()),
        width: u32_at(entry, &["meta", "w"]),
        height,
        fps: if audio || timeline {
            None
        } else {
            f64_at(video, &["fps"]).map(|fps| fps as f32)
        },
        tbr: f64_at(entry, &["meta", "bitrate"]),
        filesize: u64_at(entry, &["meta", "size"]),
        format_note: timeline.then(|| "Timeline".to_string()),
        ..Default::default()
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = r#"{
      "v": "v5pv5f",
      "title": "WMAR 2 News &amp; headlines",
      "duration": 234,
      "fps": 30,
      "i": "https://sp.rmbl.ws/s8/1/fixture.jpg",
      "author": {"name": "WMAR", "url": "https://rumble.com/c/WMAR"},
      "live": 0,
      "ua": {
        "mp4": {
          "360": {"url": "https://sp.rmbl.ws/video-360.mp4", "meta": {"h": 360, "w": 640, "bitrate": 500, "size": 1000}},
          "720": {"url": "https://sp.rmbl.ws/video-720.mp4", "meta": {"h": 720, "w": 1280, "bitrate": 1500, "size": 2000}}
        },
        "webm": {"480": {"url": "https://sp.rmbl.ws/video-480.webm", "meta": {"h": 480, "w": 854}}},
        "audio": [{"url": "https://sp.rmbl.ws/audio.m4a", "meta": {"size": 300}}],
        "hls": {"auto": {"url": "https://sp.rmbl.ws/master.m3u8"}}
      }
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            ("https://rumble.com/embed/v5pv5f", "v5pv5f"),
            ("https://rumble.com/embed/ufe9n.v5pv5f", "v5pv5f"),
            (
                "https://rumble.com/vdmum1-moose-the-dog-helps-girls-dig-a-snow-fort.html",
                "vdmum1-moose-the-dog-helps-girls-dig-a-snow-fort",
            ),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(video_id("https://rumble.com/videos"), None);
    }

    #[test]
    fn embed_parses_formats() {
        let video: Value = serde_json::from_str(VIDEO).unwrap();
        let info = parse_video(&video, "v5pv5f", "https://rumble.com/embed/v5pv5f").expect("info");
        assert_eq!(info.id, "v5pv5f");
        assert_eq!(info.title, "WMAR 2 News & headlines");
        assert_eq!(info.uploader.as_deref(), Some("WMAR"));
        assert_eq!(info.duration, Some(234.0));
        assert_eq!(info.formats.len(), 4);
        let top = info
            .formats
            .iter()
            .find(|f| f.format_id == "mp4-720p")
            .unwrap();
        assert_eq!(top.height, Some(720));
        assert_eq!(top.width, Some(1280));
        assert_eq!(top.tbr, Some(1500.0));
        assert_eq!(top.filesize, Some(2000));
        assert_eq!(top.fps, Some(30.0));
        let audio = info
            .formats
            .iter()
            .find(|f| f.format_id == "audio")
            .unwrap();
        assert!(audio.is_audio_only());
        assert!(info.formats.iter().all(|f| !f.url.contains("m3u8")));
    }

    #[test]
    fn sys_message_becomes_error() {
        let video: Value =
            serde_json::from_str(r#"{"sys":{"msg":"Video not found"},"ua":{}}"#).unwrap();
        let err = parse_video(&video, "v0", "https://rumble.com/embed/v0").unwrap_err();
        assert!(err.to_string().contains("Video not found"));
    }
}
