//! TV5Unis (tv5unis.ca).
//!
//! Ported from `yt_dlp/extractor/tv5unis.py` (`TV5UnisVideoIE` and
//! `TV5UnisIE`). A single public GraphQL endpoint serves both URL families:
//! `productById(id: ...)` for `/videos/{collection}/{id}` pages and
//! `productByRootProductSlug(rootProductSlug: "...", ...)` for `/videos/{slug}`
//! and its season/episode variants.
//!
//! `videoElement` is either a `Video` with an HLS encoding or a
//! `RestrictedVideo` carrying a geo/rights reason; the latter is reported as an
//! error. Subtitles, tags, season labels and age ratings have no field in the
//! engine's `Info` model.
//!
//! Live probe: the endpoint answers from outside Canada; playback may still be
//! geo-restricted by the CDN.

use std::fmt::Write as _;

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_json, manifest_format, query_string};

const API: &str = "https://api.tv5unis.ca/graphql";

pub struct Tv5UnisVideoExtractor;

impl Extractor for Tv5UnisVideoExtractor {
    fn key(&self) -> &'static str {
        "tv5unis:video"
    }

    fn suitable(&self, url: &str) -> bool {
        video_target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_target(url)
            .ok_or_else(|| Error::NoMedia(format!("not a TV5Unis video URL: {url}")))?;
        let query = product_query("productById", &format!("id: {id}"));
        let product = fetch_product(ctx, &query, "productById", &id)?;
        parse_product(&product, &id, url)
    }
}

pub struct Tv5UnisExtractor;

impl Extractor for Tv5UnisExtractor {
    fn key(&self) -> &'static str {
        "tv5unis"
    }

    fn suitable(&self, url: &str) -> bool {
        slug_target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (slug, season, episode) = slug_target(url)
            .ok_or_else(|| Error::NoMedia(format!("not a TV5Unis series URL: {url}")))?;
        let mut args = format!("rootProductSlug: \"{}\"", slug.replace('"', "\\\""));
        if let (Some(season), Some(episode)) = (season, episode) {
            let _ = write!(args, ", seasonNumber: {season}, episodeNumber: {episode}");
        }
        let query = product_query("productByRootProductSlug", &args);
        let product = fetch_product(ctx, &query, "productByRootProductSlug", &slug)?;
        parse_product(&product, &slug, url)
    }
}

/// Id from `/videos/{collection}/{id}`.
pub fn video_target(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "tv5unis.ca") {
        return None;
    }
    let segments = path_segments(&parsed);
    let [videos, _collection, id] = segments.as_slice() else {
        return None;
    };
    if videos != "videos" || !id.chars().all(|ch| ch.is_ascii_digit()) {
        return None;
    }
    Some(id.clone())
}

/// Slug (plus optional season/episode numbers) from `/videos/{slug}` and
/// `/videos/{slug}/saisons/{season}/episodes/{episode}`.
pub fn slug_target(input: &str) -> Option<(String, Option<u32>, Option<u32>)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "tv5unis.ca") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [videos, slug] if videos == "videos" && !slug.is_empty() => {
            Some((slug.clone(), None, None))
        }
        [videos, slug, saisons, season, episodes, episode]
            if videos == "videos"
                && saisons == "saisons"
                && episodes == "episodes"
                && !slug.is_empty() =>
        {
            Some((slug.clone(), season.parse().ok(), episode.parse().ok()))
        }
        _ => None,
    }
}

fn product_query(name: &str, args: &str) -> String {
    format!(
        "{{ {name}({args}) {{ title summary duration seasonNumber episodeNumber \
         collection {{ title }} rating {{ name }} videoElement {{ __typename \
         ... on Video {{ mediaId encodings {{ hls {{ url }} }} }} \
         ... on RestrictedVideo {{ code reason }} }} }} }}"
    )
}

fn fetch_product(ctx: &Ctx, query: &str, name: &str, id: &str) -> Result<Value, Error> {
    let url = format!("{API}?{}", query_string(&[("query", query)]));
    let body = get_json(
        ctx,
        &url,
        &[("Accept", "application/json")],
        "TV5Unis GraphQL",
    )?;
    body.get("data")
        .and_then(|data| data.get(name))
        .cloned()
        .ok_or_else(|| Error::NoMedia(format!("TV5Unis has no `{name}` product for {id}")))
}

