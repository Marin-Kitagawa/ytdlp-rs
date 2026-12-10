//! The Daily Wire episodes and video pages.
//!
//! Ported from `yt_dlp/extractor/dailywire.py` (`DailyWireIE._real_extract`).
//! The site still ships a Next.js `__NEXT_DATA__` document, but the payload
//! moved from `pageProps.episodeData.episode` to `pageProps.initialEpisode`
//! and the recording is now Mux (`muxPlaybackId` + `muxPlaybackToken`) instead
//! of raw `segments`/`videoUrl` entries. Both shapes are accepted here.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::request_text;

static NEXT_DATA_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<script[^>]*id="__NEXT_DATA__"[^>]*>(.*?)</script>"#)
        .expect("__NEXT_DATA__ regex")
});

pub struct DailyWireExtractor;

impl Extractor for DailyWireExtractor {
    fn key(&self) -> &'static str {
        "dailywire"
    }

    fn suitable(&self, url: &str) -> bool {
        page_ref(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (kind, slug) =
            page_ref(url).ok_or_else(|| Error::NoMedia(format!("not a Daily Wire URL: {url}")))?;
        let page = request_text(ctx, url, "Daily Wire page")?;
        let data = parse_next_data(&page)
            .ok_or_else(|| Error::NoMedia("Daily Wire: no __NEXT_DATA__ document".to_string()))?;
        let props = at(&data, &["props", "pageProps"])
            .ok_or_else(|| Error::NoMedia("Daily Wire: pageProps missing".to_string()))?;
        let node = episode_node(props, kind).ok_or_else(|| {
            Error::NoMedia(format!("Daily Wire: no episode payload for `{slug}`"))
        })?;
        parse_episode(node, &slug, url)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PageKind {
    Episode,
    Video,
}

/// `/episode/{slug}` and `/videos/{slug}` on `dailywire.com`.
pub fn page_ref(input: &str) -> Option<(PageKind, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "dailywire.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 2 {
        return None;
    }
    let kind = match segments[0].as_str() {
        "episode" => PageKind::Episode,
        "videos" => PageKind::Video,
        _ => return None,
    };
    let slug = &segments[1];
    if slug.is_empty()
        || !slug
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
    {
        return None;
    }
    Some((kind, slug.clone()))
}

/// Pull the Next.js data document out of the page.
pub fn parse_next_data(page: &str) -> Option<Value> {
    let raw = NEXT_DATA_RE.captures(page)?.get(1)?.as_str();
    serde_json::from_str(raw).ok()
}

fn episode_node(props: &Value, kind: PageKind) -> Option<&Value> {
    let preferred: &[&[&str]] = match kind {
        PageKind::Episode => &[
            &["episodeData", "episode"],
            &["initialEpisode"],
            &["episode"],
        ],
        PageKind::Video => &[&["videoData", "video"], &["initialVideo"], &["video"]],
    };
    let fallbacks: &[&[&str]] = &[
        &["episodeData", "episode"],
        &["videoData", "video"],
        &["initialEpisode"],
        &["initialVideo"],
        &["episode"],
        &["video"],
    ];
    preferred
        .iter()
        .chain(fallbacks.iter())
        .find_map(|path| at(props, path).filter(|value| value.is_object()))
}

/// Map one episode/video JSON object onto `Info`.
pub fn parse_episode(node: &Value, slug: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut info = Info::new("dailywire", webpage_url);
    info.id = text_at(node, &["id"]).unwrap_or_else(|| slug.to_string());
    info.title = text_at(node, &["title"])
        .or_else(|| text_at(node, &["name"]))
        .unwrap_or_else(|| slug.to_string());
    info.description = text_at(node, &["description"]).filter(|text| !text.is_empty());
    info.duration = f64_at(node, &["duration"]);
    info.thumbnail = text_at(node, &["thumbnail"])
        .or_else(|| text_at(node, &["image"]))
        .or_else(|| text_at(node, &["images", "thumbnail", "land"]));
    info.uploader = uploader(node);

    let mut formats = Vec::new();
    for url in media_urls(node) {
        if is_hls(&url) {
            formats.push(manifest_format(&url, "hls"));
        } else {
            let ext = super::media_ext(&url, "mp4");
            formats.push(Format {
                format_id: format!("http-{ext}"),
                url,
                ext,
                protocol: "https".into(),
                ..Default::default()
            });
        }
    }

    if let Some(playback_id) = text_at(node, &["muxPlaybackId"]).filter(|id| !id.is_empty()) {
        let drm = text_at(node, &["muxDrmToken"]).unwrap_or_default();
        if !drm.is_empty() {
            return Err(Error::Extractor(
                "Daily Wire: this video is DRM-protected (Mux DRM token)".to_string(),
            ));
        }
        let token = text_at(node, &["muxPlaybackToken"]).unwrap_or_default();
        if let Some(url) = mux_manifest(&playback_id, &token) {
            formats.push(manifest_format(&url, "mux"));
        }
    }

    if formats.is_empty() {
        if node
            .get("isPaidVideo")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || node
                .get("hasFreeAndPaidVideo")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        {
            return Err(Error::Extractor(
                "Daily Wire: this episode is only available for subscribers".to_string(),
            ));
        }
        return Err(Error::NoMedia(format!(
            "Daily Wire: `{slug}` exposes no media URLs"
        )));
    }

    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

fn uploader(node: &Value) -> Option<String> {
    let first = text_at(node, &["createdBy", "firstName"]);
    let last = text_at(node, &["createdBy", "lastName"]);
    match (first, last) {
        (Some(first), Some(last)) => Some(format!("{first} {last}")),
        (Some(name), None) | (None, Some(name)) => Some(name),
        (None, None) => {
            text_at(node, &["host", "name"]).or_else(|| text_at(node, &["show", "author", "name"]))
        }
    }
}

/// `traverse_obj(episode_info, (('segments', 'videoUrl'), ..., ('video', 'audio')))`.
fn media_urls(node: &Value) -> Vec<String> {
    let mut urls = Vec::new();
    if let Some(segments) = node.get("segments").and_then(Value::as_array) {
        for segment in segments {
            push_media(segment, &mut urls);
        }
    }
    if let Some(video_url) = node.get("videoUrl") {
        push_media(video_url, &mut urls);
    }
    urls.dedup();
    urls
}

fn push_media(node: &Value, urls: &mut Vec<String>) {
    match node {
        Value::String(url) if url.starts_with("http") => urls.push(url.clone()),
        Value::Object(_) => {
            for key in ["video", "audio"] {
                if let Some(url) = text_at(node, &[key]).filter(|url| url.starts_with("http")) {
                    urls.push(url);
                }
            }
        }
        _ => {}
    }
}

fn is_hls(url: &str) -> bool {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .to_ascii_lowercase()
        .ends_with(".m3u8")
}

fn manifest_format(url: &str, id: &str) -> Format {
    Format {
        format_id: id.into(),
        url: url.into(),
        ext: "mp4".into(),
        protocol: "m3u8_native".into(),
        ..Default::default()
    }
}

/// Mux playback manifests are public, deterministic URLs; the token is only
/// appended when the page supplies one (signed playback).
fn mux_manifest(playback_id: &str, token: &str) -> Option<String> {
    if !playback_id
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
    {
        return None;
    }
    let mut url = url::Url::parse(&format!("https://stream.mux.com/{playback_id}.m3u8")).ok()?;
    if !token.is_empty() {
        url.query_pairs_mut().append_pair("token", token);
    }
    Some(url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><html><head>
<script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"initialEpisode":{
  "id":"dea33376-a312-4064-a31f-cb1550ddf055","slug":"1-fauci","title":"Fauci",
  "description":"Lee explores the politics surrounding Covid-19.",
  "duration":1391.681967,"publishedAt":"2022-02-18T11:00:03.028Z",
  "images":{"thumbnail":{"land":"https://daily-wire-production.imgix.net/episodes/x.jpg"}},
  "host":{"name":"Daily Wire Entertainment"},
  "muxPlaybackId":"AlpsMDbjhU2NA11WP00HrXa9Q017NvCXCv","muxPlaybackToken":"tok123",
  "muxDrmToken":"","isPaidVideo":false,"hasFreeAndPaidVideo":false
}}}}</script></head></html>"#;

    #[test]
    fn url_matrix() {
        assert!(DailyWireExtractor.suitable("https://www.dailywire.com/episode/1-fauci"));
        assert!(DailyWireExtractor.suitable("https://dailywire.com/videos/the-hyperions"));
        assert!(!DailyWireExtractor.suitable("https://www.dailywire.com/podcasts/morning-wire/x"));
        assert!(!DailyWireExtractor.suitable("https://www.dailywire.com/episode/"));
        assert!(!DailyWireExtractor.suitable("https://example.com/episode/1-fauci"));
    }

    #[test]
    fn parses_mux_episode() {
        let data = parse_next_data(PAGE).expect("next data");
        let props = at(&data, &["props", "pageProps"]).unwrap();
        let node = episode_node(props, PageKind::Episode).expect("episode");
        let info =
            parse_episode(node, "1-fauci", "https://www.dailywire.com/episode/1-fauci").unwrap();
        assert_eq!(info.id, "dea33376-a312-4064-a31f-cb1550ddf055");
        assert_eq!(info.title, "Fauci");
        assert_eq!(info.duration, Some(1391.681967));
        assert_eq!(info.uploader.as_deref(), Some("Daily Wire Entertainment"));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert!(info.formats[0].url.contains("token=tok123"));
    }

    #[test]
    fn drm_is_reported() {
        let node: Value = serde_json::from_str(
            r#"{"id":"x","title":"Paid","muxPlaybackId":"abc","muxDrmToken":"drm","isPaidVideo":true}"#,
        )
        .unwrap();
        let err =
            parse_episode(&node, "paid", "https://www.dailywire.com/episode/paid").unwrap_err();
        assert!(err.to_string().contains("DRM"));
    }

    #[test]
    fn old_segment_shape_still_works() {
        let node: Value = serde_json::from_str(
            r#"{"id":"old","title":"Old","segments":[{"video":"https://cdn.test/a.mp4"},{"audio":"https://cdn.test/a.m4a"}]}"#,
        )
        .unwrap();
        let info = parse_episode(&node, "old", "https://www.dailywire.com/episode/old").unwrap();
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[1].ext, "m4a");
    }
}
