//! Dailymotion.
//!
//! Ported from `yt_dlp/extractor/dailymotion.py` (`DailymotionIE._real_extract`).
//! Upstream first resolves the GraphQL media object (which needs an OAuth
//! client-credentials token), then requests
//! `https://www.dailymotion.com/player/metadata/video/{xid}`. The player
//! metadata document already contains everything this model needs, so only that
//! second request is used here. OAuth is not required for it.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{f64_at, fetch_json, text_at};

static DIMENSIONS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"/H264-(\d+)x(\d+)(?:-(60))?").expect("dailymotion dimensions regex"));
static SLUG_SPLIT: [char; 4] = ['_', '?', '#', '&'];

/// Dailymotion's public id (xid) from a watch/embed/player URL.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);

    if host == "dai.ly" {
        return super::path_segments(&parsed)
            .first()
            .and_then(|id| clean_id(id));
    }
    if !(host == "dailymotion.com" || host.ends_with(".dailymotion.com")) {
        return None;
    }

    if let Some((_, value)) = parsed.query_pairs().find(|(key, _)| key == "video") {
        return clean_id(&value);
    }

    let segments = super::path_segments(&parsed);
    for (index, segment) in segments.iter().enumerate() {
        if segment == "video" || segment == "embed" {
            if let Some(next) = segments.get(index + 1) {
                if next != "video" {
                    return clean_id(next);
                }
            }
        }
    }
    None
}

fn clean_id(raw: &str) -> Option<String> {
    let id = raw.split(SLUG_SPLIT).next()?.trim();
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(id.to_string())
    } else {
        None
    }
}

pub struct DailymotionExtractor;

impl Extractor for DailymotionExtractor {
    fn key(&self) -> &'static str {
        "dailymotion"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Dailymotion video URL: {url}")))?;
        let metadata = fetch_json(
            ctx,
            &format!(
                "https://www.dailymotion.com/player/metadata/video/{id}?app=com.dailymotion.neon"
            ),
            "Dailymotion metadata",
        )?;
        parse_metadata(&metadata, &id, url)
    }
}

/// Map a player metadata document onto `Info`.
pub fn parse_metadata(
    metadata: &Value,
    fallback_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    if let Some(error) = metadata.get("error") {
        let title = text_at(error, &["title"])
            .or_else(|| text_at(error, &["raw_message"]))
            .unwrap_or_else(|| super::snippet(error));
        return Err(Error::NoMedia(format!(
            "Dailymotion refused the video: {title}"
        )));
    }

    let title = text_at(metadata, &["title"])
        .ok_or_else(|| Error::NoMedia("Dailymotion metadata has no title".to_string()))?;

    let mut formats = Vec::new();
    if let Some(qualities) = metadata.get("qualities").and_then(Value::as_object) {
        for (quality, media_list) in qualities {
            let Some(list) = media_list.as_array() else {
                continue;
            };
            for media in list {
                let Some(media_url) = text_at(media, &["url"]) else {
                    continue;
                };
                let media_type = text_at(media, &["type"]).unwrap_or_default();
                if media_type == "application/vnd.lumberjack.manifest"
                    || media_type.eq_ignore_ascii_case("application/x-mpegURL")
                    || media_url.contains(".m3u8")
                {
                    continue;
                }
                // Upstream strips the fragment before exposing the URL.
                let media_url = media_url
                    .split('#')
                    .next()
                    .unwrap_or(&media_url)
                    .to_string();
                let mut width = None;
                let mut height = None;
                let mut fps = None;
                if let Some(captures) = DIMENSIONS_RE.captures(&media_url) {
                    width = captures.get(1).and_then(|m| m.as_str().parse().ok());
                    height = captures.get(2).and_then(|m| m.as_str().parse().ok());
                    fps = captures
                        .get(3)
                        .map(|_| 60.0f32)
                        .or_else(|| quality.ends_with("@60").then_some(60.0));
                }
                let ext = guess_ext(&media_url);
                formats.push(Format {
                    format_id: format!("http-{quality}"),
                    url: media_url,
                    ext: ext.clone(),
                    protocol: "https".into(),
                    vcodec: None,
                    acodec: None,
                    width,
                    height,
                    fps,
                    ..Default::default()
                });
            }
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Dailymotion video {fallback_id} has no progressive MP4 qualities (only HLS/DASH)"
        )));
    }

    let thumbnail = ["posters", "thumbnails"]
        .iter()
        .find_map(|key| metadata.get(*key))
        .and_then(best_thumbnail)
        .or_else(|| text_at(metadata, &["thumbnail_url"]));

    let mut info = Info::new("dailymotion", webpage_url);
    info.id = fallback_id.to_string();
    info.title = title;
    info.description = text_at(metadata, &["description"]);
    info.uploader = text_at(metadata, &["owner", "screenname"]);
    info.duration = f64_at(metadata, &["duration"]);
    info.thumbnail = thumbnail;
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

