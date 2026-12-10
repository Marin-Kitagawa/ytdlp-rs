//! ERTFLIX (ertflix.gr) video on demand.
//!
//! Ported from `yt_dlp/extractor/ertgr.py` (`ERTFlixIE._real_extract`). The
//! public app API takes a `$headers` query parameter (a serialized header
//! bundle) plus either query arguments or a JSON body:
//!
//! 1. `POST /v2/Tile/GetTiles` maps the page tile id (`vod.173258`) to its
//!    codename and metadata;
//! 2. `GET /v1/Player/AcquireContent` returns the media files for that
//!    codename.
//!
//! Only `vod.` tiles are handled: `ser.` pages are series playlists, which the
//! engine's single-video `Info` model cannot represent, and the
//! `ertflix:` codename URL family is not an HTTP URL. Subtitles, season data
//! and the WebTV embed (whose `dvrorigin` path answers `404`) are out of scope.
//!
//! Live probe: both endpoints answer, and the returned HLS/MP4/DASH URLs are
//! present for the probed tile.

use serde_json::{json, Value};

use crate::extractor::sites::{host_is, path_segments, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, manifest_format, post_json, query_string, url_ext};

const API: &str = "https://api.app.ertflix.gr";
const HEADERS_PARAM: &str = r#"{"X-Api-Date-Format":"iso","X-Api-Camel-Case":false}"#;

pub struct ErtFlixExtractor;

impl Extractor for ErtFlixExtractor {
    fn key(&self) -> &'static str {
        "ertflix"
    }

    fn suitable(&self, url: &str) -> bool {
        tile_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            tile_id(url).ok_or_else(|| Error::NoMedia(format!("not an ERTFLIX VOD URL: {url}")))?;

        let tiles = tiles_api(ctx, &id)?;
        let tile = select_tile(&tiles, &id)?;
        let codename = text_at(tile, &["Codename"])
            .ok_or_else(|| Error::NoMedia(format!("ERTFLIX tile {id} has no codename")))?;
        if !tile
            .get("HasPlayableStream")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            return Err(Error::NoMedia(format!(
                "ERTFLIX tile {id} has no playable stream"
            )));
        }

        let media = player_api(ctx, &codename)?;
        let formats = parse_formats(&media);
        if formats.is_empty() {
            return Err(Error::NoMedia(format!(
                "ERTFLIX video {codename} has no playable format"
            )));
        }
        Ok(parse_tile(tile, &id, formats, url))
    }
}

/// `vod.123456` prefix of `ertflix.gr/(.../)vod/vod.123456-slug`.
pub fn tile_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "ertflix.gr") {
        return None;
    }
    let segments = path_segments(&parsed);
    let position = segments.iter().position(|segment| segment == "vod")?;
    let candidate = segments.get(position + 1)?;
    let head = candidate.split('-').next().unwrap_or(candidate);
    let (prefix, number) = head.split_once('.')?;
    (prefix == "vod" && !number.is_empty() && number.chars().all(|ch| ch.is_ascii_digit()))
        .then(|| head.to_string())
}

fn headers_query(extra: &[(&str, &str)]) -> String {
    let mut pairs = vec![("$headers", HEADERS_PARAM)];
    pairs.extend_from_slice(extra);
    query_string(&pairs)
}

fn tiles_api(ctx: &Ctx, tile_id: &str) -> Result<Value, Error> {
    let url = format!("{API}/v2/Tile/GetTiles?{}", headers_query(&[]));
    let body = json!({
        "platformCodename": "www",
        "RequestedTiles": [{"Id": tile_id}],
    });
    let response = post_json(
        ctx,
        &url,
        &body,
        &[("Content-Type", "application/json;charset=utf-8")],
        "ERTFLIX tiles API",
    )?;
    check_success(&response, "ERTFLIX tiles API")?;
    Ok(response)
}

fn player_api(ctx: &Ctx, codename: &str) -> Result<Value, Error> {
    let url = format!(
        "{API}/v1/Player/AcquireContent?{}",
        headers_query(&[("platformCodename", "www"), ("codename", codename)])
    );
    let response = get_json(
        ctx,
        &url,
        &[("Accept", "application/json")],
        "ERTFLIX player API",
    )?;
    check_success(&response, "ERTFLIX player API")?;
    Ok(response)
}

fn check_success(response: &Value, what: &str) -> Result<(), Error> {
    if response
        .get("Result")
        .and_then(|result| result.get("Success"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        Ok(())
    } else {
        Err(Error::NoMedia(format!(
            "{what} reported an unsuccessful result"
        )))
    }
}

/// Pick the requested tile from a `GetTiles` response.
pub fn select_tile<'a>(response: &'a Value, tile_id: &str) -> Result<&'a Value, Error> {
    response
        .get("Tiles")
        .and_then(Value::as_array)
        .and_then(|tiles| {
            tiles
                .iter()
                .find(|tile| text_at(tile, &["Id"]).as_deref() == Some(tile_id))
        })
        .ok_or_else(|| Error::NoMedia(format!("ERTFLIX returned no tile {tile_id}")))
}

