//! Batch 18 of site-specific extractors: German public radio and home shopping,
//! French concert streaming, Japanese commission artwork and the Amara
//! subtitling platform.
//!
//! Like [`crate::extractor::sites`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps the parse step in a pure
//! function so it can be tested against an inline fixture offline.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **Genius** (`genius.py`): `genius.com` answers `403` to non-browser
//!   clients (Cloudflare bot check) for every video and article page, so the
//!   `page_data`/`APP_CONFIG` blobs are unreachable. `GeniusLyricsIE` is also a
//!   playlist whose entries are only media URLs, which the single-video `Info`
//!   model cannot represent.
//! - **Hungama** (`hungama.py`): the old `index.php?c=common&m=get_video_mdn_url`
//!   endpoint answers `403` and `/audio-player-data/track/{id}` now returns the
//!   Angular shell. The replacement `cpage.api.hungama.com` catalogue answers
//!   `{"data":{"head":{},"body":{}}}` from outside India, so no playable URL is
//!   exposed.
//! - **Last.fm** (`lastfm.py`): track pages are behind an F5 JavaScript
//!   challenge ("Client Challenge"), so neither `data-youtube-url` nor
//!   `header-new-playlink` reaches the client. The other two IEs are
//!   playlists.
//! - **Prankcast** (`prankcast.py`): showreel URLs now `308`-redirect to
//!   `/posts/{id}` and the App Router page no longer embeds `__NEXT_DATA__`
//!   (`ssr_data_showreel`/`ssr_data_posts` are gone); the audio URL is fetched
//!   client-side, so extraction needs JavaScript.
//!
//! Amara, DLF, HSE (show and product), Philharmonie de Paris and Skeb are
//! implemented.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod amara;
pub mod dlf;
pub mod hse;
pub mod philharmoniedeparis;
pub mod skeb;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(amara::AmaraExtractor),
        Box::new(dlf::DlfExtractor),
        Box::new(hse::HseShowExtractor),
        Box::new(hse::HseProductExtractor),
        Box::new(philharmoniedeparis::PhilharmonieDeParisExtractor),
        Box::new(skeb::SkebExtractor),
    ]
}

/// GET `url` with extra request headers and read the body as text.
pub(crate) fn get_text(
    ctx: &Ctx,
    url: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<String, Error> {
    let mut request = ctx.agent.get(url);
    for (name, value) in headers {
        request = request.set(name, value);
    }
    let response = request
        .call()
        .map_err(|err| Error::NoMedia(format!("{what}: request for {url} failed: {err}")))?;
    response
        .into_string()
        .map_err(|err| Error::NoMedia(format!("{what}: could not read the response body: {err}")))
}

/// GET a JSON document with extra request headers.
pub(crate) fn get_json(
    ctx: &Ctx,
    url: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<Value, Error> {
    let body = get_text(ctx, url, headers, what)?;
    serde_json::from_str(&body)
        .map_err(|err| Error::NoMedia(format!("{what}: unexpected JSON at {url}: {err}")))
}

/// One HLS/DASH manifest format. The manifest reader enumerates its variants.
pub(crate) fn manifest_format(
    format_id: impl Into<String>,
    url: impl Into<String>,
    protocol: &str,
    ext: &str,
) -> Format {
    Format {
        format_id: format_id.into(),
        url: url.into(),
        ext: ext.to_string(),
        protocol: protocol.to_string(),
        ..Default::default()
    }
}

/// Media extension from a URL path, lowercased; `default` when the URL has none
/// (or an implausible one). Query strings and fragments are ignored.
pub(crate) fn media_ext(url: &str, default: &str) -> String {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| default.to_string())
}

static CLOCK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*(\d+):(\d{1,2}):(\d{1,2}(?:\.\d+)?)\s*$").expect("clock regex"));

/// Seconds from an `HH:MM:SS[.fff]` timestamp, the shape Philharmonie's chapter
/// list uses.
pub(crate) fn clock_seconds(raw: &str) -> Option<f64> {
    let captures = CLOCK_RE.captures(raw)?;
    let hours: f64 = captures.get(1)?.as_str().parse().ok()?;
    let minutes: f64 = captures.get(2)?.as_str().parse().ok()?;
    let seconds: f64 = captures.get(3)?.as_str().parse().ok()?;
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert_eq!(extractors.len(), 6);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        for key in [
            "amara",
            "dlf",
            "hse",
            "hse:product",
            "philharmoniedeparis",
            "skeb",
        ] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn media_ext_ignores_query_and_rejects_junk() {
        assert_eq!(media_ext("https://x.test/a.MP3?x=1", "mp3"), "mp3");
        assert_eq!(media_ext("https://x.test/a", "mp4"), "mp4");
        assert_eq!(media_ext("https://x.test/a.", "mp4"), "mp4");
        assert_eq!(media_ext("https://x.test/a.notanextension", "mp4"), "mp4");
    }

    #[test]
    fn clock_seconds_parses_chapter_timestamps() {
        assert_eq!(clock_seconds("00:59:46.3250000"), Some(3586.325));
        assert_eq!(clock_seconds("01:02:03"), Some(3723.0));
        assert_eq!(clock_seconds("nope"), None);
    }
}
