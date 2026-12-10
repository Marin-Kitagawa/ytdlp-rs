//! NTV.ru (ntv.ru) video pages.
//!
//! Ported from `yt_dlp/extractor/ntvru.py` (`NTVRuIE._real_extract`). A watch
//! page announces its player id in the `ya:ovs:feed_url` meta tag; the player
//! state itself is a small XML document at `ntv.ru/vi{id}/`, with progressive
//! `file`/`hifile` URLs plus optional HLS/DASH manifests.
//!
//! The extra `exp/video/{id}` metadata document upstream also downloads only
//! feeds fields this engine's `Info` does not carry (tags, view/comment counts,
//! timestamps), so it is not fetched.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, html_unescape, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, manifest_format, meta_content};

static DIGITS_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"^\d+$").expect("digits regex"));

pub struct NtvRuExtractor;

impl Extractor for NtvRuExtractor {
    fn key(&self) -> &'static str {
        "ntvru"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            display_id(url).ok_or_else(|| Error::NoMedia(format!("not an ntv.ru URL: {url}")))?;
        let page = get_text(ctx, url, &[], "NTV.ru page")?;
        let video_id = video_id_from_page(&page).ok_or_else(|| {
            Error::NoMedia(format!(
                "ntv.ru page {id} has no `ya:ovs:feed_url` video id"
            ))
        })?;
        let player = get_text(
            ctx,
            &format!("https://www.ntv.ru/vi{video_id}/"),
            &[("Accept", "application/xml, text/xml, */*")],
            "NTV.ru video XML",
        )?;
        parse_player(&player, &video_id, url)
    }
}

/// Any non-empty `ntv.ru` path; upstream accepts the whole domain and looks for
/// the player id in the page itself.
pub fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "ntv.ru") {
        return None;
    }
    let segments = path_segments(&parsed);
    segments.last().cloned()
}

/// Player id from the `ya:ovs:feed_url` meta tag, which points at either
/// `www.ntv.ru/video/{id}` or `www.ntv.ru/exp/video/{id}`.
pub fn video_id_from_page(html: &str) -> Option<String> {
    let feed = meta_content(html, "ya:ovs:feed_url")?;
    let parsed = url::Url::parse(feed.trim()).ok()?;
    let segments = path_segments(&parsed);
    let candidate = match segments.as_slice() {
        [exp, video, id] if exp == "exp" && video == "video" => id,
        [video, id] if video == "video" => id,
        _ => return None,
    };
    DIGITS_RE.is_match(candidate).then(|| candidate.clone())
}

/// Map the player XML onto `Info`.
pub fn parse_player(xml: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut formats = Vec::new();
    for (tag, size_tag, ext) in [
        ("file", "size", None),
        ("hifile", "hisize", None),
        ("webmfile", "webmsize", Some("webm")),
    ] {
        let Some(url) = xml_text(xml, tag).and_then(|url| media_url(&url)) else {
            continue;
        };
        let ext = ext.unwrap_or_else(|| if url.contains(".webm") { "webm" } else { "mp4" });
        formats.push(Format {
            format_id: match tag {
                "hifile" => "http-hi".to_string(),
                "webmfile" => "http-webm".to_string(),
                _ => "http".to_string(),
            },
            protocol: if url.starts_with("https://") {
                "https".into()
            } else {
                "http".into()
            },
            url,
            ext: ext.to_string(),
            filesize: xml_text(xml, size_tag).and_then(|size| size.parse().ok()),
            ..Default::default()
        });
    }

    if let Some(hls) = xml_text(xml, "hls").and_then(|url| media_url(&url)) {
        formats.push(manifest_format("hls", hls, "m3u8_native", "mp4"));
    }
    if let Some(dash) = xml_text(xml, "dash").and_then(|url| media_url(&url)) {
        formats.push(manifest_format("dash", dash, "http_dash_segments", "mp4"));
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "NTV.ru video {video_id} has no playable formats"
        )));
    }

    let mut info = Info::new("ntvru", webpage_url);
    info.id = video_id.to_string();
    info.title = xml_text(xml, "title").unwrap_or_else(|| video_id.to_string());
    info.description = xml_text(xml, "description");
    info.duration = xml_text(xml, "totaltime").and_then(|value| value.parse().ok());
    info.thumbnail = xml_text(xml, "splash").and_then(|url| media_url(&url));
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

