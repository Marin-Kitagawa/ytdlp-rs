//! JW Platform (JW Player media API).
//!
//! Ported from `yt_dlp/extractor/jwplatform.py` (`JWPlatformIE._real_extract`)
//! and the shared `InfoExtractor._parse_jwplayer_data` /
//! `_parse_jwplayer_formats` helpers in `yt_dlp/extractor/common.py`:
//! `GET https://cdn.jwplayer.com/v2/media/{id}`. The response is either one
//! playlist item or a `playlist` array; this port keeps the first item.

use std::collections::HashSet;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::direct::{guess_ext, is_audio_ext};
use crate::extractor::sites::{f64_at, path_segments, text_at, u32_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{absolute_or_raw, parse_resolution, url_ext};

static VIDEO_ID_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[a-zA-Z0-9]{8}$").expect("jw id regex"));

/// Eight-character media id from the URL families upstream accepts.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "content.jwplatform.com" && host != "cdn.jwplayer.com" {
        return None;
    }
    let segments = path_segments(&parsed);
    let candidate = match segments.as_slice() {
        [first, id, ..]
            if ["players", "feeds", "thumbs", "previews", "manifests", "jw6"]
                .contains(&first.as_str()) =>
        {
            id
        }
        [first, second, id, ..] if first == "v2" && second == "media" => id,
        _ => return None,
    };
    // `players/{id}-{playerKey}.js` and `v2/media/{id}.json` are both valid.
    let id = candidate.split(['-', '.']).next()?;
    VIDEO_ID_RE.is_match(id).then(|| id.to_string())
}

pub struct JwPlatformExtractor;

impl Extractor for JwPlatformExtractor {
    fn key(&self) -> &'static str {
        "jwplatform"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a JW Platform URL: {url}")))?;
        let media = super::fetch_json(
            ctx,
            &format!("https://cdn.jwplayer.com/v2/media/{id}"),
            &[("Accept", "application/json")],
            "JW Platform media API",
        )?;
        parse_media(&media, &id, url)
    }
}

