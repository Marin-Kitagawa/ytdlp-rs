//! Fox News and Fox Business video.
//!
//! Ported from `yt_dlp/extractor/foxnews.py`. All three upstream classes share
//! the same Akamai AMP feed (see [`super::amp`]):
//!
//! ```text
//! GET https://api.foxnews.com/v3/video-player/{id}?callback=uid_{id}
//! ```
//!
//! - `FoxNewsExtractor` (`foxnews`) handles `video.foxnews.com/v/{id}` and the
//!   `video-embed.html`/`embed.js` players on Fox News and Fox Business.
//! - `FoxNewsVideoExtractor` (`foxnews:video`) handles `foxnews.com/video/{id}`.
//! - `FoxNewsArticleExtractor` (`foxnews:article`) reads `data-video-id` (or an
//!   embedded player URL) from an article page and resolves the same feed.
//!
//! Upstream's `_extract_embed_urls` helper is reproduced for the article case.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::path_segments;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::amp::{feed_info, strip_jsonp};
use super::{get_text, query_param};

const FEED: &str = "https://api.foxnews.com/v3/video-player";

static DATA_VIDEO_ID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)data-video-id\s*=\s*["']([^"']+)["']"#).expect("data-video-id regex")
});
static EMBED_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?i)video\.foxnews\.com/v/(?:video-embed\.html|embed\.js)\?[^"'<>]*?\b(?:video_)?id=(\d+)"#,
    )
    .expect("fox embed regex")
});

pub struct FoxNewsExtractor;

impl Extractor for FoxNewsExtractor {
    fn key(&self) -> &'static str {
        "foxnews"
    }

    fn suitable(&self, url: &str) -> bool {
        video_page_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_page_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Fox News video URL: {url}")))?;
        video_feed(ctx, &id, url, "foxnews")
    }
}

pub struct FoxNewsVideoExtractor;

impl Extractor for FoxNewsVideoExtractor {
    fn key(&self) -> &'static str {
        "foxnews:video"
    }

    fn suitable(&self, url: &str) -> bool {
        site_video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = site_video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Fox News video page: {url}")))?;
        video_feed(ctx, &id, url, "foxnews:video")
    }
}

pub struct FoxNewsArticleExtractor;

impl Extractor for FoxNewsArticleExtractor {
    fn key(&self) -> &'static str {
        "foxnews:article"
    }

    fn suitable(&self, url: &str) -> bool {
        article_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = article_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Fox News article URL: {url}")))?;
        let page = get_text(ctx, url, &[], "Fox News article page")?;
        let id = article_video_id(&page).ok_or_else(|| {
            Error::NoMedia(format!(
                "Fox News article {display_id} has no data-video-id or video player embed"
            ))
        })?;
        video_feed(ctx, &id, url, "foxnews:article")
    }
}

/// Id from `video.(insider.)foxnews|foxbusiness.com/v/{id}` and the
/// `video-embed.html` / `embed.js` query shapes.
pub fn video_page_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "video.foxnews.com"
            | "video.insider.foxnews.com"
            | "video.foxbusiness.com"
            | "video.insider.foxbusiness.com"
    ) {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.first().map(String::as_str) != Some("v") {
        return None;
    }
    match segments.get(1).map(String::as_str) {
        Some("video-embed.html") | Some("embed.js") => query_param(input, "video_id")
            .or_else(|| query_param(input, "id"))
            .and_then(|id| digit_prefix(&id)),
        Some(segment) => digit_prefix(segment),
        None => None,
    }
}

/// Id from `foxnews.com/video/{id}`.
pub fn site_video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "foxnews.com" {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [video, id, ..] if video == "video" => digit_prefix(id),
        _ => None,
    }
}

/// Display slug of an article page, excluding `/v/`, `/video/` and the root.
pub fn article_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "foxnews.com" && host != "insider.foxnews.com" {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 2 {
        return None;
    }
    let first = segments.first()?.as_str();
    if first == "v" || first == "video" {
        return None;
    }
    let last = segments.last()?;
    let stem = last.split('.').next().unwrap_or(last);
    let usable = !stem.is_empty()
        && stem
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        && stem.chars().any(|ch| ch.is_ascii_lowercase());
    usable.then(|| stem.to_string())
}

/// Video id announcement on an article page: `data-video-id` first, then an
/// embedded `video.foxnews.com` player URL.
pub fn article_video_id(html: &str) -> Option<String> {
    if let Some(capture) = DATA_VIDEO_ID_RE.captures(html) {
        if let Some(id) = capture.get(1) {
            return Some(id.as_str().trim().to_string());
        }
    }
    EMBED_RE
        .captures(html)
        .and_then(|capture| capture.get(1))
        .map(|id| id.as_str().to_string())
}

fn video_feed(ctx: &Ctx, id: &str, webpage_url: &str, key: &str) -> Result<Info, Error> {
    let feed_url = format!("{FEED}/{id}?callback=uid_{id}");
    let body = get_text(
        ctx,
        &feed_url,
        &[("Accept", "application/json, application/javascript")],
        "Fox News video feed",
    )?;
    let feed: Value = serde_json::from_str(strip_jsonp(&body))
        .map_err(|err| Error::NoMedia(format!("Fox News feed for {id}: {err}")))?;
    let mut info = feed_info(&feed, id, webpage_url, key)?;
    info.id = id.to_string();
    info.extractor_key = key.to_string();
    info.extractor = "Fox News (ytdlp-rs)".into();
    Ok(info)
}

