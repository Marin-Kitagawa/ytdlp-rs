//! Dumpert (Dutch video site).
//!
//! Ported from `yt_dlp/extractor/dumpert.py` (`DumpertIE._real_extract`): the
//! item JSON carries a `media` array; the `VIDEO` entry's `variants` list mixes
//! HLS playlists, progressive MP4s and still images. Each variant becomes one
//! format (`m3u8_native` for `.m3u8`, direct otherwise); stills become
//! thumbnails.
//!
//! Upstream asks `api-live.dumpert.nl` for the item. That host answers with a
//! Cloudflare challenge to plain HTTP clients, so this port first tries the API
//! and then falls back to the item page, which server-renders the exact same
//! item JSON inside a `JSON.parse("...")` literal.

use serde_json::Value;

use crate::extractor::sites::{f64_at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{embedded_state, protocol_of, request_text, url_ext, BROWSER_UA};

/// Canonical ID: the numeric part and slug separated by `_`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let host = host.strip_prefix("legacy.").unwrap_or(host);
    if host != "dumpert.nl" {
        return None;
    }

    let mut id = None;
    if let Some(selected) = parsed
        .query_pairs()
        .find(|(key, _)| key == "selectedId")
        .map(|(_, value)| value.into_owned())
    {
        id = Some(selected);
    }

    let segments = path_segments(&parsed);
    if let Some(first) = segments.first() {
        if matches!(first.as_str(), "item" | "embed" | "mediabase") {
            let parts: Vec<&str> = segments[1..]
                .iter()
                .take(if first == "mediabase" { 2 } else { 1 })
                .map(String::as_str)
                .collect();
            id = Some(parts.join("_"));
        }
    }

    let id = id?;
    valid_id(&id).then_some(id)
}

fn valid_id(id: &str) -> bool {
    let Some(split) = id.find(|ch: char| ch == '_' || ch == '/') else {
        return false;
    };
    let (number, rest) = id.split_at(split);
    let slug = &rest[1..];
    !number.is_empty()
        && number.chars().all(|ch| ch.is_ascii_digit())
        && !slug.is_empty()
        && slug
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

pub struct DumpertExtractor;

impl Extractor for DumpertExtractor {
    fn key(&self) -> &'static str {
        "dumpert"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Dumpert item URL: {url}")))?;

        if let Some(item) = fetch_from_api(ctx, &id) {
            ctx.log(format!("Dumpert item {id} from the mobile API"));
            return parse_item(&item, &id, url);
        }

        ctx.log(format!(
            "Dumpert item {id}: API blocked, reading the server-rendered page"
        ));
        let page_url = format!("https://www.dumpert.nl/item/{id}");
        let html = request_text(
            ctx,
            &page_url,
            &[("User-Agent", BROWSER_UA), ("Accept", "text/html")],
            "Dumpert item page",
        )?;
        let item = item_from_html(&html).ok_or_else(|| {
            Error::NoMedia(format!("Dumpert item {id}: no item JSON on the page"))
        })?;
        parse_item(&item, &id, url)
    }
}

fn fetch_from_api(ctx: &Ctx, id: &str) -> Option<Value> {
    let api = format!("https://api-live.dumpert.nl/mobile_api/json/info/{id}");
    let body = request_text(
        ctx,
        &api,
        &[("User-Agent", BROWSER_UA), ("Accept", "application/json")],
        "Dumpert mobile API",
    )
    .ok()?;
    let value: Value = serde_json::from_str(&body).ok()?;
    item_from_value(&value)
}

/// Pull the first item out of an API response (`{"items": [...]}`).
pub fn item_from_value(value: &Value) -> Option<Value> {
    value
        .get("items")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .cloned()
}

/// Pull the first item out of the server-rendered page state.
pub fn item_from_html(html: &str) -> Option<Value> {
    let state = embedded_state(html)?;
    let state = state.get("state")?.as_object()?;
    for (key, value) in state {
        if !key.starts_with("getItemDetails") {
            continue;
        }
        let data = value.get("data")?.get("result")?.get("data")?;
        if let Some(item) = item_from_value(data) {
            return Some(item);
        }
    }
    None
}

fn is_image(url: &str) -> bool {
    matches!(
        url_ext(url).as_deref(),
        Some("jpg" | "jpeg" | "png" | "webp" | "gif")
    )
}

fn is_subtitle(url: &str) -> bool {
    matches!(
        url_ext(url).as_deref(),
        Some("vtt" | "srt" | "ass" | "ttml")
    )
}

