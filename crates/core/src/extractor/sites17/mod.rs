//! Batch 17 of site-specific extractors: regional television.
//!
//! Like [`crate::extractor::sites`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps the parse step in a pure
//! function so it can be tested against an inline fixture offline.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs (or
//! HLS/DASH manifests, which the engine downloads itself) are included.
//!
//! Batch notes - candidates that were read upstream and deliberately skipped:
//!
//! - **Česká televize** (`ceskatelevize.py`): the player bootstrap endpoint
//!   `https://www.ceskatelevize.cz/v-api/iframe-hash/` now answers `410 Gone`,
//!   and current pages no longer contain the `getPlaylistUrl(...)` call the
//!   extractor parses. The redesigned site exposes its player through a new
//!   GraphQL API that would need a separate port.
//! - **Télé-Québec** (`telequebec.py`): `mnmedias.api.telequebec.tv` and
//!   `squat.api.telequebec.tv` no longer resolve (NXDOMAIN),
//!   `zonevideo.telequebec.tv/media/*` answers `404`, and the broadcaster has
//!   relaunched on `telequebec.tv` with a new CMS.
//! - **ERT WebTV embed** (`ertgr.py`, `ERTWebtvEmbedIE`): the
//!   `mediastream.ert.gr/vodedge/...` path derived from the `f=` parameter
//!   answers `404`, so the embed no longer has a playable endpoint.
//!
//! What remains are nine extractors over seven broadcasters: KiKA, LA7 Play,
//! RTÉ television and radio, TV5Unis (video id and series slug), RTVCPlay,
//! TV 2 Denmark's regional sites and ERTFLIX VOD.

use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod ertflix;
pub mod kika;
pub mod la7;
pub mod rte;
pub mod rtvcplay;
pub mod tv2dk;
pub mod tv5unis;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(ertflix::ErtFlixExtractor),
        Box::new(kika::KikaExtractor),
        Box::new(la7::La7Extractor),
        Box::new(rte::RteExtractor),
        Box::new(rte::RteRadioExtractor),
        Box::new(rtvcplay::RtvcPlayExtractor),
        Box::new(tv2dk::Tv2DkExtractor),
        Box::new(tv5unis::Tv5UnisVideoExtractor),
        Box::new(tv5unis::Tv5UnisExtractor),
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

/// POST a JSON document with extra request headers and parse the JSON reply.
pub(crate) fn post_json(
    ctx: &Ctx,
    url: &str,
    body: &Value,
    headers: &[(&str, &str)],
    what: &str,
) -> Result<Value, Error> {
    let mut request = ctx.agent.post(url).set("Accept", "application/json");
    for (name, value) in headers {
        request = request.set(name, value);
    }
    let response = request
        .send_string(&body.to_string())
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

/// Lowercase extension of a URL path, ignoring query and fragment.
pub(crate) fn url_ext(url: &str) -> Option<String> {
    let path = url.split(['?', '#']).next()?;
    let name = path.rsplit('/').next()?;
    let (_, ext) = name.rsplit_once('.')?;
    (!ext.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// Query string with `application/x-www-form-urlencoded` escaping.
pub(crate) fn query_string(pairs: &[(&str, &str)]) -> String {
    let mut serializer = url::form_urlencoded::Serializer::new(String::new());
    for (name, value) in pairs {
        serializer.append_pair(name, value);
    }
    serializer.finish()
}

/// URL-safe base64 without padding, as used by the LA7 GraphQL path segment.
pub(crate) fn base64_url(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let a = chunk[0] as u32;
        let b = chunk.get(1).copied().unwrap_or(0) as u32;
        let c = chunk.get(2).copied().unwrap_or(0) as u32;
        let bits = (a << 16) | (b << 8) | c;
        out.push(ALPHABET[(bits >> 18) as usize & 0x3f] as char);
        out.push(ALPHABET[(bits >> 12) as usize & 0x3f] as char);
        if chunk.len() > 1 {
            out.push(ALPHABET[(bits >> 6) as usize & 0x3f] as char);
        }
        if chunk.len() > 2 {
            out.push(ALPHABET[bits as usize & 0x3f] as char);
        }
    }
    out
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
            "ertflix",
            "kika",
            "la7",
            "rte",
            "rte:radio",
            "rtvcplay",
            "tv2dk",
            "tv5unis",
            "tv5unis:video",
        ] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn base64_url_matches_urlsafe_without_padding() {
        assert_eq!(base64_url(b"hello"), "aGVsbG8");
        assert_eq!(base64_url(b"a"), "YQ");
        assert_eq!(base64_url(b"ab"), "YWI");
        assert_eq!(base64_url(br#"{"path": "/x"}"#), "eyJwYXRoIjogIi94In0");
    }

    #[test]
    fn query_string_escapes_values() {
        assert_eq!(query_string(&[("a", "b c")]), "a=b+c");
        assert_eq!(
            query_string(&[("$headers", "{\"x\":1}")]),
            "%24headers=%7B%22x%22%3A1%7D"
        );
    }

    #[test]
    fn url_ext_ignores_query() {
        assert_eq!(
            url_ext("https://x.test/a/b.M3U8?x=1").as_deref(),
            Some("m3u8")
        );
        assert_eq!(url_ext("https://x.test/a/b"), None);
    }
}
