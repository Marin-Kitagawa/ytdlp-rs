//! Batch 15 of site-specific extractors: video hosts and player embeds.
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
//! - **CloudyCDN** (`cloudycdn.py`): every documented embed URL
//!   (`embed.cloudycdn.services/...`) now 302s to `/404`, the player API at
//!   `player.cloudycdn.services/player/{site}/media/{id}/` answers 404, and
//!   `cloudycdn.services` itself does not resolve. The site is retired.
//! - **ustudio** (`ustudio.py`): the legacy `v1.ustudio.com/embed/.../config.xml`
//!   host is NXDOMAIN and `app.ustudio.com/embed/.../config.json` answers 404;
//!   the current site is behind a Cloudflare challenge. No live endpoint.
//! - **Viidea** (`viidea.py`): videolectures.net now serves an Anubis
//!   proof-of-work challenge before the lecture page, so the `cfg` block cannot
//!   be read without executing JavaScript.
//!
//! What remains are seven extractors over six sites: bunny.net Stream embeds,
//! Glomex (video pages and iframe player), 3Q SDN, Videa, Stream.cz /
//! Televize Seznam and VidLii.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod bunnycdn;
pub mod glomex;
pub mod streamcz;
pub mod threeqsdn;
pub mod videa;
pub mod vidlii;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(bunnycdn::BunnyCdnExtractor),
        Box::new(glomex::GlomexExtractor),
        Box::new(glomex::GlomexEmbedExtractor),
        Box::new(threeqsdn::ThreeQSDNExtractor),
        Box::new(videa::VideaExtractor),
        Box::new(streamcz::StreamCzExtractor),
        Box::new(vidlii::VidLiiExtractor),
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

/// POST a JSON body and parse a JSON response.
pub(crate) fn post_json(
    ctx: &Ctx,
    url: &str,
    body: &str,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<Value, Error> {
    let mut request = ctx
        .agent
        .post(url)
        .set("Accept", "application/json")
        .set("Content-Type", "application/json");
    for (name, value) in headers {
        request = request.set(name, value);
    }
    let response = request
        .send_string(body)
        .map_err(|err| Error::NoMedia(format!("{what}: request for {url} failed: {err}")))?;
    let text = response.into_string().map_err(|err| {
        Error::NoMedia(format!("{what}: could not read the response body: {err}"))
    })?;
    serde_json::from_str(&text)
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

/// First value of one query parameter, decoded.
pub(crate) fn query_param(input: &str, key: &str) -> Option<String> {
    url::Url::parse(input)
        .ok()?
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

static META_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("meta tag regex"));
static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)([a-zA-Z:_-]+)\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("attr regex")
});
static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title regex"));

/// Text of the page's `<title>` element, unescaped and trimmed.
pub(crate) fn page_title(html: &str) -> Option<String> {
    let raw = TITLE_RE.captures(html)?.get(1)?.as_str();
    let title = crate::extractor::sites::strip_html(raw);
    (!title.is_empty()).then_some(title)
}

/// Content of the first `<meta>` tag whose `name` or `property` equals `key`.
pub(crate) fn meta_content(html: &str, key: &str) -> Option<String> {
    for tag in META_TAG_RE.find_iter(html) {
        let mut name = None;
        let mut content = None;
        for capture in ATTR_RE.captures_iter(tag.as_str()) {
            let attribute = capture.get(1)?.as_str().to_ascii_lowercase();
            let value = capture
                .get(2)
                .or_else(|| capture.get(3))
                .map(|value| crate::extractor::sites::html_unescape(value.as_str()))
                .unwrap_or_default();
            match attribute.as_str() {
                "name" | "property" => name = Some(value),
                "content" => content = Some(value),
                _ => {}
            }
        }
        if name.as_deref() == Some(key) {
            if let Some(content) = content {
                return Some(content);
            }
        }
    }
    None
}

/// `Some(joined)` when `base` resolves `href`, otherwise `None`; unlike
/// `absolute`, an empty value is allowed to fall back to `None`.
pub(crate) fn join_url(base: &str, href: &str) -> Option<String> {
    url::Url::parse(base)
        .ok()?
        .join(href)
        .ok()
        .map(|url| url.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_is_unique_and_named() {
        let extractors = all();
        assert_eq!(extractors.len(), 7);
        let mut keys: Vec<&str> = extractors.iter().map(|extractor| extractor.key()).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), extractors.len());
        for key in [
            "bunnycdn",
            "glomex",
            "glomex:embed",
            "3qsdn",
            "videa",
            "streamcz",
            "vidlii",
        ] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn query_param_decodes_once() {
        assert_eq!(
            query_param("https://x.test/a?name=foo&other=1", "name").as_deref(),
            Some("foo")
        );
        assert_eq!(
            query_param("https://x.test/a?v=a%20b", "v").as_deref(),
            Some("a b")
        );
        assert_eq!(query_param("https://x.test/a?v=", "v"), None);
    }

    #[test]
    fn meta_content_reads_name_property_and_entities() {
        let html = r#"<html><head>
          <meta content="" name="description"/>
          <meta property="og:title" content="A &amp; B" />
        </head></html>"#;
        assert_eq!(meta_content(html, "description").as_deref(), Some(""));
        assert_eq!(meta_content(html, "og:title").as_deref(), Some("A & B"));
        assert_eq!(meta_content(html, "missing"), None);
    }

    #[test]
    fn page_title_strips_markup_and_entities() {
        assert_eq!(
            page_title("<html><title> A &amp; B </title></html>").as_deref(),
            Some("A & B")
        );
        assert!(page_title("<html></html>").is_none());
    }
}
