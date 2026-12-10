//! Mux Video (`stream.new` and `player.mux.com`).
//!
//! Ported from `yt_dlp/extractor/mux.py` (`MuxIE._real_extract`): the playback
//! ID is read from the URL and the HLS manifest is
//! `https://stream.mux.com/{id}.m3u8`, with an optional `token` query parameter
//! taken from the embed URL's `playback-token` parameter.
//!
//! Upstream expands the manifest into renditions. This port emits the manifest
//! itself as one `m3u8_native` format; the engine's manifest reader expands it
//! at download time.

use crate::extractor::sites::{host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

/// Playback ID and optional playback token.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let segments = path_segments(&parsed);
    if host_is(&parsed, "stream.new") {
        match segments.as_slice() {
            [first, id, ..] if first == "v" => valid_id(id),
            _ => None,
        }
    } else if host_is(&parsed, "player.mux.com") {
        segments.first().and_then(|id| valid_id(id))
    } else {
        None
    }
}

fn valid_id(id: &str) -> Option<String> {
    let usable = !id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_');
    usable.then(|| id.to_string())
}

/// `playback-token` query parameter, when the embed URL carries one.
pub fn playback_token(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    parsed
        .query_pairs()
        .find(|(key, _)| key == "playback-token")
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

/// Build the single manifest format for a playback ID.
pub fn manifest_url(id: &str, token: Option<&str>) -> String {
    match token {
        Some(token) => format!("https://stream.mux.com/{id}.m3u8?token={token}"),
        None => format!("https://stream.mux.com/{id}.m3u8"),
    }
}

pub fn build_info(id: &str, token: Option<&str>, webpage_url: &str) -> Info {
    let mut info = Info::new("mux", webpage_url);
    info.id = id.to_string();
    info.title = id.to_string();
    info.formats = vec![Format {
        format_id: "hls".into(),
        url: manifest_url(id, token),
        ext: "mp4".into(),
        protocol: "m3u8_native".into(),
        ..Default::default()
    }];
    info.ext = Some("mp4".into());
    info
}

pub struct MuxExtractor;

impl Extractor for MuxExtractor {
    fn key(&self) -> &'static str {
        "mux"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Mux playback URL: {url}")))?;
        ctx.log(format!("Mux playback id {id}"));
        Ok(build_info(&id, playback_token(url).as_deref(), url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_matrix() {
        assert_eq!(
            video_id("https://stream.new/v/OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j").as_deref(),
            Some("OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j")
        );
        assert_eq!(
            video_id("https://stream.new/v/OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j/embed").as_deref(),
            Some("OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j")
        );
        assert_eq!(
            video_id("https://player.mux.com/OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j?autoplay=1")
                .as_deref(),
            Some("OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j")
        );
        assert_eq!(
            video_id("https://stream.new/OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j"),
            None
        );
        assert_eq!(video_id("https://example.com/v/abc"), None);
        assert_eq!(video_id("https://stream.new/v/"), None);
    }

    #[test]
    fn token_is_passed_through() {
        let url = "https://player.mux.com/abc123?playback-token=eyJhbGciOi.def";
        assert_eq!(playback_token(url).as_deref(), Some("eyJhbGciOi.def"));
        assert_eq!(playback_token("https://player.mux.com/abc123"), None);
        assert_eq!(
            manifest_url("abc123", Some("tok")),
            "https://stream.mux.com/abc123.m3u8?token=tok"
        );
        assert_eq!(
            manifest_url("abc123", None),
            "https://stream.mux.com/abc123.m3u8"
        );
    }

    #[test]
    fn builds_info_from_fixture_id() {
        let info = build_info(
            "OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j",
            None,
            "https://stream.new/v/OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j",
        );
        assert_eq!(info.title, "OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j");
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.protocol, "m3u8_native");
        assert_eq!(format.ext, "mp4");
        assert_eq!(
            format.url,
            "https://stream.mux.com/OCtRWZiZqKvLbnZ32WSEYiGNvHdAmB01j.m3u8"
        );
    }
}
