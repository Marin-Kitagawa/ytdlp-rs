//! Newgrounds.
//!
//! Ported from `yt_dlp/extractor/newgrounds.py` (`NewgroundsIE._real_extract`).
//! The page may inline the source file in
//! `embedController([{"url": "..."}])` (common for audio and older portal
//! entries). Otherwise `GET https://www.newgrounds.com/portal/video/{id}` with
//! `X-Requested-With: XMLHttpRequest` returns `sources` keyed by `720p` etc.
//! Login is only needed for age-gated entries upstream; those return an error
//! here instead of prompting.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::direct::is_audio_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{html_unescape, parse_duration, text_at};

static EMBED_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"embedController\(\[\{"url"\s*:\s*"([^"]+)""#).expect("embed regex"));
static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title regex"));
static OG_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:title["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:title regex")
});
static OG_IMAGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:image["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:image regex")
});
static OG_DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:description["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:description regex")
});
static AUTHOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)(?:Author|Writer)\s*(?:</[a-z0-9]+>\s*)?<a[^>]+>([^<]+)")
        .expect("author regex")
});
static DURATION_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""duration"\s*:\s*["']?(\d+(?:\.\d+)?)"#).expect("duration regex"));
static FILESIZE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""filesize"\s*:\s*["']?(\d+)"#).expect("filesize regex"));

pub fn media_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !super::host_is(&parsed, "newgrounds.com") {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let id = match segments.as_slice() {
        [first, second, id, ..]
            if (first == "portal" && second == "view")
                || (first == "audio" && second == "listen") =>
        {
            id
        }
        _ => return None,
    };
    id.chars().all(|c| c.is_ascii_digit()).then(|| id.clone())
}

pub struct NewgroundsExtractor;

impl Extractor for NewgroundsExtractor {
    fn key(&self) -> &'static str {
        "newgrounds"
    }

    fn suitable(&self, url: &str) -> bool {
        media_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = media_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Newgrounds media URL: {url}")))?;
        let page = super::request_text(ctx, url, &[], "Newgrounds page")?;
        if let Some(info) = parse_embedded(&page, &id, url)? {
            return Ok(info);
        }

        let json_text = super::request_text(
            ctx,
            &format!("https://www.newgrounds.com/portal/video/{id}"),
            &[
                ("Accept", "application/json"),
                ("X-Requested-With", "XMLHttpRequest"),
                ("Referer", url),
            ],
            "Newgrounds video API",
        )?;
        let json: Value = serde_json::from_str(&json_text).map_err(|err| {
            Error::NoMedia(format!(
                "Newgrounds video API returned non-JSON for {id}: {err}"
            ))
        })?;
        let mut info = parse_video_json(&json, &id, url)?;
        apply_page_metadata(&mut info, &page);
        Ok(info)
    }
}

/// The inline `embedController` source, if present.
pub fn parse_embedded(page: &str, id: &str, webpage_url: &str) -> Result<Option<Info>, Error> {
    let Some(captures) = EMBED_RE.captures(page) else {
        return Ok(None);
    };
    let raw = captures.get(1).unwrap().as_str().replace("\\/", "/");
    let url = html_unescape(&raw);
    let ext = guess_ext(&url);
    let audio_only = is_audio_ext(&ext);
    let format = Format {
        format_id: "source".into(),
        url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: audio_only.then(|| "none".to_string()),
        acodec: audio_only.then(|| ext.clone()),
        ..Default::default()
    };

    let mut info = Info::new("newgrounds", webpage_url);
    info.id = id.to_string();
    info.title = format!("Newgrounds {id}");
    info.ext = Some(ext);
    info.formats = vec![format];
    apply_page_metadata(&mut info, page);
    Ok(Some(info))
}

/// Map the `portal/video/{id}` JSON onto `Info`.
pub fn parse_video_json(json: &Value, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut formats = Vec::new();
    if let Some(sources) = json.get("sources").and_then(Value::as_object) {
        for (label, entries) in sources {
            let Some(items) = entries.as_array() else {
                continue;
            };
            for item in items {
                let Some(url) = text_at(item, &["src"]) else {
                    continue;
                };
                let ext = guess_ext(&url);
                let audio_only = is_audio_ext(&ext);
                formats.push(Format {
                    format_id: label.clone(),
                    url,
                    ext: ext.clone(),
                    protocol: "https".into(),
                    vcodec: audio_only.then(|| "none".to_string()),
                    acodec: audio_only.then(|| ext.clone()),
                    height: label
                        .strip_suffix('p')
                        .and_then(|value| value.parse::<u32>().ok()),
                    ..Default::default()
                });
            }
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Newgrounds media {id} exposes no sources (it may be age-gated or need a login)"
        )));
    }

    formats.sort_by_key(|format| format.height.unwrap_or(0));

    let mut info = Info::new("newgrounds", webpage_url);
    info.id = id.to_string();
    info.title = text_at(json, &["title"]).unwrap_or_else(|| format!("Newgrounds {id}"));
    info.description = text_at(json, &["description"]);
    info.uploader = text_at(json, &["author"]);
    info.duration = super::f64_at(json, &["duration"]);
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

