//! RÚV (Iceland's public broadcaster) `spila` episode pages.
//!
//! Ported from `yt_dlp/extractor/ruv.py` (`RuvSpilaIE._real_extract`). The page
//! is a JavaScript shell, so the extractor asks the public GraphQL endpoint for
//! the series and the requested episode:
//!
//! ```text
//! POST https://www.ruv.is/gql/  {"query": "{ Program(id: 38532) { ... } }"}
//! ```
//!
//! The upstream extractor sends the same query as a GET parameter; the current
//! endpoint only honours the query when it is POSTed as JSON (GET returns a
//! stale default program), so the transport is adapted while the query and the
//! field mapping stay the same.
//!
//! `RuvIE` (Sarpurinn) is not ported: `ruv.is/sarpurinn/...` now redirects to
//! the `sjonvarp` shell and the `video.src` assignment it reads is gone.

use serde_json::{json, Value};

use crate::extractor::sites::{host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{manifest_format, post_json, url_ext};

const GQL_URL: &str = "https://www.ruv.is/gql/";

pub struct RuvSpilaExtractor;

impl Extractor for RuvSpilaExtractor {
    fn key(&self) -> &'static str {
        "ruv:spila"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_ids(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (series_id, display_id) = episode_ids(url)
            .ok_or_else(|| Error::NoMedia(format!("not a RÚV spila page: {url}")))?;
        let query = episode_query(&series_id, &display_id);
        let body = json!({ "query": query }).to_string();
        let root = post_json(ctx, GQL_URL, &body, &[], "RÚV GraphQL response")?;
        parse_program(&root, &display_id, url)
    }
}

/// `(series_id, episode_id)` from
/// `ruv.is/{sjonvarp,utvarp,krakkaruv,ungruv}/spila/.../{series_id}/{episode_id}`.
pub fn episode_ids(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "ruv.is") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 5 {
        return None;
    }
    if !matches!(
        segments[0].as_str(),
        "sjonvarp" | "utvarp" | "krakkaruv" | "ungruv"
    ) || segments[1] != "spila"
    {
        return None;
    }
    let series_id = &segments[segments.len() - 2];
    let display_id = &segments[segments.len() - 1];
    if !series_id.chars().all(|ch| ch.is_ascii_digit()) || series_id.is_empty() {
        return None;
    }
    if display_id.is_empty()
        || !display_id
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit())
    {
        return None;
    }
    Some((series_id.clone(), display_id.clone()))
}

/// The upstream GraphQL document, with the ids substituted.
pub fn episode_query(series_id: &str, display_id: &str) -> String {
    format!(
        r#"{{ Program(id: {series_id}){{ title image description short_description episodes(id: {{value: "{display_id}"}}) {{ rating title duration file image firstrun description subtitles {{ name value }} clips {{ time text }} }} }} }}"#
    )
}

/// Map the `data.Program` response onto `Info`.
pub fn parse_program(root: &Value, display_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let program = root
        .get("data")
        .and_then(|value| value.get("Program"))
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!("RÚV GraphQL returned no program for {display_id}"))
        })?;
    let episode = program
        .get("episodes")
        .and_then(Value::as_array)
        .and_then(|episodes| episodes.first())
        .ok_or_else(|| Error::NoMedia(format!("RÚV program has no episode {display_id}")))?;

    let file = episode
        .get("file")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("RÚV episode {display_id} has no media file")))?;

    let title = episode
        .get("title")
        .and_then(Value::as_str)
        .filter(|title| !title.trim().is_empty())
        .or_else(|| program.get("title").and_then(Value::as_str))
        .unwrap_or(display_id)
        .to_string();
    let description = non_empty(episode.get("description"))
        .or_else(|| non_empty(program.get("description")))
        .or_else(|| non_empty(program.get("short_description")));
    let duration = episode.get("duration").and_then(Value::as_f64);
    let thumbnail = episode
        .get("image")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(|url| url.replace("$$IMAGESIZE$$", "1960"));

    let formats = vec![media_format(file, display_id)];
    let ext = formats.first().map(|format| format.ext.clone());

    let mut info = Info::new("ruv:spila", webpage_url);
    info.id = display_id.to_string();
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = ext;
    info.formats = formats;
    Ok(info)
}

