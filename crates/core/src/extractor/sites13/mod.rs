//! Batch 13 of site-specific extractors: news and current affairs.
//!
//! Every module ports one upstream yt-dlp extractor (cited in the module
//! header) and keeps the parse step in a pure function so it can be tested
//! against an inline fixture offline.
//!
//! The engine's [`Info`](crate::model::Info) model is single-video. Upstream
//! playlist extractors in this batch are therefore reduced to their first
//! entry, which the module headers call out; the podcast/collection pages
//! themselves (NPR stories, CTV News bins, Le Figaro section lists, RT News
//! pages with several clips) are not represented as playlists.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **RT News** (`rtnews.py`): `RTNewsIE` is playlist-only and its
//!   `cdnv.rt.com` media host is retired — current articles carry two or three
//!   distinct clips under `mf.b37mrtl.ru`. `rtd.rt.com` now redirects to
//!   `en.rtdoc.tv`, whose player no longer exposes the `'Med': [...]` block,
//!   and `ruptly.tv` no longer resolves from here. Nothing left to port.
//! - **CTV News** (`ctvnews.py`): every URL family delegates to
//!   `NineCNineMediaIE` (`9c9media:ctvnews_web:{clip_id}`), an authenticated
//!   platform API that is not part of this batch.
//! - **ABC News stories** (`abcnews.py`, `AbcNewsIE`): the story payload no
//!   longer has the `everscroll` list upstream indexes, and `featuredVideo`
//!   lost its `video.feed` reference (upstream now fails with
//!   `KeyError('everscroll')`). Only the AMP video feed is ported.
//! - **NPR** (`npr.py`): `api.npr.org/query` answers `403 Access Denied`
//!   (Akamai) for the documented key from this host, so the story API cannot
//!   be verified; the extractor is also playlist-only.
//! - **Seznam Zpravy** (`seznamzpravy.py`): the `/iframe/player` endpoint used
//!   by both extractors returns 404. Current articles inline signed
//!   `sdn.cz` URLs for several unrelated clips, with no single-video mapping.
//! - **Le Figaro sections** (`lefigaro.py`, `LeFigaroVideoSectionIE`): a
//!   GraphQL paged playlist; only the embed player is ported.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{html_unescape, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod abcnews;
pub mod amp;
pub mod dvtv;
pub mod foxnews;
pub mod lefigaro;
pub mod n1;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(abcnews::AbcNewsVideoExtractor),
        Box::new(dvtv::DvtvExtractor),
        Box::new(foxnews::FoxNewsExtractor),
        Box::new(foxnews::FoxNewsVideoExtractor),
        Box::new(foxnews::FoxNewsArticleExtractor),
        Box::new(lefigaro::LeFigaroVideoExtractor),
        Box::new(n1::N1InfoAssetExtractor),
        Box::new(n1::N1InfoArticleExtractor),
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

static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title regex"));

/// Text of the page's `<title>` element, unescaped and trimmed.
pub(crate) fn page_title(html: &str) -> Option<String> {
    let raw = TITLE_RE.captures(html)?.get(1)?.as_str();
    let title = strip_html(raw);
    (!title.is_empty()).then_some(title)
}

static META_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("meta tag"));
static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)([a-z:_-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("attribute regex")
});

/// `content` of the first `<meta>` tag whose `property`/`name`/`itemprop`
/// attribute equals `key` (case-insensitive), decoded for HTML entities.
pub(crate) fn meta_content(html: &str, key: &str) -> Option<String> {
    for tag in META_TAG_RE.find_iter(html) {
        let mut key_attr: Option<String> = None;
        let mut content: Option<String> = None;
        for capture in ATTR_RE.captures_iter(tag.as_str()) {
            let name = capture[1].to_ascii_lowercase();
            let value = capture
                .get(2)
                .or_else(|| capture.get(3))
                .map(|value| value.as_str())
                .unwrap_or_default();
            match name.as_str() {
                "property" | "name" | "itemprop" => {
                    if key_attr.is_none() {
                        key_attr = Some(value.to_string());
                    }
                }
                "content" => content = Some(value.to_string()),
                _ => {}
            }
        }
        if key_attr
            .as_deref()
            .map(|name| name.eq_ignore_ascii_case(key))
            .unwrap_or(false)
        {
            if let Some(content) = content {
                let content = html_unescape(&content).trim().to_string();
                if !content.is_empty() {
                    return Some(content);
                }
            }
        }
    }
    None
}

/// First value of one query parameter, percent-decoded.
pub(crate) fn query_param(input: &str, key: &str) -> Option<String> {
    url::Url::parse(input)
        .ok()?
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

/// Lowercase extension of a media URL, ignoring the query and fragment.
pub(crate) fn url_ext(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let name = path.rsplit('/').next()?;
    let (_, ext) = name.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    (!ext.is_empty() && ext.len() <= 5 && ext.chars().all(|c| c.is_ascii_alphanumeric()))
        .then_some(ext)
}

/// Map a MIME type onto a container extension (`None` for unknown types).
pub(crate) fn mime_ext(mime: &str) -> Option<&'static str> {
    match mime.trim().to_ascii_lowercase().as_str() {
        "video/mp4" | "application/mp4" => Some("mp4"),
        "video/webm" => Some("webm"),
        "video/x-flv" => Some("flv"),
        "video/f4m" | "application/f4m" => Some("f4m"),
        "application/x-mpegurl" | "application/vnd.apple.mpegurl" | "audio/x-mpegurl" => {
            Some("m3u8")
        }
        "application/dash+xml" => Some("mpd"),
        "audio/mpeg" | "audio/mp3" => Some("mp3"),
        "audio/mp4" | "audio/m4a" => Some("m4a"),
        "audio/ogg" => Some("ogg"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert_eq!(extractors.len(), 8);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        for key in [
            "abcnews:video",
            "dvtv",
            "foxnews",
            "foxnews:article",
            "foxnews:video",
            "lefigaro",
            "n1:article",
            "n1:asset",
        ] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn meta_content_reads_either_attribute_order() {
        assert_eq!(
            meta_content(
                r#"<meta property="og:title" content="A &amp; B" />"#,
                "og:title"
            )
            .as_deref(),
            Some("A & B")
        );
        assert_eq!(
            meta_content(
                r#"<meta content="x" name="twitter:title">"#,
                "twitter:title"
            )
            .as_deref(),
            Some("x")
        );
        assert_eq!(
            meta_content(
                r#"<meta itemprop='contentUrl' content='https://x/1.mp4'>"#,
                "contentUrl"
            )
            .as_deref(),
            Some("https://x/1.mp4")
        );
        assert!(meta_content("<meta charset=\"utf-8\">", "og:title").is_none());
    }

    #[test]
    fn extensions_and_titles() {
        assert_eq!(url_ext("https://x/a/b.MP4?token=1").as_deref(), Some("mp4"));
        assert_eq!(url_ext("https://x/a/b"), None);
        assert_eq!(mime_ext("application/x-mpegURL"), Some("m3u8"));
        assert_eq!(
            page_title("<html><title> A &amp; B </title></html>").as_deref(),
            Some("A & B")
        );
    }
}
