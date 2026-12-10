//! Third batch of site-specific extractors: audio, image and community sites.
//!
//! Like [`crate::extractor::sites`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps the parse step in a pure
//! function so it can be tested against an inline fixture offline.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs (or
//! HLS/DASH manifests, which the engine downloads itself) are included.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **SoundCloud** (`soundcloud.py`): the API needs a `client_id` scraped from
//!   a JavaScript bundle (and v2 pagination); no static endpoint.
//! - **Bilibili** (`bilibili.py`): playurl/view need WBI MD5 signing and
//!   anti-bot headers; the extractor is ~2.7k lines.
//! - **Audiomack** (`audiomack.py`): the legacy
//!   `api/music/url/song/...` endpoint now 301s to the HTML homepage.
//! - **Flickr** (`flickr.py`): `api.flickr.com/services/rest` answers 502 from
//!   this network, so the upstream `photos.getInfo`/`video.getStreamInfo` flow
//!   could not be exercised.
//! - **9GAG** (`ninegag.py`): the public JSON API is behind Cloudflare and
//!   upstream needs `impersonate=True`; plain `ureq` gets 403.
//! - **Tumblr** (`tumblr.py`): dashboard-only posts need an OAuth access token.
//! - **VK** (`vk.py`): API token.
//! - **Naver TV** (`naver.py`): HMAC-SHA1 signed `now_web2` requests.
//! - **AfreecaTV** (`afreecatv.py`): signed API calls and cookies.

use crate::extractor::Extractor;

pub mod acast;
pub mod acfun;
pub mod audioboom;
pub mod audius;
pub mod clyp;
pub mod freesound;
pub mod hearthis;
pub mod mixcloud;
pub mod odnoklassniki;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(mixcloud::MixcloudExtractor),
        Box::new(acast::AcastExtractor),
        Box::new(audioboom::AudioboomExtractor),
        Box::new(audius::AudiusExtractor),
        Box::new(clyp::ClypExtractor),
        Box::new(hearthis::HearthisExtractor),
        Box::new(freesound::FreesoundExtractor),
        Box::new(acfun::AcfunExtractor),
        Box::new(odnoklassniki::OdnoklassnikiExtractor),
    ]
}

/// A plain `Mozilla/5.0`-style user agent for endpoints that reject the
/// engine's full desktop UA (Mixcloud answers 403 to both the `ytdlp-rs`
/// suffix and to a Chrome UA that does not match the TLS fingerprint).
pub(crate) const COMPAT_UA: &str = "Mozilla/5.0 (compatible; ytdlp-rs/0.1)";

/// Decode `%XX` escapes (but not `+`) in one URL path segment. Upstream calls
/// `urllib.parse.unquote`, which has the same behaviour.
pub(crate) fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(value) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(value);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Form-encode one value for a query string or a form body.
pub(crate) fn url_encode(value: &str) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    serializer.append_pair("value", value);
    serializer
        .finish()
        .strip_prefix("value=")
        .unwrap_or_default()
        .to_string()
}

/// Extensions that can be named in a `Format.ext` field. Anything else falls
/// back to the caller's default.
pub(crate) fn media_ext(url: &str, default: &str) -> String {
    let ext = url
        .split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase())
        .filter(|ext| {
            !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric())
        })
        .unwrap_or_else(|| default.to_string());
    ext
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert!(extractors.len() >= 9);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        assert!(keys.contains(&"mixcloud"));
        assert!(keys.contains(&"acfun"));
    }

    #[test]
    fn percent_decoding_matches_url_path_rules() {
        assert_eq!(percent_decode("a%20b"), "a b");
        assert_eq!(percent_decode("a+b"), "a+b");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn query_encoding_escapes_separators() {
        assert_eq!(url_encode("a b&c=d"), "a+b%26c%3Dd");
    }

    #[test]
    fn extension_detection() {
        assert_eq!(media_ext("https://x.test/a.M4A?x=1", "mp3"), "m4a");
        assert_eq!(media_ext("https://x.test/stream", "mp3"), "mp3");
    }
}
