//! Philharmonie de Paris concert streams.
//!
//! Ported from `yt_dlp/extractor/philharmoniedeparis.py`
//! (`PhilharmonieDeParisIE._real_extract`). Every accepted URL shape is folded
//! onto the numeric concert id, and
//! `otoplayer.philharmoniedeparis.fr/fr/config/{id}.json` returns the player
//! configuration: a title, a poster and `files.desktop.file` /
//! `files.mobile.file` HLS manifests (usually the same URL).
//!
//! Older catalogue entries no longer expose `files`; they only carry a
//! `chapters` array with one manifest per movement. Upstream returns a playlist
//! for those. The engine's `Info` model is single-video, so this port reports a
//! playlist-only configuration instead of inventing a combined stream. Current
//! concerts (`mode: vod`) carry the full-length manifest and extract fine.

use serde_json::Value;

use crate::extractor::sites::{at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{clock_seconds, get_json, manifest_format};

const CONFIG_BASE: &str = "https://otoplayer.philharmoniedeparis.fr/fr/config";

pub struct PhilharmonieDeParisExtractor;

impl Extractor for PhilharmonieDeParisExtractor {
    fn key(&self) -> &'static str {
        "philharmoniedeparis"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Philharmonie de Paris URL: {url}")))?;
        let config = get_json(
            ctx,
            &format!("{CONFIG_BASE}/{id}.json?id={id}&lang=fr-FR"),
            &[],
            "Philharmonie config JSON",
        )?;
        parse_config(&config, &id, url)
    }
}

/// Numeric concert id from any of the upstream URL shapes.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let segments = path_segments(&parsed);

    match host.as_str() {
        "live.philharmoniedeparis.fr" => {
            if parsed.path().eq_ignore_ascii_case("/misc/playlist.ashx") {
                return query_param(&parsed, "id").and_then(|id| leading_digits(&id));
            }
            match segments.as_slice() {
                [kind, id, ..]
                    if matches!(
                        kind.to_ascii_lowercase().as_str(),
                        "concert" | "embed" | "embedapp"
                    ) =>
                {
                    leading_digits(id)
                }
                _ => None,
            }
        }
        "pad.philharmoniedeparis.fr" => {
            if parsed.path().eq_ignore_ascii_case("/player.aspx") {
                return query_param(&parsed, "id").and_then(|id| leading_digits(&id));
            }
            match segments.as_slice() {
                [doc, cimu, id, ..] if doc == "doc" && cimu == "CIMU" => leading_digits(id),
                _ => None,
            }
        }
        "philharmoniedeparis.fr" => match segments.as_slice() {
            [fr, live, concert, id, ..] if fr == "fr" && live == "live" && concert == "concert" => {
                leading_digits(id)
            }
            _ => None,
        },
        "otoplayer.philharmoniedeparis.fr" => match segments.as_slice() {
            [fr, embed, id, ..] if fr == "fr" && embed == "embed" => leading_digits(id),
            _ => None,
        },
        _ => None,
    }
}

fn leading_digits(raw: &str) -> Option<String> {
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    (!digits.is_empty()).then_some(digits)
}

