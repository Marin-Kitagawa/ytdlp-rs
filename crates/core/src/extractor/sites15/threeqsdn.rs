//! 3Q SDN (playout.3qsdn.com).
//!
//! Ported from `yt_dlp/extractor/threeqsdn.py` (`ThreeQSDNIE._real_extract`).
//! The player configuration at `/config/{uuid}` is public JSON carrying DASH,
//! HLS and progressive MP4 renditions, plus title, poster, description and
//! duration. 401 means the stream is geo-restricted upstream.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::sites::{f64_at, host_is, path_segments, text_at, u32_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, manifest_format};

static UUID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$")
        .expect("3Q SDN uuid regex")
});

pub struct ThreeQSDNExtractor;

impl Extractor for ThreeQSDNExtractor {
    fn key(&self) -> &'static str {
        "3qsdn"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let video_id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a 3Q SDN URL: {url}")))?;
        let config_url = format!("https://playout.3qsdn.com/config/{video_id}");
        let config = get_json(ctx, &config_url, &[], "3Q SDN player configuration")?;
        parse_config(&config, &video_id, url)
    }
}

/// UUID from `https://playout.3qsdn.com/{uuid}` (query parameters optional).
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "playout.3qsdn.com") {
        return None;
    }
    let id = path_segments(&parsed).into_iter().next()?;
    UUID_RE.is_match(&id).then_some(id)
}

/// Map the player configuration onto `Info`.
pub fn parse_config(config: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let live = text_at(config, &["streamContent"]).as_deref() == Some("live");
    let aspect = f64_at(config, &["aspect"]).filter(|aspect| *aspect > 0.0);

    let mut formats = Vec::new();
    if let Some(sources) = config.get("sources").and_then(Value::as_object) {
        for (source_type, source) in sources {
            match (source_type.as_str(), source) {
                ("dash", Value::String(url)) if url.starts_with("http") => {
                    formats.push(manifest_format("mpd", url, "http_dash_segments", "mp4"));
                }
                ("hls", Value::String(url)) if url.starts_with("http") => {
                    let mut format = manifest_format("hls", url, "m3u8_native", "mp4");
                    format.format_note = live.then(|| "live".to_string());
                    formats.push(format);
                }
                ("progressive", Value::Array(items)) => {
                    for item in items {
                        let Some(src) =
                            text_at(item, &["src"]).filter(|src| src.starts_with("http"))
                        else {
                            continue;
                        };
                        let ext = guess_ext(&src);
                        let height = u32_at(item, &["height"]);
                        let format_id = match height {
                            Some(height) if height > 0 => format!("http-{ext}-{height}p"),
                            _ => format!("http-{ext}"),
                        };
                        formats.push(Format {
                            format_id,
                            url: src,
                            ext,
                            protocol: "https".into(),
                            vcodec: (height == Some(0)).then(|| "none".to_string()),
                            width: height
                                .filter(|height| *height > 0)
                                .zip(aspect)
                                .map(|(height, aspect)| (height as f64 * aspect).round() as u32),
                            height: height.filter(|height| *height > 0),
                            ..Default::default()
                        });
                    }
                }
                _ => {}
            }
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "3Q SDN video {video_id} has no playable sources"
        )));
    }

    let title = text_at(config, &["title"])
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| video_id.to_string());
    let thumbnail = text_at(config, &["poster"]).filter(|url| url.starts_with("http"));
    let description = text_at(config, &["description"]).filter(|text| !text.is_empty());
    let duration = f64_at(config, &["vlength"]).filter(|value| *value > 0.0);

    let mut info = Info::new("3qsdn", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"{
      "aspect": 2.34718826405868,
      "description": "Video Ads Demo",
      "poster": "https://sdn-global-prog-cache.3qsdn.com/3144/files/17/07/17/672975/poster.jpg",
      "sources": {
        "hls": "https://sdn-global-streaming-cache.3qsdn.com/stream/3144/files/17/07/672975/manifest.m3u8",
        "hlsHEVC": null,
        "dash": null,
        "progressive": [
          {"src": "https://sdn-global-prog-cache.3qsdn.com/stream/3144/6.mp4", "type": "video/mp4", "height": 144},
          {"src": "https://sdn-global-prog-cache.3qsdn.com/stream/3144/2.mp4", "type": "video/mp4", "height": 720},
          {"src": "https://sdn-global-prog-cache.3qsdn.com/stream/3144/audio.mp4", "type": "audio/mp4", "height": 0}
        ]
      },
      "streamContent": "demand",
      "title": "Video Ads",
      "vlength": 888.032
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://playout.3qsdn.com/7201c779-6b3c-11e7-a40e-002590c750be",
            "http://playout.3qsdn.com/9edf36e0-6bf2-11e2-a16a-9acf09e2db48",
            "http://playout.3qsdn.com/0280d6b9-1215-11e6-b427-0cc47a188158?protocol=http",
            "https://playout.3qsdn.com/d755d94b-4ab9-11e3-9162-0025907ad44f?js=true",
        ] {
            assert!(ThreeQSDNExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://playout.3qsdn.com/7201c779-6b3c-11e7-a40e-002590c750b",
            "https://playout.3qsdn.com/not-a-uuid",
            "https://example.com/7201c779-6b3c-11e7-a40e-002590c750be",
        ] {
            assert!(!ThreeQSDNExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_config_and_renditions() {
        let config: Value = serde_json::from_str(CONFIG).unwrap();
        let info = parse_config(
            &config,
            "7201c779-6b3c-11e7-a40e-002590c750be",
            "https://playout.3qsdn.com/7201c779-6b3c-11e7-a40e-002590c750be",
        )
        .expect("info");
        assert_eq!(info.id, "7201c779-6b3c-11e7-a40e-002590c750be");
        assert_eq!(info.title, "Video Ads");
        assert_eq!(info.description.as_deref(), Some("Video Ads Demo"));
        assert_eq!(info.duration, Some(888.032));
        assert_eq!(info.formats.len(), 4);

        let hls = &info.formats[0];
        assert_eq!(hls.format_id, "hls");
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        assert_eq!(hls.format_note, None);

        let first = info
            .formats
            .iter()
            .find(|format| format.format_id == "http-mp4-144p")
            .expect("144p");
        assert_eq!(first.width, Some((144.0 * 2.347_f64).round() as u32));
        assert_eq!(first.height, Some(144));

        let audio = info
            .formats
            .iter()
            .find(|format| format.format_id == "http-mp4")
            .expect("audio");
        assert_eq!(audio.vcodec.as_deref(), Some("none"));
        assert_eq!(audio.height, None);
    }

    #[test]
    fn live_stream_is_marked() {
        let mut config: Value = serde_json::from_str(CONFIG).unwrap();
        config["streamContent"] = Value::String("live".into());
        let info = parse_config(&config, "x", "https://playout.3qsdn.com/x").expect("info");
        let hls = info
            .formats
            .iter()
            .find(|format| format.format_id == "hls")
            .expect("hls");
        assert_eq!(hls.format_note.as_deref(), Some("live"));
    }

    #[test]
    fn empty_sources_are_reported() {
        let config: Value = serde_json::from_str(r#"{"title":"x","sources":{}}"#).unwrap();
        let err = parse_config(&config, "x", "https://playout.3qsdn.com/x").unwrap_err();
        assert!(err.to_string().contains("no playable sources"));
    }
}
