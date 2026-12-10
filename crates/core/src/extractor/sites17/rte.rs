//! RTÉ television and radio.
//!
//! Ported from `yt_dlp/extractor/rte.py` (`RteBaseIE._real_extract`). The show
//! metadata and stream locations live in a public playlist JSON document:
//!
//! - `feeds.rasset.ie/rteavgen/player/playlist?...&showId={id}`
//! - `www.rte.ie/rteavgen/getplaylist/?type=web&format=json&id={id}` (fallback)
//!
//! The string values in that JSON are XML-escaped, and `media:group` carries
//! `hls_server` + `hls_url`. RTMP, RTMPE and HDS variants are dropped because
//! the engine cannot download them; HLS is emitted as a manifest format.
//!
//! Live probe: the fallback endpoint answers with the expected show document,
//! but `cdn.rasset.ie` answers `403` for manifests from outside Ireland - the
//! same georestriction upstream reports. The legacy `/player/...` page URLs
//! also redirect to `/player/`, yet the show id in the URL is all the API
//! needs.

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_is, html_unescape, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_json, manifest_format};

const ENDPOINTS: [&str; 2] = [
    "https://feeds.rasset.ie/rteavgen/player/playlist?type=iptv&format=json&showId=",
    "https://www.rte.ie/rteavgen/getplaylist/?type=web&format=json&id=",
];

pub struct RteExtractor;

impl Extractor for RteExtractor {
    fn key(&self) -> &'static str {
        "rte"
    }

    fn suitable(&self, url: &str) -> bool {
        show_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            show_id(url).ok_or_else(|| Error::NoMedia(format!("not an RTÉ player URL: {url}")))?;
        extract_show(ctx, &id, url, false)
    }
}

pub struct RteRadioExtractor;

impl Extractor for RteRadioExtractor {
    fn key(&self) -> &'static str {
        "rte:radio"
    }

    fn suitable(&self, url: &str) -> bool {
        radio_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            radio_id(url).ok_or_else(|| Error::NoMedia(format!("not an RTÉ radio URL: {url}")))?;
        extract_show(ctx, &id, url, true)
    }
}

/// Id from `rte.ie/player/{ie|en}/show/{slug}/{id}`.
pub fn show_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "rte.ie") {
        return None;
    }
    let segments = path_segments(&parsed);
    let [player, locale, show, _slug, id, ..] = segments.as_slice() else {
        return None;
    };
    if player != "player"
        || !(2..=3).contains(&locale.chars().count())
        || show != "show"
        || !id.chars().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    Some(id.clone())
}

/// Id from the Radioplayer specifier in the URL fragment:
/// `#!rii=16:10507902:2414:...` or `#!rii=b16_3250678_8861_...`.
pub fn radio_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "rte.ie") {
        return None;
    }
    if !parsed.path().ends_with("/radioplayer/rteradioweb.html") {
        return None;
    }
    let fragment = parsed.fragment()?;
    let spec = fragment.split_once("rii=")?.1;
    let spec = spec.strip_prefix('b').unwrap_or(spec);
    let digits = spec.chars().take_while(char::is_ascii_digit).count();
    let rest = &spec[digits..];
    let rest = rest
        .strip_prefix("%3A")
        .or_else(|| rest.strip_prefix("%5F"))
        .or_else(|| rest.strip_prefix(':'))
        .or_else(|| rest.strip_prefix('_'))?;
    let id: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (!id.is_empty()).then_some(id)
}

fn extract_show(ctx: &Ctx, id: &str, webpage_url: &str, audio_only: bool) -> Result<Info, Error> {
    let mut merged: Option<Info> = None;
    let mut last_error: Option<Error> = None;

    for endpoint in ENDPOINTS {
        match get_json(ctx, &format!("{endpoint}{id}"), &[], "RTÉ playlist JSON") {
            Ok(data) => {
                let Some(show) = data
                    .get("shows")
                    .and_then(Value::as_array)
                    .and_then(|shows| shows.first())
                else {
                    continue;
                };
                let (meta, formats) = parse_show(show, id, webpage_url, audio_only);
                match merged.as_mut() {
                    Some(info) => info.formats.extend(formats),
                    None => merged = Some(Info { formats, ..meta }),
                }
            }
            Err(err) => last_error = Some(err),
        }
    }

    let mut info = merged.ok_or_else(|| {
        last_error.unwrap_or_else(|| Error::NoMedia(format!("RTÉ show {id} has no metadata")))
    })?;
    if info.formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "RTÉ show {id} has no HLS stream (RTMP/HDS are not supported)"
        )));
    }
    let mut seen = Vec::new();
    info.formats.retain(|format| {
        if seen.contains(&format.url) {
            false
        } else {
            seen.push(format.url.clone());
            true
        }
    });
    Ok(info)
}