/// Map a `/v2/media` document onto `Info`.
pub fn parse_media(media: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let item = media
        .get("playlist")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .unwrap_or(media);

    let sources: Vec<&Value> = match item.get("sources").and_then(Value::as_array) {
        Some(sources) => sources.iter().collect(),
        // Flattened single-source documents put `file` at the item level.
        None if item.get("file").is_some() => vec![item],
        None => Vec::new(),
    };

    let mut formats = Vec::new();
    let mut seen = HashSet::new();
    for source in sources {
        let Some(url) = text_at(source, &["file"]) else {
            continue;
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        let source_type = text_at(source, &["type"])
            .unwrap_or_default()
            .to_ascii_lowercase();
        let declared_ext = url_ext(&url);
        let label = text_at(source, &["label"]);
        let (label_width, label_height) = label
            .as_deref()
            .map(parse_resolution)
            .unwrap_or((None, None));

        let is_hls = source_type == "hls"
            || declared_ext.as_deref() == Some("m3u8")
            || url.contains("format=m3u8-aapl");
        let is_dash = source_type == "dash"
            || declared_ext.as_deref() == Some("mpd")
            || url.contains("format=mpd-time-csf");
        let is_audio = source_type.starts_with("audio")
            || declared_ext.as_deref().map(is_audio_ext).unwrap_or(false);

        let mut format = Format {
            format_id: label.clone().unwrap_or_else(|| formats.len().to_string()),
            url: url.clone(),
            ext: "mp4".into(),
            protocol: "https".into(),
            width: u32_at(source, &["width"]).or(label_width),
            height: u32_at(source, &["height"]).or(label_height),
            tbr: f64_at(source, &["bitrate"]).map(|bitrate| bitrate / 1000.0),
            filesize: u64_at(source, &["filesize"]),
            ..Default::default()
        };

        if is_hls {
            format.protocol = "m3u8_native".into();
            format.ext = "mp4".into();
        } else if is_dash {
            format.protocol = "http_dash_segments".into();
            format.ext = "mp4".into();
        } else if is_audio {
            format.ext = declared_ext.unwrap_or_else(|| "mp4".into());
            format.vcodec = Some("none".into());
            format.height = None;
            format.width = None;
        } else {
            format.ext = declared_ext.unwrap_or_else(|| guess_ext(&url));
        }
        if label.is_none() {
            format.format_id = if is_hls {
                "hls".into()
            } else if is_dash {
                "dash".into()
            } else if is_audio {
                "audio".into()
            } else {
                formats.len().to_string()
            };
        }

        formats.push(format);
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "JW Platform media {fallback_id} exposes no sources"
        )));
    }

    let id = text_at(item, &["mediaid"]).unwrap_or_else(|| fallback_id.to_string());
    let mut info = Info::new("jwplatform", webpage_url);
    info.id = id.clone();
    info.title = text_at(item, &["title"])
        .or_else(|| text_at(media, &["title"]))
        .unwrap_or_else(|| format!("JW Platform media {id}"));
    info.description = text_at(item, &["description"]);
    info.duration = f64_at(media, &["duration"]).or_else(|| f64_at(item, &["duration"]));
    info.thumbnail =
        text_at(item, &["image"]).map(|url| absolute_or_raw("https://cdn.jwplayer.com/", &url));
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEDIA: &str = r#"{
      "playlist": [{
        "mediaid": "nPripu9l",
        "title": "Big Buck Bunny Trailer",
        "description": "Fixture description",
        "image": "https://cdn.jwplayer.test/thumb.jpg",
        "duration": 32,
        "sources": [
          {"file": "https://cdn.jwplayer.test/master.m3u8", "type": "hls", "label": "auto"},
          {"file": "https://cdn.jwplayer.test/720.mp4", "type": "video/mp4", "label": "720p", "width": 1280, "height": 720, "bitrate": 2500000, "filesize": 1234567},
          {"file": "https://cdn.jwplayer.test/audio.m4a", "type": "audio/mp4", "label": "audio"}
        ]
      }]
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            (
                "http://content.jwplatform.com/players/nPripu9l-ALJ3XQCI.js",
                "nPripu9l",
            ),
            (
                "https://cdn.jwplayer.com/players/nPripu9l-ALJ3XQCI.js",
                "nPripu9l",
            ),
            ("https://cdn.jwplayer.com/v2/media/nPripu9l", "nPripu9l"),
            (
                "https://content.jwplatform.com/feeds/nPripu9l.json",
                "nPripu9l",
            ),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(video_id("https://cdn.jwplayer.com/v2/media/short"), None);
        assert_eq!(video_id("https://example.com/v2/media/nPripu9l"), None);
    }

    #[test]
    fn media_parses_sources() {
        let media: Value = serde_json::from_str(MEDIA).unwrap();
        let info = parse_media(
            &media,
            "nPripu9l",
            "https://cdn.jwplayer.com/v2/media/nPripu9l",
        )
        .expect("info");
        assert_eq!(info.title, "Big Buck Bunny Trailer");
        assert_eq!(info.duration, Some(32.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn.jwplayer.test/thumb.jpg")
        );
        assert_eq!(info.formats.len(), 3);
        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .unwrap();
        assert_eq!(hls.ext, "mp4");
        let mp4 = info
            .formats
            .iter()
            .find(|format| format.format_id == "720p")
            .unwrap();
        assert_eq!(mp4.height, Some(720));
        assert_eq!(mp4.tbr, Some(2500.0));
        assert_eq!(mp4.filesize, Some(1_234_567));
        let audio = info
            .formats
            .iter()
            .find(|format| format.vcodec.as_deref() == Some("none"))
            .unwrap();
        assert_eq!(audio.ext, "m4a");
    }
}
