//! Sveriges Radio episodes.
//!
//! Ported from `yt_dlp/extractor/sverigesradio.py`
//! (`SverigesRadioEpisodeIE._real_extract`). Upstream asks the
//! `sida/playerajax/audiometadata` and `getaudiourl` endpoints for three
//! bitrate variants; those endpoints now answer Akamai `403` for non-browser
//! clients from this network, so the port reads the site's public v2 episode
//! JSON instead (`api.sr.se/api/v2/episodes/get`). It returns the podcast MP3,
//! duration, programme name and artwork.
//!
//! Only numeric `/avsnitt/{id}` URLs are handled. Slug URLs need the blocked
//! HTML page to resolve the id, and the `artikel`/`gruppsida` publication
//! extractor has no working public JSON route.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, path_segments, text_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, path_ext};

pub struct SverigesRadioExtractor;

impl Extractor for SverigesRadioExtractor {
    fn key(&self) -> &'static str {
        "sverigesradio"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let episode_id = episode_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Sveriges Radio episode URL: {url}")))?;
        let payload = get_json(
            ctx,
            &format!("https://api.sr.se/api/v2/episodes/get?id={episode_id}&format=json"),
            &[("Accept", "application/json")],
            "Sveriges Radio episode JSON",
        )?;
        parse_episode(&payload, &episode_id, url)
    }
}

/// Numeric id from `sverigesradio.se[/sida]/avsnitt/{id}`.
pub fn episode_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "sverigesradio.se") {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = match segments.as_slice() {
        [avsnitt, id, ..] if avsnitt.as_str() == "avsnitt" => id,
        [sida, avsnitt, id, ..] if sida.as_str() == "sida" && avsnitt.as_str() == "avsnitt" => id,
        _ => return None,
    };
    (!id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())).then(|| id.clone())
}

/// Map the v2 episode JSON onto `Info`.
pub fn parse_episode(payload: &Value, episode_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let episode = at(payload, &["episode"])
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Sveriges Radio response for {episode_id} has no `episode`"
            ))
        })?;

    let podfile = at(episode, &["listenpodfile"])
        .filter(|value| value.is_object())
        .or_else(|| at(episode, &["downloadpodfile"]).filter(|value| value.is_object()))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Sveriges Radio episode {episode_id} has no podcast file"
            ))
        })?;
    let audio_url = text_at(podfile, &["url"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Sveriges Radio episode {episode_id} has no podcast URL"
            ))
        })?;
    let ext = path_ext(&audio_url).unwrap_or_else(|| "mp3".to_string());
    let filesize = u64_at(podfile, &["filesizeinbytes"]);
    let duration = f64_at(podfile, &["duration"]).or_else(|| f64_at(episode, &["duration"]));

    let mut info = Info::new("sverigesradio", webpage_url);
    info.id = episode_id.to_string();
    info.title = text_at(episode, &["title"])
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| episode_id.to_string());
    info.description = text_at(episode, &["description"]).filter(|text| !text.is_empty());
    info.duration = duration;
    info.thumbnail = text_at(episode, &["imageurl"]).filter(|url| url.starts_with("http"));
    info.uploader = at(episode, &["program"])
        .and_then(|program| text_at(program, &["name"]))
        .filter(|name| !name.is_empty());
    info.ext = Some(ext.clone());
    info.formats = vec![Format {
        format_id: "audio".into(),
        url: audio_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(super::audio_codec(&ext).into()),
        filesize,
        ..Default::default()
    }];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAYLOAD: &str = r#"{
      "episode": {
        "id": 1140922,
        "title": "Metoo och valen",
        "description": "Om en rosa vag, feminazis och ifragasatta rattigheter.",
        "url": "https://www.sverigesradio.se/avsnitt/1140922",
        "program": {"id": 1300, "name": "Konflikt"},
        "imageurl": "https://static-cdn.sr.se/images/1300/a03cb663.jpg?preset=api-default-square",
        "listenpodfile": {
          "id": 6619524,
          "duration": 3307,
          "filesizeinbytes": 52942983,
          "url": "https://static-cdn.sr.se/laddahem/podradio/mp/p1_konflikt/2018/09/p1_konflikt_20180901_0903_5b881fe0.mp3"
        },
        "downloadpodfile": null
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://sverigesradio.se/avsnitt/1140922?programid=1300",
            "https://www.sverigesradio.se/avsnitt/2160416",
            "https://sverigesradio.se/sida/avsnitt/1140922",
        ] {
            assert!(SverigesRadioExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://sverigesradio.se/avsnitt/p4-live-med-first-aid-kit",
            "https://sverigesradio.se/artikel/tysk-fotbollsfeber",
            "https://sverigesradio.se/sida/artikel.aspx?programid=83&artikel=7038546",
            "https://example.com/avsnitt/1140922",
        ] {
            assert!(!SverigesRadioExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_episode_and_podcast_file() {
        let payload: Value = serde_json::from_str(PAYLOAD).unwrap();
        let info = parse_episode(
            &payload,
            "1140922",
            "https://sverigesradio.se/avsnitt/1140922",
        )
        .expect("info");
        assert_eq!(info.id, "1140922");
        assert_eq!(info.title, "Metoo och valen");
        assert_eq!(info.duration, Some(3307.0));
        assert_eq!(info.uploader.as_deref(), Some("Konflikt"));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        let format = &info.formats[0];
        assert!(format
            .url
            .ends_with("p1_konflikt_20180901_0903_5b881fe0.mp3"));
        assert_eq!(format.filesize, Some(52_942_983));
        assert_eq!(format.vcodec.as_deref(), Some("none"));
        assert_eq!(format.acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn download_podfile_is_used_as_fallback() {
        let payload = serde_json::json!({
          "episode": {
            "title": "x",
            "downloadpodfile": {"duration": 5, "url": "https://static-cdn.sr.se/a.mp3"}
          }
        });
        let info = parse_episode(&payload, "1", "https://sverigesradio.se/avsnitt/1").unwrap();
        assert_eq!(info.duration, Some(5.0));
        assert_eq!(info.formats[0].url, "https://static-cdn.sr.se/a.mp3");
    }

    #[test]
    fn missing_podfile_is_an_error() {
        let payload = serde_json::json!({"episode": {"title": "x"}});
        let err = parse_episode(&payload, "1", "https://x.test").unwrap_err();
        assert!(err.to_string().contains("podcast file"));
    }
}
