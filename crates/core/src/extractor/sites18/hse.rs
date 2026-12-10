//! HSE (Home Shopping Europe) show recordings and product videos.
//!
//! Ported from `yt_dlp/extractor/hse.py` (`HSEShowIE._real_extract` and
//! `HSEProductIE._real_extract`). Both page types embed the whole Redux store
//! in `window.__REDUX_DATA__ = {...}`; the video sources are HLS manifests under
//! `tvShowPage.tvShowVideo.sources` (shows) or
//! `productContent.productContent.videos[0].sources` (products).
//!
//! Upstream only keeps sources whose mimetype is `application/x-mpegURL`, and
//! raises "No video found" when a page has none; this port does the same. Show
//! pages for the current day's replays carry no `tvShowVideo` until the
//! recording is published — those are reported, not guessed.

use serde_json::Value;

use crate::extractor::sites::{at, host_is, json_object_at, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, manifest_format};

static REDUX_MARKER: &str = "window.__REDUX_DATA__";

pub struct HseShowExtractor;

impl Extractor for HseShowExtractor {
    fn key(&self) -> &'static str {
        "hse"
    }

    fn suitable(&self, url: &str) -> bool {
        show_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            show_id(url).ok_or_else(|| Error::NoMedia(format!("not an HSE show URL: {url}")))?;
        let page = get_text(ctx, url, &[], "HSE show page")?;
        parse_show(&page, &id, url)
    }
}

pub struct HseProductExtractor;

impl Extractor for HseProductExtractor {
    fn key(&self) -> &'static str {
        "hse:product"
    }

    fn suitable(&self, url: &str) -> bool {
        product_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = product_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an HSE product URL: {url}")))?;
        let page = get_text(ctx, url, &[], "HSE product page")?;
        parse_product(&page, &id, url)
    }
}

/// Numeric id of `hse.de/dpl/c/tv-shows/{id}`.
pub fn show_id(input: &str) -> Option<String> {
    numeric_path_id(input, &["dpl", "c", "tv-shows"])
}

/// Numeric id of `hse.de/dpl/p/product/{id}`.
pub fn product_id(input: &str) -> Option<String> {
    numeric_path_id(input, &["dpl", "p", "product"])
}

fn numeric_path_id(input: &str, prefix: &[&str]) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "hse.de") {
        return None;
    }
    let segments: Vec<String> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    if segments.len() != prefix.len() + 1 {
        return None;
    }
    if !segments
        .iter()
        .zip(prefix)
        .all(|(segment, expected)| segment == expected)
    {
        return None;
    }
    let id = segments.last()?;
    (!id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())).then(|| id.clone())
}

/// The Redux store embedded in an HSE page.
pub fn parse_redux(html: &str) -> Option<Value> {
    let marker = html.find(REDUX_MARKER)?;
    let rest = &html[marker + REDUX_MARKER.len()..];
    let brace = rest.find('{')? + marker + REDUX_MARKER.len();
    serde_json::from_str(json_object_at(html, brace)?).ok()
}

