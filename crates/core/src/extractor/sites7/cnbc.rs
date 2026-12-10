//! CNBC video clips (cnbc.com/video/...).
//!
//! Ported from `yt_dlp/extractor/cnbc.py` (`CNBCVideoIE._real_extract`). The
//! page embeds the whole application state in `window.__s_data`; the
//! `clipPlayer` module inside its layout carries the Akamai HLS master URL and
//! the clip metadata. JSON-LD supplies fallbacks for title, description,
//! thumbnail and duration.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{
    host_is, json_object_at, parse_duration, path_segments, strip_html, text_at,
};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{manifest_format, media_ext, meta_content};

static JSON_LD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<script[^>]*type\s*=\s*["']application/ld\+json["'][^>]*>(.*?)</script>"#)
        .expect("json-ld regex")
});

pub struct CnbcExtractor;

impl Extractor for CnbcExtractor {
    fn key(&self) -> &'static str {
        "cnbc"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a CNBC video URL: {url}")))?;
        let webpage = crate::extractor::sites::request_text(
            ctx,
            url,
            &[("Accept", "text/html")],
            "CNBC page",
        )?;
        parse_page(&webpage, &display_id, url)
    }
}

/// `https://www.cnbc.com/video/{yyyy}/{mm}/{dd}/{slug}.html`.
fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "cnbc.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 3 || segments[0] != "video" {
        return None;
    }
    let last = segments.last()?;
    let stem = last.strip_suffix(".html")?;
    if stem.is_empty() || stem.contains('.') {
        return None;
    }
    Some(stem.to_string())
}

fn find_clip_player(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(map) => {
            if map.get("name").and_then(Value::as_str) == Some("clipPlayer") {
                if let Some(data) = map.get("data") {
                    if data.is_object() {
                        return Some(data);
                    }
                }
            }
            for child in map.values() {
                if let Some(found) = find_clip_player(child) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(find_clip_player),
        _ => None,
    }
}

fn json_ld(webpage: &str) -> Option<Value> {
    for captures in JSON_LD_RE.captures_iter(webpage) {
        let raw = captures.get(1)?.as_str().trim();
        if let Ok(value) = serde_json::from_str::<Value>(raw) {
            return Some(match value {
                Value::Array(items) => items.into_iter().next()?,
                other => other,
            });
        }
    }
    None
}

fn first_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => items.iter().find_map(first_string),
        _ => None,
    }
}

fn author_name(value: &Value) -> Option<String> {
    match value {
        Value::String(name) => Some(name.clone()),
        Value::Object(map) => map.get("name").and_then(Value::as_str).map(str::to_string),
        Value::Array(items) => items.iter().find_map(author_name),
        _ => None,
    }
}

