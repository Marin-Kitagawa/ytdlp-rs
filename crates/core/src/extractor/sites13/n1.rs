//! N1 Info (n1info.*, nova.rs) and the shared United Cloud VOD asset.
//!
//! Ported from `yt_dlp/extractor/n1.py`:
//!
//! - `N1InfoAssetIE` accepts the `best-vod.umn.cdn.united.cloud/stream?asset=…`
//!   HLS endpoint directly (one `m3u8_native` manifest).
//! - `N1InfoIIE` reads article pages. Brid/TargetVideo players are announced as
//!   `$bp("Brid_NNN", {...})` calls carrying the video id; the stream URL is
//!   built from the page's partner (`site:NNNN` or the `contentUrl` meta tag):
//!   `https://cdn-uc.brid.tv/live/partners/{site}/streaming/{video}/{video}.m3u8`.
//!   Older pages still carry `<video data-url="...">` embeds, which point at
//!   the asset endpoint above.
//!
//! `Info` is single-video: an article is reduced to its first player, and
//! YouTube/Reddit/Facebook iframes (which upstream turns into playlist entries)
//! are not followed.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{json_object_at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_text, manifest_format, meta_content, page_title, query_param};

const ASSET_HOST: &str = "best-vod.umn.cdn.united.cloud";
const BRID_CDN: &str = "https://cdn-uc.brid.tv/live/partners";

static BP_PREFIX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"\$bp\("(?:Brid|TargetVideo)_\d+",\s*"#).expect("$bp prefix regex"));
static SITE_ID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"site:(\d+)").expect("site id regex"));
static PARTNERS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"partners/(\d+)").expect("partners regex"));
static VIDEO_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<video\b[^>]*>").expect("video tag regex"));
static DATA_URL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?i)\bdata-url\s*=\s*["']([^"']+)["']"#).expect("data-url regex"));
static TAG_ID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)(?:^|\s)id\s*=\s*["']([^"']+)["']"#).expect("id attribute regex")
});

pub struct N1InfoAssetExtractor;

impl Extractor for N1InfoAssetExtractor {
    fn key(&self) -> &'static str {
        "n1:asset"
    }

    fn suitable(&self, url: &str) -> bool {
        asset_id(url).is_some()
    }

    fn extract(&self, _ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = asset_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an N1 Info asset URL: {url}")))?;
        Ok(asset_info(url, &id))
    }
}

pub struct N1InfoArticleExtractor;

impl Extractor for N1InfoArticleExtractor {
    fn key(&self) -> &'static str {
        "n1:article"
    }

    fn suitable(&self, url: &str) -> bool {
        article_slug(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let slug = article_slug(url)
            .ok_or_else(|| Error::NoMedia(format!("not an N1 article URL: {url}")))?;
        let page = get_text(ctx, url, &[], "N1 article page")?;
        let title = meta_content(&page, "og:title")
            .or_else(|| page_title(&page))
            .unwrap_or_else(|| slug.clone());
        let thumbnail = meta_content(&page, "thumbnailURL");
        parse_article(&page, &slug, &title, thumbnail.as_deref(), url)
    }
}

/// Asset id from `best-vod.umn.cdn.united.cloud/stream?asset={id}`.
pub fn asset_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host != ASSET_HOST {
        return None;
    }
    if path_segments(&parsed).as_slice() != ["stream"] {
        return None;
    }
    query_param(input, "asset")
}

/// Article slug for `n1info.<tld>` / `<sub>.n1info.<tld>` / `nova.rs` pages
/// with two or three path segments, matching `N1InfoIIE._VALID_URL`.
pub fn article_slug(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !is_n1_host(&host) {
        return None;
    }
    let segments = path_segments(&parsed);
    if !(2..=3).contains(&segments.len()) {
        return None;
    }
    let slug = segments.last()?.clone();
    (!slug.is_empty()).then_some(slug)
}

fn is_n1_host(host: &str) -> bool {
    let host = host.strip_prefix("www.").unwrap_or(host);
    if host == "nova.rs" {
        return true;
    }
    matches!(
        host.split('.').collect::<Vec<_>>().as_slice(),
        ["n1info", _] | [_, "n1info", _]
    )
}

