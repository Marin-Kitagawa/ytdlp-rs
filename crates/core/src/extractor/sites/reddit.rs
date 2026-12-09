//! Reddit-hosted video posts (`v.redd.it`).
//!
//! Ported from `yt_dlp/extractor/reddit.py` (`RedditIE._real_extract`):
//! `GET https://www.reddit.com/{path}/.json`, then
//! `secure_media.reddit_video` (or the crosspost's) supplies `fallback_url`,
//! width/height, bitrate and duration. Reddit also exposes DASH/HLS manifests;
//! those are not enumerated here, so the fallback (video-only) MP4 is the only
//! format. Audio lives in a separate DASH stream upstream, which is a real
//! limitation of this port.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{f64_at, fetch_json, html_unescape, text_at, u32_at, u64_at};

static V_REDDIT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"v\.redd\.it/([^/?#&]+)").expect("v.redd.it regex"));

pub fn post_path(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host_ok = super::host_ends_with(&parsed, "reddit.com")
        || super::host_ends_with(&parsed, "redditmedia.com");
    if !host_ok {
        return None;
    }
    let path = parsed.path().trim_end_matches('/');
    if !path.contains("/comments/") {
        return None;
    }
    Some(path.to_string())
}

pub struct RedditExtractor;

impl Extractor for RedditExtractor {
    fn key(&self) -> &'static str {
        "reddit"
    }

    fn suitable(&self, url: &str) -> bool {
        post_path(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let path = post_path(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Reddit post URL: {url}")))?;
        let data = fetch_json(
            ctx,
            &format!("https://www.reddit.com{path}/.json"),
            "Reddit post JSON",
        )?;
        parse_listing(&data, url)
    }
}

fn reddit_video(post: &Value) -> Option<&Value> {
    let direct = [("secure_media", "reddit_video"), ("media", "reddit_video")];
    for (container, key) in direct {
        if let Some(video) = post
            .get(container)
            .and_then(|container| container.get(key))
            .filter(|video| video.is_object())
        {
            return Some(video);
        }
    }
    for parent in post
        .get("crosspost_parent_list")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        for (container, key) in direct {
            if let Some(video) = parent
                .get(container)
                .and_then(|container| container.get(key))
                .filter(|video| video.is_object())
            {
                return Some(video);
            }
        }
    }
    None
}

