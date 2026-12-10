//! Vimeo.
//!
//! Ported from `yt_dlp/extractor/vimeo.py`:
//! - `VimeoIE._real_extract` (player page -> `playerConfig`/`config` JSON)
//! - `VimeoBaseInfoExtractor._parse_config`
//!
//! The upstream extractor prefers the authenticated web API for vimeo.com
//! pages. The player page still embeds the same JSON as `window.playerConfig`,
//! which needs neither a login nor JavaScript evaluation. HLS/DASH manifests are
//! listed by upstream but are not enumerated here (the downloader has no
//! manifest segment support), so only progressive files become formats.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{at, f64_at, json_object_at, request_text, text_at, u32_at};

static CONFIG_ASSIGN_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)\b(?:playerC|c)onfig\s*=\s*").expect("vimeo config regex"));

/// Numeric id from the Vimeo URL shapes upstream supports.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !(super::host_is(&parsed, "vimeo.com") || super::host_is(&parsed, "player.vimeo.com")) {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let rejected = ["album", "showcase", "event", "ondemand"];
    let first = segments.first()?.as_str();
    if rejected.contains(&first) {
        return None;
    }
    if let Some(id) = segments.get(1) {
        if first == "video" && is_numeric(id) {
            return Some(id.clone());
        }
    }
    if !rejected.contains(&first) && is_numeric(first) {
        return Some(first.to_string());
    }
    segments.into_iter().find(|segment| is_numeric(segment))
}

fn is_numeric(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_digit())
}

pub struct VimeoExtractor;

impl Extractor for VimeoExtractor {
    fn key(&self) -> &'static str {
        "vimeo"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a Vimeo video URL: {url}")))?;
        // Upstream: VimeoIE._real_extract -> player.vimeo.com/{id}. It passes
        // `Referer: https://vimeo.com/` because unlisted videos are embed-only.
        let html = request_text(
            ctx,
            &format!("https://player.vimeo.com/video/{id}"),
            &[("Referer", "https://vimeo.com/")],
            "Vimeo player page",
        )?;
        let config = parse_config_from_html(&html).ok_or_else(|| {
            Error::NoMedia(format!(
                "Vimeo player page for {id} did not contain a playerConfig JSON object"
            ))
        })?;
        parse_config(&config, &id, url)
    }
}

/// Pull the `playerConfig = {...}` (or `config = {...}`) object out of the
/// player HTML.
pub fn parse_config_from_html(html: &str) -> Option<Value> {
    let assignment = CONFIG_ASSIGN_RE.find(html)?;
    let brace = html[assignment.end()..].find('{')? + assignment.end();
    let object = json_object_at(html, brace)?;
    serde_json::from_str(object).ok()
}

/// Map a Vimeo player config onto `Info`.
pub fn parse_config(config: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let video = config
        .get("video")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Vimeo config has no `video` object (got {})",
                super::snippet(config)
            ))
        })?;

    let mut info = Info::new("vimeo", webpage_url);
    info.id = text_at(video, &["id"]).unwrap_or_else(|| fallback_id.to_string());
    info.title = text_at(video, &["title"]).unwrap_or_else(|| "Vimeo video".to_string());
    info.description = text_at(video, &["description"]);
    info.uploader = text_at(video, &["owner", "name"]);
    info.duration = f64_at(video, &["duration"]);
    info.thumbnail = text_at(video, &["thumbnail_url"])
        .or_else(|| video.get("thumbs").and_then(best_thumbnail))
        .or_else(|| at(video, &["thumbnail"]).and_then(best_thumbnail));

    let progressive = at(video, &["files", "progressive"])
        .or_else(|| at(config, &["request", "files", "progressive"]))
        .and_then(Value::as_array);

    let mut formats = Vec::new();
    for file in progressive.into_iter().flatten() {
        let Some(url) = text_at(file, &["url"]) else {
            continue;
        };
        let quality = text_at(file, &["quality"]).unwrap_or_else(|| formats.len().to_string());
        let ext = guess_ext(&url);
        formats.push(Format {
            format_id: format!("http-{quality}"),
            url,
            ext: ext.clone(),
            protocol: "https".into(),
            vcodec: None,
            acodec: None,
            width: u32_at(file, &["width"]),
            height: u32_at(file, &["height"]),
            fps: f64_at(file, &["fps"]).map(|fps| fps as f32),
            tbr: f64_at(file, &["bitrate"]),
            ..Default::default()
        });
    }

    // HLS/DASH manifests: the player exposes them under files.{hls,dash}.cdns.
    // The downloader assembles segments, so they are real usable formats now.
    for (kind, protocol) in [("hls", "m3u8_native"), ("dash", "http_dash_segments")] {
        let node = at(video, &["files", kind]).or_else(|| at(config, &["request", "files", kind]));
        let Some(cdns) = node
            .and_then(|node| node.get("cdns"))
            .and_then(Value::as_object)
        else {
            continue;
        };
        for (cdn, entry) in cdns {
            let Some(url) = text_at(entry, &["url"]) else {
                continue;
            };
            formats.push(Format {
                format_id: format!("{kind}-{cdn}"),
                url,
                ext: "mp4".into(),
                protocol: protocol.into(),
                // The manifest itself declares codecs per variant.
                vcodec: None,
                acodec: None,
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Vimeo video {fallback_id} exposes neither progressive files nor HLS/DASH manifests"
        )));
    }

    formats.sort_by(|a, b| {
        let key = |format: &Format| {
            (
                format.height.unwrap_or(0),
                (format.tbr.unwrap_or(0.0) * 100.0) as i64,
            )
        };
        key(a).cmp(&key(b))
    });
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

