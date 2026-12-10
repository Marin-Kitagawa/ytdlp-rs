//! BuzzFeed articles with embedded videos.
//!
//! Ported from `yt_dlp/extractor/buzzfeed.py` (`BuzzFeedIE._real_extract`).
//! Upstream collected `rel:bf_bucket_data` video descriptors and Facebook embed
//! URLs and returned a playlist of URL results. The current pages no longer
//! emit those buckets; their videos are YouTube embeds in `subbuzz-youtube`
//! blocks. `Info` has no playlist representation, so this port resolves the
//! first embedded YouTube video through the engine's YouTube extractor, which
//! is the same delegation upstream performed for each entry.
//!
//! Facebook-hosted embeds are not resolved (the engine has no Facebook
//! extractor).

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

static YOUTUBE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?i)(?:youtube\.com/(?:watch\?(?:[^"'\s]*?&)?v=|embed/|shorts/|v/)|youtu\.be/)([A-Za-z0-9_-]{11})"#,
    )
    .expect("BuzzFeed YouTube regex")
});

pub struct BuzzFeedExtractor;

impl Extractor for BuzzFeedExtractor {
    fn key(&self) -> &'static str {
        "buzzfeed"
    }

    fn suitable(&self, url: &str) -> bool {
        article_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = article_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a BuzzFeed article URL: {url}")))?;
        let page = crate::extractor::sites::request_text(ctx, url, &[], "BuzzFeed page")?;
        let video_id = youtube_id(&page).ok_or_else(|| {
            Error::NoMedia(format!(
                "BuzzFeed article {id} has no embedded YouTube video"
            ))
        })?;
        let watch_url = format!("https://www.youtube.com/watch?v={video_id}");
        crate::extractor::youtube::YoutubeExtractor.extract(ctx, &watch_url)
    }
}

/// Article id: the last path segment (upstream's `_match_id`).
fn article_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "buzzfeed.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 2 {
        return None;
    }
    segments.last().cloned()
}

/// First YouTube id in the article, preferring the video embed block.
pub fn youtube_id(html: &str) -> Option<String> {
    if let Some(start) = html.find("subbuzz-youtube") {
        if let Some(id) = youtube_in(&html[start..]) {
            return Some(id);
        }
    }
    youtube_in(html)
}

fn youtube_in(text: &str) -> Option<String> {
    YOUTUBE_RE
        .captures(text)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <div class="subbuzz buzz-width--standard__subbuzz buzz-type--list__subbuzz subbuzz-youtube subbuzz-index-0" data-module="sra-youtube-video">
        <a class="subbuzz__media-link subbuzz-youtube__thumb" data-id="aVCR29aE_OQ" href="http://youtube.com/watch?v=aVCR29aE_OQ" target="_blank">
          <img data-src="https://img.youtube.com/vi/aVCR29aE_OQ/mqdefault.jpg" />
        </a>
      </div>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.buzzfeed.com/abagg/this-angry-ram-destroys-a-punching-bag-like-a-boss",
            "http://www.buzzfeed.com/sheridanwatson/look-at-this-cute-dog-omg?utm_term=4ldqpia",
            "https://buzzfeed.com/craigsilverman/the-most-adorable-crash-landing-ever#.eq7pX0BAmK",
        ] {
            assert!(BuzzFeedExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.buzzfeed.com/",
            "https://www.buzzfeed.com/videos",
            "https://example.com/abagg/this-angry-ram",
        ] {
            assert!(!BuzzFeedExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn finds_embedded_youtube_id() {
        assert_eq!(youtube_id(PAGE).as_deref(), Some("aVCR29aE_OQ"));
    }

    #[test]
    fn falls_back_to_global_search() {
        let page = r#"<iframe src="https://www.youtube.com/embed/mVmBL8B-In0"></iframe>"#;
        assert_eq!(youtube_id(page).as_deref(), Some("mVmBL8B-In0"));
        assert_eq!(youtube_id("<html>no video</html>"), None);
    }

    #[test]
    fn article_id_is_last_segment() {
        assert_eq!(
            article_id("https://www.buzzfeed.com/abagg/this-angry-ram?utm=x").as_deref(),
            Some("this-angry-ram")
        );
        assert_eq!(article_id("https://www.buzzfeed.com/videos"), None);
    }
}
