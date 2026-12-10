//! ULIZA players and the ulizaportal.jp viewer page.
//!
//! Ported from `yt_dlp/extractor/uliza.py`:
//!
//! - `UlizaPlayerIE._real_extract`: the player API answers with a JS bundle
//!   that embeds a signed `prog-index.m3u8` URL. The stream id is the `ss`
//!   query parameter (falling back to the `name` parameter).
//! - `UlizaPortalIE._real_extract`: the portal page links the player bundle in
//!   a `<script src="https://player-api.p.uliza.jp/v1/players/...">` tag and
//!   supplies the human title as the page title.
//!
//! Both URLs are public; no login or signature computation is involved (the
//! signature is already part of the player response).

use once_cell::sync::Lazy;
use regex::Regex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::extractor::sites::{host_is, html_unescape, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_text, manifest_format, page_title, query_param};

static M3U8_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"["'](https://vms-api\.p\.uliza\.jp/v1/prog-index\.m3u8[^"']+)"#)
        .expect("ULIZA m3u8 regex")
});

static PLAYER_SRC_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<script[^>]*\bsrc="(https://player-api\.p\.uliza\.jp/v1/players/[^"]+)""#)
        .expect("ULIZA player script regex")
});

const PLAYER_REFERER: &str = "https://player-api.p.uliza.jp/";

pub struct UlizaPlayerExtractor;

impl Extractor for UlizaPlayerExtractor {
    fn key(&self) -> &'static str {
        "uliza"
    }

    fn suitable(&self, url: &str) -> bool {
        player_display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = player_display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a ULIZA player URL: {url}")))?;
        let player = get_text(
            ctx,
            url,
            &[("Referer", PLAYER_REFERER)],
            "ULIZA player data",
        )?;
        parse_player(&player, &display_id, url)
    }
}

pub struct UlizaPortalExtractor;

impl Extractor for UlizaPortalExtractor {
    fn key(&self) -> &'static str {
        "ulizaportal"
    }

    fn suitable(&self, url: &str) -> bool {
        portal_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = portal_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a ulizaportal page: {url}")))?;

        if let Some(expires) =
            query_param(url, "expires").and_then(|value| value.parse::<i64>().ok())
        {
            if expired(expires, now_secs()) {
                return Err(Error::Extractor(format!(
                    "the ulizaportal page {display_id} has expired"
                )));
            }
        }

        let page = get_text(ctx, url, &[], "ulizaportal page")?;
        let player_url = PLAYER_SRC_RE
            .captures(&page)
            .and_then(|captures| captures.get(1))
            .map(|value| html_unescape(value.as_str()))
            .ok_or_else(|| {
                Error::NoMedia(format!(
                    "ulizaportal page {display_id} has no ULIZA player script"
                ))
            })?;

        let player = get_text(
            ctx,
            &player_url,
            &[("Referer", PLAYER_REFERER)],
            "ULIZA player data",
        )?;
        let mut info = parse_player(&player, &display_id, url)?;
        if let Some(title) = page_title(&page) {
            info.title = title;
        }
        info.extractor = "ulizaportal (ytdlp-rs)".into();
        info.extractor_key = "ulizaportal".into();
        Ok(info)
    }
}

/// Player display id: the `name` query parameter on a `/v1/players/` URL.
pub fn player_display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "player-api.p.uliza.jp") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.first().map(String::as_str) != Some("v1")
        || segments.get(1).map(String::as_str) != Some("players")
        || segments.len() < 3
    {
        return None;
    }
    query_param(input, "name")
}

/// Page id from `ulizaportal.jp/pages/{uuid}`.
pub fn portal_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "ulizaportal.jp") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [pages, id] if pages.as_str() == "pages" && is_uuid(id) => Some(id.clone()),
        _ => None,
    }
}

fn is_uuid(value: &str) -> bool {
    let groups: Vec<&str> = value.split('-').collect();
    groups.len() == 5
        && groups.iter().zip([8, 4, 4, 4, 12]).all(|(group, len)| {
            group.len() == len
                && group
                    .chars()
                    .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase())
        })
}

/// Map the player bundle onto `Info`.
pub fn parse_player(player: &str, display_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let raw = M3U8_RE
        .captures(player)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "ULIZA player {display_id} did not contain a prog-index HLS URL"
            ))
        })?;
    let id = query_param(&raw, "ss").unwrap_or_else(|| display_id.to_string());

    let mut info = Info::new("uliza", webpage_url);
    info.id = id.clone();
    info.title = id;
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", raw, "m3u8_native", "mp4")];
    Ok(info)
}

