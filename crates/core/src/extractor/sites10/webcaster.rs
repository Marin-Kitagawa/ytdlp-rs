//! Webcaster.pro live streams and feeds.
//!
//! Ported from `yt_dlp/extractor/webcaster.py` (`WebcasterIE` and
//! `WebcasterFeedIE`). The `quote`/`media` player URL itself returns a small XML
//! document whose `<iphone>` node lists `track` and `track_noise` HLS tracks.
//! The `feed` URL returns XML with a `video_hd`/`video` player URL, which this
//! port resolves through the same parser.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{xml_tag_text, xml_text};

static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)\b([\w-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("XML attribute regex")
});

pub struct WebcasterExtractor;

impl Extractor for WebcasterExtractor {
    fn key(&self) -> &'static str {
        "webcaster"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a Webcaster URL: {url}")))?;
        let xml = crate::extractor::sites::request_text(ctx, url, &[], "Webcaster player XML")?;
        let video = parse_video_xml(&xml)?;
        Ok(video.into_info(&id, url))
    }
}

pub struct WebcasterFeedExtractor;

impl Extractor for WebcasterFeedExtractor {
    fn key(&self) -> &'static str {
        "webcaster-feed"
    }

    fn suitable(&self, url: &str) -> bool {
        feed_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = feed_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Webcaster feed URL: {url}")))?;
        let xml = crate::extractor::sites::request_text(ctx, url, &[], "Webcaster feed XML")?;
        let video_url = parse_feed_xml(&xml).ok_or_else(|| {
            Error::NoMedia(format!(
                "Webcaster feed {id} exposes no `video_hd` or `video` URL"
            ))
        })?;
        WebcasterExtractor.extract(ctx, &video_url)
    }
}

/// Captured id from `http(s)://bl.webcaster.pro/(quote|media)/start/free_{id}...`.
pub fn video_id(input: &str) -> Option<String> {
    path_id(input, &["quote", "media"])
}

/// Captured id from `http(s)://bl.webcaster.pro/feed/start/free_{id}...`.
pub fn feed_id(input: &str) -> Option<String> {
    path_id(input, &["feed"])
}

fn path_id(input: &str, kinds: &[&str]) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "bl.webcaster.pro") {
        return None;
    }
    let segments = path_segments(&parsed);
    let (kind, rest) = match segments.as_slice() {
        [kind, start, rest, ..] if start == "start" => (kind.as_str(), rest.as_str()),
        _ => return None,
    };
    if !kinds.contains(&kind) {
        return None;
    }
    let id = rest.strip_prefix("free_")?;
    (!id.is_empty()).then(|| id.to_string())
}

/// A player document resolved to the fields the media model can carry.
#[derive(Debug)]
pub struct ParsedVideo {
    pub title: String,
    pub thumbnail: Option<String>,
    pub formats: Vec<Format>,
}

impl ParsedVideo {
    pub fn into_info(self, id: &str, webpage_url: &str) -> Info {
        let mut info = Info::new("webcaster", webpage_url);
        info.id = id.to_string();
        info.title = self.title;
        info.thumbnail = self.thumbnail;
        info.ext = Some("mp4".into());
        info.formats = self.formats;
        info
    }
}

