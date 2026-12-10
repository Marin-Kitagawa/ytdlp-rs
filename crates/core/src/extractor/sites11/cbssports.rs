//! CBS Sports video embeds and watch pages.
//!
//! Ported from `yt_dlp/extractor/cbssports.py`:
//!
//! - `CBSSportsEmbedIE._real_extract`: the `player/embed` URL carries either a
//!   video UUID (`ids=`) or a numeric player id (`pcid=`) inside its `args`
//!   query parameter. Both are looked up on
//!   `https://www.cbssports.com/api/content/video/`, and the first
//!   `metaData.files[].url` is the HLS manifest.
//! - `CBSSportsIE`: upstream scrapes an iframe out of `/{section}/video/{slug}`.
//!   Those pages now redirect to `/watch/{category}/video/{slug}` and embed a
//!   `VideoObject` directly: the Next.js `__NEXT_DATA__` payload
//!   (`props.pageProps.videoItem`) or, as a fallback, the JSON-LD
//!   `<script type="application/ld+json">` block. Both are handled here.
//!
//! The TwentyFourSevenSportsIE page variant is not ported: `247sports.com`
//! answers 403 to non-browser clients. Its embed host is still served by the
//! embed extractor above.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, parse_duration, path_segments, text_at};
use crate::extractor::sites3::percent_decode;
use crate::extractor::{Ctx, Extractor};
use crate::model::{stable_id, Info};
use crate::Error;

use super::{get_json, get_text, manifest_format};

static IDS_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\bids=([0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12})").expect("CBS ids regex")
});
static PCID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\bpcid=(\d+)").expect("CBS pcid regex"));
static NEXT_DATA_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<script[^>]*\bid=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#)
        .expect("CBS next data regex")
});
static JSON_LD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<script[^>]*type=["']application/ld\+json["'][^>]*>(.*?)</script>"#)
        .expect("JSON-LD regex")
});

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbedRef {
    Id(String),
    Pcid(String),
}

pub struct CbsSportsEmbedExtractor;

impl Extractor for CbsSportsEmbedExtractor {
    fn key(&self) -> &'static str {
        "cbssports:embed"
    }

    fn suitable(&self, url: &str) -> bool {
        embed_query(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let reference = embed_query(url)
            .ok_or_else(|| Error::NoMedia(format!("not a CBS Sports player embed URL: {url}")))?;
        let (api_url, fallback_id) = match reference {
            EmbedRef::Id(uuid) => (
                format!("https://www.cbssports.com/api/content/video/?id={uuid}"),
                uuid,
            ),
            EmbedRef::Pcid(pcid) => (
                format!("https://www.cbssports.com/api/content/video/?pcid={pcid}"),
                pcid,
            ),
        };
        let data = get_json(
            ctx,
            &api_url,
            &[("Accept", "application/json")],
            "CBS Sports video API",
        )?;
        parse_embed_data(&data, &fallback_id, url)
    }
}

pub struct CbsSportsExtractor;

impl Extractor for CbsSportsExtractor {
    fn key(&self) -> &'static str {
        "cbssports"
    }

    fn suitable(&self, url: &str) -> bool {
        is_page_url(url)
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let page = get_text(ctx, url, &[], "CBS Sports video page")?;
        parse_page(&page, url)
    }
}

fn is_embed_host(parsed: &url::Url) -> bool {
    host_is(parsed, "cbssports.com")
        || parsed
            .host_str()
            .map(|host| host.eq_ignore_ascii_case("embed.247sports.com"))
            .unwrap_or(false)
}

/// Split an embed URL into the id shapes upstream accepts. The `args` query
/// value is percent-encoded once (and often twice), so it is decoded before
/// looking for `ids=` / `pcid=`.
pub fn embed_query(input: &str) -> Option<EmbedRef> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !is_embed_host(&parsed) || !parsed.path().contains("player/embed") {
        return None;
    }
    let mut text = input.to_string();
    for _ in 0..2 {
        text = percent_decode(&text);
    }
    if let Some(captures) = IDS_RE.captures(&text) {
        return Some(EmbedRef::Id(captures[1].to_ascii_lowercase()));
    }
    PCID_RE
        .captures(&text)
        .map(|captures| EmbedRef::Pcid(captures[1].to_string()))
}

