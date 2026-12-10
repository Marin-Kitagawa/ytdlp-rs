//! Glomex video pages and iframe embeds.
//!
//! Ported from `yt_dlp/extractor/glomex.py` (`GlomexIE` and
//! `GlomexEmbedIE`). Both front ends call the same public integration API:
//!
//! `GET https://integration-cloudfront-eu-west-1.mes.glomex.cloud/`
//! with `integration_id`, `playlist_id` and `current_url`.
//!
//! The response carries a `videos` array whose `source` object maps format ids
//! to HLS manifests or progressive files. Multi-video playlists are upstream
//! playlist results; this engine's model holds one video, so they are rejected
//! with a clear message instead of silently returning the first entry.

use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::sites::{at, f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, manifest_format};

const API_URL: &str = "https://integration-cloudfront-eu-west-1.mes.glomex.cloud/";
const DEFAULT_ORIGIN: &str = "https://player.glomex.com/";
const VIDEO_INTEGRATION_ID: &str = "19syy24xjn1oqlpc";

pub struct GlomexExtractor;

impl Extractor for GlomexExtractor {
    fn key(&self) -> &'static str {
        "glomex"
    }

    fn suitable(&self, url: &str) -> bool {
        video_page_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let video_id =
            video_page_id(url).ok_or_else(|| Error::NoMedia(format!("not a Glomex URL: {url}")))?;
        let data = fetch_api(ctx, &video_id, VIDEO_INTEGRATION_ID, url)?;
        parse_api(&data, &video_id, url)
    }
}

pub struct GlomexEmbedExtractor;

impl Extractor for GlomexEmbedExtractor {
    fn key(&self) -> &'static str {
        "glomex:embed"
    }

    fn suitable(&self, url: &str) -> bool {
        embed_params(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (playlist_id, integration_id) = embed_params(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Glomex embed URL: {url}")))?;
        let data = fetch_api(ctx, &playlist_id, &integration_id, DEFAULT_ORIGIN)?;
        parse_api(&data, &playlist_id, url)
    }
}

/// Id from `video.glomex.com/{section}/{id}` where the id starts `v-` and ends
/// at the next hyphen (upstream `v-[^-]+`).
pub fn video_page_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "video.glomex.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    let segment = segments.get(1)?;
    let rest = segment.strip_prefix("v-")?;
    let tail = rest.split('-').next()?;
    if tail.is_empty() {
        return None;
    }
    Some(format!("v-{tail}"))
}

/// `(playlist_id, integration_id)` from the iframe player URL.
pub fn embed_params(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "player.glomex.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments
        .last()
        .map(String::as_str)
        .filter(|name| *name == "iframe-player.html")
        .is_none()
    {
        return None;
    }
    let playlist_id = super::query_param(input, "playlistId")?;
    let integration_id = super::query_param(input, "integrationId")?;
    Some((playlist_id, integration_id))
}

fn fetch_api(
    ctx: &Ctx,
    playlist_id: &str,
    integration_id: &str,
    current_url: &str,
) -> Result<Value, Error> {
    let mut api = url::Url::parse(API_URL)
        .map_err(|err| Error::NoMedia(format!("bad Glomex API URL: {err}")))?;
    api.query_pairs_mut()
        .append_pair("integration_id", integration_id)
        .append_pair("playlist_id", playlist_id)
        .append_pair("current_url", current_url);
    get_json(ctx, api.as_str(), &[], "Glomex integration API")
}

/// Map an API response onto `Info`. Exactly one video is expected.
pub fn parse_api(data: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let videos = data
        .get("videos")
        .and_then(Value::as_array)
        .ok_or_else(|| Error::NoMedia("Glomex API response has no `videos` array".to_string()))?;
    if videos.is_empty() {
        return Err(Error::NoMedia(format!(
            "Glomex returned no videos for {fallback_id}"
        )));
    }
    if videos.len() > 1 {
        return Err(Error::Extractor(format!(
            "Glomex playlist {fallback_id} has {} videos; this engine extracts one video at a time",
            videos.len()
        )));
    }
    parse_video(&videos[0], fallback_id, webpage_url)
}

