//! Wistia.
//!
//! Ported from `yt_dlp/extractor/wistia.py` (`WistiaIE._real_extract`,
//! `WistiaBaseIE._download_embed_config`, `_extract_media`):
//! `GET http://fast.wistia.net/embed/medias/{id}.json` with the embed page as
//! `Referer`. Assets with status other than 2 (still processing / failed),
//! previews and storyboards are skipped; stills become the thumbnail.

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_ends_with, path_segments, text_at, u32_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::url_ext;

/// Ten-character lowercase media id from a Wistia URL or `wistia:` pseudo URL.
pub fn config_id(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix("wistia:") {
        return valid_id(rest).then(|| rest.to_string());
    }
    let parsed = url::Url::parse(trimmed).ok()?;
    if !(host_ends_with(&parsed, "wistia.com") || host_ends_with(&parsed, "wistia.net")) {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = match segments.as_slice() {
        [first, second, id, ..]
            if first == "embed" && (second == "iframe" || second == "medias") =>
        {
            id
        }
        [first, id, ..] if first == "iframe" || first == "medias" => id,
        _ => return None,
    };
    // `medias/{id}.json` is accepted by upstream's `.json` test URL.
    let id = id.split('.').next()?;
    valid_id(id).then(|| id.to_string())
}

fn valid_id(id: &str) -> bool {
    id.len() == 10
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

pub struct WistiaExtractor;

impl Extractor for WistiaExtractor {
    fn key(&self) -> &'static str {
        "wistia"
    }

    fn suitable(&self, url: &str) -> bool {
        config_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = config_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Wistia media URL: {url}")))?;
        let base = format!("http://fast.wistia.net/embed/medias/{id}.json");
        // Some videos require the embedding page as Referer.
        let referer = if url.trim().starts_with("http") {
            url.trim().to_string()
        } else {
            base.clone()
        };
        let config = super::fetch_json(
            ctx,
            &base,
            &[
                ("Referer", referer.as_str()),
                ("Accept", "application/json"),
            ],
            "Wistia media JSON",
        )?;
        if let Some(error) = config.get("error") {
            return Err(Error::NoMedia(format!(
                "Wistia media {id} is unavailable: {error}"
            )));
        }
        if password_protected(&config) {
            return Err(Error::NoMedia(format!(
                "Wistia media {id} is password-protected; this engine has no password option"
            )));
        }
        let mut info = parse_media(&config, &id, url)?;
        // Upstream resolves `.bin` assets with a HEAD request. The container /
        // `ext` fields cover most of them, but the original file and still
        // images often have neither, so ask the CDN as a best effort.
        for format in &mut info.formats {
            if format.protocol != "m3u8_native" && format.url.ends_with(".bin") {
                if let Some(ext) = head_extension(ctx, &format.url, false) {
                    format.ext = ext;
                }
            }
        }
        if let Some(thumbnail) = info.thumbnail.clone() {
            if thumbnail.ends_with(".bin") {
                if let Some(ext) = head_extension(ctx, &thumbnail, true) {
                    info.thumbnail = Some(thumbnail.replace(".bin", &format!(".{ext}")));
                }
            }
        }
        Ok(info)
    }
}

/// HEAD a `.bin` URL and map its content type. `image_only` restricts the
/// mapping to still-image types (used for thumbnails).
fn head_extension(ctx: &Ctx, url: &str, image_only: bool) -> Option<String> {
    let content_type = crate::http::head(&ctx.agent, url).content_type?;
    let ext = ext_from_content_type(&content_type)?;
    let image = matches!(ext.as_str(), "jpg" | "png" | "webp" | "gif");
    (image || !image_only).then_some(ext)
}

/// Content type to container, mirroring `urlhandle_detect_ext` callers.
fn ext_from_content_type(content_type: &str) -> Option<String> {
    let content_type = content_type.split(';').next()?.trim().to_ascii_lowercase();
    let ext = match content_type.as_str() {
        "video/mp4" => "mp4",
        "video/quicktime" => "mp4",
        "video/webm" => "webm",
        "video/x-flv" => "flv",
        "video/x-matroska" => "mkv",
        "audio/mpeg" => "mp3",
        "audio/mp4" => "m4a",
        "application/x-mpegurl" | "application/vnd.apple.mpegurl" => "mp4",
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => return None,
    };
    Some(ext.to_string())
}

/// Upstream checks `embed_options.embedOptions.plugin.passwordProtectedVideo.on`
/// against the literal string `"true"`.
pub fn password_protected(config: &Value) -> bool {
    let Some(media) = config.get("media") else {
        return false;
    };
    let options = media
        .get("embed_options")
        .or_else(|| media.get("embedOptions"));
    let flag = options
        .and_then(|options| options.get("plugin"))
        .and_then(|plugin| plugin.get("passwordProtectedVideo"))
        .and_then(|protected| protected.get("on"));
    match flag {
        Some(Value::Bool(value)) => *value,
        Some(Value::String(value)) => value == "true",
        _ => false,
    }
}

/// Map a Wistia embed config (`{"media": {...}}`) onto `Info`.
pub fn parse_media(config: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let data = config
        .get("media")
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Wistia response has no `media` object (got {})",
                crate::extractor::sites::snippet(config)
            ))
        })?;

    let mut formats = Vec::new();
    let mut thumbnail = None;
    if let Some(assets) = data.get("assets").and_then(Value::as_array) {
        for asset in assets {
            let Some(url) = text_at(asset, &["url"]) else {
                continue;
            };
            let status = u64_at(asset, &["status"]);
            let asset_type = text_at(asset, &["type"]).unwrap_or_default();
            if status.is_some_and(|status| status != 2)
                || asset_type == "preview"
                || asset_type == "storyboard"
            {
                continue;
            }
            if asset_type == "still" || asset_type == "still_image" {
                if thumbnail.is_none() {
                    thumbnail = Some(url);
                }
                continue;
            }

            let display_name = text_at(asset, &["display_name"]);
            let audio_only = display_name.as_deref() == Some("Audio");
            let mut format_id = asset_type.clone();
            if let Some(display_name) = display_name.as_deref() {
                if let Some(stem) = asset_type.strip_suffix("_video") {
                    format_id = format!("{stem}-{display_name}");
                }
            }

            // Upstream resolves `.bin` with a HEAD request. The container field
            // carries the same information, so use it before falling back.
            let declared_ext = text_at(asset, &["ext"]);
            let container = text_at(asset, &["container"]);
            let mut ext = declared_ext.unwrap_or_else(|| match url_ext(&url).as_deref() {
                Some("bin") | None => container.clone().unwrap_or_else(|| "mp4".into()),
                Some(found) => found.to_string(),
            });
            let is_hls =
                container.as_deref() == Some("m3u8") || ext == "m3u8" || url.contains(".m3u8");
            if is_hls {
                ext = "mp4".into();
            } else if ext == "mov" {
                ext = "mp4".into();
            }

            let protocol = if is_hls {
                "m3u8_native"
            } else if url.starts_with("http://") {
                "http"
            } else {
                "https"
            };

            formats.push(Format {
                format_id,
                url,
                ext,
                protocol: protocol.into(),
                vcodec: if audio_only {
                    Some("none".into())
                } else {
                    text_at(asset, &["codec"])
                },
                acodec: None,
                width: if audio_only {
                    None
                } else {
                    u32_at(asset, &["width"])
                },
                height: if audio_only {
                    None
                } else {
                    u32_at(asset, &["height"])
                },
                tbr: f64_at(asset, &["bitrate"]),
                filesize: u64_at(asset, &["size"]),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Wistia media {fallback_id} exposes no playable assets"
        )));
    }

    let id = text_at(data, &["hashedId"]).unwrap_or_else(|| fallback_id.to_string());
    let mut info = Info::new("wistia", webpage_url);
    info.id = id.clone();
    info.title = text_at(data, &["name"]).unwrap_or_else(|| format!("Wistia media {fallback_id}"));
    info.description = text_at(data, &["seoDescription"]);
    info.duration = f64_at(data, &["duration"]);
    info.thumbnail = thumbnail;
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

    const CONFIG: &str = r#"{
      "media": {
        "hashedId": "a6ndpko1wg",
        "name": "Fixture Wistia title",
        "seoDescription": "Fixture description",
        "duration": 966.0,
        "assets": [
          {"url": "https://embed-ssl.wistia.test/still.jpg", "type": "still", "width": 1280, "height": 720},
          {"url": "https://embed-ssl.wistia.test/hls.m3u8", "type": "hls_video", "display_name": "Auto", "container": "m3u8", "status": 2},
          {"url": "https://embed-ssl.wistia.test/hd.bin", "type": "original", "ext": "mp4", "width": 1920, "height": 1080, "bitrate": 5000, "size": 12345678, "status": 2, "codec": "h264"},
          {"url": "https://embed-ssl.wistia.test/audio.bin", "type": "audio", "display_name": "Audio", "ext": "m4a", "status": 2},
          {"url": "https://embed-ssl.wistia.test/processing.mp4", "type": "original", "status": 1},
          {"url": "https://embed-ssl.wistia.test/storyboard.jpg", "type": "storyboard", "status": 2}
        ],
        "captions": [{"language": "en"}]
      }
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            (
                "https://fast.wistia.net/embed/iframe/sh7fpupwlt",
                "sh7fpupwlt",
            ),
            (
                "http://fast.wistia.com/embed/medias/sh7fpupwlt.json",
                "sh7fpupwlt",
            ),
            (
                "https://fast.wistia.net/embed/medias/sh7fpupwlt",
                "sh7fpupwlt",
            ),
            ("wistia:sh7fpupwlt", "sh7fpupwlt"),
        ] {
            assert_eq!(config_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(
            config_id("https://fast.wistia.net/embed/iframe/SH7FPUPWLT"),
            None
        );
        assert_eq!(
            config_id("https://example.com/embed/iframe/sh7fpupwlt"),
            None
        );
    }

    #[test]
    fn content_type_maps_to_container() {
        assert_eq!(
            ext_from_content_type("video/mp4; charset=binary").as_deref(),
            Some("mp4")
        );
        assert_eq!(
            ext_from_content_type("video/quicktime").as_deref(),
            Some("mp4")
        );
        assert_eq!(ext_from_content_type("video/webm").as_deref(), Some("webm"));
        assert_eq!(ext_from_content_type("text/html"), None);
    }

    #[test]
    fn password_flag_is_recognized() {
        let config = serde_json::json!({
            "media": {"embed_options": {"plugin": {"passwordProtectedVideo": {"on": "true"}}}}
        });
        assert!(password_protected(&config));
        let open = serde_json::json!({"media": {"embedOptions": {"plugin": {}}}});
        assert!(!password_protected(&open));
    }

    #[test]
    fn config_parses_assets() {
        let config: Value = serde_json::from_str(CONFIG).unwrap();
        let info = parse_media(
            &config,
            "a6ndpko1wg",
            "https://fast.wistia.net/embed/medias/a6ndpko1wg",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture Wistia title");
        assert_eq!(info.duration, Some(966.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://embed-ssl.wistia.test/still.jpg")
        );
        // still, storyboard and the processing asset are not formats.
        assert_eq!(info.formats.len(), 3);
        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .unwrap();
        assert_eq!(hls.ext, "mp4");
        assert_eq!(hls.format_id, "hls-Auto");
        let hd = info
            .formats
            .iter()
            .find(|format| format.format_id == "original")
            .unwrap();
        assert_eq!(hd.height, Some(1080));
        assert_eq!(hd.tbr, Some(5000.0));
        assert_eq!(hd.filesize, Some(12_345_678));
        let audio = info
            .formats
            .iter()
            .find(|format| format.format_id == "audio")
            .unwrap();
        assert!(audio.is_audio_only());
        assert_eq!(audio.ext, "m4a");
    }
}
