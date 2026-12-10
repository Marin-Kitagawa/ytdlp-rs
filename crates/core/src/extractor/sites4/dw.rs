//! Deutsche Welle (DW) video and audio pages.
//!
//! Ported from `yt_dlp/extractor/dw.py` (`DWIE._real_extract`). Upstream read
//! hidden form inputs (`media_title`, `media_id`, `file_name`) from the old
//! `/av-{id}` pages, which have since been replaced by a React application.
//! The current pages expose the same data in two stable public shapes:
//!
//! - video pages carry a schema.org `VideoObject` JSON-LD block whose
//!   `contentUrl` is an HLS manifest;
//! - audio pages carry the mp3 URL plus title, teaser, poster and duration in
//!   the `window.__APP_STATE__` JSON (`mp3Src`, `name`, `teaser`,
//!   `posterImageUrl`, `duration`).
//!
//! `av-` URLs still redirect and are accepted; they are resolved as video and
//! fall back to the audio fields when the page has no `VideoObject`.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{first_url, json_unescape, media_ext, parse_iso_duration};

static MP3_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""mp3Src"\s*:\s*"([^"]+)""#).expect("DW mp3Src regex"));
static OG_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#""openGraphMetadata"\s*:\s*\{\s*"url"\s*:\s*"([^"]+)""#)
        .expect("DW openGraphMetadata regex")
});
static AUDIO_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)"trackingPageTypeKey"\s*:\s*"AUDIO".*?"name"\s*:\s*"((?:[^"\\]|\\.)*)""#)
        .expect("DW audio title regex")
});
static TEASER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)"mp3Src"\s*:\s*"[^"]+".*?"teaser"\s*:\s*"((?:[^"\\]|\\.)*)""#)
        .expect("DW teaser regex")
});
static POSTER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)"posterImageUrl"\s*:\s*"([^"]+)".*?"mp3Src""#).expect("DW poster regex")
});
static DURATION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)"mp3Src"\s*:\s*"[^"]+".*?"duration"\s*:\s*(\d+(?:\.\d+)?)"#)
        .expect("DW duration regex")
});

pub struct DwExtractor;

impl Extractor for DwExtractor {
    fn key(&self) -> &'static str {
        "dw"
    }

    fn suitable(&self, url: &str) -> bool {
        media_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (id, _kind) =
            media_parts(url).ok_or_else(|| Error::NoMedia(format!("not a DW page URL: {url}")))?;
        let page = crate::extractor::sites::request_text(ctx, url, &[], "DW page")?;
        parse_page(&page, &id, url)
    }
}

/// `(media id, kind)` from a DW media page path.
///
/// Accepted shapes:
/// - `https://www.dw.com/en/intelligent-light/video-19112290`
/// - `https://www.dw.com/en/worldlink-my-business/audio-19111941`
/// - `https://www.dw.com/en/intelligent-light/av-19112290` (legacy, redirects)
fn media_parts(input: &str) -> Option<(String, &'static str)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "dw.com") {
        return None;
    }
    let last = path_segments(&parsed).pop()?;
    let (kind, id) = last.rsplit_once('-')?;
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    let kind = match kind {
        "video" => "video",
        "audio" => "audio",
        "av" => "av",
        _ => return None,
    };
    Some((id.to_string(), kind))
}

fn capture(regex: &Regex, text: &str) -> Option<String> {
    regex
        .captures(text)
        .and_then(|captures| captures.get(1))
        .map(|value| json_unescape(value.as_str()))
        .filter(|value| !value.is_empty())
}

/// Map a DW media page onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    if let Some(object) = super::video_object(html) {
        if let Some(media_url) = text_at(&object, &["contentUrl"]) {
            return parse_video(&object, &media_url, id, webpage_url);
        }
    }
    parse_audio(html, id, webpage_url)
}

