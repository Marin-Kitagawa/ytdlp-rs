//! Vidyard.
//!
//! Ported from `yt_dlp/extractor/vidyard.py` (`VidyardIE._real_extract`,
//! `VidyardBaseIE._fetch_video_json`, `_process_video_json`):
//! `GET https://play.vidyard.com/player/{id}.json` -> `payload.chapters[]`.
//! Extra title/duration data comes from `https://play.vidyard.com/video/{uuid}`
//! when it answers; it is optional. A multi-chapter player keeps the first
//! chapter because `Info` describes one video.

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_ends_with, html_unescape, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{absolute_or_raw, parse_resolution, url_ext};

/// Player UUID from the URL families upstream accepts.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !host_ends_with(&parsed, "vidyard.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = if host == "play.vidyard.com" {
        match segments.as_slice() {
            [first, id, ..] if first == "player" => id.clone(),
            [first, ..] => first.clone(),
            _ => return None,
        }
    } else if host == "embed.vidyard.com" || host == "share.vidyard.com" {
        match segments.as_slice() {
            [first, id, ..] if first == "share" || first == "watch" => id.clone(),
            _ => return None,
        }
    } else {
        // Tenant hosts such as `name.hubs.vidyard.com/watch/{id}`.
        match segments.as_slice() {
            [first, id, ..] if first == "watch" => id.clone(),
            _ => return None,
        }
    };
    let id = id.split('.').next()?;
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    valid.then(|| id.to_string())
}

pub struct VidyardExtractor;

impl Extractor for VidyardExtractor {
    fn key(&self) -> &'static str {
        "vidyard"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Vidyard video URL: {url}")))?;
        let player = super::fetch_json(
            ctx,
            &format!("https://play.vidyard.com/player/{id}.json"),
            &[("Referer", "https://play.vidyard.com/")],
            "Vidyard player JSON",
        )?;
        let payload = player
            .get("payload")
            .ok_or_else(|| Error::NoMedia(format!("Vidyard has no `payload` for {id}")))?;

        // `_get_additional_metadata`: best-effort, keyed by facadeUuid.
        let facade = at(payload, &["chapters"])
            .and_then(Value::as_array)
            .and_then(|chapters| chapters.first())
            .and_then(|chapter| text_at(chapter, &["facadeUuid"]));
        let extra = facade.as_deref().and_then(|uuid| {
            super::fetch_json_opt(
                ctx,
                &format!("https://play.vidyard.com/video/{uuid}"),
                &[("Referer", "https://play.vidyard.com/")],
                "Vidyard additional metadata",
            )
        });

        parse_payload(payload, &id, url, extra.as_ref())
    }
}

fn at<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = root;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

/// Map a Vidyard `payload` onto `Info`.
pub fn parse_payload(
    payload: &Value,
    fallback_id: &str,
    webpage_url: &str,
    extra: Option<&Value>,
) -> Result<Info, Error> {
    let chapters = payload
        .get("chapters")
        .and_then(Value::as_array)
        .filter(|chapters| !chapters.is_empty())
        .ok_or_else(|| Error::NoMedia(format!("Vidyard video {fallback_id} has no chapters")))?;
    let chapter = &chapters[0];

    let mut formats = Vec::new();
    if let Some(sources) = chapter.get("sources").and_then(Value::as_object) {
        // HLS: prefer the `auto` master playlist; otherwise list the variants.
        let hls = sources.get("hls").and_then(Value::as_array);
        let auto_master = hls.and_then(|items| {
            items
                .iter()
                .find(|item| text_at(item, &["profile"]).as_deref() == Some("auto"))
        });
        let hls_items: Vec<&Value> = match (auto_master, hls) {
            (Some(master), _) => vec![master],
            (None, Some(items)) => items.iter().collect(),
            (None, None) => Vec::new(),
        };
        for item in hls_items {
            let Some(url) = text_at(item, &["url"]) else {
                continue;
            };
            let profile = text_at(item, &["profile"]).unwrap_or_else(|| "auto".into());
            let (width, height) = parse_resolution(&profile);
            formats.push(Format {
                format_id: format!("hls-{profile}"),
                url: absolute_or_raw("https://play.vidyard.com/", &url),
                ext: "mp4".into(),
                protocol: "m3u8_native".into(),
                width,
                height,
                ..Default::default()
            });
        }

        for (kind, items) in sources {
            if kind == "hls" {
                continue;
            }
            let Some(items) = items.as_array() else {
                continue;
            };
            for item in items {
                let Some(url) = text_at(item, &["url"]) else {
                    continue;
                };
                let profile = text_at(item, &["profile"]).unwrap_or_else(|| "default".into());
                let (width, height) = parse_resolution(&profile);
                let ext = mime_ext(text_at(item, &["mimeType"]).as_deref())
                    .or_else(|| url_ext(&url))
                    .unwrap_or_else(|| "mp4".into());
                formats.push(Format {
                    format_id: format!("http-{kind}-{profile}"),
                    url: absolute_or_raw("https://play.vidyard.com/", &url),
                    ext,
                    protocol: "https".into(),
                    width,
                    height,
                    ..Default::default()
                });
            }
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Vidyard video {fallback_id} exposes no sources"
        )));
    }

    let id = text_at(chapter, &["facadeUuid"]).unwrap_or_else(|| fallback_id.to_string());
    let mut info = Info::new("vidyard", webpage_url);
    info.id = id.clone();
    info.title = text_at(chapter, &["name"])
        .or_else(|| extra.and_then(|value| text_at(value, &["name"])))
        .unwrap_or_else(|| format!("Vidyard video {fallback_id}"));
    info.description = text_at(chapter, &["description"]).map(|text| html_unescape(&text));
    info.duration = f64_at(chapter, &["milliseconds"])
        .map(|millis| millis / 1000.0)
        .or_else(|| f64_at(chapter, &["seconds"]))
        .or_else(|| extra.and_then(|value| f64_at(value, &["seconds"])));
    info.thumbnail = text_at(chapter, &["thumbnailUrls", "normal"])
        .or_else(|| text_at(chapter, &["thumbnailUrls", "small"]))
        .or_else(|| extra.and_then(|value| text_at(value, &["thumbnailUrl"])));
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

