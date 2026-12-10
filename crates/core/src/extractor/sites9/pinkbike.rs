//! Pinkbike videos.
//!
//! Ported from `yt_dlp/extractor/pinkbike.py` (`PinkbikeIE._real_extract`): the
//! page lists progressive MP4 renditions as `<source data-quality="720p"
//! src="...">` elements. Metadata comes from Open Graph tags and the
//! `media-description` block.
//!
//! Live probe from this network: `www.pinkbike.com` answers with a Cloudflare
//! JavaScript challenge (upstream yt-dlp fails with "No video formats found"
//! for the same reason), so the HTML parse is covered by the fixture below.
//! The extractor itself needs no JavaScript, login or signing.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{absolute, request_text, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{attribute, media_ext, meta_content, tags};

pub struct PinkbikeExtractor;

impl Extractor for PinkbikeExtractor {
    fn key(&self) -> &'static str {
        "pinkbike"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Pinkbike video URL: {url}")))?;
        let page_url = format!("https://www.pinkbike.com/video/{id}");
        let html = request_text(ctx, &page_url, &[], "Pinkbike video page")?;
        parse_page(&html, &id, url)
    }
}

/// Upstream matches `/video/{id}` and the legacy Flash embed `kvid-y5.swf?id=`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host == "pinkbike.com" {
        let segments: Vec<&str> = parsed
            .path_segments()?
            .filter(|segment| !segment.is_empty())
            .collect();
        if let ["video", id] = segments.as_slice() {
            if !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()) {
                return Some(id.to_string());
            }
        }
        return None;
    }
    if host == "es.pinkbike.org" && parsed.path() == "/i/kvid/kvid-y5.swf" {
        return parsed
            .query_pairs()
            .find(|(key, _)| key == "id")
            .map(|(_, value)| value.into_owned())
            .filter(|id| !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()));
    }
    None
}

static DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)id="media-description"[^>]*>(.+?)<"#).expect("Pinkbike description regex")
});
static AUTHOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<a[^>]+\brel=["']author[^>]*>([^<]+)"#).expect("Pinkbike author regex")
});

/// Progressive renditions in document order.
pub fn formats_from_html(html: &str, base: &str) -> Vec<Format> {
    let mut formats = Vec::new();
    for tag in tags(html) {
        let Some(quality) = attribute(tag, "data-quality") else {
            continue;
        };
        let Some(source) = attribute(tag, "src") else {
            continue;
        };
        let Some(url) = absolute(base, &source) else {
            continue;
        };
        let height = quality
            .strip_suffix(['p', 'P'])
            .and_then(|height| height.parse::<u32>().ok());
        formats.push(Format {
            format_id: quality,
            ext: media_ext(&url, "mp4"),
            protocol: if url.starts_with("https://") {
                "https".into()
            } else {
                "http".into()
            },
            height,
            url,
            ..Default::default()
        });
    }
    formats
}

/// Map the page HTML onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let base = format!("https://www.pinkbike.com/video/{id}/");
    let formats = formats_from_html(&html.replace("\\\"", "\""), &base);
    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Pinkbike video {id} exposes no progressive formats"
        )));
    }

    let title = meta_content(html, "og:title")
        .map(|title| {
            title
                .strip_suffix(" Video - Pinkbike")
                .unwrap_or(&title)
                .to_string()
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("Pinkbike video {id}"));

    let description = DESCRIPTION_RE
        .captures(html)
        .and_then(|capture| capture.get(1))
        .map(|text| strip_html(text.as_str()))
        .filter(|text| !text.is_empty())
        .or_else(|| {
            meta_content(html, "og:description").map(|description| {
                description
                    .strip_prefix(&format!("{title}. "))
                    .unwrap_or(&description)
                    .to_string()
            })
        })
        .filter(|text| !text.is_empty());

    let uploader = AUTHOR_RE
        .captures(html)
        .and_then(|capture| capture.get(1))
        .map(|text| strip_html(text.as_str()))
        .filter(|text| !text.is_empty());

    let mut info = Info::new("pinkbike", webpage_url);
    info.id = id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = uploader;
    info.duration = meta_content(html, "video:duration")
        .and_then(|duration| duration.trim().parse::<f64>().ok());
    info.thumbnail = meta_content(html, "og:image");
    info.ext = Some(formats[0].ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
<meta property="og:title" content="Brandon Semenuk - RAW 100 Video - Pinkbike">
<meta property="og:description" content="Brandon Semenuk - RAW 100. Official release: www.redbull.ca/rupertwalker">
<meta property="og:image" content="https://ep1.pinkbike.org/p4pb12345/p4pb12345.jpg">
<meta property="video:duration" content="100">
</head><body>
<a href="/user/revelco/" rel="author">revelco</a>
<div id="media-description" class="description">Official release: www.redbull.ca/rupertwalker</div>
<video poster="thumb.jpg">
  <source data-quality="720P" src="https://ep1.pinkbike.org/video/402811_720.mp4">
  <source data-quality="360p" src="//ep1.pinkbike.org/video/402811_360.mp4">
</video>
</body></html>"#;

    #[test]
    fn url_matrix() {
        for url in [
            "http://www.pinkbike.com/video/402811/",
            "https://pinkbike.com/video/402811",
            "http://es.pinkbike.org/i/kvid/kvid-y5.swf?id=406629",
        ] {
            assert!(PinkbikeExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.pinkbike.com/video/",
            "https://www.pinkbike.com/video/abc",
            "https://www.pinkbike.com/news/402811/",
            "https://es.pinkbike.org/i/kvid/other.swf?id=406629",
            "https://example.com/video/402811",
        ] {
            assert!(!PinkbikeExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_page() {
        let info =
            parse_page(PAGE, "402811", "http://www.pinkbike.com/video/402811/").expect("info");
        assert_eq!(info.id, "402811");
        assert_eq!(info.title, "Brandon Semenuk - RAW 100");
        assert_eq!(
            info.description.as_deref(),
            Some("Official release: www.redbull.ca/rupertwalker")
        );
        assert_eq!(info.uploader.as_deref(), Some("revelco"));
        assert_eq!(info.duration, Some(100.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://ep1.pinkbike.org/p4pb12345/p4pb12345.jpg")
        );
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].format_id, "720P");
        assert_eq!(info.formats[0].height, Some(720));
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(
            info.formats[1].url,
            "https://ep1.pinkbike.org/video/402811_360.mp4"
        );
        assert_eq!(info.formats[1].height, Some(360));
    }

    #[test]
    fn escaped_attribute_quotes_work() {
        let escaped = PAGE.replace(
            r#"<source data-quality="720P" src="https://ep1.pinkbike.org/video/402811_720.mp4">"#,
            r#"<source data-quality=\"480p\" src=\"https://ep1.pinkbike.org/video/402811_480.mp4\">"#,
        );
        let info = parse_page(&escaped, "402811", "http://www.pinkbike.com/video/402811/").unwrap();
        assert!(info.formats.iter().any(|format| format.height == Some(480)));
    }

    #[test]
    fn no_formats_is_an_error() {
        let err = parse_page("<html><body>blocked</body></html>", "1", "http://x").unwrap_err();
        assert!(err.to_string().contains("no progressive formats"));
    }
}
