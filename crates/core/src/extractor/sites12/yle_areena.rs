//! Yle Areena (Finland) on-demand programmes, live events and podcasts.
//!
//! Ported from `yt_dlp/extractor/yle_areena.py` (`YleAreenaIE._real_extract`).
//! The player API at `player.api.yle.fi/v1/preview/{id}.json` returns one of
//! `ongoing_ondemand`, `ongoing_event` or `gone`:
//!
//! - podcasts and audio programmes expose `media_url` (direct MP3);
//! - live events expose `ongoing_event.manifest_url`;
//! - normal episodes expose `ongoing_ondemand.manifest_url`.
//!
//! Both manifests are HLS. The upstream JSON-LD title is used there only to
//! split season/episode labels; the player API already carries the localised
//! episode title, description, duration and age rating, so the page is fetched
//! solely for its `og:image` thumbnail.
//!
//! Kaltura-hosted leftovers are not supported (no Kaltura IE in this engine).

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::text_at;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, get_text, manifest_format, meta_content, url_ext};

const PREVIEW_URL: &str = "https://player.api.yle.fi/v1/preview";
const APP_ID: &str = "player_static_prod";
const APP_KEY: &str = "8930d72170e48303cf5f3867780d549b";

static AREENA_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^https?://areena\.yle\.fi/(podcastit/)?([\d-]+)").expect("areena URL")
});

pub struct YleAreenaExtractor;

impl Extractor for YleAreenaExtractor {
    fn key(&self) -> &'static str {
        "yle_areena"
    }

    fn suitable(&self, url: &str) -> bool {
        areena_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (video_id, is_podcast) =
            areena_id(url).ok_or_else(|| Error::NoMedia(format!("not an Areena URL: {url}")))?;
        let page = get_text(ctx, url, &[], "Yle Areena page").ok();
        let root = get_json(
            ctx,
            &format!("{PREVIEW_URL}/{video_id}.json?app_id={APP_ID}&app_key={APP_KEY}"),
            &[
                ("origin", "https://areena.yle.fi"),
                ("referer", "https://areena.yle.fi/"),
                ("content-type", "application/json"),
            ],
            "Yle Areena player JSON",
        )?;
        parse_player(&root, page.as_deref(), &video_id, is_podcast, url)
    }
}

/// `(video_id, is_podcast)` from `areena.yle.fi/[podcastit/]{id}`.
pub fn areena_id(input: &str) -> Option<(String, bool)> {
    let captures = AREENA_URL_RE.captures(input.trim())?;
    let is_podcast = captures.get(1).is_some();
    let id = captures.get(2)?.as_str();
    // Require a real `1-12345`-style id, not a bare separator.
    if id.chars().filter(|ch| ch.is_ascii_digit()).count() < 2 {
        return None;
    }
    Some((id.to_string(), is_podcast))
}

/// Map the `data` object of the preview response onto `Info`.
pub fn parse_player(
    root: &Value,
    page: Option<&str>,
    video_id: &str,
    is_podcast: bool,
    webpage_url: &str,
) -> Result<Info, Error> {
    let data = root
        .get("data")
        .filter(|value| value.is_object())
        .ok_or_else(|| Error::NoMedia(format!("Yle Areena returned no data for {video_id}")))?;
    let ondemand = data
        .get("ongoing_ondemand")
        .filter(|value| value.is_object());
    let event = data.get("ongoing_event").filter(|value| value.is_object());

    let direct_audio = ondemand
        .filter(|_| is_podcast)
        .and_then(|meta| meta.get("media_url"))
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("http"));

    let (metadata, is_live) = if direct_audio.is_some() {
        (ondemand, false)
    } else if event
        .and_then(|meta| meta.get("manifest_url"))
        .and_then(Value::as_str)
        .is_some()
    {
        (event, true)
    } else if ondemand
        .and_then(|meta| meta.get("manifest_url"))
        .and_then(Value::as_str)
        .is_some()
    {
        (ondemand, false)
    } else {
        (None, false)
    };

    let Some(metadata) = metadata else {
        if ondemand
            .and_then(|meta| meta.get("kaltura"))
            .and_then(|value| value.get("id"))
            .and_then(Value::as_str)
            .is_some()
        {
            return Err(Error::Extractor(format!(
                "Yle Areena {video_id} is Kaltura-hosted, which this engine does not support"
            )));
        }
        if data.get("gone").is_some() {
            return Err(Error::NoMedia(format!(
                "Yle Areena content {video_id} is no longer available"
            )));
        }
        return Err(Error::NoMedia(format!(
            "Yle Areena {video_id} exposes no playable media"
        )));
    };

    let formats = match direct_audio {
        Some(url) => vec![direct_audio_format(url)],
        None => {
            let url = metadata
                .get("manifest_url")
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("http"))
                .ok_or_else(|| {
                    Error::NoMedia(format!("Yle Areena {video_id} has no manifest URL"))
                })?;
            vec![manifest_format("hls", url, "m3u8_native", "mp4")]
        }
    };

    let localized = metadata.get("title");
    let title = text_at(localized.unwrap_or(metadata), &["fin"])
        .or_else(|| text_at(metadata, &["title"]))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| video_id.to_string());
    let description = metadata
        .get("description")
        .and_then(|value| text_at(value, &["fin"]).or_else(|| text_at(metadata, &["description"])))
        .filter(|text| !text.trim().is_empty());
    // Live duration is not accurate, matching upstream (`metadata.pop('duration')`).
    let duration = if is_live {
        None
    } else {
        metadata
            .get("duration")
            .and_then(|value| value.get("duration_in_seconds"))
            .and_then(Value::as_f64)
    };
    let thumbnail = page.and_then(|page| meta_content(page, "og:image"));

    let ext = formats.first().map(|format| format.ext.clone());
    let mut info = Info::new("yle_areena", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = ext;
    info.formats = formats;
    Ok(info)
}

