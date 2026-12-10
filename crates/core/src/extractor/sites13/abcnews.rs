//! ABC News video pages.
//!
//! Ported from `yt_dlp/extractor/abcnews.py` (`AbcNewsVideoIE`, an `AMPIE`
//! subclass). The video id is read from the URL and the AMP feed is fetched
//! from the public itemfeed endpoint:
//!
//! ```text
//! GET https://abcnews.go.com/video/itemfeed?id={video_id}
//! ```
//!
//! The story extractor (`AbcNewsIE`) is not ported: the current page payload
//! dropped the `everscroll` list upstream indexes and `featuredVideo` no longer
//! contains the `video.feed` reference, so upstream itself fails on story URLs
//! with `KeyError('everscroll')`. Only `/video/...`, `/video/embed`,
//! `/video/itemfeed` and the FiveThirtyEight embed are handled.

use serde_json::Value;

use crate::extractor::sites::path_segments;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::amp::feed_info;
use super::{get_text, query_param};

const ITEMFEED: &str = "https://abcnews.go.com/video/itemfeed?id=";

pub struct AbcNewsVideoExtractor;

impl Extractor for AbcNewsVideoExtractor {
    fn key(&self) -> &'static str {
        "abcnews:video"
    }

    fn suitable(&self, url: &str) -> bool {
        video_ref(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (video_id, _display_id) = video_ref(url)
            .ok_or_else(|| Error::NoMedia(format!("not an ABC News video URL: {url}")))?;
        let body = get_text(
            ctx,
            &format!("{ITEMFEED}{video_id}"),
            &[("Accept", "application/json")],
            "ABC News video feed",
        )?;
        let feed: Value = serde_json::from_str(super::amp::strip_jsonp(&body))
            .map_err(|err| Error::NoMedia(format!("ABC News feed for {video_id}: {err}")))?;
        let mut info = feed_info(&feed, &video_id, url, "abcnews:video")?;
        info.id = video_id;
        info.extractor_key = "abcnews:video".into();
        info.extractor = "ABC News (ytdlp-rs)".into();
        Ok(info)
    }
}

/// Video id (and, for `/video/{display}-{id}` pages, the display id).
/// Mirrors `AbcNewsVideoIE._VALID_URL`.
pub fn video_ref(input: &str) -> Option<(String, Option<String>)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let segments = path_segments(&parsed);

    if host == "fivethirtyeight.abcnews.go.com" {
        // /video/embed/{page}/{id}
        let id = segments.last()?;
        return digit_id(id).map(|id| (id, None));
    }
    if host != "abcnews.go.com" {
        return None;
    }

    let video_at = segments.iter().position(|segment| segment == "video")?;
    let after = &segments[video_at + 1..];
    match after.first().map(String::as_str) {
        Some("embed") | Some("itemfeed") => {
            let id = query_param(input, "id")?;
            digit_id(&id).map(|id| (id, None))
        }
        Some(_) => {
            // /{...}/video/{display_id}-{id}
            let (display, id) = after.last()?.rsplit_once('-')?;
            if display.is_empty() {
                return None;
            }
            digit_id(id).map(|id| (id, Some(display.to_string())))
        }
        None => None,
    }
}

