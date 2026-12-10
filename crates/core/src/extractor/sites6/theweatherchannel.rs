//! The Weather Channel (`weather.com` video pages).
//!
//! Ported from `yt_dlp/extractor/theweatherchannel.py`
//! (`TheWeatherChannelIE._real_extract`): a POST to
//! `https://weather.com/api/v1/p/redux-dal` asks the `getCMSAssetsUrlConfig`
//! DAL action for the page's asset. The response holds the video object, whose
//! `variants` map mixes JPEG stills, HLS playlists, progressive MP4s and (on
//! older items) ThePlatform SMIL documents.
//!
//! This port keeps the JPEG stills as thumbnail candidates, emits `.m3u8`
//! variants as `m3u8_native` formats and other media variants as direct
//! formats. ThePlatform SMIL and Adobe F4M variants are skipped: they need the
//! upstream SMIL/F4M readers, which this engine does not have.

use serde_json::{json, Value};

use crate::extractor::sites::{at, host_is, parse_duration, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{post_json, protocol_of, url_ext, BROWSER_UA};

/// `(asset_name, locale, display_id)` parsed from a weather.com video URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub asset_name: String,
    pub locale: String,
    pub display_id: String,
}

/// Parse a `weather.com[/<locale>]/.../video/<slug>` URL.
pub fn parse_url(input: &str) -> Option<Target> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "weather.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    // The slug is the segment after the last `video` segment.
    let position = segments.iter().rposition(|segment| segment == "video")?;
    let display_id = segments.get(position + 1)?.clone();
    if display_id.is_empty() {
        return None;
    }
    let locale = segments
        .first()
        .filter(|segment| match segment.split_once('-') {
            Some((language, region)) => {
                language.len() == 2
                    && region.len() == 2
                    && language.chars().all(|ch| ch.is_ascii_lowercase())
                    && region.chars().all(|ch| ch.is_ascii_uppercase())
            }
            None => false,
        })
        .cloned()
        .unwrap_or_else(|| "en-US".into());
    let asset_name = format!("/{}", segments[..=position + 1].join("/"));
    Some(Target {
        asset_name,
        locale,
        display_id,
    })
}

pub struct TheWeatherChannelExtractor;

impl Extractor for TheWeatherChannelExtractor {
    fn key(&self) -> &'static str {
        "theweatherchannel"
    }

    fn suitable(&self, url: &str) -> bool {
        parse_url(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let target = parse_url(url)
            .ok_or_else(|| Error::NoMedia(format!("not a weather.com video URL: {url}")))?;
        let body = json!([{
            "name": "getCMSAssetsUrlConfig",
            "params": {
                "language": target.locale.replace('-', "_"),
                "query": {"assetName": {"$in": target.asset_name}},
            }
        }]);
        let data = post_json(
            ctx,
            "https://weather.com/api/v1/p/redux-dal",
            &body,
            &[
                ("Content-Type", "application/json"),
                ("User-Agent", BROWSER_UA),
            ],
            "weather.com DAL request",
        )?;
        let asset = first_asset(&data).ok_or_else(|| {
            Error::NoMedia(format!(
                "weather.com returned no asset for {}",
                target.display_id
            ))
        })?;
        parse_asset(&asset, &target, url)
    }
}

/// First `data[0]` entry under `dal.getCMSAssetsUrlConfig.<any key>`.
pub fn first_asset(data: &Value) -> Option<Value> {
    let action = at(data, &["dal", "getCMSAssetsUrlConfig"])?.as_object()?;
    let entry = action.values().next()?;
    entry
        .get("data")
        .and_then(Value::as_array)
        .and_then(|entries| entries.first())
        .cloned()
}

fn is_image(url: &str) -> bool {
    matches!(
        url_ext(url).as_deref(),
        Some("jpg" | "jpeg" | "png" | "webp" | "gif")
    )
}

fn is_skipped_manifest(url: &str) -> bool {
    // F4M needs the Adobe HDS reader; ThePlatform SMIL needs the SMIL reader.
    url_ext(url).as_deref() == Some("f4m") || url.contains("link.theplatform.com")
}

