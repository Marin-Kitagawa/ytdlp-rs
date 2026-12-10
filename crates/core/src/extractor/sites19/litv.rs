//! LiTV (litv.tv) VOD episodes and live streams.
//!
//! Ported from `yt_dlp/extractor/litv.py` (`LiTVIE._real_extract`). The watch
//! page carries a Next.js `__NEXT_DATA__` payload with the programme metadata
//! and its asset ids; `POST /api/get-urls` then returns the signed HLS URL for
//! one asset.
//!
//! Two deliberate differences from upstream:
//!
//! - the anonymous `get-urls-no-auth` endpoint no longer exists (`404`), so the
//!   single `get-urls` endpoint is always used with a generated `puid`;
//! - a series container page (no assets of its own) is flattened to its first
//!   episode, which is what upstream produces with `noplaylist` set. The
//!   engine's `Info` has no playlist shape.
//!
//! LiTV is geo-locked to Taiwan; outside TW the API answers
//! `OutsideRegionError`, which is reported as an extractor error.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

use crate::extractor::sites::{absolute, at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_text, manifest_format, post_json};

static NEXT_DATA_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<script[^>]*\bid=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#)
        .expect("LiTV next data regex")
});

const API_URL: &str = "https://www.litv.tv/api/get-urls";
const STATIC_BASE: &str = "https://p-cdnstatic.svc.litv.tv/";
const URL_TEMPLATE: &str = "https://www.litv.tv/{content_type}/watch/{id}";

pub struct LitvExtractor;

impl Extractor for LitvExtractor {
    fn key(&self) -> &'static str {
        "litv"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (content_type, video_id) =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a LiTV URL: {url}")))?;

        let page = get_text(ctx, url, &[], "LiTV watch page")?;
        let props = page_props(&page).ok_or_else(|| {
            Error::NoMedia(format!(
                "LiTV page {video_id} has no `__NEXT_DATA__` payload"
            ))
        })?;
        let mut program = program_information(&props);

        // A series container lists episodes but no assets of its own.
        let mut effective_id = video_id.clone();
        if asset_id(&program).is_none() {
            if let Some((episode_id, episode_url)) = first_episode(&props, &content_type) {
                let episode_page = get_text(ctx, &episode_url, &[], "LiTV episode page")?;
                let episode_props = page_props(&episode_page).ok_or_else(|| {
                    Error::NoMedia(format!(
                        "LiTV episode page {episode_id} has no `__NEXT_DATA__` payload"
                    ))
                })?;
                program = program_information(&episode_props);
                effective_id = episode_id;
            }
        }
        let (asset, media_type) = match asset_id(&program) {
            Some(asset) => (asset, "vod".to_string()),
            None => {
                let content_id = text_at(&program, &["content_id"]).ok_or_else(|| {
                    Error::NoMedia(format!("LiTV page {effective_id} has no playable asset"))
                })?;
                let media_type = text_at(&program, &["content_type"]).unwrap_or_default();
                (content_id, media_type)
            }
        };

        let body = json!({
            "AssetId": asset,
            "MediaType": media_type,
            "puid": pseudo_uuid(),
        })
        .to_string();
        let response = post_json(ctx, API_URL, &body, "LiTV stream API")?;
        parse_urls(&response, &effective_id, &program, url)
    }
}

/// `(content type, video id)` from `/watch/` pages and the legacy
/// `/vod/{type}/content.do?content_id=` shape.
pub fn video_id(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "litv.tv") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() >= 3 && segments[1] == "watch" {
        let id = &segments[2];
        if !id.is_empty() {
            return Some((segments[0].clone(), id.clone()));
        }
    }
    if segments.len() >= 3
        && segments[0] == "vod"
        && segments.last().map(String::as_str) == Some("content.do")
    {
        let id = parsed
            .query_pairs()
            .find(|(name, _)| name == "content_id")
            .map(|(_, value)| value.into_owned())?;
        if !id.is_empty() {
            return Some((segments[1].clone(), id));
        }
    }
    None
}

