//! Brightcove (new player / Playback API).
//!
//! Ported from `yt_dlp/extractor/brightcove.py`
//! (`BrightcoveNewIE._real_extract`, `BrightcoveNewBaseIE._parse_brightcove_metadata`):
//! the player's `config.json` (or `index.min.js`) supplies the policy key, then
//! `GET https://edge.api.brightcove.com/playback/v1/accounts/{account}/videos/{id}`
//! is called with `Accept: application/json;pk={policy}`.
//!
//! Only `videoId` URLs are handled; `playlistId` needs playlist results that the
//! current `Info` model does not carry.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, strip_html, text_at, u32_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{absolute_or_raw, url_ext};

static POLICY_KEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"policyKey\s*:\s*["'](?P<key>[^"']+)["']"#).expect("brightcove policy key regex")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub account_id: String,
    pub player_id: String,
    pub embed: String,
    pub content_type: String,
    pub video_id: String,
}

/// Parse a `players.brightcove.net` player URL.
pub fn target(input: &str) -> Option<Target> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !crate::extractor::sites::host_is(&parsed, "players.brightcove.net") {
        return None;
    }
    let segments: Vec<String> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    let [account_id, player_embed, index, ..] = segments.as_slice() else {
        return None;
    };
    if index.as_str() != "index.html" || !account_id.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (player_id, embed) = player_embed.rsplit_once('_')?;
    if player_id.is_empty() || embed.is_empty() {
        return None;
    }

    let mut content_type = None;
    let mut video_id = None;
    for (key, value) in parsed.query_pairs() {
        match key.as_ref() {
            "videoId" => {
                content_type = Some("video");
                video_id = Some(value.to_string());
            }
            "playlistId" => {
                content_type = Some("playlist");
                video_id = Some(value.to_string());
            }
            _ => {}
        }
    }

    Some(Target {
        account_id: account_id.clone(),
        player_id: player_id.to_string(),
        embed: embed.to_string(),
        content_type: content_type?.to_string(),
        video_id: video_id?,
    })
}

pub struct BrightcoveExtractor;

impl Extractor for BrightcoveExtractor {
    fn key(&self) -> &'static str {
        "brightcove"
    }

    fn suitable(&self, url: &str) -> bool {
        target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let target = target(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Brightcove player URL: {url}")))?;
        if target.content_type != "video" {
            return Err(Error::NoMedia(format!(
                "Brightcove playlist {} is not supported by this extractor; use a `videoId` URL",
                target.video_id
            )));
        }

        let base = format!(
            "https://players.brightcove.net/{}/{}_{}/",
            target.account_id, target.player_id, target.embed
        );
        let mut policy_key = super::fetch_json_opt(
            ctx,
            &format!("{base}config.json"),
            &[],
            "Brightcove player config",
        )
        .and_then(|config| text_at(&config, &["video_cloud", "policy_key"]));

        if policy_key.is_none() {
            // Some players inline the policy key in the minified bundle.
            let script = super::request_text(
                ctx,
                &format!("{base}index.min.js"),
                &[],
                "Brightcove player script",
            )?;
            policy_key = policy_key_from_js(&script);
        }
        let policy_key = policy_key.ok_or_else(|| {
            Error::NoMedia(format!(
                "Brightcove player {}/{} did not expose a policy key",
                target.account_id, target.player_id
            ))
        })?;

        let accept = format!("application/json;pk={policy_key}");
        let api = format!(
            "https://edge.api.brightcove.com/playback/v1/accounts/{}/videos/{}",
            target.account_id, target.video_id
        );
        let data = super::fetch_json(
            ctx,
            &api,
            &[("Accept", accept.as_str())],
            "Brightcove Playback API",
        )?;
        parse_video(&data, &target.video_id, url)
    }
}

/// First `policyKey: "..."` assignment in a player bundle.
pub fn policy_key_from_js(script: &str) -> Option<String> {
    POLICY_KEY_RE
        .captures(script)
        .and_then(|captures| captures.name("key"))
        .map(|key| key.as_str().to_string())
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
        "x-mpegurl" | "vnd.apple.mpegurl" => "m3u8",
        "dash+xml" => "mpd",
        "mp2t" => "ts",
        other => other,
    };
    Some(ext.to_string())
}