/// Map a weather.com asset onto `Info`.
pub fn parse_asset(asset: &Value, target: &Target, webpage_url: &str) -> Result<Info, Error> {
    let id = text_at(asset, &["id"])
        .ok_or_else(|| Error::NoMedia("weather.com asset has no id".to_string()))?;

    let mut formats = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let mut images: Vec<(u32, String)> = Vec::new();
    if let Some(variants) = asset.get("variants").and_then(Value::as_object) {
        for (variant_id, value) in variants {
            let Some(raw) = value.as_str() else {
                continue;
            };
            let url = raw.trim();
            if url.is_empty() || seen.iter().any(|seen| seen == url) {
                continue;
            }
            seen.push(url.to_string());

            if is_image(url) {
                images.push((image_width(url).unwrap_or(0), url.to_string()));
                continue;
            }
            if is_skipped_manifest(url) {
                continue;
            }
            let ext = url_ext(url).unwrap_or_else(|| "mp4".into());
            let (protocol, ext) = if ext == "m3u8" {
                ("m3u8_native".to_string(), "mp4".to_string())
            } else if matches!(ext.as_str(), "mp4" | "m4v" | "webm" | "mov") {
                (protocol_of(url), ext)
            } else {
                continue;
            };
            formats.push(Format {
                format_id: variant_id.clone(),
                url: url.to_string(),
                ext,
                protocol,
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "weather.com asset {id} exposes no playable variant"
        )));
    }

    let seo = asset.get("seometa").unwrap_or(&Value::Null);
    let mut info = Info::new("theweatherchannel", webpage_url);
    info.id = id;
    info.title = text_at(asset, &["title"])
        .or_else(|| text_at(seo, &["title"]))
        .unwrap_or_else(|| target.display_id.clone());
    info.description = text_at(asset, &["description"])
        .filter(|text| !text.is_empty())
        .or_else(|| text_at(seo, &["description"]))
        .filter(|text| !text.is_empty())
        .or_else(|| text_at(seo, &["og:description"]));
    info.uploader = text_at(asset, &["providername"]);
    info.duration = text_at(asset, &["duration"]).and_then(|raw| parse_duration(&raw));
    // The og:image is the 16:9 hero still; variant stills are resize URLs.
    info.thumbnail = text_at(seo, &["og:image"]).or_else(|| {
        images
            .into_iter()
            .max_by_key(|(width, _)| *width)
            .map(|(_, url)| url)
    });
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

fn image_width(url: &str) -> Option<u32> {
    let query = url.split_once('?')?.1;
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("w=") {
            return value.parse().ok();
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESPONSE: &str = r#"{
      "dal": {
        "getCMSAssetsUrlConfig": {
          "language:en_US;query:{assetName:{$in:/storms/hurricane/video/invest-95l}}": {
            "loading": false,
            "loaded": true,
            "data": [{
              "id": "81acef2d-ee8c-4545-ba83-bff3cc80db97",
              "title": "Invest 95L In Atlantic Has A Medium Chance Of Development",
              "description": "",
              "duration": "00:00:34",
              "providername": "TWC - Digital",
              "providerid": "b5a999e0-9e04-11e1-9ee2-001d092f5a10",
              "seometa": {
                "title": "Invest 95L | Weather.com",
                "description": "",
                "og:description": "Tropics update",
                "og:image": "https://v.w-x.co/1689967332071_0721_INVEST_95L_1.jpg"
              },
              "variants": {
                "0": "https://s.w-x.co/072123_95L_2pm.jpeg",
                "16": "https://s.w-x.co/util/image/w/072123_95L_2pm.jpeg?v=at&w=1280&h=720",
                "video": "https://v.w-x.co/fixture/0721_INVEST_95L_1_HighRes.mp4",
                "hls": "https://v.w-x.co/fixture/0721_INVEST_95L_1_Playlist.m3u8",
                "web": "https://v.w-x.co/fixture/0721_INVEST_95L_1_Playlist.m3u8"
              }
            }]
          }
        }
      }
    }"#;

    #[test]
    fn url_matrix() {
        let plain = parse_url(
            "https://weather.com/storms/hurricane/video/invest-95l-in-atlantic-has-a-medium-chance-of-development",
        )
        .expect("plain url");
        assert_eq!(plain.locale, "en-US");
        assert_eq!(
            plain.asset_name,
            "/storms/hurricane/video/invest-95l-in-atlantic-has-a-medium-chance-of-development"
        );
        assert_eq!(
            plain.display_id,
            "invest-95l-in-atlantic-has-a-medium-chance-of-development"
        );

        let localized = parse_url(
            "https://weather.com/en-CA/international/videos/video/unidentified-object-falls-from-sky-in-india",
        )
        .expect("localized url");
        assert_eq!(localized.locale, "en-CA");
        assert_eq!(
            localized.asset_name,
            "/en-CA/international/videos/video/unidentified-object-falls-from-sky-in-india"
        );

        assert!(parse_url("https://weather.com/storms/hurricane/news/some-article").is_none());
        assert!(parse_url("https://example.com/video/x").is_none());
    }

    #[test]
    fn parses_asset_and_dedupes_manifests() {
        let response: Value = serde_json::from_str(RESPONSE).unwrap();
        let asset = first_asset(&response).expect("asset");
        let target = parse_url(
            "https://weather.com/storms/hurricane/video/invest-95l-in-atlantic-has-a-medium-chance-of-development",
        )
        .unwrap();
        let info = parse_asset(
            &asset,
            &target,
            "https://weather.com/storms/hurricane/video/invest-95l",
        )
        .expect("info");
        assert_eq!(info.id, "81acef2d-ee8c-4545-ba83-bff3cc80db97");
        assert_eq!(info.duration, Some(34.0));
        assert_eq!(info.uploader.as_deref(), Some("TWC - Digital"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://v.w-x.co/1689967332071_0721_INVEST_95L_1.jpg")
        );
        // `hls` and `web` are the same playlist, so only one survives.
        assert_eq!(info.formats.len(), 2);
        let hls = info
            .formats
            .iter()
            .find(|format| format.format_id == "hls")
            .unwrap();
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        let mp4 = info
            .formats
            .iter()
            .find(|format| format.format_id == "video")
            .unwrap();
        assert_eq!(mp4.protocol, "https");
        assert_eq!(mp4.ext, "mp4");
    }

    #[test]
    fn asset_without_formats_is_an_error() {
        let asset: Value =
            serde_json::from_str(r#"{"id":"x","variants":{"0":"https://x.test/a.jpg"}}"#).unwrap();
        let target = Target {
            asset_name: "/a/video/b".into(),
            locale: "en-US".into(),
            display_id: "b".into(),
        };
        let err = parse_asset(&asset, &target, "https://weather.com/a/video/b").unwrap_err();
        assert!(err.to_string().contains("no playable variant"));
    }
}
