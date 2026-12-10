//! Batch 14 of site-specific extractors: podcasts, radio and independent music.
//!
//! Like the earlier batches, every module ports one upstream yt-dlp extractor
//! (cited in the module header) and keeps the parse step in a pure function so
//! it can be tested against an inline fixture offline.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **Jamendo** (`jamendo.py`): the JSON API rejects requests that do not
//!   carry the `X-Jam-Call` signature header (`$sha1(path + nonce)*nonce~`).
//!   That is request signing, which this batch does not implement, and the
//!   track page carries no usable bundled model (it renders `{}`).
//! - Playlist-only extractors in the ported files are not represented because
//!   the Rust `Info` model has no entries array: Omny.fm show/playlist pages,
//!   Art19 shows, iHeart podcast pages, the Guardian series listing and
//!   PalcoMP3 artist pages are therefore out of scope.
//! - **Sveriges Radio** (`sverigesradio.py`): the `playerajax` endpoint answers
//!   Akamai `403` for non-browser clients from this network, so the port uses
//!   the site's public `api.sr.se` v2 episode JSON (which returns the same
//!   podcast MP3) instead. Only numeric `/avsnitt/{id}` URLs are handled;
//!   slug URLs need the blocked HTML page.
//!
//! Included sites: Omny.fm episodes, Art19 episodes, iHeartRadio episodes,
//! Sveriges Radio episodes, Guardian podcast episodes, Mixlr events and
//! recordings, Substack posts, and PalcoMP3 songs.

use std::collections::HashMap;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod art19;
pub mod iheart;
pub mod mixlr;
pub mod omnyfm;
pub mod palcomp3;
pub mod substack;
pub mod sverigesradio;
pub mod theguardian;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(omnyfm::OmnyfmExtractor),
        Box::new(art19::Art19Extractor),
        Box::new(iheart::IheartRadioExtractor),
        Box::new(sverigesradio::SverigesRadioExtractor),
        Box::new(theguardian::TheGuardianPodcastExtractor),
        Box::new(mixlr::MixlrEventExtractor),
        Box::new(mixlr::MixlrRecordingExtractor),
        Box::new(substack::SubstackExtractor),
        Box::new(palcomp3::PalcoMp3Extractor),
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

static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)')"#)
        .expect("HTML attribute regex")
});

/// Attributes of one HTML start tag, keyed by lower-cased name.
pub(crate) fn attrs(tag: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for captures in ATTR_RE.captures_iter(tag) {
        let name = captures
            .get(1)
            .map(|value| value.as_str().to_ascii_lowercase());
        let value = captures.get(2).or_else(|| captures.get(3));
        if let (Some(name), Some(value)) = (name, value) {
            map.insert(name, crate::extractor::sites::html_unescape(value.as_str()));
        }
    }
    map
}

static META_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("meta tag regex"));

/// `content` of the first `<meta>` whose `property` or `name` equals `key`.
pub(crate) fn meta_content(html: &str, key: &str) -> Option<String> {
    for tag in META_RE.find_iter(html) {
        let map = attrs(tag.as_str());
        let matches = map
            .get("property")
            .or_else(|| map.get("name"))
            .map(|value| value.eq_ignore_ascii_case(key))
            .unwrap_or(false);
        if !matches {
            continue;
        }
        if let Some(content) = map.get("content") {
            let content = content.trim();
            if !content.is_empty() {
                return Some(content.to_string());
            }
        }
    }
    None
}

/// Parse the JSON body of `<script id="...">…</script>`.
pub(crate) fn script_json(html: &str, id: &str) -> Option<Value> {
    let pattern = format!(
        r#"(?is)<script\b[^>]*\bid\s*=\s*["']{}["'][^>]*>(.*?)</script>"#,
        regex::escape(id)
    );
    let regex = Regex::new(&pattern).ok()?;
    let raw = regex.captures(html)?.get(1)?.as_str();
    serde_json::from_str(raw.trim()).ok()
}

/// Path extension of a URL, lower-cased (`None` for extension-less paths).
pub(crate) fn path_ext(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let name = parsed.path_segments()?.next_back()?;
    let (_, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    (!ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric()))
        .then_some(ext)
}

/// Audio extension named by a `Content-Type` header.
pub(crate) fn audio_ext(content_type: Option<&str>) -> Option<&'static str> {
    let content_type = content_type?.to_ascii_lowercase();
    let family = content_type.split(';').next()?.trim();
    match family {
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/aac" | "audio/aacp" => Some("aac"),
        "audio/mp4" | "audio/x-m4a" | "audio/m4a" => Some("m4a"),
        "audio/ogg" | "application/ogg" => Some("ogg"),
        "audio/opus" => Some("opus"),
        "audio/flac" | "audio/x-flac" => Some("flac"),
        _ => None,
    }
}

/// Codec name for an audio container extension.
pub(crate) fn audio_codec(ext: &str) -> &'static str {
    match ext {
        "m4a" | "aac" => "aac",
        "ogg" => "vorbis",
        "opus" => "opus",
        "flac" => "flac",
        "wav" => "pcm",
        _ => "mp3",
    }
}

