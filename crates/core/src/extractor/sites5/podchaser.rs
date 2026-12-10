//! Podchaser podcast episodes.
//!
//! Ported from `yt_dlp/extractor/podchaser.py` (`PodchaserIE._real_extract`):
//! the public API at `https://api.podchaser.com` returns the podcast object and
//! `podcasts/{podcast}/episodes/{episode}/player_ids` returns the episode with
//! its `audio_url`. Bare podcast URLs are paged playlists and are out of scope;
//! only episode URLs are handled.

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_is, path_segments, strip_html, text_at};
use crate::extractor::sites3::media_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::audio_codec;

const API_BASE: &str = "https://api.podchaser.com";

pub struct PodchaserExtractor;

impl Extractor for PodchaserExtractor {
    fn key(&self) -> &'static str {
        "podchaser"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (podcast_id, episode_id) = episode_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Podchaser episode URL: {url}")))?;

        let podcast_url = format!("{API_BASE}/podcasts/{podcast_id}");
        let podcast =
            crate::extractor::sites::fetch_json(ctx, &podcast_url, "Podchaser podcast API")?;
        let episode_url =
            format!("{API_BASE}/podcasts/{podcast_id}/episodes/{episode_id}/player_ids");
        let episode =
            crate::extractor::sites::fetch_json(ctx, &episode_url, "Podchaser episode API")?;
        parse_episode(&episode, &podcast, &episode_id, url)
    }
}

/// Split a Podchaser episode URL into `(podcast_id, episode_id)`.
///
/// Shape (upstream `_VALID_URL` minus the bare-podcast branch):
/// `https://www.podchaser.com/podcasts/{slug}-{podcast_id}/episodes/{slug}-{episode_id}`
fn episode_parts(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "podchaser.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 4 || segments[0] != "podcasts" || segments[2] != "episodes" {
        return None;
    }
    let podcast_id = trailing_digits(&segments[1])?;
    let episode_id = trailing_digits(&segments[3])?;
    Some((podcast_id, episode_id))
}

fn trailing_digits(slug: &str) -> Option<String> {
    let digits: String = slug
        .chars()
        .rev()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (!digits.is_empty()).then_some(digits)
}

/// Map the podcast and episode API objects onto `Info`.
pub fn parse_episode(
    episode: &Value,
    podcast: &Value,
    fallback_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let id = text_at(episode, &["id"]).unwrap_or_else(|| fallback_id.to_string());
    let audio_url = text_at(episode, &["audio_url"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Podchaser episode {id} has no audio_url (it may be a trailer or members-only)"
            ))
        })?;
    let ext = media_ext(&audio_url, "mp3");

    let format = Format {
        format_id: ext.clone(),
        url: audio_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(audio_codec(&ext)),
        ..Default::default()
    };

    let description = text_at(episode, &["description"])
        .filter(|text| !text.is_empty())
        .or_else(|| {
            text_at(episode, &["description_sanitized"])
                .map(|text| strip_html(&text))
                .filter(|text| !text.is_empty())
        });

    let mut info = Info::new("podchaser", webpage_url);
    info.id = id;
    info.title = text_at(episode, &["title"]).unwrap_or_else(|| "Podchaser episode".into());
    info.description = description;
    info.uploader = text_at(podcast, &["itunes_author"]).or_else(|| text_at(podcast, &["title"]));
    info.duration = f64_at(episode, &["length"]);
    info.thumbnail = text_at(episode, &["image_url"])
        .filter(|url| url.starts_with("http"))
        .or_else(|| text_at(podcast, &["image_url"]).filter(|url| url.starts_with("http")));
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PODCAST: &str = r#"{
      "id": 36924,
      "title": "The Adam Friedland Show",
      "itunes_author": "The Adam Friedland Show",
      "image_url": "https://megaphone.imgix.net/podcasts/fixture.png",
      "slug": "the-adam-friedland-show"
    }"#;

    const EPISODE: &str = r#"{
      "id": 104365585,
      "podcast_id": 36924,
      "title": "Ep. 285 – freeze me off",
      "air_date": "2021-11-10 08:00:59",
      "length": 3798,
      "image_url": "https://megaphone.imgix.net/podcasts/episode.jpg",
      "audio_url": "https://traffic.megaphone.fm/IMP7060459040.mp3?updated=1753746806",
      "description": "cam ahn",
      "slug": "ep-285-freeze-me-off"
    }"#;

    #[test]
    fn url_matching() {
        assert!(PodchaserExtractor.suitable(
            "https://www.podchaser.com/podcasts/cum-town-36924/episodes/ep-285-freeze-me-off-104365585"
        ));
        assert!(PodchaserExtractor.suitable(
            "https://podchaser.com/podcasts/the-bone-zone-28853/episodes/an-episode-123"
        ));
        // Bare podcast and episode-list pages are playlists.
        assert!(
            !PodchaserExtractor.suitable("https://www.podchaser.com/podcasts/the-bone-zone-28853")
        );
        assert!(!PodchaserExtractor.suitable(
            "https://www.podchaser.com/podcasts/sean-carrolls-mindscape-scienc-699349/episodes"
        ));
        assert!(!PodchaserExtractor.suitable("https://example.com/podcasts/x-1/episodes/y-2"));
    }

    #[test]
    fn splits_ids() {
        assert_eq!(
            episode_parts(
                "https://www.podchaser.com/podcasts/cum-town-36924/episodes/ep-285-freeze-me-off-104365585"
            ),
            Some(("36924".to_string(), "104365585".to_string()))
        );
    }

    #[test]
    fn parses_episode() {
        let episode: Value = serde_json::from_str(EPISODE).unwrap();
        let podcast: Value = serde_json::from_str(PODCAST).unwrap();
        let info = parse_episode(
            &episode,
            &podcast,
            "104365585",
            "https://www.podchaser.com/podcasts/cum-town-36924/episodes/ep-285-freeze-me-off-104365585",
        )
        .expect("info");
        assert_eq!(info.id, "104365585");
        assert_eq!(info.title, "Ep. 285 – freeze me off");
        assert_eq!(info.uploader.as_deref(), Some("The Adam Friedland Show"));
        assert_eq!(info.duration, Some(3798.0));
        assert_eq!(info.description.as_deref(), Some("cam ahn"));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert!(format.is_audio_only());
        assert_eq!(format.ext, "mp3");
        assert_eq!(format.acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn missing_audio_is_an_error() {
        let episode: Value = serde_json::from_str(r#"{"id": 5, "title": "x"}"#).unwrap();
        let podcast: Value = serde_json::from_str(PODCAST).unwrap();
        let err = parse_episode(
            &episode,
            &podcast,
            "5",
            "https://www.podchaser.com/podcasts/x-1/episodes/y-5",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no audio_url"));
    }
}
