//! SAPO Vídeos (Portugal and its African editions).
//!
//! Ported from `yt_dlp/extractor/sapo.py` (`SapoIE._real_extract`): the page id
//! maps onto the public RSS feed `http://rd3.videos.sapo.pt/{id}/rss2`, whose
//! `<item>` carries the synopsis, duration, author and direct `videoFile` URL.
//! An `sapo:HD` flag adds the 720p rendition by rewriting the `/mov/1` suffix
//! to `/mov/39`, exactly like upstream.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{parse_duration, request_text, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{decode_entities, tag_text};

const RSS_BASE: &str = "http://rd3.videos.sapo.pt";

static ID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^/[A-Za-z0-9]{20}$").expect("SAPO id regex"));
static ITEM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<item>(.*?)</item>").expect("SAPO item regex"));
static SIZE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(\d+)x(\d+)$").expect("SAPO video size regex"));
static MEDIA_CONTENT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<media:content\b[^>]*\burl\s*=\s*["']([^"']+)["']"#)
        .expect("SAPO media content regex")
});

pub struct SapoExtractor;

impl Extractor for SapoExtractor {
    fn key(&self) -> &'static str {
        "sapo"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a SAPO Vídeos URL: {url}")))?;
        let feed_url = format!("{RSS_BASE}/{id}/rss2");
        let xml = request_text(
            ctx,
            &feed_url,
            &[("Referer", "http://videos.sapo.pt/")],
            "SAPO RSS feed",
        )?;
        parse_feed(&xml, &id, url)
    }
}

/// Validate the upstream URL shape and return the 20-character video id.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let valid_host = matches!(
        host.as_str(),
        "videos.sapo.pt"
            | "www.videos.sapo.pt"
            | "v2.videos.sapo.pt"
            | "videos.sapo.cv"
            | "www.videos.sapo.cv"
            | "v2.videos.sapo.cv"
            | "videos.sapo.ao"
            | "www.videos.sapo.ao"
            | "v2.videos.sapo.ao"
            | "videos.sapo.mz"
            | "www.videos.sapo.mz"
            | "v2.videos.sapo.mz"
            | "videos.sapo.tl"
            | "www.videos.sapo.tl"
            | "v2.videos.sapo.tl"
    );
    if !valid_host {
        return None;
    }
    let path = parsed.path();
    if !ID_RE.is_match(path) {
        return None;
    }
    Some(path[1..].to_string())
}