fn digit_id(raw: &str) -> Option<String> {
    (!raw.is_empty() && raw.chars().all(|ch| ch.is_ascii_digit())).then(|| raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"{
      "channel": {
        "item": {
          "guid": "20411932",
          "title": "'This Week' Exclusive: Iran's Foreign Minister Zarif",
          "pubDate": "Sun, 29 Sep 2013 11:30:00 GMT",
          "media-group": {
            "media-title": "'This Week' Exclusive: Iran's Foreign Minister Zarif",
            "media-description": "George Stephanopoulos goes one-on-one with Iranian Foreign Minister Dr. Javad Zarif.",
            "media-thumbnail": {"@attributes": {"url": "https://s.abcnews.com/images/ThisWeek/abc_tw_zarif_130929_wg.jpg", "width": "640", "height": "360"}},
            "media-content": [
              {"@attributes": {"url": "https://service-pkgabcnews.akamaized.net/opp/hls/abcnews/130929_tw_zarif_1003_,500,700,.mp4.csmil/manifest.f4m", "type": "video/f4m", "duration": "180"}},
              {"@attributes": {"url": "https://service-pkgabcnews.akamaized.net/opp/hls/abcnews/130929_tw_zarif_1003_,500,700,.mp4.csmil/playlist.m3u8", "type": "application/x-mpegURL", "duration": "180"}},
              {"@attributes": {"url": "https://ondemand.abcnews.com/playback/abcnews/130929_tw_zarif_1003_700.mp4", "type": "video/mp4"}},
              {"@attributes": {"url": "https://ondemand.abcnews.com/playback/abcnews/130929_tw_zarif_1003_700.mp4", "type": "video/mp4"}}
            ]
          }
        }
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "http://abcnews.go.com/ThisWeek/video/week-exclusive-irans-foreign-minister-zarif-20411932",
            "http://abcnews.go.com/video/embed?id=46979033",
            "http://abcnews.go.com/2020/video/2020-husband-stands-teacher-jail-student-affairs-26119478",
            "http://abcnews.go.com/video/itemfeed?id=46979033",
            "https://abcnews.go.com/GMA/News/video/history-christmas-story-67894761",
            "https://fivethirtyeight.abcnews.go.com/video/embed/123/46979033",
        ] {
            assert!(AbcNewsVideoExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://abcnews.go.com/",
            "https://abcnews.go.com/Entertainment/peter-billingsley-child-actor-christmas-story-hollywood-power/story?id=51286501",
            "https://abcnews.go.com/video/embed",
            "https://abcnews.go.com/video/embed?id=abc",
            "https://example.com/video/foo-123",
        ] {
            assert!(!AbcNewsVideoExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn ids_are_extracted() {
        assert_eq!(
            video_ref("https://abcnews.go.com/GMA/News/video/history-christmas-story-67894761")
                .unwrap(),
            (
                "67894761".to_string(),
                Some("history-christmas-story".to_string())
            )
        );
        assert_eq!(
            video_ref("https://abcnews.go.com/video/embed?id=46979033").unwrap(),
            ("46979033".to_string(), None)
        );
        assert_eq!(
            video_ref("https://fivethirtyeight.abcnews.go.com/video/embed/123/46979033").unwrap(),
            ("46979033".to_string(), None)
        );
    }

    #[test]
    fn parses_feed_and_skips_flash() {
        let feed: Value = serde_json::from_str(FEED).unwrap();
        let info = feed_info(
            &feed,
            "20411932",
            "http://abcnews.go.com/ThisWeek/video/week-exclusive-irans-foreign-minister-zarif-20411932",
            "abcnews:video",
        )
        .expect("info");
        assert_eq!(info.id, "20411932");
        assert_eq!(
            info.title,
            "'This Week' Exclusive: Iran's Foreign Minister Zarif"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("George Stephanopoulos goes one-on-one with Iranian Foreign Minister Dr. Javad Zarif.")
        );
        assert_eq!(info.duration, Some(180.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://s.abcnews.com/images/ThisWeek/abc_tw_zarif_130929_wg.jpg")
        );
        assert_eq!(info.formats.len(), 2, "f4m skipped, duplicate mp4 merged");
        let hls = &info.formats[0];
        assert_eq!(hls.format_id, "hls");
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        assert!(hls.url.ends_with("/playlist.m3u8"));
        assert_eq!(info.formats[1].ext, "mp4");
        assert_eq!(info.formats[1].protocol, "https");
    }

    #[test]
    fn feed_error_is_reported() {
        let feed: Value =
            serde_json::from_str(r#"{"error": "The requested video was not found"}"#).unwrap();
        let err = feed_info(
            &feed,
            "1",
            "https://abcnews.go.com/video/embed?id=1",
            "abcnews:video",
        )
        .unwrap_err();
        assert!(err
            .to_string()
            .contains("The requested video was not found"));
    }
}