fn mime_ext(mime: Option<&str>) -> Option<String> {
    let mime = mime?.to_ascii_lowercase();
    let subtype = mime
        .split(';')
        .next()?
        .split('/')
        .nth(1)?
        .trim()
        .to_string();
    let ext = match subtype.as_str() {
        "mp4" => "mp4",
        "webm" => "webm",
        "quicktime" => "mov",
        "x-matroska" => "mkv",
        "mp2t" => "ts",
        other => other,
    };
    Some(ext.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: &str = r#"{
      "payload": {
        "playerUuid": "player-uuid",
        "chapters": [{
          "facadeUuid": "oTDMPlUv--51Th455G5u7Q",
          "name": "Homepage Video",
          "description": "Look &amp; see the description.",
          "milliseconds": 99000,
          "thumbnailUrls": {
            "small": "https://cdn.vidyard.test/small.jpg",
            "normal": "https://cdn.vidyard.test/normal.jpg"
          },
          "sources": {
            "hls": [
              {"profile": "auto", "url": "https://cdn.vidyard.test/master.m3u8"},
              {"profile": "720p", "url": "https://cdn.vidyard.test/720.m3u8"}
            ],
            "mp4": [
              {"profile": "720p", "url": "https://cdn.vidyard.test/720.mp4", "mimeType": "video/mp4"},
              {"profile": "480p", "url": "https://cdn.vidyard.test/480.mp4", "mimeType": "video/mp4"}
            ]
          }
        }]
      }
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            (
                "https://vyexample03.hubs.vidyard.com/watch/oTDMPlUv--51Th455G5u7Q",
                "oTDMPlUv--51Th455G5u7Q",
            ),
            (
                "https://share.vidyard.com/watch/oTDMPlUv--51Th455G5u7Q?",
                "oTDMPlUv--51Th455G5u7Q",
            ),
            (
                "https://embed.vidyard.com/share/oTDMPlUv--51Th455G5u7Q",
                "oTDMPlUv--51Th455G5u7Q",
            ),
            (
                "https://play.vidyard.com/oTDMPlUv--51Th455G5u7Q",
                "oTDMPlUv--51Th455G5u7Q",
            ),
            (
                "https://play.vidyard.com/player/oTDMPlUv--51Th455G5u7Q.json?disable_analytics=0",
                "oTDMPlUv--51Th455G5u7Q",
            ),
            (
                "https://play.vidyard.com/qhMAu5A76GZVrFzOPgSf9A/type/standalone",
                "qhMAu5A76GZVrFzOPgSf9A",
            ),
            (
                "https://play.vidyard.com/iDqTwWGrd36vaLuaCY3nTs.html",
                "iDqTwWGrd36vaLuaCY3nTs",
            ),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(video_id("https://example.com/watch/oTDMPlUv"), None);
        assert_eq!(video_id("https://play.vidyard.com/"), None);
    }

    #[test]
    fn payload_parses_sources() {
        let player: Value = serde_json::from_str(PLAYER).unwrap();
        let payload = player.get("payload").unwrap();
        let info = parse_payload(
            payload,
            "oTDMPlUv--51Th455G5u7Q",
            "https://play.vidyard.com/oTDMPlUv--51Th455G5u7Q",
            None,
        )
        .expect("info");
        assert_eq!(info.id, "oTDMPlUv--51Th455G5u7Q");
        assert_eq!(info.title, "Homepage Video");
        assert_eq!(
            info.description.as_deref(),
            Some("Look & see the description.")
        );
        assert_eq!(info.duration, Some(99.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn.vidyard.test/normal.jpg")
        );
        // Only the `auto` HLS master, plus both progressive renditions.
        assert_eq!(info.formats.len(), 3);
        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .unwrap();
        assert_eq!(hls.format_id, "hls-auto");
        assert_eq!(hls.ext, "mp4");
        let mp4 = info
            .formats
            .iter()
            .find(|format| format.format_id == "http-mp4-720p")
            .unwrap();
        assert_eq!(mp4.height, Some(720));
        assert_eq!(mp4.ext, "mp4");
    }
}
