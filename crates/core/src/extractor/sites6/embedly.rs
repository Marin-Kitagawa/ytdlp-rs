//! Embedly card/widget wrapper.
//!
//! Ported from `yt_dlp/extractor/embedly.py` (`EmbedlyIE._real_extract`): an
//! Embedly media widget URL carries the real media page in its `src` or `url`
//! query parameter (occasionally URL-encoded twice). The extractor unwraps that
//! URL and hands it to the matching site extractor.
//!
//! yt-dlp resolves the inner URL with its general dispatch loop; this port calls
//! the engine's own `extract_with`, so the whole registry (YouTube, Vimeo, ...)
//! is available. Nothing is fetched from Embedly itself.

use crate::extractor::sites::host_is;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

const EMBEDLY_HOSTS: [&str; 2] = ["embedly.com", "cdn.embedly.com"];

/// The media URL wrapped by an Embedly widget URL.
pub fn target_url(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !EMBEDLY_HOSTS.contains(&host) {
        return None;
    }
    if !parsed.path().ends_with("/widgets/media.html") {
        return None;
    }

    let query = |name: &str| {
        parsed
            .query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
            .filter(|value| !value.is_empty())
    };
    let src = query("src");
    let url = query("url");

    // Upstream prefers the `url` parameter when it names a YouTube tab
    // (playlist/channel), and otherwise the `src` parameter.
    if let Some(candidate) = url.as_deref().filter(|value| is_youtube_tab(value)) {
        return Some(candidate.to_string());
    }
    let candidate = src.or(url)?;
    // Some widgets double-encode the value.
    let decoded = crate::extractor::sites3::percent_decode(&candidate);
    let decoded = if decoded.starts_with("http") {
        decoded
    } else {
        crate::extractor::sites3::percent_decode(&decoded)
    };
    valid_http(&decoded).then_some(decoded)
}

fn valid_http(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    (lower.starts_with("https://") || lower.starts_with("http://"))
        && !lower.contains("embedly.com/")
}

/// Rough `YoutubeTabIE.suitable` check: playlists, channels and handle pages.
fn is_youtube_tab(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url.trim()) else {
        return false;
    };
    if !(host_is(&parsed, "youtube.com") || host_is(&parsed, "m.youtube.com")) {
        return false;
    }
    let path = parsed.path();
    let has_list = parsed
        .query_pairs()
        .any(|(key, value)| key == "list" && !value.is_empty());
    has_list
        || path == "/playlist"
        || path.starts_with("/playlist/")
        || path.starts_with("/@")
        || path.starts_with("/channel/")
        || path.starts_with("/user/")
        || path.starts_with("/c/")
        || path.starts_with("/results")
        || path.starts_with("/hashtag/")
}

pub struct EmbedlyExtractor;

impl Extractor for EmbedlyExtractor {
    fn key(&self) -> &'static str {
        "embedly"
    }

    fn suitable(&self, url: &str) -> bool {
        target_url(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let target = target_url(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Embedly media widget URL: {url}")))?;
        ctx.log(format!("embedly: unwrapping {target}"));
        let mut info = crate::extractor::extract_with(ctx, &target)?;
        // Keep the wrapper visible without losing the inner site's identity.
        ctx.log(format!(
            "embedly: {} formats from `{}`",
            info.formats.len(),
            info.extractor_key
        ));
        info.extractor = format!("{} (via embedly, ytdlp-rs)", info.extractor_key);
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_matrix() {
        assert!(target_url(
            "https://cdn.embedly.com/widgets/media.html?src=https%3A%2F%2Fplayer.vimeo.com%2Fvideo%2F1234567%3Fh%3Dabcdefgh"
        )
        .is_some());
        assert_eq!(
            target_url(
                "https://cdn.embedly.com/widgets/media.html?src=https%3A%2F%2Fexample.com%2Fv%2F1"
            )
            .as_deref(),
            Some("https://example.com/v/1")
        );
        assert_eq!(
            target_url(
                "https://www.embedly.com/widgets/media.html?url=http%3A%2F%2Fexample.com%2Fa"
            )
            .as_deref(),
            Some("http://example.com/a")
        );
        assert!(target_url("https://cdn.embedly.com/widgets/platform.js?src=x").is_none());
        assert!(
            target_url("https://example.com/widgets/media.html?src=https%3A%2F%2Fa.test").is_none()
        );
        assert!(
            target_url("https://cdn.embedly.com/widgets/media.html?type=text%2Fhtml").is_none()
        );
    }

    #[test]
    fn youtube_playlist_url_wins_over_the_embed_src() {
        let url = "https://cdn.embedly.com/widgets/media.html\
                   ?src=http%3A%2F%2Fwww.youtube.com%2Fembed%2Fvideoseries%3Flist%3DUUGLim4T2loE5rwCMdpCIPVg\
                   &url=https%3A%2F%2Fwww.youtube.com%2Fwatch%3Fv%3DSU4fj_aEMVw%26list%3DUUGLim4T2loE5rwCMdpCIPVg";
        assert_eq!(
            target_url(url).as_deref(),
            Some("https://www.youtube.com/watch?v=SU4fj_aEMVw&list=UUGLim4T2loE5rwCMdpCIPVg")
        );
    }

    #[test]
    fn double_encoded_src_is_decoded() {
        let url = "https://cdn.embedly.com/widgets/media.html\
                   ?src=https%253A%252F%252Fexample.com%252Fwatch%253Fv%253D1";
        assert_eq!(
            target_url(url).as_deref(),
            Some("https://example.com/watch?v=1")
        );
    }

    #[test]
    fn youtube_tab_detection() {
        assert!(is_youtube_tab("https://www.youtube.com/watch?v=x&list=PL1"));
        assert!(is_youtube_tab("https://www.youtube.com/@channel"));
        assert!(is_youtube_tab("https://www.youtube.com/playlist?list=PL1"));
        assert!(!is_youtube_tab("https://player.vimeo.com/video/1"));
        assert!(!is_youtube_tab("https://www.youtube.com/watch?v=x"));
    }
}
