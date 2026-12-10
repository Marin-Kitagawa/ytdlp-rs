//! First Channel (1tv.ru) live stream.
//!
//! Ported from `yt_dlp/extractor/firsttv.py` (`FirstTVLiveIE._real_extract`).
//! `stream.1tv.ru/api/playlist/1tvch-v1_as_array.json` lists the current DASH
//! and HLS endpoints for the channel; the DASH manifest is used, as upstream
//! does.
//!
//! `FirstTVIE` (on-demand clips) is not ported: the watch pages are now a
//! client-side React app with no `data-playlist-url` attribute and no media
//! markup, so the upstream scrape has nothing left to find.

use serde_json::Value;

use crate::extractor::sites::{at, host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_json, get_text, manifest_format, page_title};

const PLAYLIST_URL: &str = "https://stream.1tv.ru/api/playlist/1tvch-v1_as_array.json";

pub struct FirstTvLiveExtractor;

impl Extractor for FirstTvLiveExtractor {
    fn key(&self) -> &'static str {
        "1tv:live"
    }

    fn suitable(&self, url: &str) -> bool {
        is_live(url)
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        if !is_live(url) {
            return Err(Error::NoMedia(format!("not a 1tv.ru live URL: {url}")));
        }
        let streams = get_json(
            ctx,
            PLAYLIST_URL,
            &[("Accept", "application/json")],
            "1tv.ru live playlist",
        )?;
        // The page only supplies the human title; the stream lives in the JSON.
        let page = get_text(ctx, url, &[], "1tv.ru live page").unwrap_or_else(|err| {
            ctx.log(format!("1tv.ru live title unavailable: {err}"));
            String::new()
        });
        let title = page_title(&page).unwrap_or_else(|| "ПЕРВЫЙ КАНАЛ ПРЯМОЙ ЭФИР".to_string());
        parse_streams(&streams, &title, url)
    }
}

/// `1tv.ru/live` (and its query variants).
pub fn is_live(input: &str) -> bool {
    let Ok(parsed) = url::Url::parse(input.trim()) else {
        return false;
    };
    if !host_is(&parsed, "1tv.ru") {
        return false;
    }
    path_segments(&parsed)
        .first()
        .map(String::as_str)
        .map(|segment| segment == "live")
        .unwrap_or(false)
}

/// Map the playlist JSON onto `Info`.
pub fn parse_streams(streams: &Value, title: &str, webpage_url: &str) -> Result<Info, Error> {
    let mpd = at(streams, &["mpd"])
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries.iter().find_map(|entry| {
                entry
                    .as_str()
                    .map(str::trim)
                    .filter(|url| url.starts_with("https://") || url.starts_with("http://"))
            })
        })
        .ok_or_else(|| Error::NoMedia("1tv.ru live playlist has no DASH manifest".to_string()))?;

    let mut info = Info::new("1tv:live", webpage_url);
    info.id = "live".into();
    info.title = title.to_string();
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("dash", mpd, "http_dash_segments", "mp4")];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYLIST: &str = r#"{
      "country": "RU",
      "hls": ["https://mobdrm.1tv.ru/hls-live2/streams/1tv-dvr/1tv-4h.m3u8?e=1"],
      "mpd": [
        "https://cdn8.1internet.tv/dash-live2/streams/1tv-dvr/1tvdash.mpd?e=1796898780",
        "https://cdn8.1internet.tv/dash-live3/streams/1tv-dvr/1tvdash.mpd?e=1796898780"
      ],
      "hds": "https://cdn8.1internet.tv/hds-live/1tv.f4m"
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.1tv.ru/live",
            "http://1tv.ru/live?ysclid=1",
            "https://1tv.ru/live#player",
        ] {
            assert!(FirstTvLiveExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.1tv.ru/shows/naedine-so-vsemi/vypuski/gost-lyudmila-senchina",
            "https://www.1tv.ru/",
            "https://www.sport1tv.ru/live",
            "https://example.com/live",
        ] {
            assert!(!FirstTvLiveExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_dash_manifest() {
        let streams: Value = serde_json::from_str(PLAYLIST).unwrap();
        let info = parse_streams(
            &streams,
            "ПЕРВЫЙ КАНАЛ ПРЯМОЙ ЭФИР СМОТРЕТЬ ОНЛАЙН",
            "https://www.1tv.ru/live",
        )
        .expect("info");
        assert_eq!(info.id, "live");
        assert_eq!(info.title, "ПЕРВЫЙ КАНАЛ ПРЯМОЙ ЭФИР СМОТРЕТЬ ОНЛАЙН");
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.format_id, "dash");
        assert_eq!(format.protocol, "http_dash_segments");
        assert_eq!(format.ext, "mp4");
        assert_eq!(
            format.url,
            "https://cdn8.1internet.tv/dash-live2/streams/1tv-dvr/1tvdash.mpd?e=1796898780"
        );
    }

    #[test]
    fn missing_mpd_is_an_error() {
        let streams: Value = serde_json::from_str(r#"{"hls": ["https://x/y.m3u8"]}"#).unwrap();
        let err = parse_streams(&streams, "t", "https://www.1tv.ru/live").unwrap_err();
        assert!(err.to_string().contains("no DASH manifest"));
    }
}
