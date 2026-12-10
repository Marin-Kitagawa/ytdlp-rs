//! RTVCPlay (rtvcplay.co).
//!
//! Ported from `yt_dlp/extractor/rtvcplay.py` (`RTVCPlayIE._real_extract`).
//! The page embeds its hydrated state in
//! `window.__RTVCPLAY_STATE__ = {...}`; `content.currentContent` carries either
//! a VOD `video.assetid` (substituted into `base_url_hls`) or a live
//! `channel.hls`.
//!
//! Program pages return a season/podcast playlist upstream. The engine's
//! `Info` model is single-video, so those pages report a clear error instead of
//! fabricating an entry. The standalone `/embed/` player has moved to a
//! Kaltura `setMedia` bootstrap that no longer matches the upstream `config`
//! shape and is not ported.
//!
//! Live probe: live channels hydrate and play; VOD pages are geo-restricted
//! outside Colombia and hydrate an error object.

use serde_json::Value;

use crate::extractor::sites::{host_is, json_object_at, path_segments, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_text, manifest_format};

const STATE_MARKER: &str = "window.__RTVCPLAY_STATE__";

pub struct RtvcPlayExtractor;

impl Extractor for RtvcPlayExtractor {
    fn key(&self) -> &'static str {
        "rtvcplay"
    }

    fn suitable(&self, url: &str) -> bool {
        page_target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = page_target(url)
            .ok_or_else(|| Error::NoMedia(format!("not an RTVCPlay page URL: {url}")))?;
        let html = get_text(ctx, url, &[], "RTVCPlay page")?;
        parse_page(&html, &id, url)
    }
}

/// Page id from `/{category}/{...}/{id}`, excluding `/embed/`.
pub fn page_target(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "rtvcplay.co") {
        return None;
    }
    let segments = path_segments(&parsed);
    let (category, id) = (segments.first()?, segments.last()?);
    if category == "embed" || segments.len() < 2 {
        return None;
    }
    let valid = !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-');
    valid.then(|| id.clone())
}

/// Extract the hydrated state object from a page.
pub fn page_state(html: &str) -> Option<Value> {
    let marker = html.find(STATE_MARKER)?;
    let brace = html[marker..].find('{')? + marker;
    let object = json_object_at(html, brace)?;
    serde_json::from_str(object).ok()
}

/// Map a hydrated page onto `Info`.
pub fn parse_page(html: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let state = page_state(html)
        .ok_or_else(|| Error::NoMedia(format!("RTVCPlay page {video_id} has no hydrated state")))?;
    let content = state
        .get("content")
        .and_then(|content| content.get("currentContent"))
        .ok_or_else(|| {
            Error::NoMedia(format!("RTVCPlay page {video_id} has no `currentContent`"))
        })?;

    let hls = match text_at(content, &["video", "assetid"]) {
        Some(asset_id) => text_at(content, &["base_url_hls"])
            .map(|template| template.replace("[node:field_asset_id]", &asset_id)),
        None => text_at(content, &["channel", "hls"]),
    }
    .filter(|url| url.starts_with("http"))
    .ok_or_else(|| {
        Error::NoMedia(format!(
            "RTVCPlay page {video_id} is a program/playlist page; single-video extraction is not supported"
        ))
    })?;

    let mut info = Info::new("rtvcplay", webpage_url);
    info.id = video_id.to_string();
    info.title = text_at(content, &["title"]).unwrap_or_else(|| video_id.to_string());
    info.description = text_at(content, &["description"])
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());
    info.thumbnail = text_at(content, &["channel", "image", "logo", "path"])
        .or_else(|| text_at(content, &["resource", "image", "cover_desktop", "path"]))
        .filter(|url| url.starts_with("http"));
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", hls, "m3u8_native", "mp4")];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><body><script>
      window.__RTVCPLAY_STATE__ = {"auth":{"authenticated":false},"content":{"currentContent":{"id":"1847","title":"Canal Institucional","description":"<p>Viaja a cada región colombiana.</p>\r\n","channel":{"hls":"https://streaming.rtvc.gov.co/TV_CanalInstitucional_live/smil:live.smil/playlist.m3u8","image":{"logo":{"path":"https://rtvcplay-v2.s3-accelerate.amazonaws.com/logo-canal-institucional_0.png"}}},"base_url_hls":"https://streaming.rtvc.gov.co/RTVCPlay-vod/smil:[node:field_asset_id].smil/playlist.m3u8"}}};
      var after = {"ignored": true};
    </script></body></html>"#;

    const VOD_PAGE: &str = r#"<html><script>
      window.__RTVCPLAY_STATE__ = {"content":{"currentContent":{"title":"Señoritas","description":"Dos amigas.","video":{"assetid":"12345"},"base_url_hls":"https://streaming.rtvc.gov.co/RTVCPlay-vod/smil:[node:field_asset_id].smil/playlist.m3u8","resource":{"image":{"cover_desktop":{"path":"https://cdn.test/cover.jpg"}}}}}};
    </script></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.rtvcplay.co/en-vivo/canal-institucional",
            "https://rtvcplay.co/peliculas-ficcion/senoritas",
            "https://www.rtvcplay.co/competencias-basicas-ciudadanas-y-socioemocionales/profe-en-tu-casa/james-regresa-clases-28022022",
        ] {
            assert!(RtvcPlayExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.rtvcplay.co/",
            "https://www.rtvcplay.co/embed/72b0e699-248b-4929-a4a8-3782702fa7f9",
            "https://www.rtvcplay.co/en-vivo/",
            "https://example.com/en-vivo/canal-institucional",
        ] {
            assert!(!RtvcPlayExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_live_channel() {
        let info = parse_page(
            PAGE,
            "canal-institucional",
            "https://www.rtvcplay.co/en-vivo/canal-institucional",
        )
        .expect("info");
        assert_eq!(info.id, "canal-institucional");
        assert_eq!(info.title, "Canal Institucional");
        assert_eq!(
            info.description.as_deref(),
            Some("Viaja a cada región colombiana.")
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://rtvcplay-v2.s3-accelerate.amazonaws.com/logo-canal-institucional_0.png")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(
            info.formats[0].url,
            "https://streaming.rtvc.gov.co/TV_CanalInstitucional_live/smil:live.smil/playlist.m3u8"
        );
    }

    #[test]
    fn substitutes_vod_asset_id() {
        let info = parse_page(
            VOD_PAGE,
            "senoritas",
            "https://www.rtvcplay.co/peliculas-ficcion/senoritas",
        )
        .expect("info");
        assert_eq!(
            info.formats[0].url,
            "https://streaming.rtvc.gov.co/RTVCPlay-vod/smil:12345.smil/playlist.m3u8"
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn.test/cover.jpg")
        );
    }

    #[test]
    fn program_page_is_reported() {
        let err = parse_page(
            r#"<script>window.__RTVCPLAY_STATE__ = {"content":{"currentContent":{"title":"Profe en tu casa"}}};</script>"#,
            "profe-en-tu-casa",
            "https://www.rtvcplay.co/x/profe-en-tu-casa",
        )
        .unwrap_err();
        assert!(err.to_string().contains("playlist"));
    }

    #[test]
    fn missing_state_is_an_error() {
        let err = parse_page("<html></html>", "x", "https://www.rtvcplay.co/x/y").unwrap_err();
        assert!(err.to_string().contains("hydrated state"));
    }
}