/// Map a Dumpert item onto `Info`.
pub fn parse_item(item: &Value, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let media = item
        .get("media")
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries
                .iter()
                .find(|entry| entry.get("mediatype").and_then(Value::as_str) == Some("VIDEO"))
        })
        .ok_or_else(|| Error::NoMedia(format!("Dumpert item {id} has no video stream")))?;

    let mut formats = Vec::new();
    if let Some(variants) = media.get("variants").and_then(Value::as_array) {
        for variant in variants {
            let Some(uri) = text_at(variant, &["uri"]) else {
                continue;
            };
            let version = text_at(variant, &["version"]).unwrap_or_else(|| "default".into());
            if is_image(&uri) || is_subtitle(&uri) {
                continue;
            }
            let ext = url_ext(&uri).unwrap_or_else(|| "mp4".into());
            let (format_id, protocol, ext) = if ext == "m3u8" {
                (version, "m3u8_native".to_string(), "mp4".to_string())
            } else {
                (version, protocol_of(&uri), ext)
            };
            formats.push(Format {
                format_id,
                url: uri,
                ext,
                protocol,
                // The HLS master carries the same muxed streams as the
                // progressive variants; both have video and audio.
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Dumpert item {id} exposes no playable variant"
        )));
    }

    let mut info = Info::new("dumpert", webpage_url);
    info.id = id.replace('_', "/");
    info.title = text_at(item, &["title"]).unwrap_or_else(|| id.to_string());
    info.description = text_at(item, &["description"]);
    info.duration = f64_at(media, &["duration"]);
    info.thumbnail = best_still(item);
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

fn best_still(item: &Value) -> Option<String> {
    let stills = item.get("stills")?;
    for key in ["still-large", "still", "thumb-large", "thumb"] {
        if let Some(url) = text_at(stills, &[key]) {
            return Some(url);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const ITEM: &str = r#"{
      "id": "100031688_b317a185",
      "title": "Epic schijnbeweging",
      "description": "<p>Die zag je niet eh</p>",
      "media": [{
        "mediatype": "VIDEO",
        "duration": 12,
        "variants": [
          {"version": "mobile", "uri": "https://media.dumpert.test/v/270/index.m3u8"},
          {"version": "720p", "uri": "https://media.dumpert.test/v/720/index.m3u8"},
          {"version": "1080p", "uri": "https://media.dumpert.test/v/1080/index.mp4"},
          {"version": "thumb", "uri": "https://media.dumpert.test/v/thumb.png"},
          {"version": "thumbrail", "uri": "https://media.dumpert.test/v/thumbs.vtt"}
        ]
      }],
      "stills": {
        "thumb": "https://media.dumpert.test/v/thumb.png",
        "still": "https://media.dumpert.test/v/poster.jpg",
        "still-medium": "https://media.dumpert.test/v/poster-small.png",
        "still-large": "https://media.dumpert.test/v/poster.jpg"
      }
    }"#;

    #[test]
    fn url_matrix() {
        assert_eq!(
            video_id("https://www.dumpert.nl/item/6646981_951bc60f").as_deref(),
            Some("6646981_951bc60f")
        );
        assert_eq!(
            video_id("https://www.dumpert.nl/embed/6675421_dc440fe7").as_deref(),
            Some("6675421_dc440fe7")
        );
        assert_eq!(
            video_id("http://legacy.dumpert.nl/mediabase/6646981/951bc60f").as_deref(),
            Some("6646981_951bc60f")
        );
        assert_eq!(
            video_id("https://www.dumpert.nl/toppers?selectedId=100031688_b317a185").as_deref(),
            Some("100031688_b317a185")
        );
        assert_eq!(video_id("https://www.dumpert.nl/item/123"), None);
        assert_eq!(video_id("https://example.com/item/1_abc"), None);
        assert_eq!(video_id("https://www.dumpert.nl/"), None);
    }

    #[test]
    fn filters_non_media_variants() {
        let item: Value = serde_json::from_str(ITEM).unwrap();
        let info = parse_item(
            &item,
            "100031688_b317a185",
            "https://www.dumpert.nl/item/100031688_b317a185",
        )
        .expect("info");
        assert_eq!(info.id, "100031688/b317a185");
        assert_eq!(info.title, "Epic schijnbeweging");
        assert_eq!(info.duration, Some(12.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://media.dumpert.test/v/poster.jpg")
        );
        // Three media variants; the PNG thumb and the VTT rail are dropped.
        assert_eq!(info.formats.len(), 3);
        let hls = &info.formats[0];
        assert_eq!(hls.format_id, "mobile");
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        let mp4 = info
            .formats
            .iter()
            .find(|format| format.format_id == "1080p")
            .unwrap();
        assert_eq!(mp4.protocol, "https");
        assert_eq!(mp4.ext, "mp4");
    }

    #[test]
    fn reads_state_from_rendered_page() {
        let html = r#"<script>JSON.parse(
          "{\"state\":{\"getItemDetails-itemId=1_abc\":{\"data\":{\"result\":{\"data\":{\"items\":[{\"title\":\"T\",\"media\":[{\"mediatype\":\"VIDEO\",\"variants\":[{\"version\":\"720p\",\"uri\":\"https://m.test/a.mp4\"}]}]}]}}}}}}")
        </script>"#;
        let item = item_from_html(html).expect("item");
        assert_eq!(item["title"], "T");
        assert!(item_from_html("<html></html>").is_none());
    }

    #[test]
    fn missing_video_is_an_error() {
        let item: Value = serde_json::from_str(r#"{"title":"x","media":[]}"#).unwrap();
        let err = parse_item(&item, "1_abc", "https://www.dumpert.nl/item/1_abc").unwrap_err();
        assert!(err.to_string().contains("no video stream"));
    }
}