fn asset_info(stream_url: &str, id: &str) -> Info {
    let mut info = Info::new("n1:asset", stream_url);
    info.id = id.to_string();
    info.title = id.to_string();
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", stream_url, "m3u8_native", "mp4")];
    info
}

/// Map an article page onto `Info` (first player only).
pub fn parse_article(
    page: &str,
    slug: &str,
    title: &str,
    thumbnail: Option<&str>,
    webpage_url: &str,
) -> Result<Info, Error> {
    let players = brid_players(page);
    let (video_id, stream_url) = if let Some(player) = players.first() {
        let video_id = text_at(player, &["video"])
            .filter(|id| !id.is_empty())
            .ok_or_else(|| {
                Error::NoMedia(format!(
                    "N1 article {slug} has a $bp player without a video id"
                ))
            })?;
        let site_id = site_id(page).ok_or_else(|| {
            Error::NoMedia(format!(
                "N1 article {slug} has no partner id (`site:` or contentUrl meta)"
            ))
        })?;
        let url = format!("{BRID_CDN}/{site_id}/streaming/{video_id}/{video_id}.m3u8");
        (video_id, url)
    } else if let Some((id, url)) = video_tag_asset(page) {
        (id, url)
    } else {
        return Err(Error::NoMedia(format!(
            "N1 article {slug} has no Brid player or <video data-url> embed"
        )));
    };

    let mut info = Info::new("n1:article", webpage_url);
    info.id = video_id;
    info.title = title.to_string();
    info.thumbnail = thumbnail.map(str::to_string);
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", stream_url, "m3u8_native", "mp4")];
    Ok(info)
}

/// Player JSON objects from every `$bp("Brid_NNN", {...})` call, in order.
pub fn brid_players(page: &str) -> Vec<Value> {
    let mut players = Vec::new();
    for hit in BP_PREFIX_RE.find_iter(page) {
        let mut start = hit.end();
        while page.as_bytes().get(start) == Some(&b' ') {
            start += 1;
        }
        let Some(object) = json_object_at(page, start) else {
            continue;
        };
        if let Ok(player) = serde_json::from_str::<Value>(object) {
            players.push(player);
        }
    }
    players
}

/// Partner id from `site:NNNN`, else `partners/NNNN` in the contentUrl meta.
pub fn site_id(page: &str) -> Option<String> {
    if let Some(capture) = SITE_ID_RE.captures(page) {
        return capture.get(1).map(|id| id.as_str().to_string());
    }
    let content_url = meta_content(page, "contentUrl")?;
    PARTNERS_RE
        .captures(&content_url)
        .and_then(|capture| capture.get(1))
        .map(|id| id.as_str().to_string())
}