fn direct_audio_format(url: &str) -> Format {
    let ext = url_ext(url).unwrap_or_else(|| "mp3".to_string());
    Format {
        format_id: ext.clone(),
        url: url.to_string(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(ext.clone()),
        ext,
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPISODE: &str = r#"{
      "meta": {"id": "1-4371942"},
      "data": {
        "ongoing_ondemand": {
          "description": {"fin": "Pete saa tarpeekseen.", "swe": "Pete får nog."},
          "subtitles": [],
          "series": {"id": "1-4530023", "title": {"fin": "Modernit miehet", "swe": "Moderna män"}},
          "start_time": "2019-01-06T00:01:00.000+02:00",
          "duration": {"duration_in_seconds": 1435, "h": 0, "m": 0, "s": 1435},
          "title": {"fin": "Pouchit", "swe": "Pouch"},
          "season": {"id": "1-4371934", "season_number": 1},
          "episode_number": 2,
          "manifest_url": "https://yleawsmpondemand-04.akamaized.net/vod/world/x/index.m3u8?hdnts=abc",
          "content_rating": {"age_restriction": 7, "reasons": ["sex"]}
        }
      }
    }"#;

    const PODCAST: &str = r#"{
      "data": {
        "ongoing_ondemand": {
          "title": {"fin": "Värityspäivä"},
          "description": {"fin": "Murun ja Paukun ikioma kaupunki."},
          "duration": {"duration_in_seconds": 442},
          "media_url": "https://yleawsmpondemand-04.akamaized.net/audio/x/episode.mp3"
        }
      }
    }"#;

    const LIVE: &str = r#"{
      "data": {
        "ongoing_event": {
          "title": {"fin": "Pentulive 2024"},
          "manifest_url": "https://yleawsmpondemand-04.akamaized.net/live/x/index.m3u8",
          "duration": {"duration_in_seconds": 10}
        }
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://areena.yle.fi/1-4371942",
            "https://areena.yle.fi/1-2158940/",
            "https://areena.yle.fi/podcastit/1-71022852",
            "https://areena.yle.fi/1-72251830?x=1",
        ] {
            assert!(YleAreenaExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://areena.yle.fi/",
            "https://areena.yle.fi/podcastit/",
            "https://areena.yle.fi/program/1-4371942",
            "https://example.com/1-4371942",
        ] {
            assert!(!YleAreenaExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_ondemand_episode() {
        let root: Value = serde_json::from_str(EPISODE).unwrap();
        let page = r#"<meta property="og:image" content="https://img.img-cdn.yle.fi/x.jpg" />"#;
        let info = parse_player(
            &root,
            Some(page),
            "1-4371942",
            false,
            "https://areena.yle.fi/1-4371942",
        )
        .expect("info");
        assert_eq!(info.id, "1-4371942");
        assert_eq!(info.title, "Pouchit");
        assert_eq!(info.description.as_deref(), Some("Pete saa tarpeekseen."));
        assert_eq!(info.duration, Some(1435.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://img.img-cdn.yle.fi/x.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn parses_podcast_audio() {
        let root: Value = serde_json::from_str(PODCAST).unwrap();
        let info = parse_player(
            &root,
            None,
            "1-71022852",
            true,
            "https://areena.yle.fi/podcastit/1-71022852",
        )
        .expect("info");
        assert_eq!(info.title, "Värityspäivä");
        assert_eq!(info.duration, Some(442.0));
        let format = &info.formats[0];
        assert_eq!(format.ext, "mp3");
        assert_eq!(format.vcodec.as_deref(), Some("none"));
        assert!(format.is_audio_only());
    }

    #[test]
    fn live_event_has_no_duration() {
        let root: Value = serde_json::from_str(LIVE).unwrap();
        let info = parse_player(
            &root,
            None,
            "1-72251830",
            false,
            "https://areena.yle.fi/1-72251830",
        )
        .expect("info");
        assert_eq!(info.title, "Pentulive 2024");
        assert_eq!(info.duration, None);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
    }

    #[test]
    fn gone_content_is_an_error() {
        let root = serde_json::json!({"data": {"gone": {"message": "removed"}}});
        let err = parse_player(&root, None, "1-1", false, "https://areena.yle.fi/1-1").unwrap_err();
        assert!(err.to_string().contains("no longer available"));
    }
}
