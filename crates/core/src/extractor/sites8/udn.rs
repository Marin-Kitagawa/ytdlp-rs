//! 聯合影音 (video.udn.com) news clips.
//!
//! Ported from `yt_dlp/extractor/udn.py` (`UDNEmbedIE._real_extract`). The
//! player configuration is a JavaScript object (`var options = {...}`) with
//! single-quoted strings. Each entry under `video` is an API path that answers
//! with a signed CDN URL (plain text), which upstream fetches one by one.
//!
//! `hds` (`f4m`) is skipped: the engine has no F4M assembler. `hls` becomes one
//! `m3u8_native` format; `mp4` uses the signed URL and the `_720p_2628.mp4`
//! naming pattern for height/bitrate.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{absolute, host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{media_ext, request_text, unescape_js_single};

static TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?m)^\s*title\s*:\s*'((?:[^'\\]|\\.)*)'"#).expect("udn title regex")
});

static POSTER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?m)^\s*poster\s*:\s*'((?:[^'\\]|\\.)*)'"#).expect("udn poster regex")
});

static VIDEO_BLOCK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)\bvideo\s*:\s*\{(.*?)\}").expect("udn video block regex"));

static ENTRY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"([A-Za-z0-9_]+)\s*:\s*'([^']*)'"#).expect("udn video entry regex"));

static MP4_META_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"_(\d+)p_(\d+)\.mp4").expect("udn mp4 meta regex"));

pub struct UdnExtractor;

impl Extractor for UdnExtractor {
    fn key(&self) -> &'static str {
        "udn"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url).ok_or_else(|| Error::NoMedia(format!("not a UDN URL: {url}")))?;
        let page = request_text(ctx, url, "UDN page")?;
        let options = parse_options(&page).ok_or_else(|| {
            Error::NoMedia(format!(
                "UDN {id}: no `var options` player config on the page"
            ))
        })?;

        // External sites sometimes embed a YouTube clip instead of a UDN one.
        if let Some((_, youtube)) = options.videos.iter().find(|(kind, _)| kind == "youtube") {
            if let Some(embed) = absolute(url, youtube) {
                return crate::extractor::youtube::YoutubeExtractor.extract(ctx, &embed);
            }
        }

        let mut formats = Vec::new();
        for (kind, api_ref) in &options.videos {
            if kind == "youtube" || kind == "hds" {
                continue;
            }
            let Some(api_url) = absolute(url, api_ref) else {
                continue;
            };
            let body = request_text(ctx, &api_url, &format!("UDN {kind} media path"))?;
            let Some(media_ref) = clean_media_body(&body) else {
                continue;
            };
            let Some(media_url) = absolute(url, &media_ref) else {
                continue;
            };
            if let Some(format) = classify_media(&media_url, kind) {
                formats.push(format);
            }
        }

        if formats.is_empty() {
            return Err(Error::NoMedia(format!(
                "UDN {id}: no playable mp4/hls rendition"
            )));
        }

        let mut info = Info::new("udn", url);
        info.id = id;
        info.title = options.title.unwrap_or_else(|| "UDN video".to_string());
        info.thumbnail = options.poster;
        info.ext = formats.first().map(|format| format.ext.clone());
        info.formats = formats;
        Ok(info)
    }
}

/// `video.udn.com/embed/news/{id}` and `video.udn.com/play/news/{id}`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "video.udn.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 3 {
        return None;
    }
    let (kind, section, id) = (&segments[0], &segments[1], &segments[2]);
    if !(kind == "embed" || kind == "play") || section != "news" {
        return None;
    }
    (id.chars().all(|ch| ch.is_ascii_digit()) && !id.is_empty()).then_some(id.clone())
}

#[derive(Debug, Default)]
pub struct Options {
    pub title: Option<String>,
    pub poster: Option<String>,
    /// `(key, api path)` pairs from the `video` object, in page order.
    pub videos: Vec<(String, String)>,
}

/// Parse the `var options = {...}` player configuration.
pub fn parse_options(page: &str) -> Option<Options> {
    let start = page.find("var options")?;
    let brace = page[start..].find('{')? + start;
    let slice = &page[brace..];

    let title = TITLE_RE
        .captures(slice)
        .and_then(|captures| captures.get(1))
        .map(|value| unescape_js_single(value.as_str()))
        .filter(|text| !text.is_empty());
    let poster = POSTER_RE
        .captures(slice)
        .and_then(|captures| captures.get(1))
        .map(|value| unescape_js_single(value.as_str()))
        .filter(|text| !text.is_empty());

    let block = VIDEO_BLOCK_RE.captures(slice)?.get(1)?.as_str();
    let videos: Vec<(String, String)> = ENTRY_RE
        .captures_iter(block)
        .filter_map(|captures| {
            let key = captures.get(1)?.as_str().to_string();
            let value = captures.get(2)?.as_str().to_string();
            (!value.is_empty()).then_some((key, value))
        })
        .collect();
    if videos.is_empty() {
        return None;
    }

    Some(Options {
        title,
        poster,
        videos,
    })
}

