//! S4C Clic (Wales) programme pages.
//!
//! Ported from `yt_dlp/extractor/s4c.py` (`S4CIE._real_extract`). Three public
//! JSON endpoints drive the page:
//!
//! 1. `www.s4c.cymru/df/full_prog_details` — title, billing and duration;
//! 2. `player-api.s4c-cdn.co.uk/player-configuration/prod` — poster, subtitle
//!    tracks and the media `filename`;
//! 3. `player-api.s4c-cdn.co.uk/streaming-urls/prod` — the signed HLS master
//!    playlist (`hls`).
//!
//! Some programmes are geo-restricted to the UK; the `region` query parameter
//! follows the player's `application` value exactly as upstream does. The
//! series page (`S4CSeriesIE`) is a playlist and is not ported because the
//! shared model has no episode list.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{absolute, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_json, manifest_format};

const DETAILS_URL: &str = "https://www.s4c.cymru/df/full_prog_details";
const CONFIG_URL: &str = "https://player-api.s4c-cdn.co.uk/player-configuration/prod";
const STREAMING_URL: &str = "https://player-api.s4c-cdn.co.uk/streaming-urls/prod";

static PROGRAMME_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^https?://(?:www\.)?s4c\.cymru/clic/programme/(\d+)").expect("s4c URL")
});

pub struct S4cExtractor;

impl Extractor for S4cExtractor {
    fn key(&self) -> &'static str {
        "s4c"
    }

    fn suitable(&self, url: &str) -> bool {
        programme_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let programme_id = programme_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an S4C programme: {url}")))?;

        let details = get_json(
            ctx,
            &format!("{DETAILS_URL}?lang=e&programme_id={programme_id}"),
            &[],
            "S4C programme details",
        )
        .ok();

        let config = get_json(
            ctx,
            &format!(
                "{CONFIG_URL}?programme_id={programme_id}&signed=0&lang=en&mode=od&appId=clic&streamName="
            ),
            &[],
            "S4C player config",
        )?;
        let filename = text_at(&config, &["filename"])
            .filter(|name| !name.is_empty())
            .ok_or_else(|| {
                Error::NoMedia(format!(
                    "S4C player config for {programme_id} has no filename"
                ))
            })?;
        let region = if config.get("application").and_then(Value::as_str) == Some("s4chttpl") {
            "UK"
        } else {
            "WW"
        };
        let streaming = get_json(
            ctx,
            &format!(
                "{STREAMING_URL}?mode=od&application=clic&region={region}&extra=false&thirdParty=false&filename={filename}"
            ),
            &[],
            "S4C streaming URLs",
        )?;

        parse_programme(details.as_ref(), &config, &streaming, &programme_id, url)
    }
}

/// Programme id from `s4c.cymru/clic/programme/{digits}`.
pub fn programme_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "s4c.cymru") {
        return None;
    }
    let segments = path_segments(&parsed);
    let captures = PROGRAMME_URL_RE.captures(input.trim())?;
    let id = captures.get(1)?.as_str();
    match segments.as_slice() {
        [clic, programme, ..] if clic == "clic" && programme == "programme" && !id.is_empty() => {
            Some(id.to_string())
        }
        _ => None,
    }
}