/// HLS/DASH/progressive formats from a `Player/AcquireContent` response.
pub fn parse_formats(media: &Value) -> Vec<Format> {
    let mut formats = Vec::new();
    let mut seen = Vec::new();
    for file in media
        .get("MediaFiles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if text_at(file, &["RoleCodename"]).as_deref() != Some("main") {
            continue;
        }
        for source in file
            .get("Formats")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            let Some(url) = text_at(source, &["Url"]).filter(|url| url.starts_with("http")) else {
                continue;
            };
            if seen.contains(&url) {
                continue;
            }
            seen.push(url.clone());
            match url_ext(&url).as_deref() {
                Some("m3u8") => {
                    formats.push(manifest_format("hls", url, "m3u8_native", "mp4"));
                }
                Some("mpd") => {
                    formats.push(manifest_format("dash", url, "http_dash_segments", "mp4"));
                }
                ext => {
                    let ext = ext.unwrap_or("mp4").to_string();
                    formats.push(Format {
                        format_id: text_at(file, &["Id"]).unwrap_or_else(|| ext.clone()),
                        url,
                        ext,
                        protocol: "https".into(),
                        ..Default::default()
                    });
                }
            }
        }
    }
    formats
}

/// Map a tile document onto `Info`.
pub fn parse_tile(tile: &Value, tile_id: &str, formats: Vec<Format>, webpage_url: &str) -> Info {
    let mut info = Info::new("ertflix", webpage_url);
    info.id = tile_id.to_string();
    info.title = text_at(tile, &["Title"]).unwrap_or_else(|| tile_id.to_string());
    info.description = text_at(tile, &["ShortDescription"])
        .or_else(|| text_at(tile, &["TinyDescription"]))
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());
    info.duration = tile
        .get("DurationSeconds")
        .and_then(Value::as_f64)
        .filter(|value| *value > 0.0);
    info.thumbnail = tile
        .get("Images")
        .and_then(Value::as_array)
        .and_then(|images| {
            images
                .iter()
                .find(|image| image.get("IsMain").and_then(Value::as_bool) == Some(true))
                .or_else(|| images.first())
        })
        .and_then(|image| text_at(image, &["Url"]))
        .filter(|url| url.starts_with("http"));
    info.ext = Some("mp4".into());
    info.formats = formats;
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    const TILES: &str = r#"{
      "Tiles": [{
        "Id": "vod.173258",
        "Codename": "aoratoi-ergates",
        "Title": "Αόρατοι Εργάτες",
        "ShortDescription": "<p>Ένα γεύμα που παραδίδεται με ένα κλικ.</p>",
        "PublishDate": "2022-08-24T18:00:00+00:00",
        "DurationSeconds": 3166,
        "AgeRating": 8,
        "HasPlayableStream": true,
        "Images": [
          {"Role": "hbbtv", "Url": "https://files2.app.ertflix.gr/bg.jpg", "IsMain": false},
          {"Role": "photo", "Url": "https://files2.app.ertflix.gr/main.jpg", "IsMain": true}
        ]
      }],
      "Result": {"Success": true, "Code": 0}
    }"#;

    const MEDIA: &str = r#"{
      "MediaFiles": [{
        "Id": 74212,
        "RoleCodename": "main",
        "Formats": [
          {"Id": 86716, "Url": "https://mediaserve.ert.gr/bpk-vod/vodext/default/x/index.m3u8"},
          {"Id": 86718, "Url": "https://www.ertflix.gr/_MP4/x/x_4mbps.mp4"},
          {"Id": 86717, "Url": "https://mediaserve.ert.gr/bpk-vod/vodext/default/x/index.mpd"}
        ]
      }, {
        "Id": 999,
        "RoleCodename": "trailer",
        "Formats": [{"Id": 1, "Url": "https://mediaserve.ert.gr/trailer.m3u8"}]
      }],
      "Result": {"Success": true, "Code": 0}
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.ertflix.gr/vod/vod.173258-aoratoi-ergates",
            "https://www.ertflix.gr/en/vod/vod.127652-ta-kalytera-mas-chronia-ep1",
            "https://www.ertflix.gr/vod/vod.1-x?x=1",
        ] {
            assert!(ErtFlixExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.ertflix.gr/series/ser.3448-monogramma",
            "https://www.ertflix.gr/vod/",
            "https://www.ertflix.gr/vod/vod.abc",
            "https://example.com/vod/vod.173258-x",
        ] {
            assert!(!ErtFlixExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_tile_and_formats() {
        let response: Value = serde_json::from_str(TILES).unwrap();
        let tile = select_tile(&response, "vod.173258").expect("tile");
        let media: Value = serde_json::from_str(MEDIA).unwrap();
        let formats = parse_formats(&media);
        assert_eq!(formats.len(), 3);
        assert_eq!(formats[0].format_id, "hls");
        assert_eq!(formats[0].protocol, "m3u8_native");
        assert_eq!(formats[1].format_id, "74212");
        assert_eq!(formats[1].ext, "mp4");
        assert_eq!(formats[2].protocol, "http_dash_segments");

        let info = parse_tile(
            tile,
            "vod.173258",
            formats,
            "https://www.ertflix.gr/vod/vod.173258-aoratoi-ergates",
        );
        assert_eq!(info.id, "vod.173258");
        assert_eq!(info.title, "Αόρατοι Εργάτες");
        assert_eq!(
            info.description.as_deref(),
            Some("Ένα γεύμα που παραδίδεται με ένα κλικ.")
        );
        assert_eq!(info.duration, Some(3166.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://files2.app.ertflix.gr/main.jpg")
        );
        assert_eq!(info.formats.len(), 3);
    }

    #[test]
    fn missing_tile_is_an_error() {
        let response: Value = serde_json::from_str(TILES).unwrap();
        let err = select_tile(&response, "vod.999").unwrap_err();
        assert!(err.to_string().contains("no tile"));
    }

    #[test]
    fn unsuccessful_result_is_an_error() {
        let response: Value = serde_json::from_str(r#"{"Result": {"Success": false}}"#).unwrap();
        assert!(check_success(&response, "x").is_err());
    }
}
