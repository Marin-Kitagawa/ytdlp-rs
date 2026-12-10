//! GoPro shared videos.
//!
//! Ported from `yt_dlp/extractor/gopro.py` (`GoProIE._real_extract`). The page
//! no longer embeds `window.__reflectData`; the current Next.js page carries
//! the media id inside the signed `og:image` URL (a JWT whose payload has
//! `medium_id`). The download descriptor at
//! `https://api.gopro.com/media/{id}/download` still lists `variations` with
//! direct MP4 URLs. Old pages that do have `__reflectData` are still honoured.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{
    at, host_is, html_unescape, json_object_at, path_segments, text_at, u32_at,
};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{base64url_decode, fetch_json, meta_image, request_text};

static REFLECT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)window\.__reflectData\s*=\s*").expect("__reflectData regex"));

static OG_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<meta[^>]+(?:property|name)="(?:og|twitter):title"[^>]+content="([^"]*)""#)
        .expect("og:title regex")
});

static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<title[^>]*>(.*?)</title>").expect("title regex"));

static JWT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"eyJ[A-Za-z0-9_-]*\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+").expect("JWT regex")
});

pub struct GoProExtractor;

impl Extractor for GoProExtractor {
    fn key(&self) -> &'static str {
        "gopro"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url).ok_or_else(|| Error::NoMedia(format!("not a GoPro URL: {url}")))?;
        let page = request_text(ctx, url, "GoPro page")?;
        let parsed = parse_page(&page);
        let medium_id = parsed.medium_id.ok_or_else(|| {
            Error::NoMedia(format!(
                "GoPro: {id} has no `__reflectData` and no media id in its og:image"
            ))
        })?;
        let download = fetch_json(
            ctx,
            &format!("https://api.gopro.com/media/{medium_id}/download"),
            "GoPro download descriptor",
        )?;

        let mut info = Info::new("gopro", url);
        info.id = id;
        info.title = parsed.title.unwrap_or_else(|| "GoPro video".to_string());
        info.thumbnail = parsed.thumbnail;
        info.duration = parsed.duration;
        info.uploader = parsed.uploader;
        info.formats = parse_download(&download);
        if info.formats.is_empty() {
            return Err(Error::NoMedia(format!(
                "GoPro media {medium_id} exposes no variations"
            )));
        }
        info.ext = info.formats.first().map(|format| format.ext.clone());
        Ok(info)
    }
}

/// `gopro.com/v/{id}` (the share link).
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "gopro.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 2 || !segments[0].eq_ignore_ascii_case("v") {
        return None;
    }
    let id = &segments[1];
    (id.chars().all(|ch| ch.is_ascii_alphanumeric()) && id.len() > 3).then_some(id.clone())
}

#[derive(Debug, Default, PartialEq)]
pub struct PageData {
    pub title: Option<String>,
    pub thumbnail: Option<String>,
    pub medium_id: Option<String>,
    pub duration: Option<f64>,
    pub uploader: Option<String>,
}

/// Parse both the legacy `__reflectData` payload and the current meta tags.
pub fn parse_page(page: &str) -> PageData {
    let mut data = PageData {
        title: meta_title(page),
        thumbnail: meta_image(page),
        ..Default::default()
    };

    if let Some(reflect) = reflect_data(page) {
        data.medium_id = reflect
            .get("collectionMedia")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| text_at(item, &["id"]));
        if let Some(title) = text_at(&reflect, &["collection", "title"]) {
            data.title = Some(title);
        }
        data.duration = reflect
            .get("collectionMedia")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("source_duration"))
            .and_then(|value| match value {
                Value::Number(number) => number.as_f64(),
                Value::String(text) => text.trim().parse().ok(),
                _ => None,
            });
        data.uploader = text_at(&reflect, &["account", "nickname"]);
    }

    if data.medium_id.is_none() {
        data.medium_id = data.thumbnail.as_deref().and_then(medium_id_from_jwt);
    }
    data
}

fn meta_title(page: &str) -> Option<String> {
    let raw = OG_TITLE_RE
        .captures(page)
        .or_else(|| TITLE_RE.captures(page))
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()))?;
    let title = raw.replace(['\n', '\r'], " ");
    let title = title.trim();
    let title = title.strip_suffix(" | GoPro").unwrap_or(title).trim();
    (!title.is_empty()).then(|| title.to_string())
}

fn reflect_data(page: &str) -> Option<Value> {
    let assignment = REFLECT_RE.find(page)?;
    let brace = page[assignment.end()..].find('{')? + assignment.end();
    let object = json_object_at(page, brace)?;
    serde_json::from_str(object).ok()
}

/// Decode the `medium_id` claim from the JWT embedded in the `og:image` URL
/// (`https://images-02.gopro.com/resize/1280w/eyJ...`).
pub fn medium_id_from_jwt(url: &str) -> Option<String> {
    let token = JWT_RE.find(url)?.as_str();
    let payload = token.split('.').nth(1)?;
    let decoded = base64url_decode(payload)?;
    let json: Value = serde_json::from_slice(&decoded).ok()?;
    text_at(&json, &["medium_id"]).filter(|id| !id.is_empty())
}