/// Best-effort HEAD: resolve the final URL's extension or, failing that, the
/// `Content-Type` audio family. Used by podcast players that redirect.
pub(crate) fn head_ext(ctx: &Ctx, url: &str) -> Option<String> {
    let response = ctx.agent.head(url).call().ok()?;
    let content_type = response.header("content-type").map(str::to_string);
    let final_url = response.get_url().to_string();
    path_ext(&final_url).or_else(|| audio_ext(content_type.as_deref()).map(str::to_string))
}

/// Remove a URL query and fragment, matching `update_url(query=None)`.
pub(crate) fn without_query(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            parsed.set_query(None);
            parsed.set_fragment(None);
            parsed.to_string()
        }
        Err(_) => url.to_string(),
    }
}

static TRACKING_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?ix)^(?:
            (?:dts|www)\.podtrac\.com/(?:pts/)?redirect\.[0-9a-z]{3,4}/|
            podtrac\.com/(?:pts/)?redirect\.[0-9a-z]{3,4}/|
            pscrb\.fm/rss/p/|
            chtbl\.com/track(?:/[^/.]+)?/|
            play\.podtrac\.com(?:/[^/.]+)?/|
            chrt\.fm/track(?:/[^/.]+)?/|
            mgln\.ai/e(?:/[^/.]+)?/|
            flex\.acast\.com/|
            pd(?:cn\.co|st\.fm)/e/|
            [0-9]\.gum\.fm/
        )",
    )
    .expect("podcast tracking prefix regex")
});

/// Strip podcast analytics prefixes (`podtrac`, `pscrb`, `chrt`, …).
pub(crate) fn clean_podcast_url(url: &str) -> String {
    let (scheme, rest) = match url.split_once("://") {
        Some((scheme, rest)) => (format!("{scheme}://"), rest),
        None => (String::new(), url),
    };
    let mut rest = rest.to_string();
    for _ in 0..4 {
        let stripped = TRACKING_RE.replace(&rest, "").into_owned();
        if stripped == rest {
            break;
        }
        rest = stripped;
    }
    format!("{scheme}{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert_eq!(extractors.len(), 9);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        for key in [
            "art19",
            "iheartradio",
            "mixlr",
            "mixlr:recording",
            "omnyfm",
            "palcomp3",
            "sverigesradio",
            "substack",
            "theguardian:podcast",
        ] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn attributes_handle_both_quote_styles() {
        let map = attrs(r#"<div class="a b" data-x='1' hidden data-source="u">"#);
        assert_eq!(map.get("class").map(String::as_str), Some("a b"));
        assert_eq!(map.get("data-x").map(String::as_str), Some("1"));
        assert_eq!(map.get("data-source").map(String::as_str), Some("u"));
        assert!(!map.contains_key("hidden"));
    }

    #[test]
    fn meta_content_reads_property_and_name() {
        let html = r#"<meta content="A &amp; B" property="og:title">
            <meta name="author" content="Someone">"#;
        assert_eq!(meta_content(html, "og:title").as_deref(), Some("A & B"));
        assert_eq!(meta_content(html, "author").as_deref(), Some("Someone"));
        assert!(meta_content(html, "twitter:title").is_none());
    }

    #[test]
    fn script_json_reads_next_data() {
        let html = r#"<script id="__NEXT_DATA__" type="application/json">{"a": 1}</script>"#;
        assert_eq!(script_json(html, "__NEXT_DATA__").unwrap()["a"], 1);
        assert!(script_json(html, "missing").is_none());
    }

    #[test]
    fn extensions_and_codecs() {
        assert_eq!(
            path_ext("https://x.test/a/b.mp3?t=1").as_deref(),
            Some("mp3")
        );
        assert_eq!(path_ext("https://x.test/src"), None);
        assert_eq!(audio_ext(Some("audio/mpeg; charset=x")), Some("mp3"));
        assert_eq!(audio_ext(Some("audio/mp4")), Some("m4a"));
        assert_eq!(audio_ext(Some("text/html")), None);
        assert_eq!(audio_codec("m4a"), "aac");
        assert_eq!(audio_codec("mp3"), "mp3");
    }

    #[test]
    fn tracking_prefixes_are_removed() {
        assert_eq!(
            clean_podcast_url(
                "https://podtrac.com/pts/redirect.mp3/pscrb.fm/rss/p/traffic.omny.fm/x/audio.mp3?a=1"
            ),
            "https://traffic.omny.fm/x/audio.mp3?a=1"
        );
        assert_eq!(
            clean_podcast_url("https://www.podtrac.com/pts/redirect.mp3/cdn.test/a.mp3"),
            "https://cdn.test/a.mp3"
        );
        assert_eq!(
            clean_podcast_url("https://cdn.test/a.mp3"),
            "https://cdn.test/a.mp3"
        );
    }

    #[test]
    fn query_is_dropped() {
        assert_eq!(
            without_query("https://x.test/a.jpg?t=1&size=Medium#f"),
            "https://x.test/a.jpg"
        );
    }
}