/// `expires` is a Unix timestamp in seconds; upstream rejects it when
/// `expires <= now`.
pub fn expired(expires: i64, now: i64) -> bool {
    expires <= now
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: &str = r#"
      (function() {
        var player = {
          src: {"video":"https://vms-api.p.uliza.jp/v1/prog-index.m3u8?expires=1796903215&signature=9be120f011a6a0573c02e788ae2923aa7b32e434525a4394eeeece22b06051f2&ss=ae350126-5e22-4a7f-a8ac-8d0fd448b800&version=1","name":"cookings"},
          format: "hls",
          mime: "application/x-mpegURL"
        };
      })();
    "#;

    const PORTAL: &str = r#"
      <html><head><title>Presentation player sample</title></head>
      <body>
      <script type="text/javascript" src="https://player-api.p.uliza.jp/v1/players/uliza_jp_gallery_normal/promotion/admin?type=presentation&amp;name=cookings&amp;targetid=player1"></script>
      </body></html>
    "#;

    #[test]
    fn player_url_matching() {
        for url in [
            "https://player-api.p.uliza.jp/v1/players/timeshift-disabled/pia/admin?type=normal&playerobjectname=ulizaPlayer&name=livestream01_dvr&repeatable=true",
            "https://player-api.p.uliza.jp/v1/players/uliza_jp_gallery_normal/promotion/admin?type=presentation&name=cookings&targetid=player1",
            "https://player-api.p.uliza.jp/v1/players/default-player/pia/admin?type=normal&name=pia_movie_uliza_fix&targetid=ulizahtml5&repeatable=true",
        ] {
            assert!(UlizaPlayerExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://player-api.p.uliza.jp/v1/players/default-player/pia/admin?type=normal&targetid=ulizahtml5",
            "https://player-api.p.uliza.jp/v1/players/",
            "https://ulizaportal.jp/pages/005f18b7-e810-5618-cb82-0987c5755d44",
            "https://example.com/v1/players/x?name=y",
        ] {
            assert!(!UlizaPlayerExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn portal_url_matching() {
        for url in [
            "https://ulizaportal.jp/pages/005f18b7-e810-5618-cb82-0987c5755d44",
            "https://www.ulizaportal.jp/pages/005e1b23-fe93-5780-19a0-98e917cc4b7d?expires=4102412400&signature=f422",
        ] {
            assert!(UlizaPortalExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://ulizaportal.jp/",
            "https://ulizaportal.jp/pages/not-a-uuid",
            "https://example.com/pages/005f18b7-e810-5618-cb82-0987c5755d44",
        ] {
            assert!(!UlizaPortalExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_player_stream_id_from_ss() {
        let info = parse_player(
            PLAYER,
            "cookings",
            "https://player-api.p.uliza.jp/v1/players/uliza_jp_gallery_normal/promotion/admin?type=presentation&name=cookings",
        )
        .expect("info");
        assert_eq!(info.id, "ae350126-5e22-4a7f-a8ac-8d0fd448b800");
        assert_eq!(info.title, "ae350126-5e22-4a7f-a8ac-8d0fd448b800");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert!(info.formats[0]
            .url
            .contains("ss=ae350126-5e22-4a7f-a8ac-8d0fd448b800"));
    }

    #[test]
    fn portal_title_and_script_are_parsed() {
        let player_url = PLAYER_SRC_RE
            .captures(PORTAL)
            .and_then(|captures| captures.get(1))
            .map(|value| html_unescape(value.as_str()))
            .expect("player src");
        assert_eq!(
            player_url,
            "https://player-api.p.uliza.jp/v1/players/uliza_jp_gallery_normal/promotion/admin?type=presentation&name=cookings&targetid=player1"
        );
        assert_eq!(
            page_title(PORTAL).as_deref(),
            Some("Presentation player sample")
        );
    }

    #[test]
    fn expiry_comparison() {
        assert!(expired(100, 100));
        assert!(expired(99, 100));
        assert!(!expired(101, 100));
    }

    #[test]
    fn missing_manifest_is_an_error() {
        let err = parse_player("var x = 1;", "x", "https://player-api.p.uliza.jp/x").unwrap_err();
        assert!(err.to_string().contains("prog-index"));
    }
}
