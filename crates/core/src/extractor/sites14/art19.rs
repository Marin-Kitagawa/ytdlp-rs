//! Art19 podcast episodes.
//!
//! Ported from `yt_dlp/extractor/art19.py` (`Art19IE._real_extract`). The
//! episode UUID is in the page or RSS URL; the public RSS metadata endpoint
//! (`https://rss.art19.com/episodes/{uuid}.json`) carries the title, series,
//! cover, duration and the media variants. The player metadata endpoint used
//! upstream returns `404` for older episodes and is only best-effort there, so
//! this port relies on the RSS document alone.
//!
//! Show pages are playlist extractors upstream and are not ported.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, path_ext};

pub struct Art19Extractor;

impl Extractor for Art19Extractor {
    fn key(&self) -> &'static str {
        "art19"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let episode_id =
            episode_id(url).ok_or_else(|| Error::NoMedia(format!("not an Art19 URL: {url}")))?;
        let metadata = get_json(
            ctx,
            &format!("https://rss.art19.com/episodes/{episode_id}.json"),
            &[("Accept", "application/json")],
            "Art19 RSS metadata",
        )?;
        parse_metadata(&metadata, &episode_id, url)
    }
}

/// Episode UUID from `art19.com/shows/{slug}/episodes/{uuid}` or
/// `rss.art19.com/episodes/{uuid}.mp3`.
pub fn episode_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let segments = path_segments(&parsed);
    let candidate = if host_is(&parsed, "art19.com") {
        match segments.as_slice() {
            [shows, _show, episodes, id, ..]
                if shows.as_str() == "shows" && episodes.as_str() == "episodes" =>
            {
                id.clone()
            }
            _ => return None,
        }
    } else if host_is(&parsed, "rss.art19.com") {
        match segments.as_slice() {
            [episodes, name, ..] if episodes.as_str() == "episodes" => name
                .strip_suffix(".mp3")
                .or_else(|| name.strip_suffix(".MP3"))
                .unwrap_or(name)
                .to_string(),
            _ => return None,
        }
    } else {
        return None;
    };
    is_uuid(&candidate).then_some(candidate)
}

/// The upstream regex allows UUIDs with or without dashes.
fn is_uuid(raw: &str) -> bool {
    let hex: String = raw.chars().filter(|ch| *ch != '-').collect();
    hex.len() == 32 && hex.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// Map the RSS document onto `Info`.
pub fn parse_metadata(
    metadata: &Value,
    episode_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let content = at(metadata, &["content"])
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!("Art19 metadata for {episode_id} has no `content`"))
        })?;

    let mut formats = vec![Format {
        format_id: "direct".into(),
        url: format!("https://rss.art19.com/episodes/{episode_id}.mp3"),
        ext: "mp3".into(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some("mp3".into()),
        ..Default::default()
    }];

    if let Some(Value::Object(media)) = at(content, &["media"]) {
        for (format_id, data) in media {
            if format_id == "waveform_bin" {
                continue;
            }
            let url = text_at(data, &["url"]).filter(|url| url.starts_with("http"));
            let Some(url) = url else { continue };
            let ext = path_ext(&url).unwrap_or_else(|| format_id.clone());
            formats.push(Format {
                format_id: format_id.clone(),
                url,
                ext: ext.clone(),
                protocol: "https".into(),
                vcodec: Some("none".into()),
                acodec: Some(super::audio_codec(&ext).into()),
                ..Default::default()
            });
        }
    }

    let mut info = Info::new("art19", webpage_url);
    info.id = episode_id.to_string();
    info.title = text_at(content, &["episode_title"])
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| episode_id.to_string());
    info.description =
        text_at(content, &["episode_description_plain"]).filter(|text| !text.is_empty());
    info.duration = f64_at(content, &["duration"]);
    info.thumbnail = text_at(content, &["cover_image"]).filter(|url| url.starts_with("http"));
    info.uploader = text_at(content, &["series_title"]).filter(|name| !name.is_empty());
    info.ext = Some("mp3".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = r#"{
      "content": {
        "episode_title": "Why Did DeSantis Drop Out?",
        "episode_description_plain": "The Daily Briefing for January 22.",
        "episode_id": "5ba1413c-48b8-472b-9cc3-cfd952340bdb",
        "duration": 527.4,
        "cover_image": "https://content.production.cdn.art19.com/images/a.jpeg",
        "series_title": "The Daily Briefing",
        "media": {
          "waveform_bin": {"url": "https://content.production.cdn.art19.com/x.dat"},
          "mp3": {"url": "https://content.production.cdn.art19.com/x.mp3"},
          "ogg": {"url": "https://content.production.cdn.art19.com/x.ogg"}
        }
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://rss.art19.com/episodes/5ba1413c-48b8-472b-9cc3-cfd952340bdb.mp3",
            "https://art19.com/shows/scamfluencers/episodes/8319b776-4153-4d22-8630-631f204a03dd",
            "https://www.art19.com/shows/enthuellt/episodes/8319b776-4153-4d22-8630-631f204a03dd?x=1",
        ] {
            assert!(Art19Extractor.suitable(url), "{url}");
        }
        for url in [
            "https://art19.com/shows/scamfluencers",
            "https://rss.art19.com/scamfluencers",
            "https://example.com/shows/x/episodes/8319b776-4153-4d22-8630-631f204a03dd",
            "https://art19.com/shows/x/episodes/not-a-uuid",
        ] {
            assert!(!Art19Extractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_rss_metadata_and_media() {
        let metadata: Value = serde_json::from_str(METADATA).unwrap();
        let info = parse_metadata(
            &metadata,
            "5ba1413c-48b8-472b-9cc3-cfd952340bdb",
            "https://rss.art19.com/episodes/5ba1413c-48b8-472b-9cc3-cfd952340bdb.mp3",
        )
        .expect("info");
        assert_eq!(info.title, "Why Did DeSantis Drop Out?");
        assert_eq!(
            info.description.as_deref(),
            Some("The Daily Briefing for January 22.")
        );
        assert_eq!(info.duration, Some(527.4));
        assert_eq!(info.uploader.as_deref(), Some("The Daily Briefing"));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        assert_eq!(info.formats.len(), 3);
        assert_eq!(info.formats[0].format_id, "direct");
        assert!(info
            .formats
            .iter()
            .any(|f| f.format_id == "ogg" && f.ext == "ogg"));
        assert!(info
            .formats
            .iter()
            .all(|f| f.vcodec.as_deref() == Some("none")));
        assert!(info.formats.iter().all(|f| f.url.starts_with("https://")));
    }

    #[test]
    fn uuid_allows_missing_dashes() {
        assert_eq!(
            episode_id("https://rss.art19.com/episodes/5ba1413c48b8472b9cc3cfd952340bdb.mp3")
                .as_deref(),
            Some("5ba1413c48b8472b9cc3cfd952340bdb")
        );
    }

    #[test]
    fn missing_content_is_an_error() {
        let err = parse_metadata(&serde_json::json!({}), "x", "https://x.test").unwrap_err();
        assert!(err.to_string().contains("content"));
    }
}
