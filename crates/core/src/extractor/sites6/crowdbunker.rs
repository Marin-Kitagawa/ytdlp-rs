//! CrowdBunker.
//!
//! Ported from `yt_dlp/extractor/crowdbunker.py`
//! (`CrowdBunkerIE._real_extract`): `GET
//! https://api.crowdbunker.com/post/{id}/details` returns the post, whose
//! `video` object exposes `hlsManifest.url` and `dashManifest.url` plus
//! thumbnails, title, description, duration and counters.
//!
//! Upstream uses `api.divulg.org`; the site itself now reads the same payload
//! from `api.crowdbunker.com` (it sends an `Accept-Language` header, and the old
//! host answers 403 without the site's locale headers). Channel playlists
//! (`/@name`) are out of scope; only single posts are handled.
//!
//! Upstream expands both manifests into renditions. This port emits each
//! manifest as one format; the engine's manifest reader expands them at
//! download time.

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{fetch_json, BROWSER_UA};

/// Post ID from `https://crowdbunker.com/v/{id}`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "crowdbunker.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [first, id, ..] if first == "v" => {
            let usable = !id.is_empty()
                && !id.contains(|ch: char| matches!(ch, '/' | '?' | '#' | '&' | '$'))
                && id
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'));
            usable.then(|| id.clone())
        }
        _ => None,
    }
}

pub struct CrowdBunkerExtractor;

impl Extractor for CrowdBunkerExtractor {
    fn key(&self) -> &'static str {
        "crowdbunker"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a CrowdBunker post URL: {url}")))?;
        let api = format!("https://api.crowdbunker.com/post/{id}/details");
        let data = fetch_json(
            ctx,
            &api,
            &[
                ("Accept", "application/json"),
                ("Accept-Language", "en"),
                ("x-locale", "en"),
                ("x-error-contract", "v2"),
                ("User-Agent", BROWSER_UA),
            ],
            "CrowdBunker post details",
        )?;
        parse_post(&data, &id, url)
    }
}

/// Map a `/post/{id}/details` payload onto `Info`.
pub fn parse_post(data: &Value, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let video = data
        .get("video")
        .filter(|value| value.is_object())
        .ok_or_else(|| Error::NoMedia(format!("CrowdBunker post {id} has no video")))?;

    let mut formats = Vec::new();
    for (key, format_id, protocol) in [
        ("hlsManifest", "hls", "m3u8_native"),
        ("dashManifest", "dash", "http_dash_segments"),
    ] {
        let Some(url) = text_at(video, &[key, "url"]) else {
            continue;
        };
        if url.trim().is_empty() {
            continue;
        }
        formats.push(Format {
            format_id: format_id.into(),
            url,
            ext: "mp4".into(),
            protocol: protocol.into(),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "CrowdBunker post {id} exposes no playable manifest"
        )));
    }

    let mut info = Info::new("crowdbunker", webpage_url);
    info.id = id.to_string();
    info.title = text_at(video, &["title"]).unwrap_or_else(|| format!("CrowdBunker video {id}"));
    info.description = text_at(video, &["description"]);
    info.uploader = text_at(data, &["channel", "name"]);
    info.duration = f64_at(video, &["duration"]);
    info.thumbnail = best_thumbnail(video);
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

fn best_thumbnail(video: &Value) -> Option<String> {
    let thumbnails = video.get("thumbnails")?.as_array()?;
    thumbnails
        .iter()
        .filter_map(|thumb| {
            let url = text_at(thumb, &["url"])?;
            let width = f64_at(thumb, &["width"]).unwrap_or(0.0);
            let height = f64_at(thumb, &["height"]).unwrap_or(0.0);
            Some((width * height, url))
        })
        .max_by(|left, right| {
            left.0
                .partial_cmp(&right.0)
                .unwrap_or(std::cmp::Ordering::Equal)
        })
        .map(|(_, url)| url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAILS: &str = r#"{
      "uid": "0z4Kms8pi8I",
      "likesCount": 23,
      "channel": {"name": "Jérémie Mercier", "id": "UCeN_qQV829NYf0pvPJhW5dQ"},
      "video": {
        "title": "117) Pass vax et solutions",
        "description": "Fixture description",
        "duration": 5386,
        "viewCount": 512,
        "hlsManifest": {"url": "https://manifest.video-cdn.divulg.org/fixture/3-Z711.m3u8"},
        "dashManifest": {"url": "https://manifest.video-cdn.divulg.org/fixture/3-Z711.mpd"},
        "thumbnails": [
          {"url": "https://img.crowdbunker.com/fixture/default.jpg", "width": "120", "height": "90"},
          {"url": "https://img.crowdbunker.com/fixture/maxres.jpg", "width": "1920", "height": "1080"}
        ]
      }
    }"#;

    #[test]
    fn url_matrix() {
        assert_eq!(
            video_id("https://crowdbunker.com/v/0z4Kms8pi8I").as_deref(),
            Some("0z4Kms8pi8I")
        );
        assert_eq!(
            video_id("https://www.crowdbunker.com/v/abc-def_1.2?x=1").as_deref(),
            Some("abc-def_1.2")
        );
        assert_eq!(video_id("https://crowdbunker.com/@Milan_UHRIN"), None);
        assert_eq!(video_id("https://crowdbunker.com/v/"), None);
        assert_eq!(video_id("https://example.com/v/0z4Kms8pi8I"), None);
    }

    #[test]
    fn parses_manifests_and_metadata() {
        let data: Value = serde_json::from_str(DETAILS).unwrap();
        let info = parse_post(
            &data,
            "0z4Kms8pi8I",
            "https://crowdbunker.com/v/0z4Kms8pi8I",
        )
        .expect("info");
        assert_eq!(info.id, "0z4Kms8pi8I");
        assert_eq!(info.title, "117) Pass vax et solutions");
        assert_eq!(info.uploader.as_deref(), Some("Jérémie Mercier"));
        assert_eq!(info.duration, Some(5386.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://img.crowdbunker.com/fixture/maxres.jpg")
        );
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[1].protocol, "http_dash_segments");
    }

    #[test]
    fn post_without_video_is_an_error() {
        let data: Value = serde_json::from_str(r#"{"uid":"x"}"#).unwrap();
        let err = parse_post(&data, "x", "https://crowdbunker.com/v/x").unwrap_err();
        assert!(err.to_string().contains("no video"));
    }
}