/// Map `_embedded.variations` (or `files`) onto formats.
pub fn parse_download(data: &Value) -> Vec<Format> {
    let variations = at(data, &["_embedded", "variations"])
        .or_else(|| at(data, &["_embedded", "files"]))
        .and_then(Value::as_array);
    let mut formats = Vec::new();
    for (index, variation) in variations.into_iter().flatten().enumerate() {
        let Some(url) = text_at(variation, &["url"]).filter(|url| url.starts_with("http")) else {
            continue;
        };
        if variation
            .get("available")
            .and_then(Value::as_bool)
            .is_some_and(|available| !available)
        {
            continue;
        }
        let ext = text_at(variation, &["type"]).unwrap_or_else(|| "mp4".to_string());
        let label = text_at(variation, &["label"]);
        let quality = text_at(variation, &["quality"]);
        let format_id = quality
            .clone()
            .or_else(|| label.clone())
            .unwrap_or_else(|| index.to_string());
        let vcodec = text_at(variation, &["video_codec"]).filter(|codec| !codec.is_empty());
        formats.push(Format {
            format_id,
            url,
            ext,
            protocol: "https".into(),
            vcodec,
            acodec: None,
            width: u32_at(variation, &["width"]),
            height: u32_at(variation, &["height"]),
            format_note: label,
            ..Default::default()
        });
    }
    formats
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMAGE_JWT: &str = "eyJhbGciOiJIUzI1NiJ9.eyJtZWRpdW1faWQiOiIxOTY0ODQ5NzQ5MzU4MDE5ODUzIiwib3duZXIiOiJjZWZhYzQ1ZC05ZWIyLTQ4MmYtYmY4NS0zNmY4ZTY0YjcxNTEiLCJpc19wdWJsaWMiOnRydWUsIm8iOjMsInRyYW5zIjoiR1BBVCIsInJlZ2lvbiI6InVzLXdlc3QtMiIsInRodW1ibmFpbF91cGRhdGVkX2RhdGUiOiIyMDIxLTA5LTE5VDE3OjE0OjIzWiJ9.JNk0cxxZBTbii2APlWQY6CT0VSptQR8RDHG3655DhWg";

    const PAGE: &str = r#"<!doctype html><html><head>
<title>My GoPro Adventure - 9/19/21</title>
<meta property="og:title" content="My GoPro Adventure - 9/19/21"/>
<meta property="og:image" content="https://images-02.gopro.com/resize/1280w/eyJhbGciOiJIUzI1NiJ9.eyJtZWRpdW1faWQiOiIxOTY0ODQ5NzQ5MzU4MDE5ODUzIiwib3duZXIiOiJjZWZhYzQ1ZC05ZWIyLTQ4MmYtYmY4NS0zNmY4ZTY0YjcxNTEiLCJpc19wdWJsaWMiOnRydWUsIm8iOjMsInRyYW5zIjoiR1BBVCIsInJlZ2lvbiI6InVzLXdlc3QtMiIsInRodW1ibmFpbF91cGRhdGVkX2RhdGUiOiIyMDIxLTA5LTE5VDE3OjE0OjIzWiJ9.JNk0cxxZBTbii2APlWQY6CT0VSptQR8RDHG3655DhWg"/>
</head><body></body></html>"#;

    const DOWNLOAD: &str = r#"{
      "filename": "GH011516.MP4",
      "_embedded": {
        "variations": [
          {"url":"https://media-cdn.test/source/1.mp4","width":2704,"height":1520,"label":"source","type":"mp4","video_codec":"h264","quality":"1520p","available":true},
          {"url":"https://media-cdn.test/proxy/1.mp4","width":1920,"height":1080,"label":"high_res_proxy_mp4","type":"mp4","video_codec":"h264","quality":"1080p","available":true},
          {"url":"https://media-cdn.test/low/1.mp4","width":426,"height":240,"label":"mp4_low","type":"mp4","video_codec":"","quality":"240p","available":false}
        ]
      }
    }"#;

    #[test]
    fn url_matrix() {
        assert!(GoProExtractor.suitable("https://gopro.com/v/ZNVvED8QDzR5V"));
        assert!(GoProExtractor.suitable("https://www.gopro.com/v/KRm6Vgp2peg4e"));
        assert!(!GoProExtractor.suitable("https://gopro.com/v/"));
        assert!(!GoProExtractor.suitable("https://gopro.com/channel/foo"));
        assert!(!GoProExtractor.suitable("https://example.com/v/ZNVvED8QDzR5V"));
    }

    #[test]
    fn jwt_payload_yields_medium_id() {
        let url = format!("https://images-02.gopro.com/resize/1280w/{IMAGE_JWT}");
        assert_eq!(
            medium_id_from_jwt(&url).as_deref(),
            Some("1964849749358019853")
        );
    }

    #[test]
    fn page_parses_title_and_id() {
        let parsed = parse_page(PAGE);
        assert_eq!(
            parsed.title.as_deref(),
            Some("My GoPro Adventure - 9/19/21")
        );
        assert_eq!(parsed.medium_id.as_deref(), Some("1964849749358019853"));
        assert!(parsed.thumbnail.unwrap().contains("images-02.gopro.com"));
    }

    #[test]
    fn variation_mapping_skips_unavailable() {
        let data: Value = serde_json::from_str(DOWNLOAD).unwrap();
        let formats = parse_download(&data);
        assert_eq!(formats.len(), 2);
        assert_eq!(formats[0].format_id, "1520p");
        assert_eq!(formats[1].height, Some(1080));
        assert_eq!(formats[1].vcodec.as_deref(), Some("h264"));
    }

    #[test]
    fn legacy_reflect_data_wins() {
        let page = r#"<script>window.__reflectData = {"collectionMedia":[{"id":"123","source_duration":45187}],"collection":{"title":"DARKNESS"},"account":{"nickname":"night"}};</script>"#;
        let parsed = parse_page(page);
        assert_eq!(parsed.medium_id.as_deref(), Some("123"));
        assert_eq!(parsed.title.as_deref(), Some("DARKNESS"));
        assert_eq!(parsed.duration, Some(45187.0));
        assert_eq!(parsed.uploader.as_deref(), Some("night"));
    }
}
