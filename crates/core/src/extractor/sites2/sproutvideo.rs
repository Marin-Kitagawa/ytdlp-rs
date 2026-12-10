//! SproutVideo.
//!
//! Ported from `yt_dlp/extractor/sproutvideo.py` (`SproutVideoIE._real_extract`):
//! the embed page carries a base64-encoded player-info blob in a JS assignment.
//! Its `hls` block is turned into the documented
//! `https://{base}.videos.sproutvideo.com/{s3_user_hash}/{s3_video_hash}/video/index.m3u8`
//! URL plus the CloudFront policy query; `downloads` holds progressive files.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{base64_decode, encode_query};

static PLAYER_INFO_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?s)(?:window\.|(?:var|const|let)\s+)(?:dat|(?:player|video)Info|)\s*=\s*["']([A-Za-z0-9+/=]+)["']"#,
    )
    .expect("sproutvideo player info regex")
});

/// Sixteen-hex video id (the first hash in `/embed/{user}/{video}`).
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "videos.sproutvideo.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = match segments.as_slice() {
        [first, id, _video, ..] if first == "embed" => id,
        _ => return None,
    };
    let valid = !id.is_empty() && id.chars().all(|c| c.is_ascii_hexdigit());
    valid.then(|| id.to_ascii_lowercase())
}

pub struct SproutVideoExtractor;

impl Extractor for SproutVideoExtractor {
    fn key(&self) -> &'static str {
        "sproutvideo"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a SproutVideo embed URL: {url}")))?;
        let webpage = super::request_text(ctx, url, &[], "SproutVideo embed page")?;
        let data = parse_player_info(&webpage).ok_or_else(|| {
            Error::NoMedia(format!(
                "SproutVideo embed page for {id} had no decodable player info"
            ))
        })?;
        parse_data(&data, &id, url)
    }
}

/// Decode the base64 player-info assignment in the embed HTML.
pub fn parse_player_info(html: &str) -> Option<Value> {
    let captures = PLAYER_INFO_RE.captures(html)?;
    let encoded = captures.get(1)?.as_str();
    let bytes = base64_decode(encoded)?;
    serde_json::from_slice(&bytes).ok()
}

/// Build the HLS query from `signatures.m` + `sessionID`, dropping the
/// `CloudFront-` prefix as upstream does.
fn manifest_query(data: &Value) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    if let Some(signatures) = data
        .get("signatures")
        .and_then(|value| value.get("m"))
        .and_then(Value::as_object)
    {
        for (key, value) in signatures {
            if let Some(value) = value.as_str() {
                pairs.push((
                    key.trim_start_matches("CloudFront-").to_string(),
                    value.to_string(),
                ));
            }
        }
        // Feature unification can swap serde_json's map implementation, so sort
        // the signed parameters instead of relying on iteration order.
        pairs.sort_by(|left, right| left.0.cmp(&right.0));
    }
    if let Some(session) = text_at(data, &["sessionID"]) {
        pairs.push(("sessionID".into(), session));
    }
    pairs
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => *value,
        Some(Value::Null) | None => false,
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::String(text)) => !text.is_empty() && text != "false",
        Some(Value::Number(number)) => number.as_f64().unwrap_or(0.0) != 0.0,
    }
}