/// First `<video ... data-url="...">` embed, reduced to its asset endpoint.
fn video_tag_asset(page: &str) -> Option<(String, String)> {
    for tag in VIDEO_TAG_RE.find_iter(page) {
        let tag = tag.as_str();
        let Some(url) = DATA_URL_RE
            .captures(tag)
            .and_then(|capture| capture.get(1))
            .map(|url| url.as_str().to_string())
        else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        let asset = query_param(&url, "asset");
        let id = TAG_ID_RE
            .captures(tag)
            .and_then(|capture| capture.get(1))
            .map(|id| id.as_str().to_string())
            .or_else(|| asset.clone())
            .or_else(|| Some(url.clone()))?;
        return Some((id, url));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<!doctype html><html><head>
      <meta property="og:title" content="V Srbiji samo ta konec tedna vec kot 200 pozarov" />
      <meta itemprop="thumbnailURL" content="https://cdn-uc.brid.tv/shared/26831/live/partners/26827/snapshot/2182656_fhd_x.jpg" />
      <meta itemprop="contentUrl" content="https://cdn-uc.brid.tv/shared/26831/live/partners/26827/sd/2182656.mp4" />
    </head><body>
      <script>$bp("TargetVideo_53610466", {"video":"2182656","width":"16","height":"9","id":"40109"});</script>
      <script>$bp("TargetVideo_53610521", {"video":"2182499","width":"16","height":"9","id":"40109"});</script>
    </body></html>"#;

    #[test]
    fn asset_url_matching() {
        assert_eq!(
            asset_id("https://best-vod.umn.cdn.united.cloud/stream?asset=ljsottomazilirija3060921-n1info-si-worldwide&stream=hp1400&t=0&player=m3u8v&sp=n1info&u=n1info&p=n1Sh4redSecre7iNf0").as_deref(),
            Some("ljsottomazilirija3060921-n1info-si-worldwide")
        );
        assert_eq!(
            asset_id("https://best-vod.umn.cdn.united.cloud/stream?stream=hp1400"),
            None
        );
        assert_eq!(asset_id("https://example.com/stream?asset=x"), None);
        assert_eq!(
            asset_id("https://best-vod.umn.cdn.united.cloud/other?asset=x"),
            None
        );
    }

    #[test]
    fn article_url_matching() {
        for url in [
            "https://n1info.si/novice/svet/v-srbiji-samo-ta-konec-tedna-vec-kot-200-pozarov/",
            "https://n1info.rs/vesti/cuta-biti-u-kosovskoj-mitrovici-znaci-da-te-docekaju-eksplozivnim-napravama/",
            "https://hr.n1info.com/vijesti/pravobraniteljica-o-ubojstvu-u-zagrebu-radi-se-o-doista-nezapamcenoj-situaciji/",
            "https://sportklub.n1info.rs/tenis/us-open/glava-telo-igra-kako-je-novak-ispustio-istorijsku-sansu/",
            "https://nova.rs/vesti/drustvo/ako-vucic-izgubi-izbore-ja-cu-da-crknem-jugoslavija-je-gotova/",
        ] {
            assert!(N1InfoArticleExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://n1info.si/",
            "https://n1info.si/novice/",
            "https://n1info.si/a/b/c/d",
            "https://example.com/novice/svet/story/",
            "https://n1info.si.example.com/novice/svet/story/",
        ] {
            assert!(!N1InfoArticleExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_brid_player_and_meta_partner() {
        let players = brid_players(PAGE);
        assert_eq!(players.len(), 2);
        assert_eq!(text_at(&players[0], &["video"]).as_deref(), Some("2182656"));
        assert_eq!(site_id(PAGE).as_deref(), Some("26827"));
        let info = parse_article(
            PAGE,
            "v-srbiji-samo-ta-konec-tedna-vec-kot-200-pozarov",
            "V Srbiji samo ta konec tedna vec kot 200 pozarov",
            Some("https://cdn-uc.brid.tv/shared/26831/live/partners/26827/snapshot/2182656_fhd_x.jpg"),
            "https://n1info.si/novice/svet/v-srbiji-samo-ta-konec-tedna-vec-kot-200-pozarov/",
        )
        .expect("info");
        assert_eq!(info.id, "2182656");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(
            info.formats[0].url,
            "https://cdn-uc.brid.tv/live/partners/26827/streaming/2182656/2182656.m3u8"
        );
    }

    #[test]
    fn video_tag_fallback_uses_asset_url() {
        let page = r#"<html><body><video data-id="related" id="old-player" data-url="https://best-vod.umn.cdn.united.cloud/stream?asset=abc-n1info&stream=hp1400"></video></body></html>"#;
        let info =
            parse_article(page, "slug", "Title", None, "https://n1info.si/a/b/slug").expect("info");
        assert_eq!(info.id, "old-player");
        assert_eq!(
            info.formats[0].url,
            "https://best-vod.umn.cdn.united.cloud/stream?asset=abc-n1info&stream=hp1400"
        );
    }

    #[test]
    fn page_without_video_is_an_error() {
        let err = parse_article(
            "<html></html>",
            "slug",
            "Title",
            None,
            "https://n1info.si/a/b/slug",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no Brid player"));
    }
}
