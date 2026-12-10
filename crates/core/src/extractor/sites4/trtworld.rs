//! TRT World video pages.
//!
//! Ported from `yt_dlp/extractor/trtworld.py` (`TrtWorldIE._real_extract`).
//! Upstream read the `__NUXT__` payload of the old site; TRT World has since
//! moved to Next.js, and the current `/video/tv/shows/{show}/play/{episode}`
//! pages carry the same schema.org `VideoObject` inside the React Server
//! Components payload. `contentUrl` is an HLS manifest on CloudFront.
//!
//! The page prints a plain schema.org `VideoObject` JSON-LD block in the head
//! and an escaped copy in the RSC payload. The plain block is preferred; the
//! escaped copy is decoded and used as a fallback.

use serde_json::Value;

use crate::extractor::sites::{host_ends_with, json_object_at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{first_url, json_unescape, media_ext, parse_iso_duration};

pub struct TrtWorldExtractor;

impl Extractor for TrtWorldExtractor {
    fn key(&self) -> &'static str {
        "trtworld"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = episode_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a TRT World video URL: {url}")))?;
        let page = crate::extractor::sites::request_text(ctx, url, &[], "TRT World page")?;
        parse_page(&page, &id, url)
    }
}

/// Episode id from `/video/tv/shows/{show}/play/{episode}`.
fn episode_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "trtworld.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [video, tv, shows, _show, play, episode]
            if video == "video" && tv == "tv" && shows == "shows" && play == "play" =>
        {
            Some(episode.clone())
        }
        _ => None,
    }
}

/// The `mainEntity` VideoObject embedded in the RSC payload.
fn main_entity(text: &str) -> Option<Value> {
    let marker = text.find("\"mainEntity\":")?;
    let start = marker + text.get(marker..)?.find('{')?;
    let object = json_object_at(text, start)?;
    serde_json::from_str(object).ok()
}

/// Map a TRT World video page onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let object = super::video_object(html)
        .or_else(|| main_entity(&json_unescape(html)))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "TRT World page {id} has no VideoObject JSON-LD block"
            ))
        })?;

    let media_url = text_at(&object, &["contentUrl"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "TRT World page {id} has no contentUrl in its JSON-LD"
            ))
        })?;
    let manifest = media_url.contains(".m3u8");
    let ext = if manifest {
        "mp4".to_string()
    } else {
        media_ext(&media_url, "mp4")
    };
    let format = Format {
        format_id: if manifest { "hls".into() } else { ext.clone() },
        url: media_url,
        ext: ext.clone(),
        protocol: if manifest {
            "m3u8_native".into()
        } else {
            "https".into()
        },
        ..Default::default()
    };

    let mut info = Info::new("trtworld", webpage_url);
    info.id = id.to_string();
    info.title = text_at(&object, &["name"]).unwrap_or_else(|| format!("TRT World {id}"));
    info.description = text_at(&object, &["description"]);
    info.duration = text_at(&object, &["duration"]).and_then(|raw| parse_iso_duration(&raw));
    info.thumbnail = object.get("thumbnailUrl").and_then(first_url);
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Mirrors the JSON-LD block TRT World prints in the page head. A second,
    // escaped copy also appears in the Next.js RSC payload; the plain block is
    // what the extractor prefers.
    const PAGE: &str = r#"<html><head><script type="application/ld+json">{"@context":"https://schema.org","@graph":[{"@type":"WebPage","name":"TRT World"},{"mainEntity":{"@type":"VideoObject","name":"Raising Expectations: The Truth About AI","description":"This series explores how AI is changing how we think and work.","thumbnailUrl":["https://cdn.test/thumb.jpg"],"uploadDate":"2026-08-31T07:03:34.682Z","contentUrl":"https://cdn.test/video.m3u8"}}]}</script></head><body></body></html>"#;

    const ESCAPED_PAGE: &str = r#"<html><body><script>self.__next_f.push([1,"12:[[\"$\",\"script\",null,{\"type\":\"application/ld+json\",\"dangerouslySetInnerHTML\":{\"__html\":\"{\"@context\":\"https://schema.org\",\"mainEntity\":{\"@type\":\"VideoObject\",\"name\":\"Escaped fixture\",\"contentUrl\":\"https://cdn.test/escaped.m3u8\"}}\"}}]]"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.trtworld.com/video/tv/shows/683ef88ecff794df5643fb6e/play/5b8ffcb9b96b",
            "https://trtworld.com/video/tv/shows/abc/play/def",
        ] {
            assert!(TrtWorldExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.trtworld.com/",
            "https://www.trtworld.com/video/tv/shows/683ef88ecff794df5643fb6e",
            "https://www.trtworld.com/video/tv/shows/a/play",
            "https://www.trtworld.com/article/1686f8f3ac11",
            "https://example.com/video/tv/shows/a/play/b",
        ] {
            assert!(!TrtWorldExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_embedded_json_ld() {
        let info = parse_page(
            PAGE,
            "5b8ffcb9b96b",
            "https://www.trtworld.com/video/tv/shows/683ef88ecff794df5643fb6e/play/5b8ffcb9b96b",
        )
        .expect("info");
        assert_eq!(info.id, "5b8ffcb9b96b");
        assert_eq!(info.title, "Raising Expectations: The Truth About AI");
        assert_eq!(
            info.description.as_deref(),
            Some("This series explores how AI is changing how we think and work.")
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn.test/thumb.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn parses_escaped_rsc_copy() {
        let info = parse_page(
            ESCAPED_PAGE,
            "escaped",
            "https://www.trtworld.com/video/tv/shows/a/play/escaped",
        )
        .expect("info");
        assert_eq!(info.title, "Escaped fixture");
        assert_eq!(info.formats[0].url, "https://cdn.test/escaped.m3u8");
    }

    #[test]
    fn page_without_json_ld_is_an_error() {
        let err = parse_page(
            "<html>nothing</html>",
            "x",
            "https://www.trtworld.com/video/tv/shows/a/play/x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no VideoObject"));
    }
}