/// Map the three JSON documents onto `Info`.
pub fn parse_programme(
    details: Option<&Value>,
    config: &Value,
    streaming: &Value,
    programme_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let hls = text_at(streaming, &["hls"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("S4C programme {programme_id} has no HLS URL")))?;

    let first = details
        .and_then(|value| value.get("full_prog_details"))
        .and_then(Value::as_array)
        .and_then(|items| items.first());

    let title = first
        .and_then(|item| text_at(item, &["programme_title"]))
        .filter(|title| !title.trim().is_empty())
        .or_else(|| text_at(config, &["prog_title"]))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| programme_id.to_string());

    let description = first
        .and_then(|item| text_at(item, &["full_billing"]))
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .or_else(|| {
            first
                .and_then(|item| text_at(item, &["short_billing"]))
                .map(|text| text.trim().to_string())
                .filter(|text| !text.is_empty())
        });

    let duration = first
        .and_then(|item| text_at(item, &["duration"]))
        .and_then(|minutes| minutes.trim().parse::<f64>().ok())
        .map(|minutes| minutes * 60.0)
        .or_else(|| config.get("programmeDuration").and_then(Value::as_f64));

    let thumbnail = text_at(config, &["poster"])
        .filter(|poster| !poster.is_empty())
        .and_then(|poster| absolute(webpage_url, &poster));

    let mut info = Info::new("s4c", webpage_url);
    info.id = programme_id.to_string();
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", hls, "m3u8_native", "mp4")];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAILS: &str = r#"{
      "full_prog_details": [{
        "programme_title": "Uchafbwyntiau",
        "series_title": "Pride Cymru 2024",
        "full_billing": "A look at the highlights of Pride Cymru 2024.",
        "short_billing": "Highlights.",
        "last_tx": "17 July 2024",
        "clic_aired": "1 July 2024",
        "id": "893068169",
        "duration": "15",
        "series_id": "893067960",
        "thumbnail_url": "Pride_2024S4C-P11_Uchafbwyntiau-0608.jpg"
      }],
      "other_progs_in_series": []
    }"#;

    const CONFIG: &str = r#"{
      "mode": "od",
      "progId": "893068169",
      "application": "s4chttpl-ww",
      "series_title": "Pride Cymru 2024",
      "prog_title": "Uchafbwyntiau",
      "programmeDuration": 900,
      "filename": "pride_cymru_2024__uchafbwyntiau_pride_2_r4e07r_00353b2450",
      "poster": "https://www.s4c.cymru/amg/1920x1080/Pride_2024S4C-P11_Uchafbwyntiau-0608.jpg",
      "subtitles": [{"0": "https://www.s4c.cymru/sami/E_A893068368.vtt", "1": "English", "3": "en"}]
    }"#;

    const STREAMING: &str = r#"{
      "cdn": "https://vod-ww.s4c-cdn.co.uk",
      "hls": "https://vod-ww.s4c-cdn.co.uk/pride_cymru_2024__uchafbwyntiau_pride_2_r4e07r_00353b2450/cmaf/pride_cymru_2024__uchafbwyntiau_pride_2_r4e07r_00353b2450.m3u8",
      "dash": "https://vod-ww.s4c-cdn.co.uk/x.mpd"
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.s4c.cymru/clic/programme/893068169",
            "https://s4c.cymru/clic/programme/947426692?x=1",
        ] {
            assert!(S4cExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.s4c.cymru/",
            "https://www.s4c.cymru/clic/series/864982911",
            "https://www.s4c.cymru/clic/programme/abc",
            "https://example.com/clic/programme/893068169",
        ] {
            assert!(!S4cExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_programme_and_hls() {
        let details: Value = serde_json::from_str(DETAILS).unwrap();
        let config: Value = serde_json::from_str(CONFIG).unwrap();
        let streaming: Value = serde_json::from_str(STREAMING).unwrap();
        let info = parse_programme(
            Some(&details),
            &config,
            &streaming,
            "893068169",
            "https://www.s4c.cymru/clic/programme/893068169",
        )
        .expect("info");
        assert_eq!(info.id, "893068169");
        assert_eq!(info.title, "Uchafbwyntiau");
        assert_eq!(
            info.description.as_deref(),
            Some("A look at the highlights of Pride Cymru 2024.")
        );
        assert_eq!(info.duration, Some(900.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://www.s4c.cymru/amg/1920x1080/Pride_2024S4C-P11_Uchafbwyntiau-0608.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn details_are_optional() {
        let config: Value = serde_json::from_str(CONFIG).unwrap();
        let streaming: Value = serde_json::from_str(STREAMING).unwrap();
        let info =
            parse_programme(None, &config, &streaming, "893068169", "https://x").expect("info");
        assert_eq!(info.title, "Uchafbwyntiau");
        assert_eq!(info.duration, Some(900.0));
    }

    #[test]
    fn missing_hls_is_an_error() {
        let config: Value = serde_json::from_str(CONFIG).unwrap();
        let streaming = serde_json::json!({"dash": "https://x.mpd"});
        let err = parse_programme(None, &config, &streaming, "1", "https://x").unwrap_err();
        assert!(err.to_string().contains("no HLS URL"));
    }
}