/// Fill title/thumbnail/description/uploader/duration from the page when the
/// JSON does not carry them.
fn apply_page_metadata(info: &mut Info, page: &str) {
    if info.title.starts_with("Newgrounds ") {
        if let Some(title) = OG_TITLE_RE
            .captures(page)
            .and_then(|captures| captures.get(1))
            .map(|value| html_unescape(value.as_str()))
            .or_else(|| {
                TITLE_RE
                    .captures(page)
                    .and_then(|captures| captures.get(1))
                    .map(|value| html_unescape(value.as_str()))
            })
        {
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            if !title.is_empty() {
                info.title = title;
            }
        }
    }
    if info.thumbnail.is_none() {
        info.thumbnail = OG_IMAGE_RE
            .captures(page)
            .and_then(|captures| captures.get(1))
            .map(|value| html_unescape(value.as_str()));
    }
    if info.description.is_none() {
        info.description = OG_DESCRIPTION_RE
            .captures(page)
            .and_then(|captures| captures.get(1))
            .map(|value| html_unescape(value.as_str()));
    }
    if info.uploader.is_none() {
        info.uploader = AUTHOR_RE
            .captures(page)
            .and_then(|captures| captures.get(1))
            .map(|value| html_unescape(value.as_str()).trim().to_string());
    }
    if info.duration.is_none() {
        info.duration = DURATION_RE
            .captures(page)
            .and_then(|captures| captures.get(1))
            .and_then(|value| parse_duration(value.as_str()));
    }
    if let (Some(format), Some(size)) = (
        info.formats.first_mut(),
        FILESIZE_RE
            .captures(page)
            .and_then(|captures| captures.get(1))
            .and_then(|value| value.as_str().parse::<u64>().ok()),
    ) {
        format.filesize = Some(size);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMBED_PAGE: &str = r#"<html><head>
      <title>B7 - BusMode</title>
      <meta property="og:title" content="B7 - BusMode">
      <meta property="og:image" content="https://aicon.ngfiles.test/549/549479.png">
      <meta property="og:description" content="Fixture audio description">
      </head><body>
      <script>embedController([{"url":"https:\/\/audio.ngfiles.test\/549479\/fixture.mp3","id":"549479"}]);</script>
      <em>Author</em> <a href="https://fixture.newgrounds.com">Burn7</a>
      <script>{"duration":143,"filesize":1234567}</script>
      </body></html>"#;

    const VIDEO_JSON: &str = r#"{
      "title": "Fixture portal title",
      "author": "Fixture Author",
      "duration": 90,
      "sources": {
        "720p": [{"src": "https://video.ngfiles.test/720.mp4"}],
        "360p": [{"src": "https://video.ngfiles.test/360.mp4"}]
      }
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            ("https://www.newgrounds.com/portal/view/1", "1"),
            ("https://www.newgrounds.com/audio/listen/549479", "549479"),
            (
                "https://www.newgrounds.com/portal/view/297383/format/flash",
                "297383",
            ),
        ] {
            assert_eq!(media_id(url).as_deref(), Some(expected), "{url}");
        }
        assert_eq!(media_id("https://www.newgrounds.com/collection/cats"), None);
    }

    #[test]
    fn embedded_source_is_used() {
        let info = parse_embedded(
            EMBED_PAGE,
            "549479",
            "https://www.newgrounds.com/audio/listen/549479",
        )
        .expect("parse")
        .expect("embedded");
        assert_eq!(info.title, "B7 - BusMode");
        assert_eq!(info.uploader.as_deref(), Some("Burn7"));
        assert_eq!(info.duration, Some(143.0));
        assert_eq!(info.formats.len(), 1);
        assert!(info.formats[0].is_audio_only());
        assert_eq!(info.formats[0].ext, "mp3");
        assert_eq!(info.formats[0].filesize, Some(1_234_567));
    }

    #[test]
    fn video_json_parses_sources() {
        let json: Value = serde_json::from_str(VIDEO_JSON).unwrap();
        let info = parse_video_json(
            &json,
            "689400",
            "https://www.newgrounds.com/portal/view/689400",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture portal title");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Author"));
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].format_id, "360p");
        assert_eq!(info.formats[1].height, Some(720));
    }

    #[test]
    fn missing_sources_is_an_error() {
        let json: Value = serde_json::from_str(r#"{"sources":{}}"#).unwrap();
        let err =
            parse_video_json(&json, "1", "https://www.newgrounds.com/portal/view/1").unwrap_err();
        assert!(err.to_string().contains("no sources"));
    }
}