/// Map a Playback API video object onto `Info`.
pub fn parse_video(data: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut formats = Vec::new();
    if let Some(sources) = data.get("sources").and_then(Value::as_array) {
        for source in sources {
            let Some(src) = text_at(source, &["src"]) else {
                // RTMP-only renditions carry `stream_name`/`app_name`; the
                // downloader has no RTMP support, so they are skipped.
                continue;
            };
            if src.starts_with("rtmp") {
                continue;
            }
            let mime = text_at(source, &["type"]);
            let container = text_at(source, &["container"]);
            let declared = mime_ext(mime.as_deref())
                .or_else(|| container.as_deref().map(|value| value.to_ascii_lowercase()));
            let is_hls = container.as_deref() == Some("M2TS")
                || mime
                    .as_deref()
                    .map(|mime| {
                        let mime = mime.to_ascii_lowercase();
                        mime.contains("mpegurl") || mime.contains("m3u8")
                    })
                    .unwrap_or(false)
                || declared.as_deref() == Some("m3u8");
            let is_dash = mime
                .as_deref()
                .map(|mime| mime.to_ascii_lowercase().contains("dash+xml"))
                .unwrap_or(false)
                || declared.as_deref() == Some("mpd");

            let width = u32_at(source, &["width"]);
            let height = u32_at(source, &["height"]);
            let tbr = f64_at(source, &["avg_bitrate"]).map(|bitrate| bitrate / 1000.0);

            let mut format_id = String::from("http");
            if let Some(tbr) = tbr {
                format_id.push_str(&format!("-{tbr:.0}k"));
            }
            if let Some(height) = height {
                format_id.push_str(&format!("-{height}p"));
            }

            let mut format = Format {
                format_id,
                url: src.clone(),
                ext: "mp4".into(),
                protocol: "https".into(),
                width,
                height,
                tbr,
                filesize: u64_at(source, &["size"]),
                ..Default::default()
            };
            if is_hls {
                format.protocol = "m3u8_native".into();
            } else if is_dash {
                format.protocol = "http_dash_segments".into();
            } else {
                format.ext =
                    declared.unwrap_or_else(|| url_ext(&src).unwrap_or_else(|| "mp4".into()));
                if width == Some(0) && height == Some(0) {
                    format.vcodec = Some("none".into());
                    format.width = None;
                    format.height = None;
                } else if let Some(codec) = text_at(source, &["codec"]) {
                    format.vcodec = Some(codec);
                }
            }
            formats.push(format);
        }
    }

    if formats.is_empty() {
        if let Some(errors) = data.get("errors").and_then(Value::as_array) {
            if let Some(error) = errors.first() {
                let message = text_at(error, &["message"])
                    .or_else(|| text_at(error, &["error_subcode"]))
                    .or_else(|| text_at(error, &["error_code"]))
                    .unwrap_or_else(|| "unknown error".into());
                return Err(Error::NoMedia(format!(
                    "Brightcove video {video_id} is unavailable: {message}"
                )));
            }
        }
        return Err(Error::NoMedia(format!(
            "Brightcove video {video_id} exposes no playable sources"
        )));
    }

    let duration_millis = f64_at(data, &["duration"]);
    let duration = duration_millis
        .map(|millis| millis / 1000.0)
        .filter(|seconds| *seconds > 0.0);

    let mut info = Info::new("brightcove", webpage_url);
    info.id = text_at(data, &["id"]).unwrap_or_else(|| video_id.to_string());
    info.title = text_at(data, &["name"])
        .map(|name| strip_html(&name))
        .unwrap_or_else(|| format!("Brightcove video {video_id}"));
    info.description = text_at(data, &["description"]).map(|text| strip_html(&text));
    info.duration = duration;
    info.thumbnail = text_at(data, &["poster"])
        .or_else(|| text_at(data, &["thumbnail"]))
        .map(|url| absolute_or_raw("https://players.brightcove.net/", &url));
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

    const VIDEO: &str = r#"{
      "id": "4463358922001",
      "name": "Meet the <b>man</b> behind Popcorn Time",
      "description": "<p>Fixture description.</p>",
      "duration": 165768,
      "poster": "https://cf.brightcove.test/poster.jpg",
      "account_id": "929656772001",
      "sources": [
        {"src": "https://cdn.brightcove.test/master.m3u8", "type": "application/x-mpegURL", "container": "M2TS"},
        {"src": "https://cdn.brightcove.test/1080.mp4", "type": "video/mp4", "width": 1920, "height": 1080, "avg_bitrate": 5000000, "size": 90000000, "codec": "H264"},
        {"src": "https://cdn.brightcove.test/audio.mp4", "type": "video/mp4", "width": 0, "height": 0, "avg_bitrate": 128000, "codec": "AAC"}
      ]
    }"#;

    #[test]
    fn urls() {
        let parsed = target(
            "http://players.brightcove.net/929656772001/e41d32dc-ec74-459e-a845-6c69f7b724ea_default/index.html?videoId=4463358922001",
        )
        .expect("target");
        assert_eq!(parsed.account_id, "929656772001");
        assert_eq!(parsed.player_id, "e41d32dc-ec74-459e-a845-6c69f7b724ea");
        assert_eq!(parsed.embed, "default");
        assert_eq!(parsed.content_type, "video");
        assert_eq!(parsed.video_id, "4463358922001");

        let playlist = target(
            "https://players.brightcove.net/1752604059001/S13cJdUBz_default/index.html?playlistId=5718313430001",
        )
        .expect("playlist target");
        assert_eq!(playlist.content_type, "playlist");
        assert_eq!(playlist.video_id, "5718313430001");

        assert!(target("https://players.brightcove.net/1/index.html?videoId=2").is_none());
        assert!(target("https://example.com/1/default_default/index.html?videoId=2").is_none());
    }

    #[test]
    fn policy_key_from_bundle() {
        assert_eq!(
            policy_key_from_js(r#"var x={policyKey:"BCpkADawqM-fixture"};"#).as_deref(),
            Some("BCpkADawqM-fixture")
        );
        assert_eq!(policy_key_from_js("no key here"), None);
    }

    #[test]
    fn video_parses_sources() {
        let video: Value = serde_json::from_str(VIDEO).unwrap();
        let info = parse_video(
            &video,
            "4463358922001",
            "https://players.brightcove.net/929656772001/default_default/index.html?videoId=4463358922001",
        )
        .expect("info");
        assert_eq!(info.title, "Meet the man behind Popcorn Time");
        assert_eq!(info.description.as_deref(), Some("Fixture description."));
        assert_eq!(info.duration, Some(165.768));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cf.brightcove.test/poster.jpg")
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
            .find(|format| format.height == Some(1080))
            .unwrap();
        assert_eq!(mp4.tbr, Some(5000.0));
        assert_eq!(mp4.filesize, Some(90_000_000));
        assert_eq!(mp4.vcodec.as_deref(), Some("H264"));
        let audio = info
            .formats
            .iter()
            .find(|format| format.vcodec.as_deref() == Some("none"))
            .unwrap();
        assert_eq!(audio.tbr, Some(128.0));
    }
}
