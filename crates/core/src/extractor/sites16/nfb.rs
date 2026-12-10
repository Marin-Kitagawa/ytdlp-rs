//! National Film Board of Canada (nfb.ca) and Office national du film (onf.ca).
//!
//! Ported from `yt_dlp/extractor/nfb.py` (`NFBIE._real_extract`). Upstream reads
//! `window.PLAYER_OPTIONS` from the film page; the current site moved the player
//! payload to the `/embed/player/` page as `window.IFRAME_OPTIONS`, so this port
//! reads the film page for metadata and the embed page for the manifest. The
//! payload is the same shape: `source` is an HLS manifest and an optional
//! `dvSource` provides a described-video manifest.
//!
//! Series and episode URLs are not matched: they now `302` to the series page,
//! which has no player, and the model has no playlist entries.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{json_object_at, path_segments, text_at};
use crate::extractor::sites16::{decode_entities, get_text, manifest_format, meta_content};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

static DIRECTOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<[^>]+\bitemprop=["']director["'][^>]*>([^<]+)"#)
        .expect("NFB director regex")
});
static SYNOPSIS_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<[^>]+\bid=["']tabSynopsis["'][^>]*>\s*<p[^>]*>\s*([^<]+)"#)
        .expect("NFB synopsis regex")
});

pub struct NfbExtractor;

impl Extractor for NfbExtractor {
    fn key(&self) -> &'static str {
        "nfb"
    }

    fn suitable(&self, url: &str) -> bool {
        film_ref(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (site, slug) =
            film_ref(url).ok_or_else(|| Error::NoMedia(format!("not an NFB film URL: {url}")))?;
        let film_url = format!("https://www.{site}.ca/film/{slug}/");
        let page_html = get_text(ctx, &film_url, &[], "NFB film page")?;
        let page = parse_page(&page_html);

        let embed_url = format!("{film_url}embed/player/");
        let embed_html = get_text(ctx, &embed_url, &[], "NFB player page")?;
        let embed = parse_embed(&embed_html)?;

        Ok(build_info(&page, &embed, &slug, &film_url))
    }
}

/// `(site, slug)` for `/{film}/{slug}/` and `/{film}/{slug}/embed/player/`.
pub fn film_ref(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let site = match host {
        "nfb.ca" => "nfb",
        "onf.ca" => "onf",
        _ => return None,
    };
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [film, slug, ..] if film == "film" && !slug.is_empty() => {
            Some((site.to_string(), slug.clone()))
        }
        _ => None,
    }
}

/// Metadata carried by the film page.
#[derive(Debug, Default, PartialEq)]
pub struct Page {
    pub title: Option<String>,
    pub description: Option<String>,
    pub uploader: Option<String>,
    pub duration: Option<f64>,
    pub thumbnail: Option<String>,
}

/// Manifest fields carried by the embed page.
#[derive(Debug, Default, PartialEq)]
pub struct Embed {
    pub source: String,
    pub dv_source: Option<String>,
    pub poster: Option<String>,
    pub title: Option<String>,
    pub description: Option<String>,
}

/// Extract title, description, director, duration and fallback poster.
pub fn parse_page(html: &str) -> Page {
    let title = js_field(html, "nfb_version_title")
        .or_else(|| meta_content(html, &["og:title", "twitter:title"]));
    let duration = js_field(html, "nfb_version_duration")
        .and_then(|value| value.trim().parse::<f64>().ok())
        .filter(|duration| *duration > 0.0);
    let uploader = js_field(html, "nfb_version_creator")
        .or_else(|| {
            DIRECTOR_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|value| decode_entities(value.as_str()).trim().to_string())
        })
        .filter(|value| !value.is_empty());
    let description = meta_content(
        html,
        &["og:description", "twitter:description", "description"],
    )
    .or_else(|| {
        SYNOPSIS_RE
            .captures(html)
            .and_then(|captures| captures.get(1))
            .map(|value| decode_entities(value.as_str()).trim().to_string())
    })
    .filter(|value| !value.is_empty());
    let thumbnail =
        meta_content(html, &["og:image", "twitter:image"]).filter(|url| url.starts_with("http"));

    Page {
        title,
        description,
        uploader,
        duration,
        thumbnail,
    }
}

/// Read `window.IFRAME_OPTIONS` from the player page.
pub fn parse_embed(html: &str) -> Result<Embed, Error> {
    let marker = html
        .find("window.IFRAME_OPTIONS")
        .ok_or_else(|| Error::NoMedia("NFB player page has no IFRAME_OPTIONS".to_string()))?;
    let start = html[marker..]
        .find('{')
        .map(|offset| marker + offset)
        .ok_or_else(|| Error::NoMedia("NFB IFRAME_OPTIONS has no object".to_string()))?;
    let object = json_object_at(html, start)
        .ok_or_else(|| Error::NoMedia("NFB IFRAME_OPTIONS object is not balanced".to_string()))?;
    let options: Value = serde_json::from_str(object)
        .map_err(|err| Error::NoMedia(format!("NFB IFRAME_OPTIONS is not JSON: {err}")))?;

    let source = text_at(&options, &["source"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia("NFB player has no HLS source".to_string()))?;
    Ok(Embed {
        source,
        dv_source: text_at(&options, &["dvSource"]).filter(|url| url.starts_with("http")),
        poster: text_at(&options, &["poster"]).filter(|url| url.starts_with("http")),
        title: text_at(&options, &["overlay", "title"]).filter(|title| !title.trim().is_empty()),
        description: text_at(&options, &["overlay", "description"])
            .filter(|text| !text.trim().is_empty()),
    })
}

/// Map the two parsed pages onto `Info`.
pub fn build_info(page: &Page, embed: &Embed, slug: &str, webpage_url: &str) -> Info {
    let mut info = Info::new("nfb", webpage_url);
    info.id = slug.to_string();
    info.title = page
        .title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .or_else(|| embed.title.clone().filter(|title| !title.trim().is_empty()))
        .unwrap_or_else(|| slug.to_string());
    info.description = page
        .description
        .clone()
        .or_else(|| embed.description.clone());
    info.uploader = page.uploader.clone();
    info.duration = page.duration;
    info.thumbnail = embed.poster.clone().or_else(|| page.thumbnail.clone());
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format(
        "hls",
        embed.source.clone(),
        "m3u8_native",
        "mp4",
    )];
    if let Some(dv_source) = &embed.dv_source {
        let mut described = manifest_format("dv", dv_source.clone(), "m3u8_native", "mp4");
        described.format_note = Some("described video".into());
        info.formats.push(described);
    }
    info
}