fn best_thumbnail(thumbs: &Value) -> Option<String> {
    let object = thumbs.as_object()?;
    let mut best: Option<(u64, String)> = None;
    for (key, value) in object {
        let Some(url) = value.as_str() else {
            continue;
        };
        let width = key.parse::<u64>().unwrap_or(0);
        if best
            .as_ref()
            .map_or(true, |(best_width, _)| *best_width < width)
        {
            best = Some((width, url.to_string()));
        }
    }
    best.map(|(_, url)| url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"
      <script>
      window.playerConfig = {"video": {
        "id": 54469442,
        "title": "Fixture Vimeo title",
        "duration": 3610,
        "description": "A fixture",
        "owner": {"name": "Fixture Owner"},
        "thumbs": {"640": "https://i.vimeocdn.test/small.jpg", "1280": "https://i.vimeocdn.test/large.jpg"},
        "files": {"progressive": [
          {"url": "https://cdn.vimeo.test/360.mp4", "quality": "360p", "width": 640, "height": 360, "fps": 25, "bitrate": 500},
          {"url": "https://cdn.vimeo.test/1080.mp4", "quality": "1080p", "width": 1920, "height": 1080, "fps": 30, "bitrate": 2500}
        ]}
      }};
      </script>"#;

    #[test]
    fn urls() {
        for url in [
            "https://vimeo.com/54469442",
            "https://player.vimeo.com/video/54469442",
            "https://vimeo.com/channels/staffpicks/54469442",
            "https://www.vimeo.com/54469442#t=10",
        ] {
            assert_eq!(video_id(url).as_deref(), Some("54469442"), "{url}");
        }
        for bad in [
            "https://vimeo.com/album/54469442",
            "https://vimeo.com/user123/videos",
            "https://example.com/54469442",
        ] {
            assert_eq!(video_id(bad), None, "{bad}");
        }
    }

    #[test]
    fn config_parses_formats() {
        let config = parse_config_from_html(CONFIG).expect("config");
        let info = parse_config(
            &config,
            "54469442",
            "https://player.vimeo.com/video/54469442",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture Vimeo title");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Owner"));
        assert_eq!(info.duration, Some(3610.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://i.vimeocdn.test/large.jpg")
        );
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[1].height, Some(1080));
        assert_eq!(info.formats[1].format_id, "http-1080p");
        assert_eq!(info.formats[1].tbr, Some(2500.0));
        assert_eq!(info.ext.as_deref(), Some("mp4"));
    }

    #[test]
    fn hls_only_config_yields_a_manifest_format() {
        let config: Value = serde_json::from_str(
            r#"{"video":{"id":1,"files":{"progressive":[],"hls":{"cdns":{"akfire":{"url":"https://cdn.test/master.m3u8"}}}}}}"#,
        )
        .unwrap();
        let info = parse_config(&config, "1", "https://vimeo.com/1").expect("hls format");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
    }
}
