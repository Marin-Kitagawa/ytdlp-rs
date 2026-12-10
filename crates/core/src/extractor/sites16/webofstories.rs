//! Web of Stories oral-history interviews.
//!
//! Ported from `yt_dlp/extractor/webofstories.py` (`WebOfStoriesIE`). The story
//! page still publishes the player's `getEmbedCode(...)` arguments (speaker id,
//! story id, duration) and now also exposes a direct MP4 through `og:video` or
//! the player's `file:` setting. Only the MP4 is listed: the RTMP mirror that
//! upstream also emits is not a protocol the engine can download.
//!
//! `WebOfStoriesPlaylistIE` (`/playAll/{speaker}`) is a playlist and not ported.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{path_segments, strip_html};
use crate::extractor::sites16::{ext_from_url, get_text, meta_content};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

static STRONG_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)<strong>Title:\s*</strong>(.+?)<").expect("Web of Stories title regex")
});
static EMBED_CALL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)getEmbedCode\((.*?)\)").expect("Web of Stories embed call regex")
});
static FILE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)\bfile:\s*["']([^"']+)["']"#).expect("Web of Stories file regex")
});

pub struct WebOfStoriesExtractor;

impl Extractor for WebOfStoriesExtractor {
    fn key(&self) -> &'static str {
        "webofstories"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let fallback_id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Web of Stories URL: {url}")))?;
        let html = get_text(ctx, url, &[], "Web of Stories page")?;
        parse_page(&html, &fallback_id, url)
    }
}

/// Numeric story id from `/play/{id}` or `/play/{speaker}/{id}`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.strip_prefix("www.").unwrap_or(&host) != "webofstories.com" {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = match segments.as_slice() {
        [play, id] if play == "play" => id,
        [play, speaker, id] if play == "play" && !speaker.is_empty() => id,
        _ => return None,
    };
    (!id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit())).then(|| id.clone())
}

/// Map the story page onto `Info`.
pub fn parse_page(html: &str, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let params = embed_params(html);
    let story_id = params
        .as_ref()
        .map(|params| params.story_id.clone())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| fallback_id.to_string());

    let video = meta_content(html, &["og:video", "og:video:secure_url"])
        .filter(|url| url.starts_with("http"))
        .or_else(|| {
            FILE_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|value| value.as_str().to_string())
                .filter(|url| url.starts_with("http"))
        })
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Web of Stories story {story_id} exposes no MP4 source"
            ))
        })?;

    let title = meta_content(html, &["og:title", "twitter:title"])
        .or_else(|| {
            STRONG_TITLE_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|value| strip_html(value.as_str()))
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| story_id.clone());

    let mut info = Info::new("webofstories", webpage_url);
    info.id = story_id;
    info.title = title;
    info.description =
        meta_content(html, &["description", "og:description"]).filter(|text| !text.is_empty());
    info.thumbnail =
        meta_content(html, &["og:image", "twitter:image"]).filter(|url| url.starts_with("http"));
    info.duration = params.as_ref().and_then(|params| params.duration);
    info.ext = Some("mp4".into());
    info.formats = vec![Format {
        format_id: "mp4_sd".into(),
        protocol: if video.starts_with("https") {
            "https".into()
        } else {
            "http".into()
        },
        ext: ext_from_url(&video, "mp4"),
        url: video,
        ..Default::default()
    }];
    Ok(info)
}

/// The subset of `getEmbedCode(size, speakerId, storyId, storyDuration, ...)`
/// this port uses.
#[derive(Debug, Default, PartialEq)]
pub struct EmbedParams {
    pub story_id: String,
    pub duration: Option<f64>,
}

/// Parse the `getEmbedCode(...)` argument list.
pub fn embed_params(html: &str) -> Option<EmbedParams> {
    let raw = EMBED_CALL_RE.captures(html)?.get(1)?.as_str();
    let args: Vec<String> = raw
        .split(',')
        .map(|arg| {
            arg.trim()
                .trim_matches(|ch| ch == '\'' || ch == '"')
                .trim()
                .to_string()
        })
        .collect();
    let story_id = args.get(2)?.clone();
    if story_id.is_empty() || !story_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let duration = args
        .get(3)
        .and_then(|value| value.parse::<f64>().ok())
        .filter(|duration| *duration > 0.0);
    Some(EmbedParams { story_id, duration })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r##"<html><head>
      <meta property="og:title"  content="The temperature of the sun" />
      <meta property="og:image"  content="https://d3qf61oza7ty3z.cloudfront.net/images/1003/1003.jpg" />
      <meta name="description" content="Hans Bethe talks about calculating the temperature of the sun"/>
      <meta property="og:video"  content="https://d2o4yifwfks2gg.cloudfront.net/stories/1003/71.mp4" />
      </head><body>
      <p><strong>Title: </strong>The temperature of the sun  			</p>
      <script>
      $("#embedCode").html(getEmbedCode(size,  										  1003,  										  4536,  										  238,  										  'GL',  										  true,  										  'https://d3qf61oza7ty3z.cloudfront.net/images/1003/1003.jpg',  										  !true,  										  '71',  										  71));
      </script>
      </body></html>"##;

    #[test]
    fn url_matching() {
        for url in [
            "http://www.webofstories.com/play/hans.bethe/71",
            "http://www.webofstories.com/play/55908",
            "http://www.webofstories.com/play/54215?o=MS",
            "https://webofstories.com/play/123",
        ] {
            assert!(WebOfStoriesExtractor.suitable(url), "{url}");
        }
        for url in [
            "http://www.webofstories.com/playAll/donald.knuth",
            "http://www.webofstories.com/",
            "http://www.webofstories.com/play/hans.bethe",
            "http://www.webofstories.com/play/abc",
            "https://example.com/play/71",
        ] {
            assert!(!WebOfStoriesExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_embed_parameters() {
        let params = embed_params(PAGE).expect("params");
        assert_eq!(params.story_id, "4536");
        assert_eq!(params.duration, Some(238.0));
        assert!(embed_params("<html></html>").is_none());
    }

    #[test]
    fn parses_page_and_mp4() {
        let info =
            parse_page(PAGE, "71", "http://www.webofstories.com/play/hans.bethe/71").expect("info");
        assert_eq!(info.id, "4536");
        assert_eq!(info.title, "The temperature of the sun");
        assert_eq!(
            info.description.as_deref(),
            Some("Hans Bethe talks about calculating the temperature of the sun")
        );
        assert!(info.thumbnail.as_deref().unwrap().ends_with("1003.jpg"));
        assert_eq!(info.duration, Some(238.0));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "mp4_sd");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[0].protocol, "https");
        assert_eq!(
            info.formats[0].url,
            "https://d2o4yifwfks2gg.cloudfront.net/stories/1003/71.mp4"
        );
    }

    #[test]
    fn missing_video_is_an_error() {
        let err = parse_page(
            r#"<html><meta property="og:title" content="x"></html>"#,
            "1",
            "http://www.webofstories.com/play/1",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no MP4 source"));
    }

    #[test]
    fn quoted_title_is_decoded() {
        let info = parse_page(
            r#"<meta property="og:title" content="&quot;A Leg to Stand On&quot;" />
               <meta property="og:video" content="https://x.test/a.mp4" />"#,
            "54215",
            "http://www.webofstories.com/play/54215",
        )
        .unwrap();
        assert_eq!(info.title, "\"A Leg to Stand On\"");
        assert_eq!(info.id, "54215");
    }
}
