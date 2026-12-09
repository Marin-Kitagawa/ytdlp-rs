//! Imgur video / animated image posts.
//!
//! Ported from `yt_dlp/extractor/imgur.py` (`ImgurIE._real_extract`):
//! `GET https://api.imgur.com/post/v1/media/{id}?client_id=...&include=media,account`
//! with an explicit `Accept` header (upstream notes the API rejects some
//! requests without it). Only the API media item is used; the page's
//! `<source>` fallbacks are not fetched.

use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{fetch_json, text_at, u32_at, u64_at};

/// Upstream `ImgurBaseIE._CLIENT_ID`.
const CLIENT_ID: &str = "546c25a59c58ad7";
const SKIP_SEGMENTS: [&str; 6] = ["a", "gallery", "t", "topic", "r", "user"];

pub fn media_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !super::host_ends_with(&parsed, "imgur.com") {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let first = segments.first()?.as_str();
    if SKIP_SEGMENTS.contains(&first) {
        return None;
    }
    let last = segments.last()?;
    // `i.imgur.com/{id}.gifv` and `imgur.com/some-title-{id}` both end in the id.
    let stem = last.split('.').next()?;
    let id = stem.rsplit('-').next()?;
    if id.len() >= 5 && id.chars().all(|c| c.is_ascii_alphanumeric()) {
        Some(id.to_string())
    } else {
        None
    }
}

pub struct ImgurExtractor;

impl Extractor for ImgurExtractor {
    fn key(&self) -> &'static str {
        "imgur"
    }

    fn suitable(&self, url: &str) -> bool {
        media_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = media_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Imgur media URL: {url}")))?;
        let data = fetch_json(
            ctx,
            &format!(
                "https://api.imgur.com/post/v1/media/{id}?client_id={CLIENT_ID}&include=media,account"
            ),
            "Imgur media API",
        )?;
        parse_media(&data, &id, url)
    }
}

/// Map an Imgur post API response onto `Info`.
pub fn parse_media(data: &Value, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let media = data
        .get("media")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Imgur post {id} has no media item (it may be a gallery or album)"
            ))
        })?;

    let media_type = text_at(media, &["type"]).unwrap_or_default();
    let animated = media
        .get("metadata")
        .and_then(|meta| meta.get("is_animated"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if media_type != "video" && !animated {
        return Err(Error::NoMedia(format!(
            "Imgur post {id} is a still image, not a video or animated image"
        )));
    }

    let raw_url = text_at(media, &["url"])
        .ok_or_else(|| Error::NoMedia(format!("Imgur post {id} has no media URL")))?;
    let ext = text_at(media, &["ext"])
        .filter(|ext| !ext.is_empty())
        .unwrap_or_else(|| guess_ext(&raw_url));
    let has_sound = media
        .get("metadata")
        .and_then(|meta| meta.get("has_sound"))
        .and_then(Value::as_bool);

    let format = Format {
        format_id: "media".into(),
        url: raw_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: None,
        acodec: match (media_type.as_str(), has_sound) {
            ("image", _) => Some("none".into()),
            (_, Some(false)) => Some("none".into()),
            _ => None,
        },
        width: u32_at(media, &["width"]),
        height: u32_at(media, &["height"]),
        filesize: u64_at(media, &["size"]),
        ..Default::default()
    };

    let mut info = Info::new("imgur", webpage_url);
    info.id = id.to_string();
    info.title = text_at(media, &["metadata", "title"])
        .or_else(|| text_at(data, &["title"]))
        .unwrap_or_else(|| format!("Imgur {id}"));
    info.description =
        text_at(media, &["metadata", "description"]).or_else(|| text_at(data, &["description"]));
    info.uploader = text_at(data, &["account", "username"]);
    info.duration = super::f64_at(media, &["metadata", "duration"]);
    // Imgur's thumbnail convention is documented by the upstream fixtures.
    info.thumbnail = Some(format!("https://i.imgur.com/{id}h.jpg"));
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = r#"{
      "id": "A61SaA1",
      "title": "Fixture Imgur title",
      "account": {"username": "fixture-user"},
      "media": [{
        "type": "video",
        "url": "https://i.imgur.com/A61SaA1.mp4",
        "ext": "mp4",
        "width": 480,
        "height": 270,
        "size": 1234567,
        "metadata": {"title": "Fixture media title", "duration": 30.0, "has_sound": false, "is_animated": true}
      }]
    }"#;

    #[test]
    fn urls() {
        for (url, expected) in [
            ("https://imgur.com/A61SaA1", Some("A61SaA1")),
            ("https://i.imgur.com/A61SaA1.gifv", Some("A61SaA1")),
            (
                "https://imgur.com/mrw-gifv-is-up-running-without-any-bugs-A61SaA1",
                Some("A61SaA1"),
            ),
            ("https://imgur.com/a/abcd1234", None),
        ] {
            assert_eq!(media_id(url).as_deref(), expected, "{url}");
        }
        assert_eq!(media_id("https://example.com/A61SaA1"), None);
    }

    #[test]
    fn media_parses_format() {
        let data: Value = serde_json::from_str(DATA).unwrap();
        let info = parse_media(&data, "A61SaA1", "https://imgur.com/A61SaA1").expect("info");
        assert_eq!(info.title, "Fixture media title");
        assert_eq!(info.uploader.as_deref(), Some("fixture-user"));
        assert_eq!(info.duration, Some(30.0));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.url, "https://i.imgur.com/A61SaA1.mp4");
        assert_eq!(format.ext, "mp4");
        assert_eq!(format.width, Some(480));
        assert_eq!(format.acodec.as_deref(), Some("none"));
        assert!(format.is_video_only());
    }

    #[test]
    fn still_image_is_an_error() {
        let data: Value = serde_json::from_str(
            r#"{"media":[{"type":"image","url":"https://i.imgur.com/x.jpg","metadata":{"is_animated":false}}]}"#,
        )
        .unwrap();
        let err = parse_media(&data, "x", "https://imgur.com/x").unwrap_err();
        assert!(err.to_string().contains("still image"));
    }
}