/// Split a show document into metadata and HLS formats.
pub fn parse_show(
    show: &Value,
    id: &str,
    webpage_url: &str,
    audio_only: bool,
) -> (Info, Vec<crate::model::Format>) {
    let mut info = Info::new(if audio_only { "rte:radio" } else { "rte" }, webpage_url);
    info.id = id.to_string();
    info.title = text_at(show, &["title"])
        .map(|title| html_unescape(&title))
        .unwrap_or_else(|| id.to_string());
    info.description = text_at(show, &["description"])
        .map(|text| html_unescape(&text))
        .filter(|text| !text.is_empty());
    info.thumbnail = text_at(show, &["thumbnail"]).filter(|url| !url.is_empty());
    info.duration = f64_at(show, &["duration"]).map(|millis| millis / 1000.0);
    info.ext = Some("mp4".into());

    let mut formats = Vec::new();
    let mut seen = Vec::new();
    for group in show
        .get("media:group")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let server = text_at(group, &["hls_server"]).unwrap_or_default();
        let path = text_at(group, &["hls_url"]).unwrap_or_default();
        if server.is_empty() || path.is_empty() {
            continue;
        }
        let url = format!("{server}{path}");
        if !seen.contains(&url) {
            seen.push(url.clone());
            let mut format = manifest_format("hls", url, "m3u8_native", "mp4");
            if audio_only {
                format.vcodec = Some("none".into());
            }
            formats.push(format);
        }
    }

    (info, formats)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOW: &str = r#"{
      "itemid": 10478715,
      "ptitle": "iWitness",
      "title": "iWitness",
      "description": "The spirit of Ireland, one voice and one minute at a time.",
      "thumbnail": "https://www.rte.ie/images/000b3c5a-512.jpg",
      "duration": 60046,
      "published": "2015-10-12T23:56:00",
      "media:group": [{
        "url": "rtmpe://fmsod.rte.ie/rtevod/mp4:/2015/1012/x.mp4",
        "hls_server": "https://cdn.rasset.ie/hls-vod",
        "hls_url": "/2015/1012/x/manifest.m3u8",
        "hds_server": "http://cdn.rasset.ie/hds-vod",
        "hds_url": "/2015/1012/x/manifest.f4m",
        "rte:server": "rtmpe://fmsod.rte.ie/rtevod/"
      }]
    }"#;

    #[test]
    fn television_url_matching() {
        for url in [
            "http://www.rte.ie/player/ie/show/iwitness-862/10478715/",
            "https://rte.ie/player/en/show/some-show/123",
            "http://www.rte.ie/player/ie/show/iwitness-862/10478715/?autoplay=1",
        ] {
            assert!(RteExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.rte.ie/player/",
            "https://www.rte.ie/player/ie/show/iwitness-862/",
            "https://www.rte.ie/radio/utils/radioplayer/rteradioweb.html#!rii=16:10507902:2414:27-12-2015:",
            "https://example.com/player/ie/show/x/1",
        ] {
            assert!(!RteExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn radio_url_matching() {
        for url in [
            "http://www.rte.ie/radio/utils/radioplayer/rteradioweb.html#!rii=16:10507902:2414:27-12-2015:",
            "http://rte.ie/radio/utils/radioplayer/rteradioweb.html#!rii=b16_3250678_8861_06-04-2012_",
            "https://www.rte.ie/radio/utils/radioplayer/rteradioweb.html#!rii=b16%5F3250678%5F8861_06-04-2012_",
        ] {
            assert!(RteRadioExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.rte.ie/player/ie/show/iwitness-862/10478715/",
            "https://www.rte.ie/radio/",
            "https://example.com/radio/utils/radioplayer/rteradioweb.html#!rii=16:10507902",
        ] {
            assert!(!RteRadioExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_show_and_hls() {
        let show: Value = serde_json::from_str(SHOW).unwrap();
        let (info, formats) = parse_show(
            &show,
            "10478715",
            "http://www.rte.ie/player/ie/show/iwitness-862/10478715/",
            false,
        );
        assert_eq!(info.id, "10478715");
        assert_eq!(info.title, "iWitness");
        assert_eq!(info.duration, Some(60.046));
        assert_eq!(formats.len(), 1);
        assert_eq!(formats[0].format_id, "hls");
        assert_eq!(formats[0].protocol, "m3u8_native");
        assert_eq!(
            formats[0].url,
            "https://cdn.rasset.ie/hls-vod/2015/1012/x/manifest.m3u8"
        );
        assert_eq!(formats[0].vcodec, None);
    }

    #[test]
    fn radio_hls_is_audio_only() {
        let show: Value = serde_json::from_str(SHOW).unwrap();
        let (info, formats) = parse_show(&show, "10507902", "https://www.rte.ie/x", true);
        assert_eq!(info.extractor_key, "rte:radio");
        assert_eq!(formats[0].vcodec.as_deref(), Some("none"));
    }

    #[test]
    fn escaped_titles_are_unescaped() {
        let show: Value =
            serde_json::from_str(r#"{"title": "Rock &amp; Roll", "media:group": []}"#).unwrap();
        let (info, formats) = parse_show(&show, "1", "https://www.rte.ie/x", false);
        assert_eq!(info.title, "Rock & Roll");
        assert!(formats.is_empty());
    }
}