/// Value of a single-quoted PHP-rendered JS field such as
/// `'nfb_version_title': 'Trafficopter'`.
fn js_field(html: &str, field: &str) -> Option<String> {
    let pattern = format!(r"{field}'\s*:\s*'((?:\\.|[^'\\])*)'");
    let regex = Regex::new(&pattern).ok()?;
    let raw = regex.captures(html)?.get(1)?.as_str();
    Some(decode_js(raw))
}

/// Decode the small escape set used inside single-quoted JS strings.
fn decode_js(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(ch);
        }
    }
    decode_entities(out.trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
      <meta property="og:title" content="Trafficopter" />
      <meta property="og:description" content='This short film is a portrait of Montreal as seen from a local radio station&#x27;s traffic helicopter.' />
      <meta property="og:image" content="https://assets.nfbcdn.ca/medias/norman/thumbs_xlarge/2016/Trafficopter.jpg?w=2048&amp;h=" />
      </head><body>
      <script>
        'nfb_version_id': '213668',
        'nfb_version_title': 'Trafficopter',
        'nfb_version_year': '1972',
        'nfb_version_creator': 'Barrie Howells',
        'nfb_version_duration': '606',
      </script>
      </body></html>"#;

    const EMBED: &str = r#"<html><body><script>
      window.IFRAME_OPTIONS = {"poster": "https://assets.nfbcdn.ca/medias/norman/thumbs_xlarge/2016/Trafficopter.jpg?w=704&h=396", "language": "en", "overlay": {"embed": {"html": "<iframe src=\"https://www.nfb.ca/film/trafficopter/embed/player/\" width=\"(( width ))\"></iframe>"}, "title": "Trafficopter", "description": "This short film is a portrait of Montreal."}, "source": "https://d3acx5b8mnvbua.cloudfront.net/hls/410691_213668_VI16207000/410691_213668_VI16207000.m3u8?Policy=abc#expires=1796941659", "dvSource": "https://d3acx5b8mnvbua.cloudfront.net/hls/410691_213668_DV/410691_213668_DV.m3u8?Policy=def"};
    </script></body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.nfb.ca/film/trafficopter/",
            "https://www.onf.ca/film/mal-du-siecle/",
            "https://www.nfb.ca/film/afterlife/embed/player/",
            "https://nfb.ca/film/x?x=1",
        ] {
            assert!(NfbExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.nfb.ca/series/true-north-inside-the-rise-of-toronto-basketball/season1/episode9/",
            "https://www.onf.ca/serie/direction-nord/saison1/episode9/",
            "https://www.nfb.ca/",
            "https://www.nfb.ca/film/",
            "https://example.com/film/x",
        ] {
            assert!(!NfbExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_film_page() {
        let page = parse_page(PAGE);
        assert_eq!(page.title.as_deref(), Some("Trafficopter"));
        assert_eq!(
            page.description.as_deref(),
            Some(
                "This short film is a portrait of Montreal as seen from a local radio station's traffic helicopter."
            )
        );
        assert_eq!(page.uploader.as_deref(), Some("Barrie Howells"));
        assert_eq!(page.duration, Some(606.0));
        assert!(page
            .thumbnail
            .as_deref()
            .unwrap()
            .contains("Trafficopter.jpg"));
    }

    #[test]
    fn parses_embed_and_builds_info() {
        let embed = parse_embed(EMBED).expect("embed");
        assert!(embed.source.contains("410691_213668_VI16207000.m3u8"));
        assert!(embed.dv_source.as_deref().unwrap().contains("_DV.m3u8"));
        assert_eq!(
            embed.poster.as_deref(),
            Some("https://assets.nfbcdn.ca/medias/norman/thumbs_xlarge/2016/Trafficopter.jpg?w=704&h=396")
        );

        let info = build_info(
            &parse_page(PAGE),
            &embed,
            "trafficopter",
            "https://www.nfb.ca/film/trafficopter/",
        );
        assert_eq!(info.id, "trafficopter");
        assert_eq!(info.title, "Trafficopter");
        assert_eq!(info.duration, Some(606.0));
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].format_id, "hls");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[1].format_id, "dv");
        assert_eq!(
            info.formats[1].format_note.as_deref(),
            Some("described video")
        );
    }

    #[test]
    fn missing_options_is_an_error() {
        let err = parse_embed("<html></html>").unwrap_err();
        assert!(err.to_string().contains("IFRAME_OPTIONS"));
    }
}