/// Map a product document onto `Info`.
pub fn parse_product(product: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let video = product
        .get("videoElement")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "TV5Unis product {fallback_id} is no longer available"
            ))
        })?;

    match text_at(video, &["__typename"]).as_deref() {
        Some("RestrictedVideo") => {
            let code = text_at(video, &["code"]).unwrap_or_default();
            let reason = text_at(video, &["reason"]).unwrap_or_default();
            return Err(Error::Extractor(format!(
                "TV5Unis product {fallback_id} is restricted (code {code}): {reason}"
            )));
        }
        Some("Video") => {}
        _ => {
            return Err(Error::NoMedia(format!(
                "TV5Unis product {fallback_id} has no playable video element"
            )))
        }
    }

    let media_id = text_at(video, &["mediaId"])
        .ok_or_else(|| Error::NoMedia(format!("TV5Unis product {fallback_id} has no media id")))?;
    let hls = text_at(video, &["encodings", "hls", "url"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!("TV5Unis product {fallback_id} has no HLS encoding"))
        })?;

    let mut info = Info::new("tv5unis", webpage_url);
    info.id = media_id;
    info.title = text_at(product, &["title"]).unwrap_or_else(|| fallback_id.to_string());
    info.description = text_at(product, &["summary"]).filter(|text| !text.is_empty());
    info.duration = f64_at(product, &["duration"]);
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", hls, "m3u8_native", "mp4")];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRODUCT: &str = r#"{
      "title": "Boîte à savon",
      "summary": "Dans le petit village de Broche-à-foin, une bande de jeunes se regroupent.",
      "duration": 1200,
      "seasonNumber": 11,
      "episodeNumber": 1,
      "collection": {"title": "Watatatow"},
      "rating": {"name": "8+"},
      "videoElement": {
        "__typename": "Video",
        "mediaId": "4de6d0c6467b4511a0c04b92037a9f15",
        "encodings": {"hls": {"url": "https://content.uplynk.com/4de6d0c6467b4511a0c04b92037a9f15.m3u8?cid=4de6d0c6"}}
      }
    }"#;

    #[test]
    fn video_url_matching() {
        for url in [
            "https://www.tv5unis.ca/videos/bande-annonces/144041",
            "https://tv5unis.ca/videos/documentaires/42?x=1",
        ] {
            assert!(Tv5UnisVideoExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.tv5unis.ca/videos/boite-a-savon",
            "https://www.tv5unis.ca/videos/boite-a-savon/saisons/11/episodes/1",
            "https://www.tv5unis.ca/videos/bande-annonces/not-a-number",
            "https://example.com/videos/bande-annonces/144041",
        ] {
            assert!(!Tv5UnisVideoExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn slug_url_matching() {
        for url in [
            "https://www.tv5unis.ca/videos/boite-a-savon",
            "https://www.tv5unis.ca/videos/watatatow/saisons/11/episodes/1",
            "https://tv5unis.ca/videos/boite-a-savon/",
        ] {
            assert!(Tv5UnisExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.tv5unis.ca/videos/bande-annonces/144041",
            "https://www.tv5unis.ca/videos/",
            "https://example.com/videos/boite-a-savon",
        ] {
            assert!(!Tv5UnisExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_video_product() {
        let product: Value = serde_json::from_str(PRODUCT).unwrap();
        let info = parse_product(
            &product,
            "boite-a-savon",
            "https://www.tv5unis.ca/videos/boite-a-savon",
        )
        .expect("info");
        assert_eq!(info.id, "4de6d0c6467b4511a0c04b92037a9f15");
        assert_eq!(info.title, "Boîte à savon");
        assert_eq!(info.duration, Some(1200.0));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert!(info.formats[0]
            .url
            .starts_with("https://content.uplynk.com/"));
    }

    #[test]
    fn restricted_video_is_reported() {
        let product: Value = serde_json::from_str(
            r#"{"title": "x", "videoElement": {"__typename": "RestrictedVideo", "code": 1001, "reason": "Geo"}}"#,
        )
        .unwrap();
        let err = parse_product(&product, "x", "https://www.tv5unis.ca/videos/x").unwrap_err();
        let message = err.to_string();
        assert!(message.contains("restricted"));
        assert!(message.contains("1001"));
    }

    #[test]
    fn absent_video_is_reported() {
        let product: Value =
            serde_json::from_str(r#"{"title": "x", "videoElement": null}"#).unwrap();
        let err = parse_product(&product, "x", "https://www.tv5unis.ca/videos/x").unwrap_err();
        assert!(err.to_string().contains("no longer available"));
    }
}
