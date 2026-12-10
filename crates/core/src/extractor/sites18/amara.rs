//! Amara collaborative subtitling videos.
//!
//! Ported from `yt_dlp/extractor/amara.py` (`AmaraIE._real_extract`). Amara
//! stores the original media URL of every captioned video and exposes it
//! through `amara.org/api/videos/{id}/?format=json` as `all_urls[0]`. Most
//! entries point at YouTube or Vimeo, which upstream hands to those extractors
//! as a `url_transparent` result; this port calls the matching in-tree
//! extractor and keeps Amara's title/description/thumbnail/duration, while the
//! delegated id and formats stay authoritative. Direct file URLs are exposed
//! as a single progressive format.
//!
//! Amara has started gating some videos behind an account: those answer
//! `403 {"detail": "You do not have permission to perform this action."}` and
//! are reported as an error, not guessed.

use serde_json::Value;

use crate::extractor::sites::text_at;
use crate::extractor::sites::vimeo::VimeoExtractor;
use crate::extractor::youtube::YoutubeExtractor;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, media_ext};

pub struct AmaraExtractor;

impl Extractor for AmaraExtractor {
    fn key(&self) -> &'static str {
        "amara"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Amara video URL: {url}")))?;
        let meta = get_json(
            ctx,
            &format!("https://amara.org/api/videos/{id}/?format=json"),
            &[("Accept", "application/json")],
            "Amara video JSON",
        )?;
        let meta = parse_meta(&meta, &id)?;

        let mut info = match classify(&meta.media_url) {
            Target::Youtube(target) => YoutubeExtractor.extract(ctx, &target)?,
            Target::Vimeo(target) => VimeoExtractor.extract(ctx, &target)?,
            Target::Direct(target) => direct_info(&target, &id, url),
        };

        // Upstream is a `url_transparent` result: the delegated id, formats and
        // extractor stay, while Amara's metadata wins when it is present.
        info.title = meta.title;
        if meta.description.is_some() {
            info.description = meta.description;
        }
        if meta.thumbnail.is_some() {
            info.thumbnail = meta.thumbnail;
        }
        if meta.duration.is_some() {
            info.duration = meta.duration;
        }
        info.webpage_url = url.to_string();
        info.extractor_key = "amara".into();
        info.extractor = "Amara (ytdlp-rs)".into();
        Ok(info)
    }
}

/// Amara id from `amara.org/videos/{id}` or `amara.org/{lang}/videos/{id}`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "amara.org" {
        return None;
    }
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    let id = match segments.as_slice() {
        [videos, id, ..] if *videos == "videos" => *id,
        [language, videos, id, ..]
            if *videos == "videos"
                && !language.is_empty()
                && language
                    .chars()
                    .all(|ch| ch.is_ascii_alphanumeric() || ch == '_') =>
        {
            *id
        }
        _ => return None,
    };
    let valid = !id.is_empty() && id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '_');
    valid.then(|| id.to_string())
}

/// Metadata Amara exposes independently of the hosting site.
#[derive(Debug, Clone, PartialEq)]
pub struct Meta {
    pub title: String,
    pub description: Option<String>,
    pub thumbnail: Option<String>,
    pub duration: Option<f64>,
    pub media_url: String,
}

/// Map the Amara API document onto [`Meta`].
pub fn parse_meta(value: &Value, video_id: &str) -> Result<Meta, Error> {
    let title = text_at(value, &["title"])
        .filter(|title| !title.trim().is_empty())
        .ok_or_else(|| Error::NoMedia(format!("Amara video {video_id} has no title")))?;
    let media_url = value
        .get("all_urls")
        .and_then(Value::as_array)
        .and_then(|urls| urls.first())
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("Amara video {video_id} has no `all_urls` URL")))?;
    Ok(Meta {
        title,
        description: text_at(value, &["description"]).filter(|text| !text.is_empty()),
        thumbnail: text_at(value, &["thumbnail"]).filter(|url| url.starts_with("http")),
        duration: value.get("duration").and_then(|duration| match duration {
            Value::Number(number) => number.as_f64(),
            Value::String(text) => text.trim().parse().ok(),
            _ => None,
        }),
        media_url,
    })
}