/// Map one `videos[]` entry onto `Info`.
pub fn parse_video(video: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    if text_at(video, &["error_code"]).as_deref() == Some("contentGeoblocked") {
        let countries = video
            .get("geo_locations")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .unwrap_or_default();
        return Err(Error::Extractor(format!(
            "Glomex video is geo-restricted{}",
            if countries.is_empty() {
                String::new()
            } else {
                format!(" (allowed: {countries})")
            }
        )));
    }

    let id = text_at(video, &["clip_id"])
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| fallback_id.to_string());
    let language = text_at(video, &["language"]).filter(|value| !value.is_empty());

    let mut formats = Vec::new();
    if let Some(sources) = video.get("source").and_then(Value::as_object) {
        for (format_id, value) in sources {
            let Some(url) = value.as_str().filter(|url| url.starts_with("http")) else {
                continue;
            };
            let path = url.split(['?', '#']).next().unwrap_or(url);
            if matches!(
                guess_ext(url).as_str(),
                "jpg" | "jpeg" | "png" | "webp" | "gif"
            ) {
                continue;
            }
            let mut format = if path.ends_with(".m3u8") {
                manifest_format(format_id.clone(), url, "m3u8_native", "mp4")
            } else {
                Format {
                    format_id: format_id.clone(),
                    url: url.to_string(),
                    ext: guess_ext(url),
                    ..Default::default()
                }
            };
            format.language = language.clone();
            formats.push(format);
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Glomex video {id} has no playable sources"
        )));
    }

    let mut thumbnail = None;
    for image in at(video, &["images"])
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .chain(std::iter::once(video.get("image").unwrap_or(&Value::Null)))
    {
        if let Some(url) = text_at(image, &["url"]).filter(|url| !url.is_empty()) {
            thumbnail = Some(format!(
                "{}/profile:player-960x540",
                url.trim_end_matches('/')
            ));
            break;
        }
    }

    let mut info = Info::new("glomex", webpage_url);
    info.id = id;
    info.title = text_at(video, &["title"]).unwrap_or_else(|| fallback_id.to_string());
    info.description = text_at(video, &["description"]).filter(|text| !text.is_empty());
    info.duration = f64_at(video, &["clip_duration"]);
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const API: &str = r#"{
      "status": "ok",
      "playlist_id": "v-cb24uwg77hgh",
      "videos": [{
        "clip_id": "v-cb24uwg77hgh",
        "source": {
          "hls": "https://video-cdn-jwt-new.mes.glomex.cloud/v2/498347/v-cb24uwg77hgh/token/stream.m3u8",
          "progressive": "https://video-cdn-jwt-new.mes.glomex.cloud/v2/498347/v-cb24uwg77hgh/token/stream.mp4",
          "first_frame": "https://video-cdn-jwt-new.mes.glomex.cloud/v2/498347/v-cb24uwg77hgh/token/frame.jpg"
        },
        "type": "vod",
        "language": "de",
        "created_at": 1619895017,
        "clip_duration": 29600,
        "geo_locations": ["all"],
        "title": "Nach 2:0-Sieg: Guardiola mit ManCity vor nächstem Titel",
        "description": "Ein Bericht",
        "images": [{"id": "i-1", "url": "https://i4thumbs.glomex.com/dC1iYXYvMjAyMS8wNS8wMS8xOC81MF8yMF82"}],
        "image": {"id": "i-2", "url": "https://i4thumbs.glomex.com/dC1iYXYvMjAyMS8wNS8wMS8xOC81MF8yMF82"}
      }]
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://video.glomex.com/sport/v-cb24uwg77hgh-nach-2-0-sieg-guardiola-mit-mancity-vor-naechstem-titel",
            "https://video.glomex.com/politik/v-ch2nkhcirwc9-sf",
        ] {
            assert!(GlomexExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://video.glomex.com/sport/",
            "https://video.glomex.com/sport/other-cb24uwg77hgh",
            "https://example.com/sport/v-cb24uwg77hgh-x",
        ] {
            assert!(!GlomexExtractor.suitable(url), "{url}");
        }

        for url in [
            "https://player.glomex.com/integration/1/iframe-player.html?integrationId=4059a013k56vb2yd&playlistId=v-cfa6lye0dkdd-sf",
            "https://player.glomex.com/integration/1/iframe-player.html?origin=fullpage&integrationId=19syy24xjn1oqlpc&playlistId=rl-vcb49w1fb592p&playlistIndex=0",
        ] {
            assert!(GlomexEmbedExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://player.glomex.com/integration/1/iframe-player.html",
            "https://player.glomex.com/integration/1/iframe-player.html?playlistId=v-x",
            "https://player.glomex.com/other?playlistId=v-x&integrationId=i",
        ] {
            assert!(!GlomexEmbedExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_api_response() {
        let data: Value = serde_json::from_str(API).unwrap();
        let info = parse_api(
            &data,
            "v-cb24uwg77hgh",
            "https://video.glomex.com/sport/v-cb24uwg77hgh-x",
        )
        .expect("info");
        assert_eq!(info.id, "v-cb24uwg77hgh");
        assert_eq!(
            info.title,
            "Nach 2:0-Sieg: Guardiola mit ManCity vor nächstem Titel"
        );
        assert_eq!(info.description.as_deref(), Some("Ein Bericht"));
        assert_eq!(info.duration, Some(29600.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://i4thumbs.glomex.com/dC1iYXYvMjAyMS8wNS8wMS8xOC81MF8yMF82/profile:player-960x540")
        );
        assert_eq!(info.formats.len(), 2);
        assert!(info
            .formats
            .iter()
            .all(|format| format.ext != "jpg" && format.ext != "jpeg"));
        let hls = info
            .formats
            .iter()
            .find(|format| format.format_id == "hls")
            .expect("hls");
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        assert_eq!(hls.language.as_deref(), Some("de"));
        let progressive = info
            .formats
            .iter()
            .find(|format| format.format_id == "progressive")
            .expect("progressive");
        assert_eq!(progressive.ext, "mp4");
        assert_eq!(progressive.protocol, "https");
    }

    #[test]
    fn playlists_and_empty_payloads_are_reported() {
        let playlist: Value =
            serde_json::from_str(r#"{"videos":[{"clip_id":"v-1"},{"clip_id":"v-2"}]}"#).unwrap();
        let err = parse_api(&playlist, "pl-1", "https://player.glomex.com/x").unwrap_err();
        assert!(err.to_string().contains("playlist"));

        let empty: Value = serde_json::from_str(r#"{"videos":[]}"#).unwrap();
        let err = parse_api(&empty, "v-1", "https://player.glomex.com/x").unwrap_err();
        assert!(err.to_string().contains("no videos"));
    }

    #[test]
    fn geoblocked_video_is_reported() {
        let video: Value = serde_json::from_str(
            r#"{"error_code":"contentGeoblocked","geo_locations":["de","at"]}"#,
        )
        .unwrap();
        let err = parse_video(&video, "v-1", "https://player.glomex.com/x").unwrap_err();
        assert!(err.to_string().contains("geo-restricted"));
        assert!(err.to_string().contains("de, at"));
    }
}
