//! Skeb commission works.
//!
//! Ported from `yt_dlp/extractor/skeb.py` (`SkebIE._real_extract`). The work
//! metadata comes from `skeb.jp/api/users/{user}/works/{work}`. Skeb answers
//! `429` with a small HTML page that assigns `document.cookie =
//! "request_key=...";` on the first anonymous call; retrying with that cookie
//! returns the JSON. Upstream repeats the request with the cookie and so does
//! this port.
//!
//! A work can bundle several previews (images are skipped). Upstream returns a
//! playlist; the engine's `Info` model is single-video, so this port resolves
//! works with exactly one supported preview (`mp3`, `mp4`, `wav`) and reports
//! multi-preview works explicitly.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{path_segments, strip_html, text_at, u32_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

static REQUEST_KEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"document\.cookie\s*=\s*["']request_key=([^;"']+)"#).expect("Skeb request key")
});

pub struct SkebExtractor;

impl Extractor for SkebExtractor {
    fn key(&self) -> &'static str {
        "skeb"
    }

    fn suitable(&self, url: &str) -> bool {
        work_target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (uploader_id, work_id) = work_target(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Skeb work URL: {url}")))?;
        let works = fetch_works(ctx, &uploader_id, &work_id)?;
        parse_work(&works, &work_id, url)
    }
}

/// `(uploader, work id)` from `skeb.jp/@user/works/{id}`.
pub fn work_target(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != "skeb.jp" && host != "www.skeb.jp" {
        return None;
    }
    let segments = path_segments(&parsed);
    let [user, works, work_id, ..] = segments.as_slice() else {
        return None;
    };
    let user = user.strip_prefix('@')?;
    if user.is_empty() || works != "works" {
        return None;
    }
    if work_id.is_empty() || !work_id.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    Some((user.to_string(), work_id.clone()))
}

/// Call the work API, absorbing the anonymous `request_key` cookie challenge.
fn fetch_works(ctx: &Ctx, uploader_id: &str, work_id: &str) -> Result<Value, Error> {
    let url = format!("https://skeb.jp/api/users/{uploader_id}/works/{work_id}");
    let response = request_works(ctx, &url, None)?;
    match response {
        Ok(body) => parse_body(&body, &url),
        Err((429, body)) => {
            let key = REQUEST_KEY_RE
                .captures(&body)
                .and_then(|captures| captures.get(1))
                .map(|value| value.as_str().to_string())
                .ok_or_else(|| {
                    Error::NoMedia(format!(
                        "Skeb work {work_id} answered 429 without a request_key cookie"
                    ))
                })?;
            let retry = request_works(ctx, &url, Some(&key))?.map_err(|(status, _)| {
                Error::NoMedia(format!(
                    "Skeb work {work_id} still answered HTTP {status} with the request_key cookie"
                ))
            })?;
            parse_body(&retry, &url)
        }
        Err((status, _)) => Err(Error::NoMedia(format!(
            "Skeb work {work_id}: request for {url} answered HTTP {status}"
        ))),
    }
}

type WorksResponse = Result<String, (u16, String)>;

fn request_works(ctx: &Ctx, url: &str, request_key: Option<&str>) -> Result<WorksResponse, Error> {
    let mut request = ctx
        .agent
        .get(url)
        .set("Accept", "application/json")
        .set("Authorization", "Bearer null");
    if let Some(key) = request_key {
        request = request.set("Cookie", &format!("request_key={key}"));
    }
    match request.call() {
        Ok(response) => {
            let status = response.status();
            let body = response.into_string().map_err(|err| {
                Error::NoMedia(format!("Skeb: could not read the response body: {err}"))
            })?;
            if status >= 400 {
                return Ok(Err((status, body)));
            }
            Ok(Ok(body))
        }
        Err(ureq::Error::Status(status, response)) => {
            let body = response.into_string().unwrap_or_default();
            Ok(Err((status, body)))
        }
        Err(err) => Err(Error::NoMedia(format!(
            "Skeb: request for {url} failed: {err}"
        ))),
    }
}