/// Where Amara's `all_urls[0]` points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    Youtube(String),
    Vimeo(String),
    Direct(String),
}

/// Classify a media URL by host, mirroring upstream's `YoutubeIE`/`VimeoIE`
/// `suitable` checks.
pub fn classify(media_url: &str) -> Target {
    let host = url::Url::parse(media_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase))
        .map(|host| host.strip_prefix("www.").unwrap_or(&host).to_string())
        .unwrap_or_default();
    match host.as_str() {
        "youtube.com" | "m.youtube.com" | "youtu.be" | "music.youtube.com" => {
            Target::Youtube(media_url.to_string())
        }
        "vimeo.com" | "player.vimeo.com" => Target::Vimeo(media_url.to_string()),
        _ => Target::Direct(media_url.to_string()),
    }
}

fn direct_info(url: &str, video_id: &str, webpage_url: &str) -> Info {
    let ext = media_ext(url, "mp4");
    let mut info = Info::new("amara", webpage_url);
    info.id = video_id.to_string();
    info.ext = Some(ext.clone());
    info.formats = vec![Format {
        format_id: "direct".into(),
        url: url.to_string(),
        ext,
        protocol: "https".into(),
        ..Default::default()
    }];
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    const META: &str = r#"{
      "id": "kFovJd0lxKvD",
      "video_type": "Y",
      "title": "The Bigger Picture Is Bigger Than You!",
      "description": "A sermon.",
      "duration": 1735,
      "thumbnail": "https://userdata.amara.org/video/thumbnail/abc.jpg",
      "created": "2026-12-10T00:20:14Z",
      "all_urls": ["http://www.youtube.com/watch?v=uzd5pPsnbt0"],
      "languages": [{"code": "en", "published": true,
        "subtitles_uri": "https://amara.org/api/videos/kFovJd0lxKvD/languages/en/subtitles/?format=json"}]
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://amara.org/en/videos/jVx79ZKGK1ky/info/why-jury-trials-are-becoming-less-common/?tab=video",
            "https://www.amara.org/en/videos/kYkK1VUTWW5I/info/vimeo-at-ces-2011",
            "https://amara.org/videos/s8KL7I3jLmh6/info/the-danger-of-a-single-story/",
        ] {
            assert!(AmaraExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://amara.org/en/videos/",
            "https://amara.org/en/teams/x",
            "https://example.com/en/videos/jVx79ZKGK1ky/info/x",
        ] {
            assert!(!AmaraExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_api_metadata() {
        let value: Value = serde_json::from_str(META).unwrap();
        let meta = parse_meta(&value, "kFovJd0lxKvD").expect("meta");
        assert_eq!(meta.title, "The Bigger Picture Is Bigger Than You!");
        assert_eq!(meta.description.as_deref(), Some("A sermon."));
        assert_eq!(meta.duration, Some(1735.0));
        assert_eq!(
            meta.thumbnail.as_deref(),
            Some("https://userdata.amara.org/video/thumbnail/abc.jpg")
        );
        assert_eq!(meta.media_url, "http://www.youtube.com/watch?v=uzd5pPsnbt0");
    }

    #[test]
    fn classifies_media_hosts() {
        assert_eq!(
            classify("https://youtu.be/h6ZuVdvYnfE"),
            Target::Youtube("https://youtu.be/h6ZuVdvYnfE".into())
        );
        assert_eq!(
            classify("https://player.vimeo.com/video/18622084"),
            Target::Vimeo("https://player.vimeo.com/video/18622084".into())
        );
        assert_eq!(
            classify("https://cdn.example.test/a.mp4"),
            Target::Direct("https://cdn.example.test/a.mp4".into())
        );
    }

    #[test]
    fn metadata_without_media_url_is_an_error() {
        let value: Value = serde_json::from_str(r#"{"title": "x", "all_urls": []}"#).unwrap();
        let err = parse_meta(&value, "x").unwrap_err();
        assert!(err.to_string().contains("all_urls"));
    }

    #[test]
    fn direct_media_becomes_one_format() {
        let info = direct_info(
            "https://static.amara.org/videos/x.mp4",
            "x",
            "https://amara.org/en/videos/x/info/x",
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[0].protocol, "https");
    }
}