fn parse_video(
    object: &Value,
    media_url: &str,
    id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let manifest = media_url.contains(".m3u8");
    let ext = if manifest {
        "mp4".to_string()
    } else {
        media_ext(media_url, "mp4")
    };
    let format = Format {
        format_id: if manifest { "hls".into() } else { ext.clone() },
        url: media_url.to_string(),
        ext: ext.clone(),
        protocol: if manifest {
            "m3u8_native".into()
        } else {
            "https".into()
        },
        ..Default::default()
    };

    let mut info = Info::new("dw", webpage_url);
    info.id = id.to_string();
    info.title = text_at(object, &["name"]).unwrap_or_else(|| format!("DW {id}"));
    info.description = text_at(object, &["description"]);
    info.duration = text_at(object, &["duration"]).and_then(|raw| parse_iso_duration(&raw));
    info.thumbnail = object.get("thumbnailUrl").and_then(first_url);
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

fn parse_audio(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let media_url = capture(&MP3_RE, html)
        .or_else(|| capture(&OG_URL_RE, html))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "DW page {id} exposes neither a VideoObject nor an audio source"
            ))
        })?;
    let ext = media_ext(&media_url, "mp3");
    let format = Format {
        format_id: ext.clone(),
        url: media_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(ext.clone()),
        ..Default::default()
    };

    let mut info = Info::new("dw", webpage_url);
    info.id = id.to_string();
    info.title = capture(&AUDIO_TITLE_RE, html).unwrap_or_else(|| format!("DW {id}"));
    info.description = capture(&TEASER_RE, html);
    info.duration = capture(&DURATION_RE, html).and_then(|raw| raw.parse::<f64>().ok());
    info.thumbnail = capture(&POSTER_RE, html);
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO_PAGE: &str = r#"
      <html><head>
      <script data-rh="true" type="application/ld+json">{"@context":"https://schema.org","@type":"VideoObject","name":"Intelligent light","description":"Scientists are developing the lighting of the future.","thumbnailUrl":["https://static.dw.com/image/18342580_804.jpg","https://static.dw.com/image/18342580_604.jpg"],"uploadDate":"2016-06-03T01:27:02Z","duration":"PT3M14S","contentUrl":"https://hlsvod.dw.com/i/Events/mp4/tt/tt20160313_licht_,sd,hd,.mp4.csmil/master.m3u8","inLanguage":"en"}</script>
      </head></html>"#;

    const AUDIO_PAGE: &str = r#"
      <html><body><script> window.__APP_STATE__={"/graph-api/en/road/content":{"data":{
      "trackingId":19111941,"trackingPageTypeKey":"AUDIO","name":"WorldLink: My business","title":"WorldLink",
      "posterImageUrl":"https://static.dw.com/image/19110367_605.webp",
      "mp3Src":"https://radiodownloaddw-a.akamaihd.net/Events/dwelle/dira/mp3/eng/BF78D5E7_2.mp3",
      "formattedDuration":"55:00","duration":3300,
      "teaser":"This week on the show: the young Iraqi who's launched his own mini-market."
      }}}</script></body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.dw.com/en/intelligent-light/video-19112290",
            "https://www.dw.com/en/worldlink-my-business/audio-19111941",
            "https://www.dw.com/en/intelligent-light/av-19112290",
            "http://dw.com/en/foo/video-123",
        ] {
            assert!(DwExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.dw.com/",
            "https://www.dw.com/en/no-hope/a-19111009",
            "https://www.dw.com/en/foo/video-notanid",
            "https://example.com/en/foo/video-19112290",
        ] {
            assert!(!DwExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_video_page() {
        let info = parse_page(
            VIDEO_PAGE,
            "19112290",
            "https://www.dw.com/en/intelligent-light/video-19112290",
        )
        .expect("info");
        assert_eq!(info.id, "19112290");
        assert_eq!(info.title, "Intelligent light");
        assert_eq!(info.duration, Some(194.0));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.protocol, "m3u8_native");
        assert_eq!(format.ext, "mp4");
        assert!(format.has_video());
        assert!(format.has_audio());
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://static.dw.com/image/18342580_804.jpg")
        );
    }

    #[test]
    fn parses_audio_page() {
        let info = parse_page(
            AUDIO_PAGE,
            "19111941",
            "https://www.dw.com/en/worldlink-my-business/audio-19111941",
        )
        .expect("info");
        assert_eq!(info.id, "19111941");
        assert_eq!(info.title, "WorldLink: My business");
        assert_eq!(info.duration, Some(3300.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://static.dw.com/image/19110367_605.webp")
        );
        let format = &info.formats[0];
        assert_eq!(format.ext, "mp3");
        assert!(format.is_audio_only());
        assert_eq!(format.acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn page_without_media_is_an_error() {
        let err = parse_page(
            "<html>nothing</html>",
            "1",
            "https://www.dw.com/en/x/video-1",
        )
        .unwrap_err();
        assert!(err.to_string().contains("neither a VideoObject"));
    }
}
