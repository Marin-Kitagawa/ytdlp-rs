//! iHeartRadio podcast episodes.
//!
//! Ported from `yt_dlp/extractor/iheart.py` (`IHeartRadioIE._real_extract`).
//! The public podcast API (`api.iheart.com/api/v3/podcast/episodes/{id}`)
//! returns the episode JSON without login. `mediaUrl` is often wrapped in
//! Podtrac tracking prefixes, which `clean_podcast_url` strips.
//!
//! Podcast show pages are playlist extractors upstream and are not ported.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, path_segments, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{clean_podcast_url, get_json, path_ext};

pub struct IheartRadioExtractor;

impl Extractor for IheartRadioExtractor {
    fn key(&self) -> &'static str {
        "iheartradio"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let episode_id =
            episode_id(url).ok_or_else(|| Error::NoMedia(format!("not an iHeart URL: {url}")))?;
        let payload = get_json(
            ctx,
            &format!("https://api.iheart.com/api/v3/podcast/episodes/{episode_id}"),
            &[("Accept", "application/json")],
            "iHeart episode JSON",
        )?;
        parse_episode(&payload, &episode_id, url)
    }
}

/// Episode id is the trailing number of the final path segment:
/// `/podcast/{show}/episode/{display-id}-{id}`.
pub fn episode_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "iheart.com") && !host_is(&parsed, "iheartpodcastnetwork.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 4 || segments[0] != "podcast" || segments[2] != "episode" {
        return None;
    }
    let tail = segments.last()?;
    let (_, id) = tail.rsplit_once('-')?;
    (!id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())).then(|| id.to_string())
}

/// Map the API episode object onto `Info`.
pub fn parse_episode(payload: &Value, episode_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let episode = at(payload, &["episode"])
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!("iHeart response for {episode_id} has no `episode`"))
        })?;

    let media_url = text_at(episode, &["mediaUrl"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("iHeart episode {episode_id} has no `mediaUrl`")))?;
    let media_url = clean_podcast_url(&media_url);
    let ext = path_ext(&media_url).unwrap_or_else(|| "mp3".to_string());

    let mut info = Info::new("iheartradio", webpage_url);
    info.id = episode_id.to_string();
    info.title = text_at(episode, &["title"])
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| episode_id.to_string());
    info.description = text_at(episode, &["description"])
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());
    info.duration = f64_at(episode, &["duration"]);
    info.thumbnail = text_at(episode, &["imageUrl"]).filter(|url| url.starts_with("http"));
    info.ext = Some(ext.clone());
    info.formats = vec![Format {
        format_id: "audio".into(),
        url: media_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(super::audio_codec(&ext).into()),
        ..Default::default()
    }];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAYLOAD: &str = r#"{
      "episode": {
        "id": 70346499,
        "title": "Part One: Alexander Lukashenko: The Dictator of Belarus",
        "description": "<p>Robert is joined by Garrison Davis.</p><p><strong>FOOTNOTES</strong></p>",
        "mediaUrl": "https://podtrac.com/pts/redirect.mp3/pscrb.fm/rss/p/traffic.omny.fm/d/clips/x/audio.mp3?utm_source=Podcast&source=iheart",
        "duration": 3826,
        "startDate": 1597730400000,
        "imageUrl": "https://i.iheart.com/v3/url/aHR0cHM6Ly94LmpwZw"
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.iheart.com/podcast/105-behind-the-bastards-29236323/episode/part-one-alexander-lukashenko-the-dictator-70346499/?embed=true",
            "http://iheart.com/podcast/1119-it-could-happen-here-30717896/episode/x-12345",
            "https://iheartpodcastnetwork.com/podcast/105-stuff-you-should-know-26940277/episode/x-1",
        ] {
            assert!(IheartRadioExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.iheart.com/podcast/1119-it-could-happen-here-30717896/",
            "https://www.iheart.com/podcast/105-show/episode/part-one",
            "https://example.com/podcast/105-show/episode/x-1",
        ] {
            assert!(!IheartRadioExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_episode_and_cleans_tracking_url() {
        let payload: Value = serde_json::from_str(PAYLOAD).unwrap();
        let info = parse_episode(
            &payload,
            "70346499",
            "https://www.iheart.com/podcast/105-behind-the-bastards-29236323/episode/part-one-70346499/",
        )
        .expect("info");
        assert_eq!(info.id, "70346499");
        assert_eq!(
            info.title,
            "Part One: Alexander Lukashenko: The Dictator of Belarus"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("Robert is joined by Garrison Davis. FOOTNOTES")
        );
        assert_eq!(info.duration, Some(3826.0));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        let format = &info.formats[0];
        assert_eq!(
            format.url,
            "https://traffic.omny.fm/d/clips/x/audio.mp3?utm_source=Podcast&source=iheart"
        );
        assert_eq!(format.vcodec.as_deref(), Some("none"));
        assert_eq!(format.acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn missing_media_url_is_an_error() {
        let payload = serde_json::json!({"episode": {"title": "x"}});
        let err = parse_episode(&payload, "1", "https://x.test").unwrap_err();
        assert!(err.to_string().contains("mediaUrl"));
    }

    #[test]
    fn missing_episode_is_an_error() {
        let err = parse_episode(&serde_json::json!({}), "1", "https://x.test").unwrap_err();
        assert!(err.to_string().contains("episode"));
    }
}
