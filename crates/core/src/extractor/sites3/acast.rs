//! Acast podcast episodes.
//!
//! Ported from `yt_dlp/extractor/acast.py` (`ACastIE._real_extract`): the
//! episode page URL is mapped onto the public feeder API
//! `https://feeder.acast.com/api/v1/shows/{channel}/episodes/{id}` with
//! `showInfo=true`, which returns the episode's mp3 URL and metadata.
//!
//! Channel pages (no episode id) are not handled; that would be a playlist.

use serde_json::Value;

use crate::extractor::sites::{f64_at, path_segments, strip_html, text_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{media_ext, percent_decode};

const API_BASE: &str = "https://feeder.acast.com/api/v1/shows";

pub struct AcastExtractor;

impl Extractor for AcastExtractor {
    fn key(&self) -> &'static str {
        "acast"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (channel, episode_id) = episode_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Acast episode URL: {url}")))?;
        let api_url = format!("{API_BASE}/{channel}/episodes/{episode_id}?showInfo=true");
        let data = crate::extractor::sites::fetch_json(ctx, &api_url, "Acast episode API")?;
        parse_episode(&data, &episode_id, url)
    }
}

/// Split an Acast episode URL into `(channel, episode_id)`.
///
/// Supported shapes (upstream `_VALID_URL`):
/// - `https://shows.acast.com/{channel}/episodes/{id}`
/// - `https://www.acast.com/{channel}/{id}`
/// - `https://embed.acast.com/{channel}/{id}`
/// - `https://play.acast.com/s/{channel}/{id}`
fn episode_parts(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let segments = path_segments(&parsed);
    let (channel, episode) = if host == "play.acast.com" {
        if segments.first()?.as_str() != "s" {
            return None;
        }
        (segments.get(1)?.clone(), segments.get(2)?.clone())
    } else if host == "acast.com" || host == "shows.acast.com" || host == "embed.acast.com" {
        match segments.len() {
            3 if segments[1].as_str() == "episodes" => (segments[0].clone(), segments[2].clone()),
            2 => (segments[0].clone(), segments[1].clone()),
            _ => return None,
        }
    } else if host.ends_with(".acast.com") {
        // Legacy per-show hosts, e.g. `https://show.acast.com/episodes/{id}`.
        match segments.as_slice() {
            [episodes, id] if episodes.as_str() == "episodes" => {
                (host.strip_suffix(".acast.com")?.to_string(), id.clone())
            }
            _ => return None,
        }
    } else {
        return None;
    };
    Some((percent_decode(&channel), percent_decode(&episode)))
}

/// Map the feeder API response onto `Info`.
pub fn parse_episode(data: &Value, episode_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let media_url = text_at(data, &["url"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Acast episode {episode_id} has no media URL (it may be a members-only episode)"
            ))
        })?;
    let ext = media_ext(&media_url, "mp3");

    let show = data.get("show").unwrap_or(&Value::Null);
    let title = text_at(data, &["title"]).unwrap_or_else(|| episode_id.to_string());
    let description = text_at(data, &["description"])
        .or_else(|| text_at(data, &["summary"]))
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());

    let format = Format {
        format_id: ext.clone(),
        url: media_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(ext.clone()),
        abr: None,
        filesize: u64_at(data, &["contentLength"]),
        format_note: None,
        ..Default::default()
    };

    let mut info = Info::new("acast", webpage_url);
    info.id = text_at(data, &["id"]).unwrap_or_else(|| episode_id.to_string());
    info.title = title;
    info.description = description;
    info.uploader = text_at(show, &["author"]).or_else(|| text_at(show, &["title"]));
    info.duration = f64_at(data, &["duration"]).or_else(|| f64_at(data, &["episodeDuration"]));
    info.thumbnail = text_at(data, &["image"]);
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = r#"{
      "showId": "d826bce9-27ec-46d1-89f7-306cc3c0416a",
      "id": "2a92b283-1a75-4ad8-8396-499c641de0d9",
      "url": "https://sphinx.acast.com/sparpodcast/2.raggarmordet-rosterurdetforflutna/media.mp3",
      "contentLength": 44269737,
      "contentType": "audio/mpeg",
      "title": "2. Raggarmordet - Röster ur det förflutna",
      "description": "<p>Spår för kontakt med raggarna från 1979.</p>",
      "image": "https://assets.pippa.io/shows/616ebe1886d7b1398620b943/616ebe33c7e6e70013cae7da.jpg",
      "publishDate": "2016-10-24T17:25:00.000Z",
      "duration": 2766,
      "season": 4,
      "episode": 2,
      "show": {"author": "Third Ear Studio", "title": "Spår"}
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://shows.acast.com/sparpodcast/episodes/2.raggarmordet-rosterurdetforflutna",
            "https://www.acast.com/sparpodcast/2.raggarmordet-rosterurdetforflutna",
            "https://embed.acast.com/adambuxton/ep.12-adam-joeschristmaspodcast2015",
            "https://play.acast.com/s/rattegangspodden/s04e09styckmordetihelenelund-del2-2",
        ] {
            assert!(AcastExtractor.suitable(url), "{url}");
        }
        assert!(!AcastExtractor.suitable("https://shows.acast.com/sparpodcast"));
        assert!(!AcastExtractor.suitable("https://example.com/a/b"));
    }

    #[test]
    fn splits_channel_and_episode() {
        assert_eq!(
            episode_parts("https://shows.acast.com/sparpodcast/episodes/2.raggarmordet"),
            Some(("sparpodcast".to_string(), "2.raggarmordet".to_string()))
        );
        assert_eq!(
            episode_parts("https://play.acast.com/s/rattegangspodden/s04e09"),
            Some(("rattegangspodden".to_string(), "s04e09".to_string()))
        );
    }

    #[test]
    fn parses_episode() {
        let data: Value = serde_json::from_str(DATA).unwrap();
        let info = parse_episode(
            &data,
            "2.raggarmordet-rosterurdetforflutna",
            "https://shows.acast.com/sparpodcast/episodes/2.raggarmordet-rosterurdetforflutna",
        )
        .expect("info");
        assert_eq!(info.id, "2a92b283-1a75-4ad8-8396-499c641de0d9");
        assert_eq!(info.title, "2. Raggarmordet - Röster ur det förflutna");
        assert_eq!(info.uploader.as_deref(), Some("Third Ear Studio"));
        assert_eq!(info.duration, Some(2766.0));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.ext, "mp3");
        assert_eq!(format.filesize, Some(44269737));
        assert!(format.is_audio_only());
        assert_eq!(
            info.description.as_deref(),
            Some("Spår för kontakt med raggarna från 1979.")
        );
    }

    #[test]
    fn missing_media_is_an_error() {
        let data: Value = serde_json::from_str(r#"{"id": "x"}"#).unwrap();
        let err = parse_episode(&data, "x", "https://shows.acast.com/c/episodes/x").unwrap_err();
        assert!(err.to_string().contains("no media URL"));
    }
}