fn media_format(url: &str, display_id: &str) -> Format {
    let ext = url_ext(url).unwrap_or_else(|| "mp4".to_string());
    if ext == "m3u8" {
        return manifest_format("hls", url, "m3u8_native", "mp4");
    }
    let audio = matches!(ext.as_str(), "mp3" | "m4a" | "aac");
    Format {
        format_id: format!("{display_id}-{ext}"),
        url: url.to_string(),
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: audio.then(|| "none".to_string()),
        acodec: audio.then(|| ext.clone()),
        ..Default::default()
    }
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: &str = r#"{
      "data": {
        "Program": {
          "title": "Kiljan",
          "image": "https://myndir.ruv.is/series.jpg",
          "description": "Bókmenntaþáttur.",
          "short_description": null,
          "episodes": [{
            "title": "9. des. 2026",
            "duration": 3021,
            "file": "https://ruv-vod.akamaized.net/opid/5499937-6L4ACT/5499937-6L4ACT.m3u8",
            "image": "https://myndir.ruv.is/$$IMAGESIZE$$/episode.jpg",
            "firstrun": "2026-12-09T20:15:00",
            "description": "Meðal gesta er Vilborg Davíðsdóttir.",
            "rating": 0
          }]
        }
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.ruv.is/sjonvarp/spila/ithrottir/30657/9jcnd4",
            "https://www.ruv.is/utvarp/spila/i-ljosi-sogunnar/23795/7hqkre",
            "https://www.ruv.is/ungruv/spila/ungruv/28046/8beuph",
            "https://www.ruv.is/krakkaruv/spila/krakkafrettir/30712/9jbgb0",
            "https://ruv.is/sjonvarp/spila/kiljan/38532/bff12b",
        ] {
            assert!(RuvSpilaExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.ruv.is/",
            "https://www.ruv.is/sjonvarp/spila/ithrottir/30657",
            "https://www.ruv.is/sjonvarp/spila/ithrottir/abc/9jcnd4",
            "https://example.com/sjonvarp/spila/x/30657/9jcnd4",
        ] {
            assert!(!RuvSpilaExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_episode_and_hls() {
        let root: Value = serde_json::from_str(PROGRAM).unwrap();
        let info = parse_program(
            &root,
            "bff12b",
            "https://www.ruv.is/sjonvarp/spila/kiljan/38532/bff12b",
        )
        .expect("info");
        assert_eq!(info.id, "bff12b");
        assert_eq!(info.title, "9. des. 2026");
        assert_eq!(info.duration, Some(3021.0));
        assert_eq!(
            info.description.as_deref(),
            Some("Meðal gesta er Vilborg Davíðsdóttir.")
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://myndir.ruv.is/1960/episode.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn parses_audio_file_as_audio_only() {
        let mut root: Value = serde_json::from_str(PROGRAM).unwrap();
        root["data"]["Program"]["episodes"][0]["file"] =
            Value::String("https://ruv-vod.akamaized.net/x/episode.mp3".into());
        let info = parse_program(
            &root,
            "7hqkre",
            "https://www.ruv.is/utvarp/spila/x/1/7hqkre",
        )
        .expect("info");
        assert_eq!(info.formats[0].ext, "mp3");
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
        assert!(info.formats[0].is_audio_only());
    }

    #[test]
    fn empty_episode_list_is_an_error() {
        let root = serde_json::json!({"data": {"Program": {"title": "X", "episodes": []}}});
        let err = parse_program(&root, "x", "https://www.ruv.is/sjonvarp/spila/x/1/x").unwrap_err();
        assert!(err.to_string().contains("has no episode"));
    }

    #[test]
    fn query_embeds_ids() {
        let query = episode_query("38532", "bff12b");
        assert!(query.contains("Program(id: 38532)"));
        assert!(query.contains(r#"episodes(id: {value: "bff12b"})"#));
    }
}
