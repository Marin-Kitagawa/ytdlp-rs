//! VTV.vn video pages.
//!
//! Ported from `yt_dlp/extractor/vtv.py` (`VTVIE._real_extract`). The page
//! embeds a `VCSortableInPreviewMode` block whose `data-vid` attribute is the
//! media path on `vtv.mediacdn.vn`; the player mirrors it as an HLS master
//! playlist on `cdn-videos.vtv.vn/{path}/master.m3u8`.
//!
//! Upstream also scopes the search to a `video-highlight-box` ancestor, which
//! current pages no longer render, so the search is scoped to the preview-mode
//! block alone. When no such block exists the older `var link = "...m3u8"`
//! player bootstrap is used as a fallback, as upstream does.
//!
//! `VTVGoIE` from the same module is not ported: `vtvgo.vn` now serves a
//! client-side Next.js shell with no player markup or manifest URL.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_text, manifest_format, meta_content, tag_attribute, tags_with_class};

static PLAYER_LINK_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)(?:var\s+link\s*=\s*|addPlayer\()["'](https://[^"']+/index\.m3u8)["']"#)
        .expect("VTV player link regex")
});

const CDN_BASE: &str = "https://cdn-videos.vtv.vn/";

pub struct VtvExtractor;

impl Extractor for VtvExtractor {
    fn key(&self) -> &'static str {
        "vtv"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a VTV.vn video URL: {url}")))?;
        let page = get_text(ctx, url, &[], "VTV.vn video page")?;
        parse_page(&page, &id, url)
    }
}

/// Video id: the digits immediately before `.htm` on a `/video/...` path.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "vtv.vn") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.first().map(String::as_str) != Some("video") {
        return None;
    }
    let stem = segments.last()?.strip_suffix(".htm")?;
    let digits: String = stem
        .chars()
        .rev()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    (!digits.is_empty()).then_some(digits)
}

/// Map a video page onto `Info`.
pub fn parse_page(html: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let manifest = player_data_vid(html)
        .map(|path| manifest_from_path(&path))
        .or_else(|| {
            PLAYER_LINK_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|url| url.as_str().to_string())
        })
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "VTV.vn page for {video_id} has no player block or manifest URL"
            ))
        })?;

    let mut info = Info::new("vtv", webpage_url);
    info.id = video_id.to_string();
    info.title = meta_content(html, "og:title").unwrap_or_else(|| video_id.to_string());
    info.description = meta_content(html, "og:description").filter(|text| !text.is_empty());
    info.thumbnail = meta_content(html, "og:image");
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", manifest, "m3u8_native", "mp4")];
    Ok(info)
}

/// `data-vid` of the media block. Numeric ids used by other preview blocks are
/// ignored in favour of a media path when both are present.
fn player_data_vid(html: &str) -> Option<String> {
    let ids: Vec<String> = tags_with_class(html, "VCSortableInPreviewMode")
        .into_iter()
        .filter_map(|tag| tag_attribute(tag, "data-vid"))
        .collect();
    ids.iter()
        .find(|value| value.contains('/') || value.ends_with(".m3u8"))
        .or_else(|| ids.first())
        .cloned()
}

/// Turn the `data-vid` media path into the player's HLS master URL.
fn manifest_from_path(path: &str) -> String {
    let path = path.trim();
    if path.contains("://")
        && path
            .split(['?', '#'])
            .next()
            .unwrap_or(path)
            .ends_with(".m3u8")
    {
        return path.to_string();
    }
    let rest = path
        .strip_prefix("https://")
        .or_else(|| path.strip_prefix("http://"))
        .unwrap_or(path);
    let rest = rest
        .strip_prefix("vtv.mediacdn.vn/")
        .unwrap_or(rest)
        .trim_start_matches('/');
    if rest
        .split(['?', '#'])
        .next()
        .unwrap_or(rest)
        .ends_with(".m3u8")
    {
        return format!("{CDN_BASE}{rest}");
    }
    format!("{CDN_BASE}{rest}/master.m3u8")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
        <meta property="og:title" content="Thời sự 20h VTV1 - 12/6/2024"/>
        <meta property="og:description" content="Thời sự 20h VTV1 - 12/6/2024 VIDEO CLIP"/>
        <meta property="og:image" content="https://cdn-images.vtv.vn/zoom/1200_630/66349b6076cb4dee98746cf1/2024/06/12/thumb/1206-ts-20h.mp4/thumb0.jpg" />
      </head><body>
        <div class="VCSortableInPreviewMode" data-expand="true" type="VideoStream"
             embed-type="4" data-width="1280" data-height="720"
             data-videoFocus-id="680411"
             data-vid="vtv.mediacdn.vn/66349b6076cb4dee98746cf1/2024/06/12/h264/mp4/1206-ts-20h-02929741475480320806760.mp4"
             data-info="6669a01e2d19176441bf948e" data-autoplay="true"></div>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://vtv.vn/video/thoi-su-20h-vtv1-12-6-2024-680411.htm",
            "https://www.vtv.vn/video/zlife-1-khong-ngo-toi-phai-khong-vtv24-560248.htm?x=1",
            "http://vtv.vn/video/680411.htm",
        ] {
            assert!(VtvExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://vtv.vn/video/",
            "https://vtv.vn/tin-tuc/thoi-su-680411.htm",
            "https://vtv.vn/video/thoi-su-680411.html",
            "https://example.com/video/thoi-su-680411.htm",
        ] {
            assert!(!VtvExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_player_block_and_metadata() {
        let info = parse_page(
            PAGE,
            "680411",
            "https://vtv.vn/video/thoi-su-20h-vtv1-12-6-2024-680411.htm",
        )
        .expect("info");
        assert_eq!(info.id, "680411");
        assert_eq!(info.title, "Thời sự 20h VTV1 - 12/6/2024");
        assert_eq!(
            info.description.as_deref(),
            Some("Thời sự 20h VTV1 - 12/6/2024 VIDEO CLIP")
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn-images.vtv.vn/zoom/1200_630/66349b6076cb4dee98746cf1/2024/06/12/thumb/1206-ts-20h.mp4/thumb0.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.protocol, "m3u8_native");
        assert_eq!(format.ext, "mp4");
        assert_eq!(
            format.url,
            "https://cdn-videos.vtv.vn/66349b6076cb4dee98746cf1/2024/06/12/h264/mp4/1206-ts-20h-02929741475480320806760.mp4/master.m3u8"
        );
    }

    #[test]
    fn falls_back_to_player_link() {
        let html =
            r#"<script>var link = "https://cdn-videos.vtv.vn/abc/x.mp4/index.m3u8";</script>"#;
        let info = parse_page(html, "1", "https://vtv.vn/video/x-1.htm").expect("info");
        assert_eq!(
            info.formats[0].url,
            "https://cdn-videos.vtv.vn/abc/x.mp4/index.m3u8"
        );
        assert_eq!(info.title, "1");
    }

    #[test]
    fn missing_player_is_an_error() {
        let err = parse_page("<html></html>", "1", "https://vtv.vn/video/x-1.htm").unwrap_err();
        assert!(err.to_string().contains("no player block"));
    }
}
