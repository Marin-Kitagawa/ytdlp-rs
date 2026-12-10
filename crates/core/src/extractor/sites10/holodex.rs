//! Holodex watch pages.
//!
//! Ported from `yt_dlp/extractor/holodex.py` (`HolodexIE._real_extract`). A
//! watch page is a thin wrapper around a YouTube video id, and upstream resolves
//! it with `url_result(..., YoutubeIE)`. This port delegates to the engine's
//! YouTube extractor in the same way.
//!
//! Playlist URLs (`/api/v2/playlist/{id}` and `?playlist={id}`) are recognised
//! so they are routed here instead of the generic fallback, but they cannot be
//! represented by the single-video media model, and the playlist API now answers
//! 403 without an API key; extraction reports that limitation explicitly.

use crate::extractor::youtube::YoutubeExtractor;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

pub struct HolodexExtractor;

impl Extractor for HolodexExtractor {
    fn key(&self) -> &'static str {
        "holodex"
    }

    fn suitable(&self, url: &str) -> bool {
        target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let target =
            target(url).ok_or_else(|| Error::NoMedia(format!("not a Holodex URL: {url}")))?;
        let video_id = target.video_id.ok_or_else(|| {
            Error::Unsupported(
                "Holodex playlist URLs are not supported: the media model has no playlist entries"
                    .to_string(),
            )
        })?;
        if target.playlist_id.is_some() {
            return Err(Error::Unsupported(format!(
                "Holodex watch URL carries a playlist; extract the video directly: {}",
                youtube_url(&video_id)
            )));
        }
        YoutubeExtractor.extract(ctx, &youtube_url(&video_id))
    }
}

/// A recognised Holodex URL.
#[derive(Debug, PartialEq)]
pub struct Target {
    pub video_id: Option<String>,
    pub playlist_id: Option<String>,
}

/// Parse a watch or API-playlist URL.
pub fn target(input: &str) -> Option<Target> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !matches!(
        host.as_str(),
        "holodex.net" | "www.holodex.net" | "staging.holodex.net"
    ) {
        return None;
    }
    let segments = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect::<Vec<_>>();
    match segments.as_slice() {
        ["api", "v2", "playlist", id] if is_numeric(id) => Some(Target {
            video_id: None,
            playlist_id: Some((*id).to_string()),
        }),
        ["watch", id] if is_video_id(id) => {
            let playlist_id = parsed
                .query_pairs()
                .find(|(key, _)| key == "playlist")
                .map(|(_, value)| value.into_owned())
                .filter(|value| is_numeric(value));
            Some(Target {
                video_id: Some((*id).to_string()),
                playlist_id,
            })
        }
        _ => None,
    }
}

/// Canonical YouTube watch URL for a Holodex video id.
pub fn youtube_url(video_id: &str) -> String {
    format!("https://www.youtube.com/watch?v={video_id}")
}

fn is_video_id(value: &str) -> bool {
    value.len() == 11
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

fn is_numeric(value: &str) -> bool {
    !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_matrix() {
        assert!(HolodexExtractor.suitable("https://holodex.net/watch/9kQ2GtvDV3s"));
        assert!(HolodexExtractor.suitable("https://www.holodex.net/watch/9kQ2GtvDV3s"));
        assert!(
            HolodexExtractor.suitable("https://holodex.net/watch/_m2mQyaofjI?foo=bar&playlist=69")
        );
        assert!(HolodexExtractor.suitable("https://holodex.net/api/v2/playlist/239"));
        assert!(HolodexExtractor.suitable("https://staging.holodex.net/api/v2/playlist/125"));
        assert!(
            HolodexExtractor.suitable("https://staging.holodex.net/watch/rJJTJA_T_b0?playlist=25")
        );
        assert!(!HolodexExtractor.suitable("https://holodex.net/watch/short"));
        assert!(!HolodexExtractor.suitable("https://holodex.net/api/v2/playlist/not-a-number"));
        assert!(!HolodexExtractor.suitable("https://example.com/watch/9kQ2GtvDV3s"));
        assert!(!HolodexExtractor.suitable("https://holodex.net/channel/abc"));
    }

    #[test]
    fn parses_watch_target() {
        assert_eq!(
            target("https://holodex.net/watch/9kQ2GtvDV3s"),
            Some(Target {
                video_id: Some("9kQ2GtvDV3s".into()),
                playlist_id: None
            })
        );
        assert_eq!(
            target("https://holodex.net/watch/_m2mQyaofjI?foo=bar&playlist=69"),
            Some(Target {
                video_id: Some("_m2mQyaofjI".into()),
                playlist_id: Some("69".into())
            })
        );
        assert_eq!(
            target("https://holodex.net/api/v2/playlist/239"),
            Some(Target {
                video_id: None,
                playlist_id: Some("239".into())
            })
        );
    }

    #[test]
    fn builds_youtube_url() {
        assert_eq!(
            youtube_url("9kQ2GtvDV3s"),
            "https://www.youtube.com/watch?v=9kQ2GtvDV3s"
        );
    }
}
