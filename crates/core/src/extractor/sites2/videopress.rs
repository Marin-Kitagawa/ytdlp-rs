//! VideoPress (WordPress.com hosted video).
//!
//! Ported from `yt_dlp/extractor/videopress.py` (`VideoPressIE._real_extract`):
//! `GET https://public-api.wordpress.com/rest/v1.1/videos/{id}` with the
//! `fields` list and `birth_*` query parameters upstream sends. File URLs are
//! relative to `file_url_base`.

use serde_json::Value;

use crate::extractor::sites::{absolute, f64_at, host_is, path_segments, text_at, u32_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::url_ext;

pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !(host_is(&parsed, "videopress.com") || host_is(&parsed, "video.wordpress.com")) {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = match segments.as_slice() {
        [first, id, ..] if first == "embed" => id,
        _ => return None,
    };
    let valid = id.len() == 8 && id.chars().all(|c| c.is_ascii_alphanumeric());
    valid.then(|| id.clone())
}

pub struct VideoPressExtractor;

impl Extractor for VideoPressExtractor {
    fn key(&self) -> &'static str {
        "videopress"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a VideoPress embed URL: {url}")))?;
        // `random_birthday` upstream only exists to clear the 17+ gate; a fixed
        // adult birthday keeps the request deterministic.
        let api = format!(
            "https://public-api.wordpress.com/rest/v1.1/videos/{id}\
             ?fields=description,duration,file_url_base,files,height,original,poster,rating,title,upload_date,width\
             &birth_year=1990&birth_month=1&birth_day=1"
        );
        let video = super::fetch_json(
            ctx,
            &api,
            &[("Accept", "application/json")],
            "VideoPress API",
        )?;
        parse_video(&video, &id, url)
    }
}

/// Map a VideoPress video object onto `Info`.
pub fn parse_video(video: &Value, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let base = text_at(video, &["file_url_base", "https"])
        .or_else(|| text_at(video, &["file_url_base", "http"]));

    let mut formats = Vec::new();
    if let Some(files) = video.get("files").and_then(Value::as_object) {
        for (format_id, file) in files {
            let Some(renditions) = file.as_object() else {
                continue;
            };
            for (ext, path) in renditions {
                if ext != "mp4" && ext != "ogg" {
                    continue;
                }
                let Some(path) = path.as_str() else {
                    continue;
                };
                let url = match &base {
                    Some(base) => absolute(base, path).unwrap_or_else(|| path.to_string()),
                    None => path.to_string(),
                };
                // `determine_ext(path, ext)` upstream: a real suffix wins.
                let ext = match url_ext(path) {
                    Some(found) => found,
                    None => ext.clone(),
                };
                formats.push(Format {
                    format_id: format!("{format_id}-{ext}"),
                    url,
                    ext,
                    protocol: "https".into(),
                    ..Default::default()
                });
            }
        }
    }

    if let Some(original) = text_at(video, &["original"]) {
        let ext = url_ext(&original).unwrap_or_else(|| "mp4".into());
        formats.push(Format {
            format_id: "original".into(),
            url: original,
            ext,
            protocol: "https".into(),
            width: u32_at(video, &["width"]),
            height: u32_at(video, &["height"]),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "VideoPress video {id} exposes no downloadable files"
        )));
    }

    let mut info = Info::new("videopress", webpage_url);
    info.id = id.to_string();
    info.title = text_at(video, &["title"]).unwrap_or_else(|| format!("VideoPress video {id}"));
    info.description = text_at(video, &["description"]);
    info.duration = f64_at(video, &["duration"]).map(|millis| millis / 1000.0);
    info.thumbnail = text_at(video, &["poster"]);
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = r#"{
      "title": "VideoPress Demo",
      "description": "",
      "duration": 635000,
      "poster": "https://videos.files.wordpress.com/fixture/poster.jpg",
      "width": 1280,
      "height": 720,
      "original": "https://videos.files.wordpress.com/fixture/original.mov",
      "file_url_base": {"https": "https://videos.files.wordpress.com/fixture/"},
      "files": {
        "std": {"mp4": "std.mp4", "ogg": "std.ogg"},
        "hd": {"mp4": "hd.mp4"},
        "dvd": {"mp4": "dvd.mp4"}
      }
    }"#;

    #[test]
    fn urls() {
        assert_eq!(
            video_id("https://videopress.com/embed/kUJmAcSf").as_deref(),
            Some("kUJmAcSf")
        );
        assert_eq!(
            video_id("https://video.wordpress.com/embed/kUJmAcSf?auto=1").as_deref(),
            Some("kUJmAcSf")
        );
        assert_eq!(video_id("https://videopress.com/v/kUJmAcSf"), None);
        assert_eq!(video_id("https://example.com/embed/kUJmAcSf"), None);
        assert_eq!(video_id("https://videopress.com/embed/short"), None);
    }

    #[test]
    fn video_parses_files() {
        let video: Value = serde_json::from_str(VIDEO).unwrap();
        let info =
            parse_video(&video, "kUJmAcSf", "https://videopress.com/embed/kUJmAcSf").expect("info");
        assert_eq!(info.title, "VideoPress Demo");
        assert_eq!(info.duration, Some(635.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://videos.files.wordpress.com/fixture/poster.jpg")
        );
        assert_eq!(info.formats.len(), 5);
        let hd = info
            .formats
            .iter()
            .find(|format| format.format_id == "hd-mp4")
            .unwrap();
        assert_eq!(hd.url, "https://videos.files.wordpress.com/fixture/hd.mp4");
        assert_eq!(hd.ext, "mp4");
        let original = info
            .formats
            .iter()
            .find(|format| format.format_id == "original")
            .unwrap();
        assert_eq!(original.height, Some(720));
        assert_eq!(original.width, Some(1280));
        assert_eq!(original.ext, "mov");
    }
}
