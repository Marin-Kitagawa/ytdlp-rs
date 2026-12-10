//! TV2 Play Hungary (tv2play.hu).
//!
//! Ported from `yt_dlp/extractor/tv2hu.py` (`TV2HuIE._real_extract`). The page
//! slug is looked up in the public search API, which returns the numeric video
//! id and a `playerId`; `api/streaming-url` then redirects to a tokenised JSON
//! document whose `bitrates.hls` field is the HLS master playlist.
//!
//! Series pages (`/szalag/...`) are playlists and are deliberately out of
//! scope, matching the engine's single-video model.

use serde_json::Value;

use crate::extractor::sites::{absolute, fetch_json, host_is, path_segments, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{encode_path, manifest_format, normalize_media_url};

pub struct Tv2HuExtractor;

impl Extractor for Tv2HuExtractor {
    fn key(&self) -> &'static str {
        "tv2play.hu"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_slug(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let slug = episode_slug(url)
            .ok_or_else(|| Error::NoMedia(format!("not a TV2Play video URL: {url}")))?;

        let search_url = format!("https://tv2play.hu/api/search/{}", encode_path(&slug));
        let search = fetch_json(ctx, &search_url, "TV2Play search API")?;
        let episode = parse_episode(&search)?;

        let stream_api = format!(
            "https://tv2play.hu/api/streaming-url?playerId={}",
            encode_path(&episode.player_id)
        );
        let stream_doc = fetch_json(ctx, &stream_api, "TV2Play streaming-url API")?;
        let stream_url = parse_stream_url(&stream_doc).ok_or_else(|| {
            Error::NoMedia(format!(
                "TV2Play video {} exposed no streaming-URL document",
                episode.id
            ))
        })?;

        let video_doc = fetch_json(ctx, &stream_url, "TV2Play stream metadata")?;
        let hls_url = parse_hls_url(&video_doc).ok_or_else(|| {
            Error::NoMedia(format!(
                "TV2Play video {} exposed no HLS playlist",
                episode.id
            ))
        })?;

        Ok(episode_info(&episode, &hls_url, url))
    }
}

/// Everything up to the query/fragment after the host, excluding series pages.
fn episode_slug(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "tv2play.hu") {
        return None;
    }
    let segments = path_segments(&parsed);
    let first = segments.first()?;
    if first == "szalag" || ["api", "assets", "_next", "static"].contains(&first.as_str()) {
        return None;
    }
    Some(segments.join("/"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Episode {
    pub id: String,
    pub title: String,
    pub series_title: Option<String>,
    pub duration: Option<f64>,
    pub description: Option<String>,
    pub thumbnail: Option<String>,
    pub channel: Option<String>,
    pub player_id: String,
}

/// Map the `api/search` document onto the fields the engine needs.
pub fn parse_episode(data: &Value) -> Result<Episode, Error> {
    let content_type = text_at(data, &["contentType"]).unwrap_or_default();
    if content_type == "showpage" {
        return Err(Error::NoMedia(
            "TV2Play series pages are playlists; use an episode URL".to_string(),
        ));
    }
    if content_type != "video" {
        return Err(Error::NoMedia(format!(
            "TV2Play: unsupported content type `{content_type}`"
        )));
    }

    let id = text_at(data, &["id"])
        .ok_or_else(|| Error::NoMedia("TV2Play search result has no id".to_string()))?;
    let player_id = text_at(data, &["playerId"])
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "TV2Play video {id} has no playerId (premium only?)"
            ))
        })?;
    let title = text_at(data, &["title"]).unwrap_or_else(|| format!("TV2Play {id}"));
    let description = text_at(data, &["description"])
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());
    let thumbnail =
        text_at(data, &["thumbnailUrl"]).and_then(|raw| absolute("https://tv2play.hu/", &raw));

    Ok(Episode {
        id,
        title,
        series_title: text_at(data, &["seriesTitle"]).filter(|text| !text.trim().is_empty()),
        duration: crate::extractor::sites::f64_at(data, &["length"]),
        description,
        thumbnail,
        channel: text_at(data, &["channelName"]).filter(|text| !text.trim().is_empty()),
        player_id,
    })
}

/// `api/streaming-url` answers `{"url": "https://streamctl.tv2.hu/..."}`.
pub fn parse_stream_url(data: &Value) -> Option<String> {
    text_at(data, &["url"]).filter(|url| url.starts_with("http"))
}