/// `cbssports.com/watch/{category}/video/{slug}` and the legacy
/// `cbssports.com/{section}/video/{slug}` shape.
fn is_page_url(input: &str) -> bool {
    let Ok(parsed) = url::Url::parse(input.trim()) else {
        return false;
    };
    if !host_is(&parsed, "cbssports.com") || parsed.path().contains("player/embed") {
        return false;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [watch, category, video, slug]
            if watch.as_str() == "watch"
                && !category.is_empty()
                && video.as_str() == "video"
                && !slug.is_empty() =>
        {
            true
        }
        [section, video, slug]
            if video.as_str() == "video" && section.as_str() != "watch" && !slug.is_empty() =>
        {
            true
        }
        _ => false,
    }
}

/// Map the `api/content/video` array onto `Info`.
pub fn parse_embed_data(data: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let video = data
        .as_array()
        .and_then(|items| items.first())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "CBS Sports returned no video for `{fallback_id}` (it may have been removed)"
            ))
        })?;

    let manifest = at(video, &["metaData", "files"])
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|file| text_at(file, &["url"]))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!("CBS Sports video `{fallback_id}` has no HLS file"))
        })?;

    let id = text_at(video, &["id"]).unwrap_or_else(|| fallback_id.to_string());
    let title = text_at(video, &["title"]).unwrap_or_else(|| id.clone());

    let mut info = Info::new("cbssports:embed", webpage_url);
    info.id = id;
    info.title = title;
    info.description = text_at(video, &["description"]).filter(|text| !text.is_empty());
    info.duration = f64_at(video, &["metaData", "duration"]);
    info.thumbnail = text_at(video, &["image", "path"]).filter(|url| url.starts_with("http"));
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", manifest, "m3u8_native", "mp4")];
    Ok(info)
}

/// Map a watch page onto `Info`, preferring the Next.js payload and falling
/// back to JSON-LD.
pub fn parse_page(html: &str, webpage_url: &str) -> Result<Info, Error> {
    if let Some(video) = NEXT_DATA_RE
        .captures(html)
        .and_then(|captures| serde_json::from_str::<Value>(captures.get(1)?.as_str().trim()).ok())
        .and_then(|json| at(&json, &["props", "pageProps", "videoItem"]).cloned())
    {
        if let Ok(info) = parse_video_item(&video, webpage_url) {
            return Ok(info);
        }
    }
    if let Some(video) = json_ld_video(html) {
        if let Ok(info) = parse_json_ld(&video, webpage_url) {
            return Ok(info);
        }
    }
    Err(Error::NoMedia(format!(
        "CBS Sports page {webpage_url} has no video player payload"
    )))
}

/// Next.js `props.pageProps.videoItem`.
pub fn parse_video_item(video: &Value, webpage_url: &str) -> Result<Info, Error> {
    let manifest = text_at(video, &["url"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia("CBS Sports video item has no manifest URL".to_string()))?;
    let id = text_at(video, &["id"])
        .or_else(|| text_at(video, &["guid"]))
        .or_else(|| text_at(video, &["slug"]))
        .unwrap_or_else(|| stable_id(webpage_url));
    let title = text_at(video, &["displayTitle"])
        .or_else(|| text_at(video, &["title"]))
        .unwrap_or_else(|| id.clone());

    let mut info = Info::new("cbssports", webpage_url);
    info.id = id;
    info.title = title;
    info.description = text_at(video, &["description"]).filter(|text| !text.is_empty());
    info.duration = f64_at(video, &["duration"]);
    info.thumbnail = text_at(video, &["thumbnail"]).filter(|url| url.starts_with("http"));
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", manifest, "m3u8_native", "mp4")];
    Ok(info)
}

/// JSON-LD `VideoObject`.
pub fn parse_json_ld(video: &Value, webpage_url: &str) -> Result<Info, Error> {
    let manifest = text_at(video, &["contentUrl"])
        .or_else(|| text_at(video, &["embedUrl"]))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia("CBS Sports VideoObject has no content URL".to_string()))?;
    let id = text_at(video, &["@id"])
        .filter(|id| id.len() <= 64 && !id.starts_with("http"))
        .unwrap_or_else(|| stable_id(webpage_url));
    let title = text_at(video, &["name"]).unwrap_or_else(|| id.clone());

    let mut info = Info::new("cbssports", webpage_url);
    info.id = id;
    info.title = title;
    info.description = text_at(video, &["description"]).filter(|text| !text.is_empty());
    info.duration = text_at(video, &["duration"]).and_then(|value| parse_duration(&value));
    info.thumbnail = text_at(video, &["thumbnailUrl"])
        .or_else(|| text_at(video, &["image"]))
        .filter(|url| url.starts_with("http"));
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", manifest, "m3u8_native", "mp4")];
    Ok(info)
}

