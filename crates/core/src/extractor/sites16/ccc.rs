//! media.ccc.de talks and lectures.
//!
//! Ported from `yt_dlp/extractor/ccc.py` (`CCCIE._real_extract`). The page
//! carries the numeric event id in a `data-id` attribute; the public JSON at
//! `media.ccc.de/public/events/{id}` lists every recording (video translations,
//! audio-only mp3/opus and translated audio) with its CDN URL.
//!
//! `CCCPlaylistIE` (`/c/{conference}`) is a playlist and not ported.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, path_segments, text_at, u32_at, u64_at};
use crate::extractor::sites16::{ext_from_url, get_json, get_text};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

static EVENT_ID_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"data-id=(?:"|')(\d+)(?:"|')"#).expect("CCC event id regex"));

pub struct CccExtractor;

impl Extractor for CccExtractor {
    fn key(&self) -> &'static str {
        "ccc"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a media.ccc.de URL: {url}")))?;
        let page = get_text(ctx, url, &[], "media.ccc.de event page")?;
        let event_id = event_id(&page).ok_or_else(|| {
            Error::NoMedia(format!(
                "media.ccc.de event {display_id} has no `data-id` attribute"
            ))
        })?;
        let event = get_json(
            ctx,
            &format!("https://media.ccc.de/public/events/{event_id}"),
            &[],
            "media.ccc.de event JSON",
        )?;
        parse_event(&event, &event_id, &display_id, url)
    }
}

/// Slug after `/v/`.
pub fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_dot_ccc(&parsed) {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [video, id, ..] if video == "v" => {
            let id = id.split(['#', '?']).next().unwrap_or(id);
            (!id.is_empty()).then(|| id.to_string())
        }
        _ => None,
    }
}

/// Numeric event id from the page markup.
pub fn event_id(html: &str) -> Option<String> {
    EVENT_ID_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
}