/// Map one RSS `<item>` onto `Info`. Exposed for the offline fixture test.
pub fn parse_feed(xml: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let item = ITEM_RE
        .captures(xml)
        .and_then(|capture| capture.get(1))
        .map(|item| item.as_str())
        .ok_or_else(|| Error::NoMedia(format!("SAPO feed for {video_id} has no <item>")))?;

    let video_url = tag_text(item, "sapo:videoFile")
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("SAPO video {video_id} has no <sapo:videoFile>")))?;
    let (width, height) = tag_text(item, "sapo:videoSize")
        .and_then(|size| {
            SIZE_RE.captures(&size).map(|capture| {
                (
                    capture
                        .get(1)
                        .and_then(|value| value.as_str().parse::<u32>().ok()),
                    capture
                        .get(2)
                        .and_then(|value| value.as_str().parse::<u32>().ok()),
                )
            })
        })
        .unwrap_or((None, None));

    let mut formats = vec![Format {
        format_id: "sd".into(),
        url: video_url.clone(),
        ext: "mp4".into(),
        protocol: protocol_for(&video_url),
        width,
        height,
        format_note: Some("SD".into()),
        ..Default::default()
    }];

    if tag_text(item, "sapo:HD").as_deref() == Some("true") {
        if let Some(hd_url) = hd_variant(&video_url) {
            formats.push(Format {
                format_id: "hd".into(),
                url: hd_url,
                ext: "mp4".into(),
                protocol: protocol_for(&video_url),
                width: Some(1280),
                height: Some(720),
                format_note: Some("HD".into()),
                ..Default::default()
            });
        }
    }

    let title = tag_text(item, "title")
        .or_else(|| tag_text(xml, "title"))
        .unwrap_or_else(|| format!("SAPO {video_id}"));
    let description = tag_text(item, "sapo:synopse").map(|text| strip_html(&text));
    let thumbnail = MEDIA_CONTENT_RE
        .captures(item)
        .and_then(|capture| capture.get(1))
        .map(|url| decode_entities(url.as_str()));

    let mut info = Info::new("sapo", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = description.filter(|text| !text.is_empty());
    info.uploader = tag_text(item, "sapo:author");
    info.duration = tag_text(item, "sapo:time").and_then(|time| parse_duration(&time));
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

/// Upstream rewrites `/mov/1` to `/mov/39` for the HD rendition.
fn hd_variant(video_url: &str) -> Option<String> {
    video_url
        .strip_suffix("/mov/1")
        .map(|prefix| format!("{prefix}/mov/39"))
}

fn protocol_for(url: &str) -> String {
    if url.starts_with("https://") {
        "https".into()
    } else {
        "http".into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEED: &str = r#"<?xml version="1.0" encoding="utf-8" ?>
<rss version="2.0" xmlns:media="http://search.yahoo.com/mrss/" xmlns:sapo="http://videos.sapo.pt/mrss/">
<channel><title>SAPO Vídeos RSS</title><item>
  <guid>http://videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi</guid>
  <title>Benfica - Marcas na História</title>
  <description>&lt;h3&gt;Autor: tiago_1988&lt;/h3&gt;</description>
  <sapo:synopse>Já não pisam o nosso relvado, mas continuam marcados nos nossos corações.</sapo:synopse>
  <sapo:author>tiago_1988</sapo:author>
  <sapo:videoFile>http://rd.videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi/mov/1</sapo:videoFile>
  <sapo:videoSize>320x240</sapo:videoSize>
  <sapo:HD>true</sapo:HD>
  <sapo:tags>benfica cabral desporto</sapo:tags>
  <sapo:views>351241</sapo:views>
  <sapo:time>00:04:24</sapo:time>
  <media:content url="http://rd.videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi/pic/120x90" type="image/jpeg"/>
  <pubDate>Fri, 29 Feb 2008 19:30:20 +0000</pubDate>
</item></channel></rss>"#;

    #[test]
    fn url_matrix() {
        for url in [
            "http://videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi",
            "https://www.videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi",
            "http://v2.videos.sapo.pt/yLqjzPtbTimsn2wWBKHz",
            "https://videos.sapo.cv/IyusNAZ791ZdoCY5H5IF",
            "https://v2.videos.sapo.ao/IyusNAZ791ZdoCY5H5IF",
        ] {
            assert!(SapoExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://videos.sapo.pt/too-short",
            "https://videos.sapo.pt/UBz95kOtiWYUMTA5Ghf",
            "https://videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi/extra",
            "https://example.com/UBz95kOtiWYUMTA5Ghfi",
            "https://foo.videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi",
        ] {
            assert!(!SapoExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_rss_item() {
        let info = parse_feed(
            FEED,
            "UBz95kOtiWYUMTA5Ghfi",
            "http://videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi",
        )
        .expect("info");
        assert_eq!(info.id, "UBz95kOtiWYUMTA5Ghfi");
        assert_eq!(info.title, "Benfica - Marcas na História");
        assert_eq!(info.uploader.as_deref(), Some("tiago_1988"));
        assert_eq!(info.duration, Some(264.0));
        assert_eq!(
            info.description.as_deref(),
            Some("Já não pisam o nosso relvado, mas continuam marcados nos nossos corações.")
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("http://rd.videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi/pic/120x90")
        );
        assert_eq!(info.formats.len(), 2);
        assert_eq!(
            info.formats[0].url,
            "http://rd.videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi/mov/1"
        );
        assert_eq!(info.formats[0].width, Some(320));
        assert_eq!(info.formats[0].height, Some(240));
        assert_eq!(
            info.formats[1].url,
            "http://rd.videos.sapo.pt/UBz95kOtiWYUMTA5Ghfi/mov/39"
        );
        assert_eq!(info.formats[1].height, Some(720));
    }

    #[test]
    fn sd_only_feed_has_one_format() {
        let feed = FEED.replace("<sapo:HD>true</sapo:HD>", "<sapo:HD>false</sapo:HD>");
        let info = parse_feed(&feed, "UBz95kOtiWYUMTA5Ghfi", "http://videos.sapo.pt/x").unwrap();
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "sd");
    }

    #[test]
    fn missing_item_is_an_error() {
        let err = parse_feed("<rss></rss>", "x", "http://videos.sapo.pt/x").unwrap_err();
        assert!(err.to_string().contains("no <item>"));
    }
}