fn query_param(url: &url::Url, key: &str) -> Option<String> {
    url.query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

/// Map one player configuration onto `Info`.
pub fn parse_config(config: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let files = config.get("files").filter(|files| !files.is_null());
    let mut urls: Vec<String> = Vec::new();
    for kind in ["desktop", "mobile"] {
        if let Some(url) = files
            .and_then(|files| at(files, &[kind, "file"]))
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("http"))
        {
            if !urls.iter().any(|seen| seen == url) {
                urls.push(url.to_string());
            }
        }
    }

    if urls.is_empty() {
        let chapters = config
            .get("chapters")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        if chapters > 0 {
            return Err(Error::NoMedia(format!(
                "Philharmonie concert {video_id} exposes only a {chapters}-chapter playlist; \
                 playlists are not supported"
            )));
        }
        return Err(Error::NoMedia(format!(
            "Philharmonie concert {video_id} exposes no playable file"
        )));
    }

    let title = text_at(config, &["title"])
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| video_id.to_string());
    let thumbnail = files
        .and_then(|files| text_at(files, &["thumbnail"]))
        .or_else(|| text_at(config, &["image"]))
        .filter(|url| url.starts_with("http"));
    let duration = config
        .get("chapters")
        .and_then(Value::as_array)
        .and_then(|chapters| {
            chapters
                .iter()
                .rev()
                .find_map(|chapter| text_at(chapter, &["end"]))
        })
        .as_deref()
        .and_then(clock_seconds);

    let mut info = Info::new("philharmoniedeparis", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = urls
        .into_iter()
        .enumerate()
        .map(|(index, url)| {
            let id = if index == 0 {
                "hls".to_string()
            } else {
                format!("hls-{index}")
            };
            manifest_format(id, url, "m3u8_native", "mp4")
        })
        .collect();
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = r#"{
      "concert_id": "1207924",
      "title": "Emile Parisien, Yaron Herman, Linda May Han Oh, Prabhu Edouard \"Floating\"",
      "image": "https://cdn.philharmoniedeparis.fr/http/images/poster/PPVI000356600.png",
      "mode": "vod",
      "chapters": [
        {"title": "66", "start": "00:00:00", "end": "00:06:53.6950000"},
        {"title": "Portal", "start": "00:44:44.0290000", "end": "00:59:46.3250000"}
      ],
      "files": {
        "desktop": {"file": "https://otoplayer.philharmoniedeparis.fr/fr/m3u8/1207924.m3u8"},
        "mobile": {"file": "https://otoplayer.philharmoniedeparis.fr/fr/m3u8/1207924.m3u8"}
      }
    }"#;

    const CHAPTER_ONLY: &str = r#"{
      "concert_id": "1129666",
      "title": "Danses symphoniques",
      "mode": "sample",
      "chapters": [
        {"title": "Le Tricorne", "start": "00:00:00", "end": "00:07:22.7840000",
         "files": {"desktop": {"file": "https://otoplayer.philharmoniedeparis.fr/fr/m3u8/1129666/01.m3u8"}}}
      ],
      "files": null
    }"#;

    #[test]
    fn url_matching() {
        for (url, id) in [
            (
                "https://philharmoniedeparis.fr/fr/live/concert/1129666-danses-symphoniques",
                "1129666",
            ),
            (
                "http://live.philharmoniedeparis.fr/misc/Playlist.ashx?id=1030324&track=&lang=fr",
                "1030324",
            ),
            (
                "https://live.philharmoniedeparis.fr/embedapp/1098406/berlioz-fantastique-lelio-les-siecles-national-youth-choir-of.html?lang=fr-FR",
                "1098406",
            ),
            (
                "https://otoplayer.philharmoniedeparis.fr/fr/embed/1098406?lang=fr-FR",
                "1098406",
            ),
            (
                "https://live.philharmoniedeparis.fr/Concert/1129666-danses-symphoniques",
                "1129666",
            ),
            (
                "https://pad.philharmoniedeparis.fr/doc/CIMU/1129666",
                "1129666",
            ),
            (
                "https://pad.philharmoniedeparis.fr/player.aspx?id=1129666",
                "1129666",
            ),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(id), "{url}");
            assert!(PhilharmonieDeParisExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://philharmoniedeparis.fr/fr/live/concert/",
            "https://philharmoniedeparis.fr/fr/agenda/1129666",
            "https://live.philharmoniedeparis.fr/misc/Playlist.ashx?track=1",
            "https://example.com/fr/live/concert/1129666",
        ] {
            assert!(!PhilharmonieDeParisExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_config_with_manifest_and_duration() {
        let config: Value = serde_json::from_str(CONFIG).unwrap();
        let info = parse_config(
            &config,
            "1207924",
            "https://philharmoniedeparis.fr/fr/live/concert/1207924-x",
        )
        .expect("info");
        assert_eq!(info.id, "1207924");
        assert_eq!(
            info.title,
            "Emile Parisien, Yaron Herman, Linda May Han Oh, Prabhu Edouard \"Floating\""
        );
        assert_eq!(info.duration, Some(3586.325));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn.philharmoniedeparis.fr/http/images/poster/PPVI000356600.png")
        );
        // desktop and mobile point at the same manifest, so it is listed once.
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "hls");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(
            info.formats[0].url,
            "https://otoplayer.philharmoniedeparis.fr/fr/m3u8/1207924.m3u8"
        );
    }

    #[test]
    fn chapter_only_config_is_reported_as_playlist() {
        let config: Value = serde_json::from_str(CHAPTER_ONLY).unwrap();
        let err = parse_config(
            &config,
            "1129666",
            "https://philharmoniedeparis.fr/fr/live/concert/1129666-x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("playlist"));
    }

    #[test]
    fn config_without_files_or_chapters_is_an_error() {
        let config: Value = serde_json::from_str(r#"{"title": "x", "files": null}"#).unwrap();
        let err = parse_config(
            &config,
            "1",
            "https://philharmoniedeparis.fr/fr/live/concert/1",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no playable file"));
    }
}
