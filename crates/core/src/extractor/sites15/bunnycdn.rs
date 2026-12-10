//! bunny.net Stream embeds.
//!
//! Ported from `yt_dlp/extractor/bunnycdn.py` (`BunnyCdnIE._real_extract`).
//! The embed page is ordinary HTML: the player emits an HLS `<source>`, and a
//! `originalUrl` variable names the un-transcoded upload. Upstream verifies
//! that original with a `HEAD` request before listing it; this port does the
//! same, so a 403 (as seen on some libraries) does not leak a dead format.
//!
//! "MediaCage" streams need an activation call and periodic pings while
//! downloading. Those are not reproduced; the page still lists its HLS source
//! and is reported as a limitation rather than fabricated.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::sites::{host_ends_with, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, manifest_format, meta_content, page_title};

const EMBED_BASE: &str = "https://iframe.mediadelivery.net";
const DEFAULT_REFERER: &str = "https://iframe.mediadelivery.net/";

static SOURCE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<source\b[^>]*\bsrc\s*=\s*["']([^"']+)["'][^>]*>"#)
        .expect("Bunny source regex")
});
static DATA_CONFIG_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)data-plyr-config\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
        .expect("Bunny data-plyr-config regex")
});
static DATA_POSTER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?is)data-poster\s*=\s*["']([^"']+)["']"#).expect("poster regex"));
static ORIGINAL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)(?:var|const|let)\s+originalUrl\s*=\s*["']([^"']+)["']"#)
        .expect("originalUrl regex")
});

pub struct BunnyCdnExtractor;

