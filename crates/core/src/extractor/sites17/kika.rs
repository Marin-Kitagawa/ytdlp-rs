//! KiKA.de videos.
//!
//! Ported from `yt_dlp/extractor/kika.py` (`KikaIE._real_extract`). Two public
//! JSON documents drive the extraction:
//!
//! 1. `/_next-api/proxy/v1/videos/{id}` carries the metadata and an `assets`
//!    object whose `url` points at
//! 2. `/ackley/v1/videos/{id}/assets`, which lists progressive MP4 renditions
//!    plus an HLS master playlist.
//!
//! Subtitles are exposed by the assets document, but the engine's `Info` model
//! has no subtitle field, so they are not returned.
//!
//! Live probe: the endpoint answers for current videos; the ids in the
//! upstream tests (`logo-...-100`, `video92498`) have since been removed from
//! the catalogue and now answer `404`.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{absolute, f64_at, host_is, parse_duration, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, manifest_format, url_ext};

const API: &str = "https://www.kika.de/_next-api/proxy/v1/videos";
const PAGE: &str = "https://www.kika.de";

static VIDEO_ID_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^[a-z-]+\d+$").expect("KiKA video id regex"));

pub struct KikaExtractor;

impl Extractor for KikaExtractor {
    fn key(&self) -> &'static str {
        "kika"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a KiKA video URL: {url}")))?;
        let document = get_json(ctx, &format!("{API}/{id}"), &[], "KiKA video JSON")?;
        let assets_url = text_at(&document, &["assets", "url"])
            .and_then(|value| absolute(PAGE, &value))
            .ok_or_else(|| Error::NoMedia(format!("KiKA video {id} has no assets document")))?;
        let assets = get_json(ctx, &assets_url, &[], "KiKA video assets")?;
        parse_video(&document, &assets, &id, url)
    }
}

/// Id from `kika.de/.../videos/{id}`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "kika.de") {
        return None;
    }
    let segments = path_segments(&parsed);
    let last = segments.last()?;
    if segments.len() < 2 || segments.get(segments.len() - 2).map(String::as_str) != Some("videos")
    {
        return None;
    }
    VIDEO_ID_RE.is_match(last).then(|| last.clone())
}

/// Map the metadata and assets documents onto `Info`.
pub fn parse_video(
    document: &Value,
    assets: &Value,
    video_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let mut info = Info::new("kika", webpage_url);
    info.id = text_at(document, &["id"]).unwrap_or_else(|| video_id.to_string());
    info.title = text_at(document, &["title"]).unwrap_or_else(|| video_id.to_string());
    info.description = text_at(document, &["description"]).filter(|text| !text.is_empty());
    info.duration = f64_at(document, &["durationInSeconds"])
        .or_else(|| text_at(document, &["duration"]).and_then(|value| parse_duration(&value)));
    info.ext = Some("mp4".into());

    let mut formats = Vec::new();
    let mut seen = Vec::new();
    for media in assets
        .get("assets")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(url) = text_at(media, &["url"]).filter(|url| url.starts_with("http")) else {
            continue;
        };
        if seen.contains(&url) {
            continue;
        }
        seen.push(url.clone());

        if url_ext(&url).as_deref() == Some("m3u8") {
            formats.push(manifest_format("hls", url, "m3u8_native", "mp4"));
            continue;
        }

        let width = media
            .get("frameWidth")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0);
        let height = media
            .get("frameHeight")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0);
        let ext = url_ext(&url).unwrap_or_else(|| "mp4".into());
        let format_id = match height {
            Some(height) => format!("{ext}-{height}p"),
            None => ext.clone(),
        };
        formats.push(Format {
            format_id,
            url,
            ext,
            protocol: "https".into(),
            width,
            height,
            filesize: media
                .get("fileSize")
                .and_then(Value::as_u64)
                .filter(|value| *value > 0),
            abr: non_negative(media.get("bitrateAudio")),
            vbr: non_negative(media.get("bitrateVideo")),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "KiKA video {video_id} has no playable asset"
        )));
    }
    info.formats = formats;
    Ok(info)
}