fn json_ld_video(html: &str) -> Option<Value> {
    for captures in JSON_LD_RE.captures_iter(html) {
        let Some(raw) = captures.get(1) else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(raw.as_str().trim()) else {
            continue;
        };
        if let Some(found) = find_video_object(&value) {
            return Some(found);
        }
    }
    None
}

fn find_video_object(value: &Value) -> Option<Value> {
    match value {
        Value::Array(items) => items.iter().find_map(find_video_object),
        Value::Object(map) => {
            if map.get("@type").and_then(Value::as_str) == Some("VideoObject") {
                return Some(value.clone());
            }
            map.get("@graph").and_then(find_video_object)
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EMBED_JSON: &str = r#"[{
      "id": "4f1265cb-c3b5-44a8-bb1d-1914119a0ccc",
      "title": "2021 QB Jake Garcia senior highlights through five games",
      "description": "Loganville (Ga.) Grayson 2021 quarterback Jake Garcia has thrown for 1,022 yards.",
      "image": {"path": "https://sportshub.cbsistatic.com/i/2020/12/04/8d3819f6/4d-an4eypxohd.jpg", "width": 1280, "height": 720, "size": 125890},
      "metaData": {
        "duration": 208,
        "files": [
          {"bitrate": 1928000, "height": 540, "url": "https://cbss-vod.cbssvideo.com/transcoded/2020/12/04/1827818051911/JakeGar_601447_,37,192,132,92,8.mp4,mpx,master.m3u8"}
        ]
      }
    }]"#;

    const NEXT_DATA_PAGE: &str = r#"
      <html><head><script id="__NEXT_DATA__" type="application/json">{
        "props": {"pageProps": {"videoItem": {
          "id": "a3a2a76b-2407-4638-9f58-8c9b9a8f3102",
          "displayTitle": "BUZZER BEATER: Pace Prosser Wins Franciscan Cup For Siena",
          "description": "Check out this Buzzer Beater from Siena.",
          "duration": 31,
          "thumbnail": "https://sportshub.cbsistatic.com/i/2026/12/10/saints.jpg",
          "url": "https://morpheus-cdn.vtg.paramount.tech/gc(US)/playout/07dbe4a9-f712-42ae-8349-ae8dd58a3ac2/multi.m3u8"
        }}}
      }</script></head><body></body></html>"#;

    const JSON_LD_PAGE: &str = r#"
      <html><head><script type="application/ld+json">{
        "@context": "https://schema.org",
        "@type": "VideoObject",
        "contentUrl": "https://morpheus-cdn.vtg.paramount.tech/playout/04afb7f6/multi.m3u8",
        "name": "NCAAM Highlights: Georgia vs No. 6 Duke",
        "description": "Georgia takes on Duke.",
        "duration": "PT0H0M46S",
        "thumbnailUrl": "https://sportshub.cbsistatic.com/i/2026/12/09/boumt.jpg",
        "uploadDate": "2026-12-09T04:00:00.000Z"
      }</script></head><body></body></html>"#;

    #[test]
    fn embed_url_matching() {
        for url in [
            "https://www.cbssports.com/player/embed/?args=player_id%3Db56c03a6-231a-4bbe-9c55-af3c8a8e9636%26ids%3Db56c03a6-231a-4bbe-9c55-af3c8a8e9636%26resizable%3D1",
            "https://embed.247sports.com/player/embed/?args=%3fplayer_id%3d1827823171591%26channel%3dcollege-football-recruiting%26pcid%3d1827823171591%26width%3d640",
            "https://cbssports.com/player/embed/?ids=8fd44c2f-3dc5-4821-9118-2c825a98c0e1",
        ] {
            assert!(CbsSportsEmbedExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.cbssports.com/watch/college-basketball/video/buzzer-beater-pace-prosser-wins-franciscan-cup-for-siena1",
            "https://www.cbssports.com/player/embed/",
            "https://example.com/player/embed/?ids=8fd44c2f-3dc5-4821-9118-2c825a98c0e1",
        ] {
            assert!(!CbsSportsEmbedExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn embed_ids_and_pcid() {
        assert_eq!(
            embed_query("https://www.cbssports.com/player/embed/?args=player_id%3Db56c03a6-231a-4bbe-9c55-af3c8a8e9636%26ids%3Db56c03a6-231a-4bbe-9c55-af3c8a8e9636"),
            Some(EmbedRef::Id("b56c03a6-231a-4bbe-9c55-af3c8a8e9636".into()))
        );
        assert_eq!(
            embed_query("https://embed.247sports.com/player/embed/?args=%3fplayer_id%3d1827823171591%26pcid%3d1827823171591"),
            Some(EmbedRef::Pcid("1827823171591".into()))
        );
    }

    #[test]
    fn parses_embed_api_response() {
        let data: Value = serde_json::from_str(EMBED_JSON).unwrap();
        let info = parse_embed_data(
            &data,
            "1827823171591",
            "https://embed.247sports.com/player/embed/?args=x",
        )
        .expect("info");
        assert_eq!(info.id, "4f1265cb-c3b5-44a8-bb1d-1914119a0ccc");
        assert_eq!(
            info.title,
            "2021 QB Jake Garcia senior highlights through five games"
        );
        assert_eq!(info.duration, Some(208.0));
        assert!(info
            .description
            .as_deref()
            .unwrap()
            .starts_with("Loganville"));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert!(info.formats[0].url.contains("master.m3u8"));
    }

    #[test]
    fn empty_embed_response_is_an_error() {
        let data: Value = serde_json::from_str("[]").unwrap();
        let err = parse_embed_data(&data, "x", "https://www.cbssports.com/player/embed/?ids=x")
            .unwrap_err();
        assert!(err.to_string().contains("no video"));
    }

    #[test]
    fn page_url_matching() {
        for url in [
            "https://www.cbssports.com/watch/college-basketball/video/buzzer-beater-pace-prosser-wins-franciscan-cup-for-siena1",
            "https://www.cbssports.com/college-football/video/cover-3-stanford-spring-gleaning/",
            "https://cbssports.com/nhl/video/highlights-red-wings-at-devils-129?ftag=x",
        ] {
            assert!(CbsSportsExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.cbssports.com/",
            "https://www.cbssports.com/nfl/",
            "https://www.cbssports.com/player/embed/?ids=8fd44c2f-3dc5-4821-9118-2c825a98c0e1",
            "https://example.com/watch/nfl/video/x",
        ] {
            assert!(!CbsSportsExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_next_data_page() {
        let info = parse_page(
            NEXT_DATA_PAGE,
            "https://www.cbssports.com/watch/college-basketball/video/buzzer-beater-pace-prosser-wins-franciscan-cup-for-siena1",
        )
        .expect("info");
        assert_eq!(info.id, "a3a2a76b-2407-4638-9f58-8c9b9a8f3102");
        assert_eq!(
            info.title,
            "BUZZER BEATER: Pace Prosser Wins Franciscan Cup For Siena"
        );
        assert_eq!(info.duration, Some(31.0));
        assert_eq!(info.formats[0].protocol, "m3u8_native");
    }

    #[test]
    fn parses_json_ld_fallback() {
        let info = parse_page(
            JSON_LD_PAGE,
            "https://www.cbssports.com/watch/ncaab/video/ncaam-highlights-georgia-vs-no-6-duke-128",
        )
        .expect("info");
        assert_eq!(info.title, "NCAAM Highlights: Georgia vs No. 6 Duke");
        assert_eq!(info.duration, Some(46.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://sportshub.cbsistatic.com/i/2026/12/09/boumt.jpg")
        );
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn page_without_payload_is_an_error() {
        let err =
            parse_page("<html></html>", "https://www.cbssports.com/watch/a/video/b").unwrap_err();
        assert!(err.to_string().contains("no video player payload"));
    }
}