/// Map the page state plus JSON-LD onto `Info`.
pub fn parse_page(webpage: &str, display_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let marker = webpage
        .find("window.__s_data")
        .ok_or_else(|| Error::NoMedia("CNBC page has no `window.__s_data` state".to_string()))?;
    let start = marker
        + webpage[marker..]
            .find('{')
            .ok_or_else(|| Error::NoMedia("CNBC page state is not a JSON object".to_string()))?;
    let raw = json_object_at(webpage, start)
        .ok_or_else(|| Error::NoMedia("CNBC page state is truncated".to_string()))?;
    let state: Value = serde_json::from_str(raw)
        .map_err(|err| Error::NoMedia(format!("CNBC page state is invalid JSON: {err}")))?;

    let player = find_clip_player(&state)
        .ok_or_else(|| Error::NoMedia("CNBC page has no clipPlayer module".to_string()))?;
    let playback = text_at(player, &["playbackURL"])
        .map(|url| super::normalize_media_url(&url))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia("CNBC clip has no playbackURL".to_string()))?;

    let ld = json_ld(webpage).unwrap_or(Value::Null);

    let title = text_at(player, &["title"])
        .filter(|title| !title.trim().is_empty())
        .or_else(|| text_at(&ld, &["headline"]))
        .or_else(|| text_at(&ld, &["name"]))
        .or_else(|| meta_content(webpage, "og:title"))
        .unwrap_or_else(|| display_id.to_string());

    let description = text_at(player, &["description"])
        .or_else(|| text_at(&ld, &["description"]))
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());

    let thumbnail = text_at(player, &["thumbnail"])
        .or_else(|| ld.get("thumbnailUrl").and_then(first_string))
        .or_else(|| meta_content(webpage, "og:image"))
        .filter(|url| url.starts_with("http"));

    let duration = crate::extractor::sites::f64_at(player, &["duration"])
        .or_else(|| text_at(&ld, &["duration"]).and_then(|raw| parse_duration(&raw)));

    let uploader = text_at(player, &["section", "title"])
        .or_else(|| player.get("author").and_then(author_name))
        .or_else(|| ld.get("author").and_then(author_name))
        .filter(|name| !name.trim().is_empty());

    let format = if playback.contains(".m3u8") || media_ext(&playback, "") == "m3u8" {
        manifest_format("hls", &playback, "m3u8_native", None, None)
    } else {
        Format {
            format_id: "http".into(),
            url: playback.clone(),
            ext: media_ext(&playback, "mp4"),
            protocol: "https".into(),
            ..Default::default()
        }
    };

    let id = text_at(player, &["id"]).unwrap_or_else(|| display_id.to_string());
    let mut info = Info::new("cnbc", webpage_url);
    info.id = id;
    info.title = title;
    info.description = description;
    info.uploader = uploader;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some(format.ext.clone());
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
      <meta property="og:title" content="Here's a first look at CosMc's" />
      </head><body>
      <script charSet="UTF-8">window.__s_data={"modules":[
        {"name":"relatedContent","data":{}},
        {"name":"clipPlayer","data":{
          "id":"107344774",
          "title":"Here's a first look at McDonald's new spinoff brand, CosMc's",
          "description":"The fast-food chain unveiled CosMc's.",
          "duration":65,
          "thumbnail":"https://image.test/cosmcs.jpg",
          "section":{"title":"News Videos"},
          "author":[{"name":"Sean Conlon"}],
          "playbackURL":"\u002F\u002Fcnbcawsmpvod.akamaized.net\u002Fout\u002Fmaster.m3u8",
          "datePublished":"2023-12-07T20:56:50.000Z"
        }}
      ]};</script>
      <script type="application/ld+json">{"@type":"VideoObject","name":"JSON-LD title","description":"JSON-LD description","thumbnailUrl":["https://image.test/ld.jpg"],"duration":"PT1M5S","author":{"name":"Fallback Author"}}</script>
      </body></html>"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://www.cnbc.com/video/2023/12/07/mcdonalds-just-unveiled-cosmcsits-new-spinoff-brand.html",
            "https://cnbc.com/video/2023/12/08/jim-cramer-shares-his-take-on-seattles-tech-scene.html",
            "https://www.cnbc.com/video/2023/12/07/cosmcs.html?utm=x",
        ] {
            assert!(CnbcExtractor.suitable(url), "{url}");
        }
        assert!(!CnbcExtractor.suitable("https://www.cnbc.com/video/"));
        assert!(!CnbcExtractor.suitable("https://www.cnbc.com/video/x.html"));
        assert!(!CnbcExtractor.suitable("https://example.com/video/2023/12/07/x.html"));
    }

    #[test]
    fn parses_state_and_json_ld() {
        let info = parse_page(
            PAGE,
            "mcdonalds-just-unveiled-cosmcsits-new-spinoff-brand",
            "https://www.cnbc.com/video/2023/12/07/mcdonalds-just-unveiled-cosmcsits-new-spinoff-brand.html",
        )
        .expect("info");
        assert_eq!(info.id, "107344774");
        assert_eq!(
            info.title,
            "Here's a first look at McDonald's new spinoff brand, CosMc's"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("The fast-food chain unveiled CosMc's.")
        );
        assert_eq!(info.uploader.as_deref(), Some("News Videos"));
        assert_eq!(info.duration, Some(65.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://image.test/cosmcs.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(
            info.formats[0].url,
            "https://cnbcawsmpvod.akamaized.net/out/master.m3u8"
        );
    }

    #[test]
    fn json_ld_fallbacks() {
        let page = r#"<html><body>
          <script>window.__s_data={"modules":[{"name":"clipPlayer","data":{"playbackURL":"https://cdn.test/master.m3u8"}}]};</script>
          <script type="application/ld+json">{"name":"LD name","description":"LD desc","thumbnailUrl":"https://img.test/ld.jpg","duration":"PT2M3S","author":[{"name":"Reporter"}]}</script>
        </body></html>"#;
        let info = parse_page(
            page,
            "slug",
            "https://www.cnbc.com/video/2024/01/01/slug.html",
        )
        .expect("info");
        assert_eq!(info.title, "LD name");
        assert_eq!(info.description.as_deref(), Some("LD desc"));
        assert_eq!(info.uploader.as_deref(), Some("Reporter"));
        assert_eq!(info.duration, Some(123.0));
    }
}