/// `props.pageProps` of a Next.js page.
pub fn page_props(html: &str) -> Option<Value> {
    let raw = NEXT_DATA_RE.captures(html)?.get(1)?.as_str();
    let data: Value = serde_json::from_str(raw).ok()?;
    data.get("props")?.get("pageProps").cloned()
}

fn program_information(props: &Value) -> Value {
    props
        .get("programInformation")
        .cloned()
        .unwrap_or(Value::Null)
}

/// First asset id (`vod_{id}_{bitrate}`), if the page is a single VOD.
fn asset_id(program: &Value) -> Option<String> {
    at(program, &["assets"])
        .and_then(Value::as_array)
        .and_then(|assets| assets.first())
        .and_then(|asset| text_at(asset, &["asset_id"]))
        .filter(|id| !id.is_empty())
}

/// `(episode id, page url)` of the first episode in the series tree.
fn first_episode(props: &Value, content_type: &str) -> Option<(String, String)> {
    let seasons = at(props, &["seriesTree", "seasons"])?.as_array()?;
    let episode_id = seasons
        .iter()
        .filter_map(|season| season.get("episodes").and_then(Value::as_array))
        .flatten()
        .find_map(|episode| text_at(episode, &["content_id"]).filter(|id| !id.is_empty()))?;
    let content_type = {
        let from_program = text_at(&program_information(props), &["content_type"])
            .filter(|value| !value.is_empty());
        from_program.unwrap_or_else(|| content_type.to_string())
    };
    let url = URL_TEMPLATE
        .replace("{content_type}", &content_type)
        .replace("{id}", &episode_id);
    Some((episode_id, url))
}

/// Map the `get-urls` response onto `Info`.
pub fn parse_urls(
    response: &Value,
    video_id: &str,
    program: &Value,
    webpage_url: &str,
) -> Result<Info, Error> {
    if let Some(message) = at(response, &["error", "message"]).and_then(Value::as_str) {
        if message.contains("OutsideRegionError") {
            return Err(Error::Extractor(
                "LiTV: this video is available in Taiwan only (OutsideRegionError)".to_string(),
            ));
        }
        return Err(Error::Extractor(format!("LiTV said: {message}")));
    }

    let asset_url = at(response, &["result", "AssetURLs"])
        .and_then(Value::as_array)
        .and_then(|urls| urls.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "LiTV returned no playable asset URL for {video_id}"
            ))
        })?;

    let title = [
        text_at(program, &["title"]),
        text_at(program, &["secondary_mark"]),
    ]
    .into_iter()
    .flatten()
    .map(|part| part.trim().to_string())
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join("");

    let mut info = Info::new("litv", webpage_url);
    info.id = video_id.to_string();
    info.title = if title.is_empty() {
        video_id.to_string()
    } else {
        title
    };
    info.description = text_at(program, &["description"]).filter(|text| !text.is_empty());
    info.thumbnail =
        text_at(program, &["picture"]).and_then(|picture| absolute(STATIC_BASE, &picture));
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", asset_url, "m3u8_native", "mp4")];
    Ok(info)
}