/// Map a Reddit listing response onto `Info`.
pub fn parse_listing(data: &Value, webpage_url: &str) -> Result<Info, Error> {
    if text_at(data, &["error"]).as_deref() == Some("403") {
        let reason = text_at(data, &["reason"]).unwrap_or_else(|| "unknown".to_string());
        return Err(Error::NoMedia(format!(
            "Reddit refused the post (403, reason: {reason}); it may be private or quarantined"
        )));
    }
    let post = data
        .as_array()
        .and_then(|items| items.first())
        .and_then(|item| item.get("data"))
        .and_then(|data| data.get("children"))
        .and_then(Value::as_array)
        .and_then(|children| children.first())
        .and_then(|child| child.get("data"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Reddit response for {webpage_url} has no post data (expected a listing array)"
            ))
        })?;

    let video = reddit_video(post).ok_or_else(|| {
        let has_manifest = post
            .get("media_metadata")
            .and_then(Value::as_object)
            .map(|media| {
                media
                    .values()
                    .any(|item| item.get("e").and_then(Value::as_str) == Some("RedditVideo"))
            })
            .unwrap_or(false);
        if has_manifest {
            Error::NoMedia(
                "Reddit post only exposes HLS/DASH manifests for its video, and this engine \
                 does not enumerate manifests"
                    .to_string(),
            )
        } else {
            Error::NoMedia(format!(
                "Reddit post at {webpage_url} is not a Reddit-hosted video"
            ))
        }
    })?;

    let fallback = text_at(video, &["fallback_url"]).ok_or_else(|| {
        Error::NoMedia(
            "Reddit video has no fallback MP4 URL; it may still be processing or manifest-only"
                .to_string(),
        )
    })?;
    let id = V_REDDIT_RE
        .captures(&fallback)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
        .unwrap_or_else(|| {
            post.get("id")
                .and_then(Value::as_str)
                .unwrap_or("reddit")
                .to_string()
        });

    let format = Format {
        format_id: "fallback".into(),
        url: fallback.clone(),
        ext: guess_ext(&fallback),
        protocol: "https".into(),
        vcodec: Some("h264".into()),
        acodec: Some("none".into()),
        width: u32_at(video, &["width"]),
        height: u32_at(video, &["height"]),
        tbr: f64_at(video, &["bitrate_kbps"]),
        filesize: u64_at(video, &["size"]),
        format_note: Some("DASH video, mp4_dash".into()),
        ..Default::default()
    };

    let thumbnail = post
        .get("preview")
        .and_then(|preview| preview.get("images"))
        .and_then(Value::as_array)
        .and_then(|images| images.first())
        .and_then(|image| image.get("source"))
        .and_then(|source| text_at(source, &["url"]))
        .map(|url| html_unescape(&url));

    let mut info = Info::new("reddit", webpage_url);
    info.id = id;
    info.title = text_at(post, &["title"]).unwrap_or_else(|| "Reddit video".to_string());
    info.description = text_at(post, &["selftext"]).filter(|text| !text.trim().is_empty());
    info.uploader = text_at(post, &["author"]);
    info.duration = f64_at(video, &["duration"]).or_else(|| f64_at(post, &["duration"]));
    info.thumbnail = thumbnail;
    info.ext = Some(format.ext.clone());
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LISTING: &str = r#"[{
      "kind": "Listing",
      "data": {"children": [{"kind": "t3", "data": {
        "id": "6rrwyj",
        "title": "Fixture Reddit title",
        "selftext": "Fixture selftext",
        "author": "fixture-author",
        "subreddit": "videos",
        "preview": {"images": [{"source": {"url": "https://preview.redd.it/fixture.jpg?width=1280&amp;format=pjpg"}}]},
        "secure_media": {"reddit_video": {
          "fallback_url": "https://v.redd.it/zv89llsvexdz/DASH_720.mp4?source=fallback",
          "width": 1280,
          "height": 720,
          "bitrate_kbps": 2500,
          "duration": 12
        }}
      }}]}
    }]"#;

    #[test]
    fn urls() {
        assert_eq!(
            post_path("https://www.reddit.com/r/videos/comments/6rrwyj/that_small_heart_attack/")
                .as_deref(),
            Some("/r/videos/comments/6rrwyj/that_small_heart_attack")
        );
        assert_eq!(
            post_path("https://old.reddit.com/user/x/comments/abc/title/").as_deref(),
            Some("/user/x/comments/abc/title")
        );
        assert_eq!(post_path("https://www.reddit.com/r/videos/"), None);
        assert_eq!(
            post_path("https://example.com/r/videos/comments/a/b/"),
            None
        );
    }

    #[test]
    fn listing_parses_fallback_format() {
        let data: Value = serde_json::from_str(LISTING).unwrap();
        let info = parse_listing(
            &data,
            "https://www.reddit.com/r/videos/comments/6rrwyj/that_small_heart_attack/",
        )
        .expect("info");
        assert_eq!(info.id, "zv89llsvexdz");
        assert_eq!(info.title, "Fixture Reddit title");
        assert_eq!(info.uploader.as_deref(), Some("fixture-author"));
        assert_eq!(info.duration, Some(12.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://preview.redd.it/fixture.jpg?width=1280&format=pjpg")
        );
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.height, Some(720));
        assert_eq!(format.tbr, Some(2500.0));
        assert_eq!(format.acodec.as_deref(), Some("none"));
        assert!(format.is_video_only());
    }

    #[test]
    fn non_video_post_is_an_error() {
        let data: Value = serde_json::from_str(
            r#"[{"data":{"children":[{"data":{"id":"x","title":"text only"}}]}}]"#,
        )
        .unwrap();
        let err = parse_listing(&data, "https://www.reddit.com/r/x/comments/x/y/").unwrap_err();
        assert!(err.to_string().contains("not a Reddit-hosted video"));
    }
}