fn best_thumbnail(value: &Value) -> Option<String> {
    if let Some(url) = value.as_str() {
        return Some(url.to_string());
    }
    if let Some(nested) = value.get("thumbnails") {
        if let Some(found) = best_thumbnail(nested) {
            return Some(found);
        }
    }
    let object = value.as_object()?;
    let mut best: Option<(u64, String)> = None;
    for (key, value) in object {
        let Some(url) = value.as_str() else {
            continue;
        };
        let height = key.parse::<u64>().unwrap_or(0);
        if best
            .as_ref()
            .map_or(true, |(best_height, _)| *best_height < height)
        {
            best = Some((height, url.to_string()));
        }
    }
    best.map(|(_, url)| url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = r#"{
      "title": "Fixture Dailymotion title",
      "description": "Fixture description",
      "duration": 187,
      "owner": {"screenname": "Fixture Owner", "id": "x1"},
      "posters": {"thumbnails": {"360": "https://s1.dmcdn.test/360.jpg", "720": "https://s1.dmcdn.test/720.jpg"}},
      "qualities": {
        "auto": [{"type": "application/x-mpegURL", "url": "https://cdn.test/master.m3u8"}],
        "480": [{"type": "video/mp4", "url": "https://cdn.test/H264-854x480.mp4#cell=1"}],
        "720": [{"type": "video/mp4", "url": "https://cdn.test/H264-1280x720-60.mp4"}]
      }
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            (
                "https://www.dailymotion.com/video/x5kesuj_office-christmas-party",
                "x5kesuj",
            ),
            ("https://dai.ly/x5kesuj", "x5kesuj"),
            (
                "https://geo.dailymotion.com/player.html?video=x89eyek&mute=true",
                "x89eyek",
            ),
            ("https://www.dailymotion.com/embed/video/x5kesuj", "x5kesuj"),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(video_id("https://example.com/video/x5kesuj"), None);
    }

    #[test]
    fn metadata_parses_formats() {
        let metadata: Value = serde_json::from_str(METADATA).unwrap();
        let info = parse_metadata(
            &metadata,
            "x5kesuj",
            "https://www.dailymotion.com/video/x5kesuj",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture Dailymotion title");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Owner"));
        assert_eq!(info.duration, Some(187.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://s1.dmcdn.test/720.jpg")
        );
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].height, Some(480));
        assert_eq!(info.formats[0].url, "https://cdn.test/H264-854x480.mp4");
        assert_eq!(info.formats[1].fps, Some(60.0));
        assert_eq!(info.formats[1].width, Some(1280));
    }

    #[test]
    fn hls_only_is_an_explicit_error() {
        let metadata: Value = serde_json::from_str(
            r#"{"title":"x","qualities":{"auto":[{"type":"application/x-mpegURL","url":"https://x.test/a.m3u8"}]}}"#,
        )
        .unwrap();
        let err = parse_metadata(&metadata, "x", "https://dai.ly/x").unwrap_err();
        assert!(err.to_string().contains("progressive"));
    }
}
