//! Fifth batch of site-specific extractors: audio sharing and podcasts.
//!
//! Like [`crate::extractor::sites3`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps the parse step in a pure
//! function so it can be tested against an inline fixture offline.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs (or
//! HLS manifests, which the engine downloads itself) are included.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **Beatport** (`beatport.py`): the track page is behind Cloudflare and
//!   answers 403 to both the engine's user agent and a browser Chrome UA. The
//!   data lives in `window.Playables`, which is only served after the challenge.
//! - **Monstercat** (`monstercat.py`): a release page is a *playlist* (one
//!   entry per track); `Info` has no entries, so flattening it into one video
//!   would silently drop or mislabel tracks.
//! - **SampleFocus** (`samplefocus.py`): the sample page is a Cloudflare
//!   "Just a moment..." challenge; upstream itself needs `impersonate=True`.
//! - **Podchaser podcast pages** (`podchaser.py`): only episode URLs are
//!   handled; a bare podcast URL is a paged playlist.
//! - **Rinse FM show pages** (`rinsefm.py`): only episode URLs are handled; a
//!   show URL is a playlist.
//!
//! Radio Kapitał is an upstream `url_transparent` wrapper whose payload points
//! at Mixcloud, so [`radiokapital`] delegates the media lookup to the existing
//! Mixcloud extractor and only overrides the episode metadata.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::Extractor;

pub mod audiodraft;
pub mod libsyn;
pub mod podchaser;
pub mod radiokapital;
pub mod rinsefm;
pub mod streetvoice;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(libsyn::LibsynExtractor),
        Box::new(podchaser::PodchaserExtractor),
        Box::new(rinsefm::RinseFmExtractor),
        Box::new(streetvoice::StreetVoiceExtractor),
        Box::new(radiokapital::RadioKapitalExtractor),
        Box::new(audiodraft::AudiodraftExtractor),
    ]
}

/// Map a container extension onto the codec name yt-dlp would report for it.
pub(crate) fn audio_codec(ext: &str) -> String {
    match ext {
        "mp3" => "mp3",
        "m4a" | "mp4" | "aac" => "aac",
        "ogg" => "vorbis",
        "opus" => "opus",
        "wav" => "pcm_s16le",
        "flac" => "flac",
        other => other,
    }
    .to_string()
}

static ENTITY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"&#(x?)([0-9A-Fa-f]{1,8});").expect("numeric HTML entity regex"));

/// Decode named and numeric HTML entities. The shared
/// [`crate::extractor::sites::html_unescape`] helper only knows a handful of
/// named entities; podcast titles also carry decimal references such as
/// `&#8217;` (`’`) and `&#38;` (`&`).
pub(crate) fn unescape_html(input: &str) -> String {
    let named = crate::extractor::sites::html_unescape(input);
    ENTITY_RE
        .replace_all(&named, |captures: &regex::Captures<'_>| {
            let hex = captures
                .get(1)
                .is_some_and(|value| !value.as_str().is_empty());
            let digits = captures
                .get(2)
                .map(|value| value.as_str())
                .unwrap_or_default();
            let code = if hex {
                u32::from_str_radix(digits, 16).ok()
            } else {
                digits.parse::<u32>().ok()
            };
            code.and_then(char::from_u32)
                .map(|ch| ch.to_string())
                .unwrap_or_else(|| {
                    captures
                        .get(0)
                        .map(|m| m.as_str().to_string())
                        .unwrap_or_default()
                })
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert!(extractors.len() >= 6);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        assert!(keys.contains(&"libsyn"));
        assert!(keys.contains(&"audiodraft"));
    }

    #[test]
    fn numeric_entities_decode() {
        assert_eq!(unescape_html("#5: It&#8217;s okay"), "#5: It’s okay");
        assert_eq!(unescape_html("a &amp; b &#38; c"), "a & b & c");
        assert_eq!(unescape_html("no entities"), "no entities");
    }
}
