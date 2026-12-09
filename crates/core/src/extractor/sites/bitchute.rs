//! BitChute.
//!
//! Ported from `yt_dlp/extractor/bitchute.py` (`BitChuteIE._real_extract`):
//! two JSON POSTs to `https://api.bitchute.com/api/beta/{endpoint}`:
//! `video/media` returns `media_url` and `video` returns the metadata. Both are
//! unauthenticated. Upstream additionally probes several `seed*` mirrors when
//! the primary media host rejects a HEAD request; that probing is not ported.
//! An HLS media URL is exposed as a single manifest format, not enumerated.

use serde_json::{json, Value};

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{html_unescape, parse_duration, post_json, text_at};

pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !super::host_ends_with(&parsed, "bitchute.com") {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let first = segments.first()?.as_str();
    if !matches!(first, "video" | "embed" | "torrent") {
        return None;
    }
    let id = segments.get(1)?;
    if id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        Some(id.clone())
    } else {
        None
    }
}

pub struct BitChuteExtractor;

impl Extractor for BitChuteExtractor {
    fn key(&self) -> &'static str {
        "bitchute"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a BitChute video URL: {url}")))?;
        let body = json!({ "video_id": id }).to_string();
        let media = post_json(
            ctx,
            "https://api.bitchute.com/api/beta/video/media",
            &body,
            "BitChute media API",
        )?;
        let media_url = text_at(&media, &["media_url"]).ok_or_else(|| {
            Error::NoMedia(format!(
                "BitChute video {id} has no media URL (it may be unavailable or blocked in this region)"
            ))
        })?;
        let video = post_json(
            ctx,
            "https://api.bitchute.com/api/beta/video",
            &body,
            "BitChute video API",
        )
        .ok();
        parse_media(&id, &media_url, video.as_ref(), url)
    }
}

/// Map the media URL plus optional metadata onto `Info`.
pub fn parse_media(
    id: &str,
    media_url: &str,
    video: Option<&Value>,
    webpage_url: &str,
) -> Result<Info, Error> {
    let mut formats = Vec::new();
    if media_url.contains(".m3u8") {
        formats.push(Format {
            format_id: "hls".into(),
            url: media_url.to_string(),
            ext: "mp4".into(),
            protocol: "m3u8_native".into(),
            vcodec: None,
            acodec: None,
            ..Default::default()
        });
    } else {
        let ext = guess_ext(media_url);
        formats.push(Format {
            format_id: "source".into(),
            url: media_url.to_string(),
            ext: ext.clone(),
            protocol: "https".into(),
            vcodec: None,
            acodec: None,
            ..Default::default()
        });
    }

    let mut info = Info::new("bitchute", webpage_url);
    info.id = id.to_string();
    info.title = video
        .and_then(|video| text_at(video, &["video_name"]))
        .map(|title| html_unescape(&title))
        .unwrap_or_else(|| format!("BitChute video {id}"));
    if let Some(video) = video {
        info.description = text_at(video, &["description"]);
        info.thumbnail = text_at(video, &["thumbnail_url"]);
        info.uploader = text_at(video, &["channel", "channel_name"])
            .or_else(|| text_at(video, &["profile_name"]));
        info.duration = text_at(video, &["duration"])
            .and_then(|duration| parse_duration(&duration))
            .or_else(|| super::f64_at(video, &["duration"]));
    }
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = r#"{
      "video_name": "Fixture BitChute video",
      "description": "Fixture description",
      "thumbnail_url": "https://static.bitchute.test/thumb.jpg",
      "duration": "PT16S",
      "profile_id": "I5NgtHZn9vPj",
      "channel": {"channel_name": "Fixture Channel", "channel_id": "1VBwRfyNcKdX"},
      "state_id": "published"
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            ("https://www.bitchute.com/video/UGlrF9o9b-Q/", "UGlrF9o9b-Q"),
            ("https://old.bitchute.com/video/UGlrF9o9b-Q/", "UGlrF9o9b-Q"),
            ("https://www.bitchute.com/embed/lbb5G1hjPhw/", "lbb5G1hjPhw"),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(video_id("https://www.bitchute.com/channel/bitchute/"), None);
    }

    #[test]
    fn media_and_metadata_parse() {
        let video: Value = serde_json::from_str(VIDEO).unwrap();
        let info = parse_media(
            "UGlrF9o9b-Q",
            "https://seed122.bitchute.test/UGlrF9o9b-Q.mp4",
            Some(&video),
            "https://www.bitchute.com/video/UGlrF9o9b-Q/",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture BitChute video");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Channel"));
        assert_eq!(info.duration, Some(16.0));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[0].protocol, "https");
    }

    #[test]
    fn hls_is_exposed_as_manifest() {
        let info = parse_media(
            "x",
            "https://x.test/master.m3u8",
            None,
            "https://bitchute.com/video/x",
        )
        .expect("info");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.title, "BitChute video x");
    }
}