/// Absolute `http(s)` URL for a player value; protocol-relative values are
/// resolved against the NTV host.
fn media_url(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.starts_with("http://") || raw.starts_with("https://") {
        return Some(raw.to_string());
    }
    if raw.starts_with("//") {
        return Some(format!("https:{raw}"));
    }
    None
}

/// Inner text of the first `<tag>` element, with CDATA and entities unwrapped.
fn xml_text(xml: &str, tag: &str) -> Option<String> {
    let pattern = format!(r"(?is)<{tag}(?:\s[^>]*)?>(.*?)</{tag}>");
    let regex = Regex::new(&pattern).ok()?;
    let raw = regex.captures(xml)?.get(1)?.as_str().trim();
    let raw = raw.strip_prefix("<![CDATA[").unwrap_or(raw);
    let raw = raw.strip_suffix("]]>").unwrap_or(raw);
    let text = html_unescape(raw).trim().to_string();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
      <meta property="ya:ovs:feed_url" content="https://www.ntv.ru/exp/video/746000"/>
    </head></html>"#;

    const PLAYER: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<player>
<data download="1" host="http://www.ntv.ru"><title><![CDATA[Командующий Черноморским флотом провел переговоры]]></title><description><![CDATA[Командующий Черноморским флотом провел переговоры]]></description>
    <video embed="1"><totaltime>136</totaltime><size>14028800</size><file><![CDATA[https://ymedia-k.ntv.ru/news/2014/20140319/13_kobyakov_lo.mp4?ts=1&md5=abc]]></file><hisize>37888000</hisize><hifile><![CDATA[https://ymedia-k.ntv.ru/news/2014/20140319/13_kobyakov.mp4?ts=1&md5=def]]></hifile><playback><hls><![CDATA[https://ymedia-k.ntv.ru/news/2014/20140319/master.m3u8]]></hls></playback><splash><![CDATA[//cdn2-static.ntv.ru/home/news/20140319/cob.jpg]]></splash><views>14254</views></video>
    </data>
</player>"#;

    #[test]
    fn url_matching() {
        for url in [
            "http://www.ntv.ru/novosti/863142/",
            "https://www.ntv.ru/peredacha/svoya_igra/m58980/o818800",
            "https://www.ntv.ru/kino/Koma_film/m70281/o336036/video/",
            "https://www.ntv.ru/video/1797442",
        ] {
            assert!(NtvRuExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.ntv.ru/",
            "https://www.ntv.ru",
            "https://example.com/novosti/863142/",
        ] {
            assert!(!NtvRuExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn extracts_video_id_from_page() {
        assert_eq!(video_id_from_page(PAGE).as_deref(), Some("746000"));
        assert_eq!(
            video_id_from_page(
                r#"<meta property="ya:ovs:feed_url" content="https://www.ntv.ru/video/1797442">"#
            )
            .as_deref(),
            Some("1797442")
        );
        assert_eq!(video_id_from_page("<html></html>"), None);
    }

    #[test]
    fn parses_player_xml() {
        let info =
            parse_player(PLAYER, "746000", "http://www.ntv.ru/novosti/863142/").expect("info");
        assert_eq!(info.id, "746000");
        assert_eq!(
            info.title,
            "Командующий Черноморским флотом провел переговоры"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("Командующий Черноморским флотом провел переговоры")
        );
        assert_eq!(info.duration, Some(136.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn2-static.ntv.ru/home/news/20140319/cob.jpg")
        );
        assert_eq!(info.formats.len(), 3);

        let low = &info.formats[0];
        assert_eq!(low.format_id, "http");
        assert_eq!(low.ext, "mp4");
        assert_eq!(low.filesize, Some(14_028_800));
        assert!(low.url.contains("13_kobyakov_lo.mp4"));

        let high = &info.formats[1];
        assert_eq!(high.format_id, "http-hi");
        assert_eq!(high.filesize, Some(37_888_000));

        let hls = &info.formats[2];
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
    }

    #[test]
    fn missing_media_is_an_error() {
        let err = parse_player(
            "<player><data></data></player>",
            "1",
            "https://www.ntv.ru/video/1",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no playable formats"));
    }
}
