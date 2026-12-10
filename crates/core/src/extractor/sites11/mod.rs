//! Batch 11 of site-specific extractors: sports, film and player-embed sites.
//!
//! Like [`crate::extractor::sites`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps the parse step in a pure
//! function so it can be tested against an inline fixture offline.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs (or
//! HLS manifests, which the engine downloads itself) are included.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **Bleacher Report** (`bleacherreport.py`): `api.bleacherreport.com`
//!   answers `500 Domain Not Found`, article pages 404, and the AMP feed at
//!   `vid.bleacherreport.com` answers 503. The site is no longer extractable.
//! - **AMP** (`amp.py`): this is a base class with no `_VALID_URL` of its own.
//!   Its only consumer in this batch (`BleacherReportCMSIE`) is dead, and the
//!   other consumers (ABC News, Fox News) belong to different modules.
//! - **R7** (`r7.py`): `player-api.r7.com` no longer resolves (NXDOMAIN), so
//!   both `R7IE` and `R7ArticleIE` have no upstream endpoint.
//! - **Mzaalo** (`mzaalo.py`): `mzaalo.com` now serves Eros Now, the
//!   `production.mzaalo.com` API host is unreachable and deep links 404.
//! - **WeVidi** (`wevidi.py`): `wevidi.net/watch/*` now 302s to YouTube; the
//!   player markup the extractor reads no longer exists.
//!
//! What remains are six working extractors over four sites: dctp.tv, NRL
//! Watch, ULIZA (player and portal) and CBS Sports (player embed and the
//! current `/watch/.../video/...` pages).

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod cbssports;
pub mod dctp;
pub mod nrl;
pub mod uliza;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(cbssports::CbsSportsEmbedExtractor),
        Box::new(cbssports::CbsSportsExtractor),
        Box::new(dctp::DctpTvExtractor),
        Box::new(nrl::NrlTvExtractor),
        Box::new(uliza::UlizaPlayerExtractor),
        Box::new(uliza::UlizaPortalExtractor),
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

/// First value of one query parameter, decoded.
pub(crate) fn query_param(input: &str, key: &str) -> Option<String> {
    url::Url::parse(input)
        .ok()?
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title regex"));

/// Text of the page's `<title>` element, unescaped and trimmed.
pub(crate) fn page_title(html: &str) -> Option<String> {
    let raw = TITLE_RE.captures(html)?.get(1)?.as_str();
    let title = crate::extractor::sites::strip_html(raw);
    (!title.is_empty()).then_some(title)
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
            "cbssports:embed",
            "cbssports",
            "dctp",
            "nrl",
            "uliza",
            "ulizaportal",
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
            query_param("https://x.test/a?name=a%20b", "name").as_deref(),
            Some("a b")
        );
        assert_eq!(query_param("https://x.test/a?name=", "name"), None);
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