/// A random-looking version-4 UUID for the anonymous `puid` field; no crate is
/// pulled in for this.
fn pseudo_uuid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let seed = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed);

    let mut state = seed | 1;
    let mut hex = String::with_capacity(32);
    for _ in 0..32 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        hex.push(char::from_digit((state >> 60) as u32 & 0xf, 16).unwrap_or('0'));
    }
    format!(
        "{}-{}-4{}-a{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[13..16],
        &hex[17..20],
        &hex[20..32]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROPS: &str = r#"{
      "programInformation": {
        "content_id": "VOD00418355T001",
        "content_type": "drama",
        "series_id": "86656",
        "title": "花千骨",
        "secondary_mark": "第1集",
        "episode": "1",
        "description": "十六年前，平靜的村莊內，一名女嬰隨異相出生。",
        "picture": "pics/86656-000000-757102.jpg",
        "film_length": "0",
        "assets": [
          {"asset_id": "vod86656-000000P001_1500K", "bitrate": "1500K", "quality": "HD"}
        ]
      },
      "seriesTree": {"seasons": [{"episodes": [{"content_id": "VOD00418355T001"}]}]}
    }"#;

    const SERIES_PROPS: &str = r#"{
      "programInformation": {
        "content_id": "VOD00418355",
        "content_type": "drama",
        "title": "花千骨",
        "assets": []
      },
      "seriesTree": {"seasons": [
        {"episodes": [{"content_id": "VOD00418355T001"}, {"content_id": "VOD00418355T002"}]}
      ]}
    }"#;

    const RESPONSE: &str = r#"{
      "result": {
        "AssetURLs": ["https://p-cdnstatic.svc.litv.tv/vod/86656/master.m3u8"],
        "PlayAds": []
      },
      "id": 0
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.litv.tv/drama/watch/VOD00041610",
            "https://litv.tv/movie/watch/VOD00044841?x=1",
            "https://www.litv.tv/vod/drama/content.do?content_id=VOD00418355T001",
            "https://www.litv.tv/vod/movie/content.do?digital_id=168&content_id=VOD00414867",
        ] {
            assert!(LitvExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.litv.tv/drama",
            "https://www.litv.tv/drama/watch/",
            "https://www.litv.tv/vod/drama/content.do",
            "https://example.com/drama/watch/VOD00041610",
        ] {
            assert!(!LitvExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn reads_next_data_props() {
        let html = format!(
            r#"<html><body><script id="__NEXT_DATA__" type="application/json">{{"props":{{"pageProps":{PROPS}}}}}</script></body></html>"#
        );
        let props = page_props(&html).expect("props");
        assert_eq!(
            text_at(&program_information(&props), &["content_id"]).as_deref(),
            Some("VOD00418355T001")
        );
    }

    #[test]
    fn parses_http_error() {
        let response: Value = serde_json::from_str(
            r#"{"jsonrpc":"2.0","error":{"code":42000087,"message":"OutsideRegionError: "},"id":0}"#,
        )
        .unwrap();
        let program: Value = serde_json::from_str(PROPS).unwrap();
        let err = parse_urls(
            &response,
            "VOD00041610",
            &program,
            "https://www.litv.tv/drama/watch/VOD00041610",
        )
        .unwrap_err();
        assert!(err.to_string().contains("Taiwan only"));
    }

    #[test]
    fn parses_asset_url_and_metadata() {
        let response: Value = serde_json::from_str(RESPONSE).unwrap();
        let program: Value = serde_json::from_str::<Value>(PROPS)
            .unwrap()
            .get("programInformation")
            .cloned()
            .unwrap();
        let info = parse_urls(
            &response,
            "VOD00418355T001",
            &program,
            "https://www.litv.tv/drama/watch/VOD00418355T001",
        )
        .expect("info");
        assert_eq!(info.id, "VOD00418355T001");
        assert_eq!(info.title, "花千骨第1集");
        assert_eq!(
            info.description.as_deref(),
            Some("十六年前，平靜的村莊內，一名女嬰隨異相出生。")
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://p-cdnstatic.svc.litv.tv/pics/86656-000000-757102.jpg")
        );
        assert_eq!(info.duration, None);
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(
            info.formats[0].url,
            "https://p-cdnstatic.svc.litv.tv/vod/86656/master.m3u8"
        );
    }

    #[test]
    fn series_page_flattens_to_first_episode() {
        let props: Value = serde_json::from_str(SERIES_PROPS).unwrap();
        let (episode_id, url) = first_episode(&props, "drama").expect("episode");
        assert_eq!(episode_id, "VOD00418355T001");
        assert_eq!(url, "https://www.litv.tv/drama/watch/VOD00418355T001");
    }

    #[test]
    fn pseudo_uuid_shape() {
        let uuid = pseudo_uuid();
        assert_eq!(uuid.len(), 36);
        assert_eq!(&uuid[8..9], "-");
        assert_eq!(&uuid[14..15], "4");
    }
}