fn digit_prefix(raw: &str) -> Option<String> {
    let digits: String = raw.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    (!digits.is_empty()).then_some(digits)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"{
      "channel": {
        "pubDate": "Fri, 17 Feb 2023 05:22:24 GMT",
        "item": {
          "title": "Tucker Carlson joins 'Gutfeld!' to discuss his new documentary",
          "description": "Fox News host Tucker Carlson joins 'Gutfeld!' to discuss his new documentary 'The Death of Comedy?' on Fox Nation and the loss of free expression.",
          "guid": "6320653836112",
          "pubDate": "Fri, 17 Feb 2023 05:22:24 GMT",
          "dc-date": "2023-02-17T05:22:24.839Z",
          "itunes-duration": "00:06:44",
          "media-group": {
            "media-content": [{
              "@attributes": {
                "isDefault": true,
                "url": "https://manifest.prod.boltdns.net/manifest/v1/hls/v4/clear/694940094001/x/10s/master.m3u8?fastly_token=abc",
                "duration": "404",
                "type": "application/x-mpegURL"
              },
              "media-category": {"@attributes": {"label": "HLS_ALL"}}
            }],
            "media-title": "Tucker Carlson joins 'Gutfeld!' to discuss his new documentary",
            "media-description": "Fox News host Tucker Carlson joins 'Gutfeld!' to discuss his new documentary.",
            "media-thumbnail": {"@attributes": {
              "url": "https://cf-images.us-east-1.prod.boltdns.net/v1/static/694940094001/x/1280x720/match/image.jpg",
              "width": "320",
              "height": "240"
            }}
          }
        }
      }
    }"#;

    #[test]
    fn page_url_matching() {
        for url in [
            "https://video.foxnews.com/v/6320653836112",
            "http://video.foxnews.com/v/3937480/frozen-in-time/#sp=show-clips",
            "http://video.insider.foxnews.com/v/video-embed.html?video_id=5099377331001&autoplay=true",
            "http://video.foxnews.com/v/video-embed.html?video_id=3937480&d=video.foxnews.com",
            "http://video.foxbusiness.com/v/4442309889001",
        ] {
            assert!(FoxNewsExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://video.foxnews.com/v/",
            "https://www.foxnews.com/video/6328632286112",
            "https://www.foxnews.com/politics/2016/09/08/story.html",
            "https://example.com/v/123",
        ] {
            assert!(!FoxNewsExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn video_and_article_url_matching() {
        assert!(FoxNewsVideoExtractor.suitable("https://www.foxnews.com/video/6328632286112"));
        assert!(!FoxNewsVideoExtractor.suitable("https://www.foxnews.com/v/6328632286112"));
        assert!(!FoxNewsVideoExtractor.suitable("https://www.foxnews.com/politics/x"));

        for url in [
            "https://www.foxnews.com/politics/2016/09/08/buzz-about-bud-clinton-camp-denies-claims-wore-earpiece-at-forum.html",
            "https://www.foxnews.com/us/2018/03/09/parkland-survivor-kyle-kashuv-on-meeting-trump-his-app-to-prevent-another-school-shooting.amp.html?__twitter_impression=true",
            "http://insider.foxnews.com/2016/08/25/univ-wisconsin-student-group-pushing-silence-certain-words",
        ] {
            assert!(FoxNewsArticleExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.foxnews.com/",
            "https://www.foxnews.com/video/6328632286112",
            "https://www.foxnews.com/v/x",
            "https://example.com/politics/2016/09/08/story.html",
        ] {
            assert!(!FoxNewsArticleExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_amp_feed() {
        let feed: Value = serde_json::from_str(FEED).unwrap();
        let info = feed_info(
            &feed,
            "6320653836112",
            "https://video.foxnews.com/v/6320653836112",
            "foxnews",
        )
        .expect("info");
        assert_eq!(info.id, "6320653836112");
        assert_eq!(
            info.title,
            "Tucker Carlson joins 'Gutfeld!' to discuss his new documentary"
        );
        assert_eq!(info.duration, Some(404.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some(
                "https://cf-images.us-east-1.prod.boltdns.net/v1/static/694940094001/x/1280x720/match/image.jpg"
            )
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "HLS_ALL");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn article_video_id_shapes() {
        assert_eq!(
            article_video_id(r#"<div data-video-id="5116295019001"></div>"#).as_deref(),
            Some("5116295019001")
        );
        assert_eq!(
            article_video_id(
                r#"<iframe src="https://video.foxnews.com/v/video-embed.html?video_id=5748266721001&share=true"></iframe>"#
            )
            .as_deref(),
            Some("5748266721001")
        );
        assert_eq!(
            article_video_id(
                r#"<iframe src="https://video.foxnews.com/v/embed.js?id=3937480"></iframe>"#
            )
            .as_deref(),
            Some("3937480")
        );
        assert!(article_video_id("<html></html>").is_none());
    }
}
