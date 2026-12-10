//! APA (Austria Presse Agentur) video embeds.
//!
//! Ported from `yt_dlp/extractor/apa.py` (`APAIE._real_extract`): the public
//! `/embed/{uuid}` page only bootstraps the player, so the real metadata is read
//! from `/player/{uuid}`. That page defines a `const source = {...}` object with
//! an HLS manifest, a progressive MP4 and a poster. A legacy page can instead
//! name a JW Platform media id, which upstream resolves through `JWPlatformIE`;
//! this port does the same with the existing `jwplatform` extractor.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::path_segments;
use crate::extractor::sites2::jwplatform::JwPlatformExtractor;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::xml_text;

static MEDIA_ID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)\bmedia[iI]d\s*:\s*["']([A-Za-z0-9]{8})"#).expect("APA media id regex")
});
static HEIGHT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(\d+)\.mp4").expect("APA progressive height regex"));

pub struct ApaExtractor;

impl Extractor for ApaExtractor {
    fn key(&self) -> &'static str {
        "apa"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (base_url, id) =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not an APA embed URL: {url}")))?;
        let player_url = format!("{base_url}/player/{id}");
        let html = crate::extractor::sites::request_text(ctx, &player_url, &[], "APA player page")?;
        let page = parse_player_page(&html);

        if let Some(media_id) = page.media_id.as_deref() {
            let jw_url = format!("https://cdn.jwplayer.com/v2/media/{media_id}");
            return JwPlatformExtractor.extract(ctx, &jw_url);
        }

        build_info(&page, &id, url)
    }
}

/// `(base URL, uuid)` for `http(s)://<host>.apa.at/embed/<uuid>`.
pub fn video_id(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !host.ends_with(".apa.at") {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = match segments.as_slice() {
        [embed, id] if embed == "embed" && is_uuid(id) => id.clone(),
        _ => return None,
    };
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    Some((format!("{}://{authority}", parsed.scheme()), id))
}

fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 36 {
        return false;
    }
    bytes.iter().enumerate().all(|(index, byte)| match index {
        8 | 13 | 18 | 23 => *byte == b'-',
        _ => byte.is_ascii_hexdigit(),
    })
}

/// Fields the player page exposes. `media_id` is the legacy JW Platform branch;
/// everything else feeds the direct-format branch.
#[derive(Debug, Default, PartialEq)]
pub struct Page {
    pub media_id: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
    pub thumbnail: Option<String>,
    pub hls: Option<String>,
    pub progressive: Option<String>,
}

/// Extract the player fields from the `/player/{uuid}` page.
pub fn parse_player_page(html: &str) -> Page {
    Page {
        media_id: MEDIA_ID_RE
            .captures(html)
            .and_then(|captures| captures.get(1))
            .map(|value| value.as_str().to_string()),
        title: js_field(html, "title"),
        description: js_field(html, "description"),
        thumbnail: js_field(html, "poster"),
        hls: js_field(html, "hls").filter(|url| url.starts_with("http")),
        progressive: js_field(html, "progressive").filter(|url| url.starts_with("http")),
    }
}

/// Value of a JavaScript object field written as `field: "..."` or `field: '...'`.
fn js_field(html: &str, field: &str) -> Option<String> {
    for quote in ['"', '\''] {
        let pattern = format!(
            r#"(?s)\b{field}["']\s*:\s*{quote}((?:[^{quote}\\]|\\.)*){quote}"#,
            quote = quote
        );
        let regex = Regex::new(&pattern).ok()?;
        if let Some(raw) = regex
            .captures(html)
            .and_then(|captures| captures.get(1))
            .map(|value| value.as_str())
        {
            return Some(js_string(raw));
        }
    }
    None
}

/// Decode one JavaScript/JSON string body (the capture excludes the quotes).
fn js_string(raw: &str) -> String {
    serde_json::from_str::<String>(&format!("\"{raw}\""))
        .map(|text| xml_text(&text))
        .unwrap_or_else(|_| raw.to_string())
}

/// Map parsed player fields onto `Info`.
pub fn build_info(page: &Page, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut formats = Vec::new();
    if let Some(url) = page.hls.clone() {
        formats.push(Format {
            format_id: "hls".into(),
            url,
            ext: "mp4".into(),
            protocol: "m3u8_native".into(),
            ..Default::default()
        });
    }
    if let Some(url) = page.progressive.clone() {
        let height = HEIGHT_RE
            .captures(&url)
            .and_then(|captures| captures.get(1))
            .and_then(|value| value.as_str().parse::<u32>().ok());
        formats.push(Format {
            format_id: "progressive".into(),
            ext: media_ext(&url, "mp4"),
            url,
            protocol: "https".into(),
            height,
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "APA video {id} exposes neither an HLS nor a progressive source"
        )));
    }

    let mut info = Info::new("apa", webpage_url);
    info.id = id.to_string();
    info.title = page
        .title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| id.to_string());
    info.description = page
        .description
        .clone()
        .filter(|description| !description.trim().is_empty());
    info.thumbnail = page.thumbnail.clone();
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