fn parse_body(body: &str, url: &str) -> Result<Value, Error> {
    serde_json::from_str(body)
        .map_err(|err| Error::NoMedia(format!("Skeb: unexpected JSON at {url}: {err}")))
}

/// One supported preview, in upstream's enumeration order.
#[derive(Debug, Clone, PartialEq)]
pub struct Preview {
    pub index: usize,
    pub ext: String,
    pub url: String,
    pub id: Option<String>,
    pub poster: Option<String>,
    pub duration: Option<f64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f32>,
}

/// Previews that carry a URL, numbered like upstream's `enumerate(..., 1)`
/// over the URL-bearing entries.
pub fn supported_previews(works: &Value) -> Vec<Preview> {
    let mut previews = Vec::new();
    let Some(items) = works.get("previews").and_then(Value::as_array) else {
        return previews;
    };
    let mut index = 0;
    for item in items {
        let Some(url) = text_at(item, &["url"]).filter(|url| url.starts_with("http")) else {
            continue;
        };
        index += 1;
        let ext = text_at(item, &["information", "extension"])
            .map(|ext| ext.to_ascii_lowercase())
            .unwrap_or_default();
        if !matches!(ext.as_str(), "mp3" | "mp4" | "wav") {
            continue;
        }
        previews.push(Preview {
            index,
            ext,
            url,
            id: text_at(item, &["id"]),
            poster: text_at(item, &["poster_url"]).filter(|url| url.starts_with("http")),
            duration: item
                .get("information")
                .and_then(|information| text_at(information, &["duration"]))
                .and_then(|raw| raw.trim().parse().ok()),
            width: u32_at(item, &["information", "width"]),
            height: u32_at(item, &["information", "height"]),
            fps: item
                .get("information")
                .and_then(|information| text_at(information, &["frame_rate"]))
                .and_then(|raw| raw.trim().parse::<f32>().ok()),
        });
    }
    previews
}