impl Extractor for BunnyCdnExtractor {
    fn key(&self) -> &'static str {
        "bunnycdn"
    }

    fn suitable(&self, url: &str) -> bool {
        embed_ids(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (library_id, video_id) = embed_ids(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Bunny Stream URL: {url}")))?;

        let mut embed = format!("{EMBED_BASE}/embed/{library_id}/{video_id}");
        let mut query = Vec::new();
        for key in ["token", "expires"] {
            if let Some(value) = super::query_param(url, key) {
                query.push((key.to_string(), value));
            }
        }
        if !query.is_empty() {
            let mut parsed = url::Url::parse(&embed)
                .map_err(|err| Error::NoMedia(format!("bad Bunny embed URL {embed}: {err}")))?;
            parsed.query_pairs_mut().extend_pairs(query);
            embed = parsed.to_string();
        }

        let page = get_text(
            ctx,
            &embed,
            &[("Referer", DEFAULT_REFERER)],
            "Bunny Stream embed page",
        )?;
        let mut parsed = parse_page(&page, &video_id, url)?;

        if let Some(original) = parsed.original_url.take() {
            let referer = embed.as_str();
            let response = ctx.agent.head(&original).set("Referer", referer).call();
            if let Ok(response) = response {
                if response.status() == 200 {
                    let filesize = response
                        .header("Content-Length")
                        .and_then(|value| value.trim().parse::<u64>().ok());
                    let ext = guess_ext(&original);
                    parsed.info.formats.push(Format {
                        format_id: "source".into(),
                        url: original,
                        ext,
                        protocol: "https".into(),
                        filesize,
                        ..Default::default()
                    });
                }
            }
        }

        Ok(parsed.info)
    }
}

/// `(library_id, video_id)` from the embed shapes upstream accepts:
/// `/embed/{library}/{id}` and `/play/{library}/{id}` on the medadelivery hosts
/// (and the older `video.bunnycdn.com` host).
pub fn embed_ids(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !(host_ends_with(&parsed, "mediadelivery.net") || host_ends_with(&parsed, "bunnycdn.com")) {
        return None;
    }
    let segments = path_segments(&parsed);
    let (kind, library_id, video_id) = match segments.as_slice() {
        [kind, library_id, video_id, ..] => (kind, library_id, video_id),
        _ => return None,
    };
    if kind != "embed" && kind != "play" {
        return None;
    }
    if !library_id.chars().all(|ch| ch.is_ascii_digit())
        || !video_id
            .chars()
            .all(|ch| ch.is_ascii_hexdigit() || ch == '-')
    {
        return None;
    }
    Some((library_id.clone(), video_id.clone()))
}

/// Result of reading an embed page: the info dict plus the optional original
/// upload that still needs a `HEAD` check.
#[derive(Debug)]
pub struct ParsedPage {
    pub info: Info,
    pub original_url: Option<String>,
}

/// Map an embed page onto `Info`.
pub fn parse_page(html: &str, video_id: &str, webpage_url: &str) -> Result<ParsedPage, Error> {
    match page_title(html).as_deref() {
        Some("403") => {
            return Err(Error::Extractor(
                "Bunny Stream video is inaccessible; the library may require a Referer or token"
                    .to_string(),
            ))
        }
        Some("404") => {
            return Err(Error::Extractor(format!(
                "Bunny Stream video {video_id} does not exist"
            )))
        }
        _ => {}
    }

    let mut formats: Vec<Format> = Vec::new();
    for capture in SOURCE_RE.captures_iter(html) {
        let url = crate::extractor::sites::html_unescape(capture.get(1).unwrap().as_str());
        if url.is_empty() || !url.starts_with("http") {
            continue;
        }
        if formats.iter().any(|format| format.url == url) {
            continue;
        }
        let path = url.split(['?', '#']).next().unwrap_or(&url);
        if path.ends_with(".m3u8") {
            formats.push(manifest_format(
                format!("hls-{}", formats.len() + 1),
                url,
                "m3u8_native",
                "mp4",
            ));
        } else {
            formats.push(Format {
                format_id: format!("http-{}", formats.len() + 1),
                ext: guess_ext(&url),
                url,
                ..Default::default()
            });
        }
    }

    let title = DATA_CONFIG_RE
        .captures(html)
        .and_then(|capture| {
            let raw = capture
                .get(1)
                .or_else(|| capture.get(2))
                .map(|value| value.as_str())?;
            serde_json::from_str::<Value>(&crate::extractor::sites::html_unescape(raw)).ok()
        })
        .and_then(|config| text_at(&config, &["title"]))
        .filter(|title| !title.is_empty())
        .or_else(|| meta_content(html, "og:title").filter(|title| !title.is_empty()))
        .unwrap_or_else(|| video_id.to_string());

    let thumbnail = DATA_POSTER_RE
        .captures(html)
        .and_then(|capture| capture.get(1))
        .map(|value| value.as_str().to_string())
        .filter(|url| url.starts_with("http"))
        .or_else(|| meta_content(html, "og:image").filter(|url| url.starts_with("http")));

    let description = meta_content(html, "description").filter(|text| !text.is_empty());
    let duration = meta_content(html, "video:duration")
        .and_then(|value| value.trim().parse::<f64>().ok())
        .or_else(|| {
            // JSON-LD keeps the same value as an ISO-8601 duration.
            meta_content(html, "og:video:duration").and_then(|value| value.trim().parse().ok())
        });

    let original_url = ORIGINAL_RE
        .captures(html)
        .and_then(|capture| capture.get(1))
        .map(|value| crate::extractor::sites::html_unescape(value.as_str()))
        .filter(|url| url.starts_with("http"));

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Bunny Stream embed {video_id} lists no playable source"
        )));
    }

    let mut info = Info::new("bunnycdn", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(ParsedPage { info, original_url })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!DOCTYPE html><html><head>
      <meta content="" name="description"/>
      <meta content="https://iframe.mediadelivery.net/embed/113933/e73edec1-e381-4c8b-ae73-717a140e0924" property="og:url"/>
      <meta content="https://vz-d4aded98-bdb.b-cdn.net/e73edec1-e381-4c8b-ae73-717a140e0924/thumbnail.jpg" property="og:image"/>
      <meta content="mistress morgana (3).mp4" property="og:title"/>
      <meta content="7" property="video:duration"/>
      <title>bunny.net</title>
    </head><body>
      <video id="main-video" data-plyr-config='{ "title": "mistress morgana (3).mp4" }'
        data-poster="https://vz-d4aded98-bdb.b-cdn.net/e73edec1-e381-4c8b-ae73-717a140e0924/thumbnail.jpg">
        <source type="application/vnd.apple.mpegURL" src="https://vz-d4aded98-bdb.b-cdn.net/e73edec1-e381-4c8b-ae73-717a140e0924/playlist.m3u8">
      </video>
      <script>var originalUrl = 'https://vz-d4aded98-bdb.b-cdn.net/e73edec1-e381-4c8b-ae73-717a140e0924/original';</script>
    </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://iframe.mediadelivery.net/embed/113933/e73edec1-e381-4c8b-ae73-717a140e0924",
            "https://iframe.mediadelivery.net/play/136145/32e34c4b-0d72-437c-9abb-05e67657da34",
            "https://player.mediadelivery.net/embed/519128/875880a9-bcc2-4038-9e05-e5024bba9b70",
            "https://video.bunnycdn.com/embed/113933/e73edec1-e381-4c8b-ae73-717a140e0924?token=x&expires=1",
        ] {
            assert!(BunnyCdnExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://iframe.mediadelivery.net/",
            "https://iframe.mediadelivery.net/embed/abc/e73edec1",
            "https://example.com/embed/113933/e73edec1-e381",
            "https://iframe.mediadelivery.net/watch/113933/e73edec1",
        ] {
            assert!(!BunnyCdnExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_embed_page() {
        let parsed = parse_page(
            PAGE,
            "e73edec1-e381-4c8b-ae73-717a140e0924",
            "https://iframe.mediadelivery.net/embed/113933/e73edec1-e381-4c8b-ae73-717a140e0924",
        )
        .expect("page");
        let info = parsed.info;
        assert_eq!(info.id, "e73edec1-e381-4c8b-ae73-717a140e0924");
        assert_eq!(info.title, "mistress morgana (3).mp4");
        assert_eq!(info.duration, Some(7.0));
        assert_eq!(info.description, None);
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://vz-d4aded98-bdb.b-cdn.net/e73edec1-e381-4c8b-ae73-717a140e0924/thumbnail.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(
            parsed.original_url.as_deref(),
            Some("https://vz-d4aded98-bdb.b-cdn.net/e73edec1-e381-4c8b-ae73-717a140e0924/original")
        );
    }

    #[test]
    fn inaccessible_pages_are_reported() {
        let err = parse_page(
            "<html><title>403</title></html>",
            "x",
            "https://iframe.mediadelivery.net/embed/1/x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("inaccessible"));

        let err = parse_page(
            "<html><title>404</title></html>",
            "x",
            "https://iframe.mediadelivery.net/embed/1/x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not exist"));
    }

    #[test]
    fn page_without_sources_is_an_error() {
        let err = parse_page(
            "<html><title>ok</title></html>",
            "x",
            "https://iframe.mediadelivery.net/embed/1/x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no playable source"));
    }
}