fn media_ext(url: &str, default: &str) -> String {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| default.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><body><script>
      var initObj = {"guid": "293f6d17-692a-44e3-9fd5-7b178f3a1029"};
      const source = {
        "title": "",
        "description": "Die Blue Man Group im Interview",
        "poster": "https://kf-vn.sf.apa.at/vn/20171215_20_169570_bluemangroupe.00024.jpg",
        "thumbnailTrack": undefined,
        "subtitleTracks": undefined,
        "markers": undefined,
        labeling: { dash: { qualities: function (data) { return data.id; } } },
        "hls": "https://vs-str-russmedia.sf.apa.at/vod/_definst_/smil:clip_720.smil/playlist.m3u8?guid=293f6d17",
        "progressive": "https://vs-dl-russmedia.sf.apa.at/apavideoservice/clip_720.mp4?guid=293f6d17"
      };
      analytics: { title: '&quot;Blue&quot;: interview' };
    </script></body></html>"#;

    #[test]
    fn url_matrix() {
        assert!(
            ApaExtractor.suitable("http://uvp.apa.at/embed/293f6d17-692a-44e3-9fd5-7b178f3a1029")
        );
        assert!(ApaExtractor.suitable(
            "https://uvp-apapublisher.sf.apa.at/embed/2f94e9e6-d945-4db2-9548-f9a41ebf7b78"
        ));
        assert!(ApaExtractor.suitable(
            "http://uvp-kleinezeitung.sf.apa.at/embed/f1c44979-dba2-4ebf-b021-e4cf2cac3c81?autoplay=1"
        ));
        assert!(!ApaExtractor
            .suitable("https://uvp.apa.at/player/293f6d17-692a-44e3-9fd5-7b178f3a1029"));
        assert!(!ApaExtractor.suitable("https://apa.at/embed/293f6d17-692a-44e3-9fd5-7b178f3a1029"));
        assert!(!ApaExtractor.suitable("https://uvp.apa.at/embed/not-a-uuid"));
        assert!(!ApaExtractor
            .suitable("https://example.com/embed/293f6d17-692a-44e3-9fd5-7b178f3a1029"));
    }

    #[test]
    fn parses_player_page() {
        let page = parse_player_page(PAGE);
        assert_eq!(page.media_id, None);
        assert_eq!(page.title.as_deref(), Some(""));
        assert_eq!(
            page.description.as_deref(),
            Some("Die Blue Man Group im Interview")
        );
        assert_eq!(
            page.thumbnail.as_deref(),
            Some("https://kf-vn.sf.apa.at/vn/20171215_20_169570_bluemangroupe.00024.jpg")
        );
        assert!(page
            .hls
            .as_deref()
            .unwrap()
            .ends_with(".m3u8?guid=293f6d17"));
        assert!(page
            .progressive
            .as_deref()
            .unwrap()
            .ends_with("clip_720.mp4?guid=293f6d17"));
    }

    #[test]
    fn builds_info_and_formats() {
        let page = parse_player_page(PAGE);
        let info = build_info(
            &page,
            "293f6d17-692a-44e3-9fd5-7b178f3a1029",
            "http://uvp.apa.at/embed/293f6d17-692a-44e3-9fd5-7b178f3a1029",
        )
        .expect("info");
        assert_eq!(info.id, "293f6d17-692a-44e3-9fd5-7b178f3a1029");
        // The source title is empty, so upstream falls back to the video id.
        assert_eq!(info.title, "293f6d17-692a-44e3-9fd5-7b178f3a1029");
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].format_id, "hls");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[1].format_id, "progressive");
        assert_eq!(info.formats[1].height, Some(720));
        assert_eq!(info.formats[1].protocol, "https");
        assert_eq!(info.ext.as_deref(), Some("mp4"));
    }

    #[test]
    fn detects_legacy_jwplatform_id() {
        let page = parse_player_page(r#"<script>var cfg = { mediaId: "nPripu9l" };</script>"#);
        assert_eq!(page.media_id.as_deref(), Some("nPripu9l"));
    }

    #[test]
    fn missing_sources_is_an_error() {
        let page = parse_player_page("<html>nothing here</html>");
        assert!(build_info(&page, "id", "https://uvp.apa.at/embed/id").is_err());
    }
}