/// Map an HSE show page onto `Info`.
pub fn parse_show(html: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let redux = parse_redux(html)
        .ok_or_else(|| Error::NoMedia(format!("HSE show {video_id} has no parsable redux data")))?;
    let video = at(&redux, &["tvShowPage", "tvShowVideo"]);
    let formats = source_formats(video, video_id)?;

    let show = at(&redux, &["tvShowPage", "tvShow"]);
    let title = show
        .and_then(|show| text_at(show, &["title"]))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| video_id.to_string());
    let presenter = show
        .and_then(|show| text_at(show, &["presenter"]))
        .filter(|name| !name.trim().is_empty());

    let mut info = Info::new("hse", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.thumbnail = video.and_then(|video| text_at(video, &["poster"]));
    info.uploader = presenter;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

/// Map an HSE product page onto `Info`.
pub fn parse_product(html: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let redux = parse_redux(html).ok_or_else(|| {
        Error::NoMedia(format!("HSE product {video_id} has no parsable redux data"))
    })?;
    let video = at(&redux, &["productContent", "productContent", "videos"])
        .and_then(Value::as_array)
        .and_then(|videos| videos.first());
    let formats = source_formats(video, video_id)?;

    let product = at(&redux, &["productDetail", "product"]);
    let title = product
        .and_then(|product| text_at(product, &["name", "short"]))
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| video_id.to_string());
    let brand = product.and_then(|product| text_at(product, &["brand", "brandName"]));

    let mut info = Info::new("hse:product", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.thumbnail = video.and_then(|video| text_at(video, &["poster"]));
    info.uploader = brand.filter(|brand| !brand.trim().is_empty());
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

/// HLS formats from a `sources` array, matching upstream's mimetype filter.
fn source_formats(video: Option<&Value>, video_id: &str) -> Result<Vec<Format>, Error> {
    let sources = video
        .and_then(|video| video.get("sources"))
        .and_then(Value::as_array);
    let mut formats = Vec::new();
    for source in sources.into_iter().flatten() {
        if text_at(source, &["mimetype"]).as_deref() != Some("application/x-mpegURL") {
            continue;
        }
        let Some(url) = text_at(source, &["url"]).filter(|url| url.starts_with("http")) else {
            continue;
        };
        formats.push(manifest_format(
            format!("hls-{}", formats.len()),
            url,
            "m3u8_native",
            "mp4",
        ));
    }
    if formats.is_empty() {
        // Upstream raises this as an expected extractor error.
        return Err(Error::NoMedia(format!(
            "No video found for HSE page {video_id}"
        )));
    }
    Ok(formats)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHOW_PAGE: &str = r#"
      <html><body>
      <script>
        window.__REDUX_DATA__ = {"tvShowPage":{"tvShow":{"id":639080,"channel":"HSE24","hour":"08","actionFieldText":"tvShow | HSE24_2026-12-10_0800","date":"2026-12-10","title":"Couture Line Designermode","presenter":"Arina Pirayesh"},"tvShowVideo":{"sources":[{"mimetype":"application/x-mpegURL","url":"https://hse24-vod.akamaized.net/hse24/prod/1796886000/a/master-archive.m3u8"},{"mimetype":"video/mp4","url":"https://hse24-vod.akamaized.net/hse24/prod/1796886000/a/master.mp4"}],"poster":"https://hse24-hd-screenshots.akamaized.net/archive_prim/2026/12/10/07/0025_screenshot.jpg"}},"liveTvProducts":{}};
        window.__CLIENT_CONFIG__ = {};
      </script>
      </body></html>"#;

    const PRODUCT_PAGE: &str = r#"
      <html><body>
      <script>
        window.__REDUX_DATA__ = {"productDetail":{"product":{"baseProductNo":"487876","name":{"short":"Lederjacke mit Nietendeko","long":"Lederjacke mit Nietendeko"},"brand":{"brandName":"Pfeffinger"}}},"productContent":{"productContent":{"videos":[{"sources":[{"mimetype":"application/x-mpegURL","url":"https://hse24-amd-001.akamaized.net/cleanfeed/content/sku-a-487876_11_00003.mp4/8520559e/sku-a-487876_11_00003.m3u8"},{"mimetype":"video/mp4","url":"https://hse24-amd-001.akamaized.net/cleanfeed/content/sku-a-487876_11_00003.mp4/72894165/3980000/sku-a-487876_11_00003.mp4"}],"poster":"https://hse24-amd-001.akamaized.net/cleanfeed/content/sku-a-487876_11_00003.mp4/8520559e/poster.jpg"}]}}};
      </script>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.hse.de/dpl/c/tv-shows/639080",
            "https://hse.de/dpl/c/tv-shows/505350?x=1",
            "https://www.hse.de/dpl/p/product/487876",
        ] {
            let target = if url.contains("/product/") {
                HseProductExtractor.suitable(url)
            } else {
                HseShowExtractor.suitable(url)
            };
            assert!(target, "{url}");
        }
        for url in [
            "https://www.hse.de/dpl/c/tv-shows/",
            "https://www.hse.de/dpl/c/tv-shows/abc",
            "https://www.hse.de/dpl/p/product/487876/extra",
            "https://example.com/dpl/c/tv-shows/639080",
        ] {
            assert!(!HseShowExtractor.suitable(url), "{url}");
            assert!(!HseProductExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_show_and_hls_manifest() {
        let info = parse_show(
            SHOW_PAGE,
            "639080",
            "https://www.hse.de/dpl/c/tv-shows/639080",
        )
        .expect("info");
        assert_eq!(info.id, "639080");
        assert_eq!(info.title, "Couture Line Designermode");
        assert_eq!(info.uploader.as_deref(), Some("Arina Pirayesh"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://hse24-hd-screenshots.akamaized.net/archive_prim/2026/12/10/07/0025_screenshot.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "hls-0");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(
            info.formats[0].url,
            "https://hse24-vod.akamaized.net/hse24/prod/1796886000/a/master-archive.m3u8"
        );
    }

    #[test]
    fn parses_product_and_hls_manifest() {
        let info = parse_product(
            PRODUCT_PAGE,
            "487876",
            "https://www.hse.de/dpl/p/product/487876",
        )
        .expect("info");
        assert_eq!(info.id, "487876");
        assert_eq!(info.title, "Lederjacke mit Nietendeko");
        assert_eq!(info.uploader.as_deref(), Some("Pfeffinger"));
        assert_eq!(info.formats.len(), 1);
        assert!(info.formats[0].url.ends_with("sku-a-487876_11_00003.m3u8"));
    }

    #[test]
    fn show_without_video_reports_no_media() {
        let page =
            r#"<script>window.__REDUX_DATA__ = {"tvShowPage":{"tvShow":{"title":"x"}}};</script>"#;
        let err =
            parse_show(page, "638948", "https://www.hse.de/dpl/c/tv-shows/638948").unwrap_err();
        assert!(err.to_string().contains("No video found"));
    }

    #[test]
    fn missing_redux_is_an_error() {
        let err =
            parse_show("<html></html>", "1", "https://www.hse.de/dpl/c/tv-shows/1").unwrap_err();
        assert!(err.to_string().contains("redux"));
    }
}