/// Map decoded player info onto `Info`.
pub fn parse_data(data: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let uid = text_at(data, &["videoUid"]).unwrap_or_default();
    if uid != video_id {
        return Err(Error::NoMedia(format!(
            "SproutVideo sent the wrong video data ({uid}) for {video_id}"
        )));
    }

    let mut formats = Vec::new();
    let has_audio = data.get("has_audio").and_then(Value::as_bool);

    if truthy(data.get("hls")) {
        let base = text_at(data, &["base"]);
        let user = text_at(data, &["s3_user_hash"]);
        let video = text_at(data, &["s3_video_hash"]);
        if let (Some(base), Some(user), Some(video)) = (base, user, video) {
            let mut url =
                format!("https://{base}.videos.sproutvideo.com/{user}/{video}/video/index.m3u8");
            let query = manifest_query(data);
            if !query.is_empty() {
                url.push('?');
                url.push_str(&encode_query(&query));
            }
            formats.push(Format {
                format_id: "hls".into(),
                url,
                ext: "mp4".into(),
                protocol: "m3u8_native".into(),
                ..Default::default()
            });
        }
    }

    if let Some(downloads) = data.get("downloads").and_then(Value::as_object) {
        for (format_id, url) in downloads {
            let Some(url) = url.as_str() else {
                continue;
            };
            formats.push(Format {
                format_id: format_id.clone(),
                url: url.to_string(),
                ext: "mp4".into(),
                protocol: "https".into(),
                vcodec: (has_audio == Some(false)).then(|| "none".to_string()),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "SproutVideo {video_id} exposes neither HLS nor downloads"
        )));
    }

    let mut info = Info::new("sproutvideo", webpage_url);
    info.id = video_id.to_string();
    info.title = text_at(data, &["title"]).unwrap_or_else(|| format!("SproutVideo {video_id}"));
    info.duration = f64_at(data, &["duration"]);
    info.thumbnail = text_at(data, &["posterframe_url"]);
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

    const PAGE: &str = r#"<script>window.playerInfo = "eyJ2aWRlb1VpZCI6IjRjOWRkZGIwMTkxMGUzYzljNCIsInRpdGxlIjoiRml4dHVyZSBTcHJvdXRWaWRlbyB0aXRsZSIsImR1cmF0aW9uIjo1NzYsInBvc3RlcmZyYW1lX3VybCI6Imh0dHBzOi8vaW1hZ2VzLnNwcm91dHZpZGVvLnRlc3QvcG9zdGVyLmpwZyIsImhhc19hdWRpbyI6ZmFsc2UsImhscyI6dHJ1ZSwiYmFzZSI6ImNkbiIsInMzX3VzZXJfaGFzaCI6IjRjOWRkZGIwMTkxMGUzYzljNCIsInMzX3ZpZGVvX2hhc2giOiIwZmMyNDM4N2M0ZjI0ZWUzIiwic2lnbmF0dXJlcyI6eyJtIjp7IkNsb3VkRnJvbnQtUG9saWN5IjoicG9saWN5LXZhbHVlIiwiQ2xvdWRGcm9udC1TaWduYXR1cmUiOiJzaWctdmFsdWUiLCJDbG91ZEZyb250LUtleS1QYWlyLUlkIjoia2V5LXZhbHVlIn0sInQiOnt9LCJrIjp7fX0sInNlc3Npb25JRCI6InNlc3MtaWQiLCJkb3dubG9hZHMiOnsiaGQiOiJodHRwczovL3ZpZGVvcy5zcHJvdXR2aWRlby50ZXN0L2hkLm1wNCIsInNvdXJjZSI6Imh0dHBzOi8vdmlkZW9zLnNwcm91dHZpZGVvLnRlc3Qvc291cmNlLm1wNCJ9fQ==";</script>"#;

    #[test]
    fn urls() {
        assert_eq!(
            video_id("https://videos.sproutvideo.com/embed/4c9dddb01910e3c9c4/0fc24387c4f24ee3")
                .as_deref(),
            Some("4c9dddb01910e3c9c4")
        );
        assert_eq!(
            video_id(
                "http://videos.sproutvideo.com/embed/a79fdcb21f1be2c62e/93bf31e41e39ca27?type=hd"
            )
            .as_deref(),
            Some("a79fdcb21f1be2c62e")
        );
        assert_eq!(
            video_id("https://videos.sproutvideo.com/embed/zzzz/0f"),
            None
        );
        assert_eq!(
            video_id("https://example.com/embed/4c9dddb01910e3c9c4/0f"),
            None
        );
    }

    #[test]
    fn player_info_is_base64_decoded() {
        let data = parse_player_info(PAGE).expect("player info");
        assert_eq!(data["videoUid"], "4c9dddb01910e3c9c4");
        assert_eq!(data["duration"], 576);
    }

    #[test]
    fn data_parses_hls_and_downloads() {
        let data = parse_player_info(PAGE).expect("player info");
        let info = parse_data(
            &data,
            "4c9dddb01910e3c9c4",
            "https://videos.sproutvideo.com/embed/4c9dddb01910e3c9c4/0fc24387c4f24ee3",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture SproutVideo title");
        assert_eq!(info.duration, Some(576.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://images.sproutvideo.test/poster.jpg")
        );
        assert_eq!(info.formats.len(), 3);

        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .unwrap();
        assert_eq!(hls.ext, "mp4");
        assert_eq!(
            hls.url,
            "https://cdn.videos.sproutvideo.com/4c9dddb01910e3c9c4/0fc24387c4f24ee3/video/index.m3u8\
             ?Key-Pair-Id=key-value&Policy=policy-value&Signature=sig-value&sessionID=sess-id"
        );

        let hd = info
            .formats
            .iter()
            .find(|format| format.format_id == "hd")
            .unwrap();
        assert_eq!(hd.url, "https://videos.sproutvideo.test/hd.mp4");
        assert_eq!(hd.vcodec.as_deref(), Some("none"));
    }

    #[test]
    fn mismatched_uid_is_an_error() {
        let data = parse_player_info(PAGE).expect("player info");
        let err = parse_data(&data, "deadbeefdeadbeef", "https://x.test/").unwrap_err();
        assert!(err.to_string().contains("wrong video data"));
    }
}