/// Upstream treats `-1` as "unknown" for the bitrate fields.
fn non_negative(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|value| *value >= 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOCUMENT: &str = r#"{
      "docType": "video",
      "id": "beutolomaeus-und-die-vierte-elfe-112",
      "title": "Beutolomäus und die vierte Elfe",
      "description": "Niemand freut sich dieses Mal richtig auf Weihnachten.",
      "durationInSeconds": 3569,
      "duration": "00:59:29",
      "hasSubtitle": true,
      "assets": {
        "id": "beutolomaeus-und-die-vierte-elfe-112",
        "url": "https://www.kika.de/ackley/v1/videos/beutolomaeus-und-die-vierte-elfe-112/assets"
      }
    }"#;

    const ASSETS: &str = r#"{
      "assets": [
        {
          "profileName": "Video 2014 | MP4 Web L | 16:9 | 960x540",
          "fileSize": 626666820,
          "frameWidth": 960,
          "frameHeight": 540,
          "bitrateVideo": 1800000,
          "bitrateAudio": 192000,
          "type": "progressive",
          "url": "https://kika-progressive.ard-mcdn.de/kika_de-prod/online/mp4dyn/0/FCMS-0b412c8f_0b.mp4"
        },
        {
          "profileName": "Video 2018 | MP4 720p25 | Web XL | 16:9 | 1280x720",
          "fileSize": 0,
          "frameWidth": 1280,
          "frameHeight": 720,
          "bitrateVideo": -1,
          "bitrateAudio": -1,
          "type": "progressive",
          "url": "https://kika-progressive.ard-mcdn.de/kika_de-prod/online/mp4dyn/0/FCMS-0b412c8f_720.mp4"
        },
        {
          "profileName": "HLS",
          "type": "auto",
          "url": "https://kika-vod.ard-mcdn.de/hls-od/kika/online/mp4dyn/0/FCMS-0b412c8f_.m3u8"
        },
        {
          "profileName": "duplicate",
          "type": "auto",
          "url": "https://kika-vod.ard-mcdn.de/hls-od/kika/online/mp4dyn/0/FCMS-0b412c8f_.m3u8"
        }
      ]
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.kika.de/logo/videos/logo-vom-dienstag-achtundzwanzig-oktober-zweitausendfuenfundzwanzig-100",
            "https://kika.de/kaltstart/videos/video92498",
            "https://www.kika.de/filme/videos/beutolomaeus-und-die-vierte-elfe-112?x=1",
        ] {
            assert!(KikaExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.kika.de/videos",
            "https://www.kika.de/logo/videos/",
            "https://www.kika.de/logo/logo-die-welt-und-ich-562",
            "https://example.com/logo/videos/video92498",
        ] {
            assert!(!KikaExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_metadata_and_formats() {
        let document: Value = serde_json::from_str(DOCUMENT).unwrap();
        let assets: Value = serde_json::from_str(ASSETS).unwrap();
        let info = parse_video(
            &document,
            &assets,
            "beutolomaeus-und-die-vierte-elfe-112",
            "https://www.kika.de/filme/videos/beutolomaeus-und-die-vierte-elfe-112",
        )
        .expect("info");

        assert_eq!(info.id, "beutolomaeus-und-die-vierte-elfe-112");
        assert_eq!(info.title, "Beutolomäus und die vierte Elfe");
        assert_eq!(info.duration, Some(3569.0));
        assert_eq!(info.formats.len(), 3);

        assert_eq!(info.formats[0].format_id, "mp4-540p");
        assert_eq!(info.formats[0].height, Some(540));
        assert_eq!(info.formats[0].filesize, Some(626666820));
        assert_eq!(info.formats[0].abr, Some(192000.0));
        assert_eq!(info.formats[0].vbr, Some(1800000.0));

        // `fileSize: 0` and `bitrate*: -1` mean "unknown".
        assert_eq!(info.formats[1].filesize, None);
        assert_eq!(info.formats[1].abr, None);
        assert_eq!(info.formats[1].vbr, None);

        assert_eq!(info.formats[2].format_id, "hls");
        assert_eq!(info.formats[2].protocol, "m3u8_native");
        assert_eq!(info.formats[2].ext, "mp4");
    }

    #[test]
    fn missing_assets_is_an_error() {
        let document: Value = serde_json::from_str(DOCUMENT).unwrap();
        let assets: Value = serde_json::from_str(r#"{"assets": []}"#).unwrap();
        let err =
            parse_video(&document, &assets, "x", "https://www.kika.de/x/videos/x1").unwrap_err();
        assert!(err.to_string().contains("no playable asset"));
    }
}