/// The media-path endpoints answer with the signed URL as plain text.
fn clean_media_body(body: &str) -> Option<String> {
    let text = body.trim().trim_matches('"').trim();
    if text.starts_with("http://") || text.starts_with("https://") || text.starts_with("//") {
        Some(text.to_string())
    } else {
        None
    }
}

/// Map a resolved media URL onto a `Format`.
pub fn classify_media(media_url: &str, kind: &str) -> Option<Format> {
    let path = media_url
        .split(['?', '#'])
        .next()
        .unwrap_or(media_url)
        .to_ascii_lowercase();
    if path.ends_with(".m3u8") {
        return Some(Format {
            format_id: "hls".into(),
            url: media_url.to_string(),
            ext: "mp4".into(),
            protocol: "m3u8_native".into(),
            ..Default::default()
        });
    }
    if path.ends_with(".f4m") {
        return None;
    }
    let (height, tbr) = MP4_META_RE
        .captures(media_url)
        .map(|captures| {
            (
                captures
                    .get(1)
                    .and_then(|value| value.as_str().parse().ok()),
                captures
                    .get(2)
                    .and_then(|value| value.as_str().parse().ok()),
            )
        })
        .unwrap_or((None, None));
    Some(Format {
        format_id: format!("http-{kind}"),
        url: media_url.to_string(),
        ext: media_ext(media_url, "mp4"),
        protocol: "https".into(),
        height,
        tbr,
        ..Default::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><body><script>
    var query = uv.urlQuery();
    var options = {
        renderer: (!query.renderer ? uv.Player.Renderer.AUTO : query.renderer),
        title: '影／丹娜絲颱風暴風圈擴大 上午8:30發布海警',
        link: 'https://video.udn.com/news/1308561',
        poster: 'https://cdn.udn.com/img/720/photo/web/video/428934.jpg',
        video: {
            hls: '//video.udn.com/api-media/media-path/pvideo/250705123713619/0/hls/H/cdn',
            hds: '//video.udn.com/api-media/media-path/pvideo/250705123713619/0/hds/H/cdn',
            mp4: '//video.udn.com/api-media/media-path/pvideo/250705123713619/0/mp4/H/cdn'
        },
        subtitles: '//video.udn.com/api-player/video-subtitle/news/1308561',
        duration: '131'
    };
    </script></body></html>"#;

    #[test]
    fn url_matrix() {
        assert!(UdnExtractor.suitable("https://video.udn.com/embed/news/300040"));
        assert!(UdnExtractor.suitable("https://video.udn.com/play/news/303776"));
        assert!(!UdnExtractor.suitable("https://video.udn.com/news/1308561"));
        assert!(!UdnExtractor.suitable("https://video.udn.com/embed/news/abc"));
        assert!(!UdnExtractor.suitable("https://example.com/embed/news/300040"));
    }

    #[test]
    fn parses_options() {
        let options = parse_options(PAGE).expect("options");
        assert_eq!(
            options.title.as_deref(),
            Some("影／丹娜絲颱風暴風圈擴大 上午8:30發布海警")
        );
        assert_eq!(
            options.poster.as_deref(),
            Some("https://cdn.udn.com/img/720/photo/web/video/428934.jpg")
        );
        assert_eq!(options.videos.len(), 3);
        assert_eq!(options.videos[0].0, "hls");
    }

    #[test]
    fn classifies_manifest_and_mp4() {
        let hls = classify_media(
            "https://cdn.udn.com/vods3/250705123713619/playlist.m3u8?Signature=x",
            "hls",
        )
        .unwrap();
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");

        let mp4 = classify_media(
            "https://cdn.udn.com/media/video/250705123713619_720p_2628.mp4?Expires=1",
            "mp4",
        )
        .unwrap();
        assert_eq!(mp4.height, Some(720));
        assert_eq!(mp4.tbr, Some(2628.0));
        assert_eq!(mp4.format_id, "http-mp4");

        assert!(classify_media("https://cdn.udn.com/a.f4m", "hds").is_none());
    }

    #[test]
    fn media_body_must_be_a_url() {
        assert_eq!(
            clean_media_body("https://cdn.test/a.mp4\n").as_deref(),
            Some("https://cdn.test/a.mp4")
        );
        assert!(clean_media_body("<html>nope</html>").is_none());
    }
}
