//! Batch 12 of site-specific extractors: public broadcasters.
//!
//! Like [`crate::extractor::sites`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps the parse step in a pure
//! function so it can be tested against an inline fixture offline.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs (or
//! HLS manifests, which the engine downloads itself) are included. Signatures,
//! PO tokens, DRM, login and sites that require JavaScript execution are
//! deliberately out of scope.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **C-SPAN** (`cspan.py`): every request, including the AJAX player and the
//!   Flash XML endpoint, is answered `403 ERROR ... Request blocked` by the
//!   CloudFront distribution. Both `CSpanIE` and `CSpanCongressIE` are
//!   unreachable from a non-browser client.
//! - **MDR** (`mdr.py`): current `mdr.de` pages embed the ARD player config
//!   (`data-component="ardpl"`); the `-avCustom.xml` / `playerXml` markup the
//!   extractor searches for is gone. `MDRIE` therefore has no data URL on live
//!   pages.
//! - **RÚV Sarpurinn** (`ruv.py`, `RuvIE`): `ruv.is/sarpurinn/...` now
//!   redirects to the `sjonvarp` shell and the `video.src` assignment is gone.
//!   The spila sub-extractor still works (see `ruv.rs`).
//! - **UR Play** (`urplay.py`): `urplay.se` is behind a Cloudflare
//!   "Just a moment..." JavaScript challenge and the media API answers
//!   `403 restricted_to_sweden_only`. Porting would mean a parser that always
//!   errors from this host.
//!
//! What remains are seven working extractors over six broadcasters: TVW
//! (video and live channels), bpb, phoenix, RÚV spila, Yle Areena and S4C.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::html_unescape;
use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod bpb;
pub mod phoenix;
pub mod ruv;
pub mod s4c;
pub mod tvw;
pub mod yle_areena;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(tvw::TvwExtractor),
        Box::new(tvw::TvwTvChannelsExtractor),
        Box::new(bpb::BpbExtractor),
        Box::new(phoenix::PhoenixExtractor),
        Box::new(ruv::RuvSpilaExtractor),
        Box::new(yle_areena::YleAreenaExtractor),
        Box::new(s4c::S4cExtractor),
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

/// POST a JSON body with extra request headers and parse a JSON response.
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
static META_CONTENT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)\bcontent\s*=\s*("([^"]*)"|'([^']*)')"#).expect("content regex")
});
static META_KEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)\b(?:property|name|itemprop)\s*=\s*("([^"]*)"|'([^']*)')"#)
        .expect("meta key regex")
});
static NUMERIC_ENTITY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"&#(x?[0-9A-Fa-f]+);").expect("numeric entity regex"));

/// Decode the named entities the engine already knows plus numeric character
/// references (`&#038;`, `&#x26;`) and the common accented letters found on
/// the German broadcasters' pages.
pub(crate) fn decode_entities(input: &str) -> String {
    let named = html_unescape(input)
        .replace("&uuml;", "ü")
        .replace("&Uuml;", "Ü")
        .replace("&auml;", "ä")
        .replace("&Auml;", "Ä")
        .replace("&ouml;", "ö")
        .replace("&Ouml;", "Ö")
        .replace("&szlig;", "ß")
        .replace("&ndash;", "–")
        .replace("&mdash;", "—")
        .replace("&hellip;", "…");
    NUMERIC_ENTITY_RE
        .replace_all(&named, |captures: &regex::Captures<'_>| {
            let raw = &captures[1];
            let code = match raw.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16).ok(),
                None => raw.parse::<u32>().ok(),
            };
            code.and_then(char::from_u32)
                .map(|ch| ch.to_string())
                .unwrap_or_default()
        })
        .to_string()
}

/// `content` of the first `<meta>` element whose `name`, `property` or
/// `itemprop` equals `key`. Entities are decoded.
pub(crate) fn meta_content(html: &str, key: &str) -> Option<String> {
    for tag in META_TAG_RE.find_iter(html) {
        let tag = tag.as_str();
        let Some(name) = META_KEY_RE.captures(tag) else {
            continue;
        };
        let name = name
            .get(2)
            .or_else(|| name.get(3))
            .map(|value| value.as_str())
            .unwrap_or("");
        if !name.eq_ignore_ascii_case(key) {
            continue;
        }
        let Some(content) = META_CONTENT_RE.captures(tag) else {
            continue;
        };
        let content = content
            .get(2)
            .or_else(|| content.get(3))
            .map(|value| value.as_str())
            .unwrap_or("");
        let decoded = decode_entities(content).trim().to_string();
        return (!decoded.is_empty()).then_some(decoded);
    }
    None
}

/// Value of one attribute in a single HTML start tag. Both quoted and
/// unquoted values are accepted; entities are decoded.
pub(crate) fn html_attr(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    loop {
        let pos = rest.find(name)?;
        let before = rest[..pos].chars().next_back();
        let boundary = before.map_or(true, |ch| ch.is_whitespace() || ch == '<');
        let after = &rest[pos + name.len()..];
        if boundary {
            if let Some(after) = after.trim_start().strip_prefix('=') {
                let value = after.trim_start();
                let first = value.chars().next()?;
                if first == '"' || first == '\'' {
                    let inner = &value[1..];
                    let end = inner.find(first)?;
                    return Some(decode_entities(&inner[..end]));
                }
                let end = value
                    .find(|ch: char| ch.is_whitespace() || ch == '>')
                    .unwrap_or(value.len());
                return Some(decode_entities(&value[..end]));
            }
        }
        rest = &rest[pos + name.len()..];
    }
}

/// Remove an upstream-style suffix such as `" - TVW"`.
pub(crate) fn remove_end(value: &str, suffix: &str) -> String {
    value
        .trim()
        .strip_suffix(suffix)
        .map(str::trim_end)
        .unwrap_or_else(|| value.trim())
        .to_string()
}

/// Media extension from a URL path, ignoring query and fragment.
pub(crate) fn url_ext(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input).ok()?;
    let segment = parsed.path_segments()?.last()?;
    let ext = segment.rsplit_once('.')?.1;
    let ext = ext.to_ascii_lowercase();
    (!ext.is_empty() && ext.len() <= 5).then_some(ext)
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
            "bpb",
            "phoenix",
            "ruv:spila",
            "s4c",
            "tvw",
            "tvw:tvchannels",
            "yle_areena",
        ] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn meta_content_handles_attribute_order_and_entities() {
        let html = r#"<meta content="A &amp; B" property="og:title">"#;
        assert_eq!(meta_content(html, "og:title").as_deref(), Some("A & B"));
        let html = r#"<meta name="date" content="2023-06-21" />"#;
        assert_eq!(meta_content(html, "date").as_deref(), Some("2023-06-21"));
        assert!(meta_content("<meta name='x' content='y'>", "og:title").is_none());
    }

    #[test]
    fn url_ext_ignores_query_and_fragment() {
        assert_eq!(
            url_ext("https://x.test/a/b.mp3?x=1").as_deref(),
            Some("mp3")
        );
        assert_eq!(
            url_ext("https://x.test/a/b.m3u8#frag").as_deref(),
            Some("m3u8")
        );
        assert_eq!(url_ext("https://x.test/a/b").as_deref(), None);
    }

    #[test]
    fn remove_end_trims_suffix() {
        assert_eq!(remove_end("Title - TVW", " - TVW"), "Title");
        assert_eq!(remove_end("Title", " - TVW"), "Title");
    }
}