/// Map one Skeb work onto `Info`.
pub fn parse_work(works: &Value, work_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let previews = supported_previews(works);
    let preview = match previews.as_slice() {
        [] => {
            return Err(Error::NoMedia(format!(
                "Skeb work {work_id} has no supported preview (mp3/mp4/wav)"
            )))
        }
        [preview] => preview,
        many => {
            return Err(Error::NoMedia(format!(
                "Skeb work {work_id} has {} supported previews; playlists are not supported",
                many.len()
            )))
        }
    };

    let description = text_at(works, &["source_body"])
        .or_else(|| text_at(works, &["body"]))
        .map(|body| strip_html(&body))
        .filter(|body| !body.is_empty());
    let uploader = works
        .get("creator")
        .and_then(|creator| text_at(creator, &["name"]))
        .filter(|name| !name.trim().is_empty());

    let audio_only = matches!(preview.ext.as_str(), "mp3" | "wav");
    let format = Format {
        format_id: "preview".into(),
        url: preview.url.clone(),
        ext: preview.ext.clone(),
        protocol: "https".into(),
        vcodec: audio_only.then(|| "none".to_string()),
        acodec: (preview.ext == "mp3").then(|| "mp3".to_string()),
        width: preview.width.filter(|width| *width > 0),
        height: preview.height.filter(|height| *height > 0),
        fps: preview.fps.filter(|fps| *fps > 0.0),
        ..Default::default()
    };

    let mut info = Info::new("skeb", webpage_url);
    info.id = preview.id.clone().unwrap_or_else(|| work_id.to_string());
    info.title = format!("{work_id}-{}", preview.index);
    info.description = description;
    info.uploader = uploader;
    info.duration = preview.duration;
    info.thumbnail = preview.poster.clone();
    info.ext = Some(preview.ext.clone());
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO_WORK: &str = r#"{
      "id": 533796,
      "body": "thank you",
      "nsfw": false,
      "genre": "video",
      "tag_list": ["original"],
      "creator": {"id": 860479, "name": "姫ノ森りぃる@ひとづま"},
      "previews": [{
        "id": 466853,
        "information": {"width": 1920, "height": 1080, "duration": 313, "extension": "mp4", "frame_rate": 30},
        "url": "https://fcdn.skeb.jp/uploads/outputs/9e803993.mp4?Signature=x",
        "poster_url": "https://si.imgix.net/dfccdc06/poster.jpg",
        "vtt_url": "https://fcdn.skeb.jp/uploads/outputs/9e803993.vtt?Signature=y"
      }]
    }"#;

    const AUDIO_WORK: &str = r#"{
      "id": 489408,
      "body": "voice",
      "genre": "voice",
      "creator": {"name": "古川ノブ"},
      "previews": [{
        "id": 500000,
        "information": {"duration": 98, "extension": "mp3"},
        "url": "https://fcdn.skeb.jp/uploads/outputs/voice.mp3?Signature=z",
        "poster_url": "https://si.imgix.net/poster.jpg"
      }]
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://skeb.jp/@riiru_wm/works/10",
            "https://skeb.jp/@furukawa_nob/works/3?x=1",
            "https://www.skeb.jp/@Rizu_panda_cube/works/626",
        ] {
            assert!(SkebExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://skeb.jp/@riiru_wm/works/",
            "https://skeb.jp/@riiru_wm/works/abc",
            "https://skeb.jp/@riiru_wm",
            "https://example.com/@riiru_wm/works/10",
        ] {
            assert!(!SkebExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_video_work() {
        let works: Value = serde_json::from_str(VIDEO_WORK).unwrap();
        let info = parse_work(&works, "10", "https://skeb.jp/@riiru_wm/works/10").expect("info");
        assert_eq!(info.id, "466853");
        assert_eq!(info.title, "10-1");
        assert_eq!(info.duration, Some(313.0));
        assert_eq!(info.uploader.as_deref(), Some("姫ノ森りぃる@ひとづま"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://si.imgix.net/dfccdc06/poster.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.ext, "mp4");
        assert_eq!(format.width, Some(1920));
        assert_eq!(format.height, Some(1080));
        assert_eq!(format.fps, Some(30.0));
        assert_eq!(format.vcodec, None);
    }

    #[test]
    fn parses_audio_work() {
        let works: Value = serde_json::from_str(AUDIO_WORK).unwrap();
        let info = parse_work(&works, "3", "https://skeb.jp/@furukawa_nob/works/3").expect("info");
        assert_eq!(info.title, "3-1");
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
        assert_eq!(info.formats[0].acodec.as_deref(), Some("mp3"));
        assert!(info.formats[0].is_audio_only());
    }

    #[test]
    fn skips_unsupported_extensions_when_indexing() {
        let works: Value = serde_json::from_str(
            r#"{"previews":[
              {"information":{"extension":"psd"},"url":"https://x.test/a.psd"},
              {"information":{"extension":"mp4","duration":5},"url":"https://x.test/b.mp4"}
            ]}"#,
        )
        .unwrap();
        let previews = supported_previews(&works);
        assert_eq!(previews.len(), 1);
        // The index counts URL-bearing previews before the extension filter.
        assert_eq!(previews[0].index, 2);
    }

    #[test]
    fn multi_preview_work_is_reported() {
        let works: Value = serde_json::from_str(
            r#"{"previews":[
              {"information":{"extension":"mp4"},"url":"https://x.test/a.mp4"},
              {"information":{"extension":"mp3"},"url":"https://x.test/b.mp3"}
            ]}"#,
        )
        .unwrap();
        let err = parse_work(&works, "626", "https://skeb.jp/@x/works/626").unwrap_err();
        assert!(err.to_string().contains("playlists are not supported"));
    }

    #[test]
    fn work_without_preview_is_an_error() {
        let works: Value = serde_json::from_str(r#"{"previews":[]}"#).unwrap();
        let err = parse_work(&works, "1", "https://skeb.jp/@x/works/1").unwrap_err();
        assert!(err.to_string().contains("no supported preview"));
    }
}