/// `bitrates.hls` is frequently protocol-relative.
pub fn parse_hls_url(data: &Value) -> Option<String> {
    text_at(data, &["bitrates", "hls"])
        .map(|url| normalize_media_url(&url))
        .filter(|url| url.starts_with("http"))
}

pub fn episode_info(episode: &Episode, hls_url: &str, webpage_url: &str) -> Info {
    let mut info = Info::new("tv2play.hu", webpage_url);
    info.id = episode.id.clone();
    info.title = episode.title.clone();
    info.description = episode.description.clone();
    info.uploader = episode.channel.clone();
    info.duration = episode.duration;
    info.thumbnail = episode.thumbnail.clone();
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", hls_url, "m3u8_native", None, None)];
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEARCH: &str = r#"{
      "contentType": "video",
      "id": 249240,
      "title": "Mintaapák - 213. epizód",
      "seriesTitle": "Mintaapák",
      "length": 2164,
      "description": "<p>Nagy nap ez a Mintaapák életében.</p>",
      "channelName": "Super TV2",
      "playerId": "VklERU9fMjQ5MjQw",
      "thumbnailUrl": "https://tv2play.hu/assets/video_249240.jpg",
      "uploadedAt": "2021.08.25.",
      "seriesInfo": {"seasonNr": null, "episodeNr": 213, "partNr": null}
    }"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://tv2play.hu/mintaapak/mintaapak_213_epizod_resz",
            "https://www.tv2play.hu/taxi_2",
            "https://tv2play.hu/mintaapak/mintaapak_213_epizod_resz?utm=x",
        ] {
            assert!(Tv2HuExtractor.suitable(url), "{url}");
        }
        assert!(!Tv2HuExtractor.suitable("https://tv2play.hu/szalag/59?rendezes=nepszeruseg"));
        assert!(!Tv2HuExtractor.suitable("https://tv2play.hu/"));
        assert!(!Tv2HuExtractor.suitable("https://tv2play.hu/api/search/x"));
        assert!(!Tv2HuExtractor.suitable("https://example.com/mintaapak/x"));
    }

    #[test]
    fn parses_search_document() {
        let data: Value = serde_json::from_str(SEARCH).unwrap();
        let episode = parse_episode(&data).expect("episode");
        assert_eq!(episode.id, "249240");
        assert_eq!(episode.player_id, "VklERU9fMjQ5MjQw");
        assert_eq!(episode.title, "Mintaapák - 213. epizód");
        assert_eq!(episode.series_title.as_deref(), Some("Mintaapák"));
        assert_eq!(episode.duration, Some(2164.0));
        assert_eq!(episode.channel.as_deref(), Some("Super TV2"));
        assert_eq!(
            episode.description.as_deref(),
            Some("Nagy nap ez a Mintaapák életében.")
        );

        let info = episode_info(
            &episode,
            "https://pstream8.tv2.hu/vod10/x/manifest.m3u8",
            "https://tv2play.hu/mintaapak/mintaapak_213_epizod_resz",
        );
        assert_eq!(info.id, "249240");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.ext.as_deref(), Some("mp4"));
    }

    #[test]
    fn parses_stream_documents() {
        let stream: Value = serde_json::from_str(
            r#"{"url":"https://streamctl.tv2.hu/vod/20210825/id_527171?type=json","geoBlocked":false}"#,
        )
        .unwrap();
        assert_eq!(
            parse_stream_url(&stream).as_deref(),
            Some("https://streamctl.tv2.hu/vod/20210825/id_527171?type=json")
        );

        let video: Value = serde_json::from_str(
            r#"{"bitrates":{"hls":"//pstream8.tv2.hu/vod10/x/manifest.m3u8"}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_hls_url(&video).as_deref(),
            Some("https://pstream8.tv2.hu/vod10/x/manifest.m3u8")
        );
        assert_eq!(parse_hls_url(&serde_json::json!({})), None);
    }

    #[test]
    fn series_pages_are_rejected() {
        let data: Value = serde_json::from_str(r#"{"contentType":"showpage","id":1}"#).unwrap();
        let err = parse_episode(&data).unwrap_err();
        assert!(err.to_string().contains("playlists"));
    }
}