/// Map the public event JSON onto `Info`.
pub fn parse_event(
    event: &Value,
    event_id: &str,
    display_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let title = text_at(event, &["title"])
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| display_id.to_string());

    let mut formats = Vec::new();
    if let Some(recordings) = event.get("recordings").and_then(Value::as_array) {
        for (index, recording) in recordings.iter().enumerate() {
            let Some(url) =
                text_at(recording, &["recording_url"]).filter(|url| url.starts_with("https://"))
            else {
                continue;
            };
            let language = text_at(recording, &["language"]).filter(|value| !value.is_empty());
            let folder = text_at(recording, &["folder"]).filter(|value| !value.is_empty());

            let format_id = match (&language, &folder) {
                (Some(language), Some(folder)) => Some(format!("{language}-{folder}")),
                (Some(language), None) => Some(language.clone()),
                (None, Some(folder)) => Some(folder.clone()),
                (None, None) => None,
            }
            .unwrap_or_else(|| format!("recording-{index}"));

            let vcodec = match folder.as_deref() {
                Some(folder) if folder.contains("h264") => Some("h264".to_string()),
                Some("mp3" | "opus") => Some("none".to_string()),
                _ => None,
            };
            let acodec = match folder.as_deref() {
                Some("mp3") => Some("mp3".to_string()),
                Some("opus") => Some("opus".to_string()),
                _ => None,
            };

            formats.push(Format {
                format_id,
                ext: ext_from_url(&url, "mp4"),
                url,
                vcodec,
                acodec,
                width: u32_at(recording, &["width"]).filter(|width| *width > 0),
                height: u32_at(recording, &["height"]).filter(|height| *height > 0),
                filesize: u64_at(recording, &["size"])
                    .map(|mebibytes| mebibytes.saturating_mul(1024 * 1024)),
                language,
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "media.ccc.de event {event_id} has no recordings"
        )));
    }

    let uploader = event
        .get("persons")
        .and_then(Value::as_array)
        .map(|persons| {
            persons
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .filter(|persons| !persons.is_empty());

    let mut info = Info::new("ccc", webpage_url);
    info.id = event_id.to_string();
    info.title = title;
    info.uploader = uploader;
    info.description = text_at(event, &["description"]).filter(|text| !text.trim().is_empty());
    info.thumbnail = text_at(event, &["thumb_url"]).filter(|url| url.starts_with("http"));
    info.duration = f64_at(event, &["length"]);
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

fn host_dot_ccc(parsed: &url::Url) -> bool {
    parsed
        .host_str()
        .map(|host| {
            let host = host.to_ascii_lowercase();
            host.strip_prefix("www.").unwrap_or(&host) == "media.ccc.de"
        })
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENT: &str = r#"{
      "guid": "2b5a6a8e-327e-594d-8f92-b91201d18a02",
      "title": "Schlechte Karten - IT-Sicherheit im Jahr null der ePA für alle",
      "slug": "39c3-schlechte-karten-it-sicherheit-im-jahr-null-der-epa-fur-alle",
      "description": "Seit Mitte 2025 steht die elektronische Patientenakte für alle zur Verfügung.",
      "length": 3619,
      "persons": ["Bianca Kastl"],
      "tags": ["2403", "2025", "39c3"],
      "thumb_url": "https://static.media.ccc.de/media/congress/2025/2403-2b5a6a8e.jpg",
      "recordings": [
        {
          "folder": "h264-hd",
          "language": "deu",
          "width": 1920,
          "height": 1080,
          "size": 510,
          "recording_url": "https://cdn.media.ccc.de/congress/2025/h264-hd/39c3-2403-deu-Talk.mp4"
        },
        {
          "folder": "opus",
          "language": "deu",
          "width": 0,
          "height": 0,
          "size": 36,
          "recording_url": "https://cdn.media.ccc.de/congress/2025/opus/39c3-2403-deu-Talk_opus.opus"
        }
      ]
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://media.ccc.de/v/30C3_-_5443_-_en_-_saal_g_-_201312281830_-_introduction_to_processor_design_-_byterazor#video",
            "https://www.media.ccc.de/v/32c3-7368-shopshifting#download",
            "https://media.ccc.de/v/39c3-schlechte-karten-it-sicherheit-im-jahr-null-der-epa-fur-alle",
        ] {
            assert!(CccExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://media.ccc.de/c/30c3",
            "https://media.ccc.de/",
            "https://example.com/v/abc",
            "https://media.ccc.de/v/",
        ] {
            assert!(!CccExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn extracts_event_id() {
        assert_eq!(
            event_id(r#"<div class="talk" data-id="16261"></div>"#).as_deref(),
            Some("16261")
        );
        assert_eq!(
            event_id(r#"<div data-id='1839'></div>"#).as_deref(),
            Some("1839")
        );
        assert!(event_id("<html></html>").is_none());
    }

    #[test]
    fn parses_recordings_and_metadata() {
        let event: Value = serde_json::from_str(EVENT).unwrap();
        let info = parse_event(
            &event,
            "16261",
            "39c3-schlechte-karten",
            "https://media.ccc.de/v/39c3-schlechte-karten",
        )
        .unwrap();
        assert_eq!(info.id, "16261");
        assert_eq!(
            info.title,
            "Schlechte Karten - IT-Sicherheit im Jahr null der ePA für alle"
        );
        assert_eq!(info.uploader.as_deref(), Some("Bianca Kastl"));
        assert_eq!(info.duration, Some(3619.0));
        assert_eq!(info.formats.len(), 2);

        let hd = &info.formats[0];
        assert_eq!(hd.format_id, "deu-h264-hd");
        assert_eq!(hd.ext, "mp4");
        assert_eq!(hd.vcodec.as_deref(), Some("h264"));
        assert_eq!(hd.width, Some(1920));
        assert_eq!(hd.height, Some(1080));
        assert_eq!(hd.filesize, Some(510 * 1024 * 1024));
        assert_eq!(hd.language.as_deref(), Some("deu"));

        let audio = &info.formats[1];
        assert_eq!(audio.format_id, "deu-opus");
        assert_eq!(audio.ext, "opus");
        assert_eq!(audio.vcodec.as_deref(), Some("none"));
        assert_eq!(audio.acodec.as_deref(), Some("opus"));
        assert_eq!(audio.width, None);
    }

    #[test]
    fn empty_recordings_is_an_error() {
        let event: Value = serde_json::from_str(r#"{"title": "x", "recordings": []}"#).unwrap();
        let err = parse_event(&event, "1", "x", "https://media.ccc.de/v/x").unwrap_err();
        assert!(err.to_string().contains("no recordings"));
    }
}