/// Parse the XML returned by a `quote`/`media` player URL.
pub fn parse_video_xml(xml: &str) -> Result<ParsedVideo, Error> {
    let title = xml_tag_text(xml, "event_name")
        .filter(|title| !title.trim().is_empty())
        .ok_or_else(|| Error::NoMedia("Webcaster XML has no `event_name`".to_string()))?;
    let thumbnail = xml_tag_text(xml, "image").filter(|url| url.starts_with("http"));

    let mut formats = Vec::new();
    for (tag, format_prefix) in [("track", "hls"), ("track_noise", "hls-noise")] {
        let mut matches = 0;
        for (attrs, body) in track_elements(xml, tag) {
            let url = xml_text(&body);
            if !url.starts_with("http") || !is_m3u8(&url) {
                continue;
            }
            let format_id = if matches == 0 {
                format_prefix.to_string()
            } else {
                format!("{format_prefix}-{}", matches + 1)
            };
            matches += 1;
            formats.push(Format {
                format_id,
                url,
                ext: "mp4".into(),
                protocol: "m3u8_native".into(),
                format_note: attr_value(&attrs, "title"),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(
            "Webcaster XML exposes no HLS tracks".to_string(),
        ));
    }

    Ok(ParsedVideo {
        title,
        thumbnail,
        formats,
    })
}

/// Player URL from a feed document (`video_hd`, then `video`).
pub fn parse_feed_xml(xml: &str) -> Option<String> {
    xml_tag_text(xml, "video_hd")
        .or_else(|| xml_tag_text(xml, "video"))
        .filter(|url| url.starts_with("http"))
}

fn track_elements(xml: &str, tag: &str) -> Vec<(String, String)> {
    let pattern = format!(r"(?s)<{tag}(\s[^>]*)?>(.*?)</{tag}>");
    let Ok(regex) = Regex::new(&pattern) else {
        return Vec::new();
    };
    regex
        .captures_iter(xml)
        .map(|captures| {
            (
                captures
                    .get(1)
                    .map(|value| value.as_str().to_string())
                    .unwrap_or_default(),
                captures
                    .get(2)
                    .map(|value| value.as_str().to_string())
                    .unwrap_or_default(),
            )
        })
        .collect()
}

fn attr_value(attrs: &str, name: &str) -> Option<String> {
    ATTR_RE.captures_iter(attrs).find_map(|captures| {
        if captures.get(1)?.as_str() != name {
            return None;
        }
        let raw = captures.get(2).or_else(|| captures.get(3))?.as_str();
        Some(xml_text(raw)).filter(|value| !value.is_empty())
    })
}

fn is_m3u8(url: &str) -> bool {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase()
        .ends_with(".m3u8")
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<event>
  <event_name>Сибирь - Нефтехимик. Лучшие моменты первого периода</event_name>
  <image>https://cdn.webcaster.test/preview.jpg?x=1&amp;y=2</image>
  <iphone>
    <track title="720p">https://cdn.webcaster.test/hls/720.m3u8</track>
    <track title="1080p">https://cdn.webcaster.test/hls/1080.m3u8</track>
    <track_noise title="noise">https://cdn.webcaster.test/hls/noise.m3u8</track_noise>
  </iphone>
</event>"#;

    #[test]
    fn url_matrix() {
        assert!(WebcasterExtractor.suitable(
            "http://bl.webcaster.pro/quote/start/free_c8cefd240aa593681c8d068cff59f407_hd/q393859/eb17/1480289104"
        ));
        assert!(WebcasterExtractor.suitable(
            "http://bl.webcaster.pro/media/start/free_6246c7a4453ac4c42b4398f840d13100_hd/2_2991109016/x/4635726126"
        ));
        assert!(!WebcasterExtractor.suitable(
            "http://bl.webcaster.pro/feed/start/free_c8cefd240aa593681c8d068cff59f407_hd/q393859"
        ));
        assert!(!WebcasterExtractor.suitable("https://example.com/quote/start/free_x"));
        assert!(!WebcasterExtractor.suitable("https://bl.webcaster.pro/quote/start/no_free_x"));
        assert!(WebcasterFeedExtractor.suitable(
            "http://bl.webcaster.pro/feed/start/free_c8cefd240aa593681c8d068cff59f407_hd/q393859"
        ));
        assert!(!WebcasterFeedExtractor.suitable(
            "http://bl.webcaster.pro/quote/start/free_c8cefd240aa593681c8d068cff59f407_hd/q393859"
        ));
    }

    #[test]
    fn parses_tracks_and_metadata() {
        let video = parse_video_xml(XML).expect("video");
        assert!(video.title.starts_with("Сибирь - Нефтехимик"));
        assert_eq!(
            video.thumbnail.as_deref(),
            Some("https://cdn.webcaster.test/preview.jpg?x=1&y=2")
        );
        assert_eq!(video.formats.len(), 3);
        assert_eq!(video.formats[0].format_id, "hls");
        assert_eq!(video.formats[0].format_note.as_deref(), Some("720p"));
        assert_eq!(video.formats[1].format_id, "hls-2");
        assert_eq!(video.formats[2].format_id, "hls-noise");
        assert!(video
            .formats
            .iter()
            .all(|format| format.protocol == "m3u8_native" && format.ext == "mp4"));
    }

    #[test]
    fn non_hls_tracks_are_ignored() {
        let xml = r#"<event><event_name>t</event_name><iphone>
          <track>https://cdn.test/video.mp4</track>
        </iphone></event>"#;
        assert!(parse_video_xml(xml).is_err());
    }

    #[test]
    fn feed_prefers_hd_then_falls_back() {
        let hd = r#"<feed><video_hd>https://bl.webcaster.pro/quote/start/free_x_hd/a</video_hd>
          <video>https://bl.webcaster.pro/quote/start/free_x/a</video></feed>"#;
        assert_eq!(
            parse_feed_xml(hd).as_deref(),
            Some("https://bl.webcaster.pro/quote/start/free_x_hd/a")
        );
        let sd = r#"<feed><video>https://bl.webcaster.pro/quote/start/free_x/a</video></feed>"#;
        assert_eq!(
            parse_feed_xml(sd).as_deref(),
            Some("https://bl.webcaster.pro/quote/start/free_x/a")
        );
        assert_eq!(parse_feed_xml("<feed/>"), None);
    }

    #[test]
    fn track_tag_does_not_match_track_noise() {
        let xml = r#"<event><event_name>t</event_name><iphone>
          <track_noise>https://cdn.test/noise.m3u8</track_noise>
        </iphone></event>"#;
        let video = parse_video_xml(xml).expect("video");
        assert_eq!(video.formats.len(), 1);
        assert_eq!(video.formats[0].format_id, "hls-noise");
    }
}
