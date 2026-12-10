//! Batch 16 of site-specific extractors: education, public archives and
//! community media.
//!
//! Like [`crate::extractor::sites`], every module ports one upstream yt-dlp
//! extractor (cited in the module header) and keeps HTTP-independent parsing in
//! pure functions so it can be tested against an inline fixture.
//!
//! Only endpoints that answer with plain JSON/HTML and direct media URLs (or
//! manifests, which the engine downloads itself) are included.
//!
//! Batch notes — candidates that were read upstream and deliberately skipped:
//!
//! - **FrontendMasters** (`frontendmasters.py`): the course JSON at
//!   `api.frontendmasters.com/v1/kabuki/courses/{course}` is public, but
//!   `/video/{id}/source` answers `403` without an account session, and every
//!   upstream test for the lesson and course extractors is marked
//!   `skip: Requires FrontendMasters account credentials`. A parser that only
//!   reads the course page would always fail at the source request.
//! - **MIT** (`mit.py`): `techtv.mit.edu/videos/{id}` now answers `404` (the
//!   TechTV service is gone), and `ocw.mit.edu` was rebuilt as a Hugo site whose
//!   course pages no longer contain the `ocw_embed_chapter_media` call or a
//!   YouTube iframe that `OCWMITIE` reads.
//! - **Library of Congress** (`libraryofcongress.py`): `loc.gov` answers a
//!   Cloudflare "Just a moment..." challenge (`403`) to every plain HTTP client,
//!   and `media.loc.gov/services/v1/media` answers `404` ("Record Not Found")
//!   for the ids used by the upstream tests, so neither the page nor the media
//!   API can be read without a browser.
//! - **Egghead courses** (`egghead.py`): `EggheadCourseIE` is a playlist, and
//!   the media model has no playlist entries. The lesson extractor is ported.
//! - **NFB series** (`nfb.py`): `/series/.../seasonN/episodeN/` now `302`s to
//!   the series page, which carries no player. Film pages and their
//!   `/embed/player/` page still expose the manifest, so only films are ported.
//! - **ViMP playlists** (`videocampus_sachsen.py`): album/category/channel/tag
//!   URLs are paginated playlists; only the single-video extractor is ported.
//!
//! Registration note: Wikimedia Commons file pages end in a media extension
//! (`.webm`, `.ogv`), so this batch must be registered **before**
//! `DirectExtractor`, exactly like `sites9` for Dropbox links. If it is appended
//! after `direct`, every Commons URL is claimed by the direct extractor and the
//! page is treated as the media file.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::html_unescape;
use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod ccc;
pub mod egghead;
pub mod nfb;
pub mod videocampus_sachsen;
pub mod webofstories;
pub mod wikimedia;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(ccc::CccExtractor),
        Box::new(egghead::EggheadLessonExtractor),
        Box::new(nfb::NfbExtractor),
        Box::new(videocampus_sachsen::VimpExtractor),
        Box::new(webofstories::WebOfStoriesExtractor),
        Box::new(wikimedia::WikimediaExtractor),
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

/// Lowercase file extension of the URL path, ignoring query and fragment.
pub(crate) fn ext_from_url(url: &str, default: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let ext = path.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    let ext = ext.to_ascii_lowercase();
    if !ext.is_empty() && ext.len() <= 5 && ext.chars().all(|ch| ch.is_ascii_alphanumeric()) {
        ext
    } else {
        default.to_string()
    }
}

static META_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("meta regex"));
static NUM_ENTITY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"&#(x[0-9A-Fa-f]+|[0-9]+);").expect("numeric entity regex"));
static NAMED_ENTITY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"&([A-Za-z][A-Za-z0-9]+);").expect("named entity regex"));

/// Decode the HTML entities that appear in meta values, including numeric ones
/// (`&#x27;`, `&#34;`) and the accented Latin-1 names common in the European
/// portals of this batch.
pub(crate) fn decode_entities(input: &str) -> String {
    let decoded = NUM_ENTITY_RE
        .replace_all(&html_unescape(input), |captures: &regex::Captures| {
            let raw = &captures[1];
            let code = if let Some(hex) = raw.strip_prefix('x') {
                u32::from_str_radix(hex, 16).ok()
            } else {
                raw.parse::<u32>().ok()
            };
            code.and_then(char::from_u32)
                .map(|ch| ch.to_string())
                .unwrap_or_else(|| captures[0].to_string())
        })
        .into_owned();
    NAMED_ENTITY_RE
        .replace_all(&decoded, |captures: &regex::Captures| {
            named_entity(&captures[1])
                .map(|ch| ch.to_string())
                .unwrap_or_else(|| captures[0].to_string())
        })
        .into_owned()
}

fn named_entity(name: &str) -> Option<char> {
    Some(match name {
        "auml" => 'ä',
        "ouml" => 'ö',
        "uuml" => 'ü',
        "Auml" => 'Ä',
        "Ouml" => 'Ö',
        "Uuml" => 'Ü',
        "szlig" => 'ß',
        "eacute" => 'é',
        "egrave" => 'è',
        "ecirc" => 'ê',
        "agrave" => 'à',
        "acirc" => 'â',
        "aacute" => 'á',
        "ccedil" => 'ç',
        "icirc" => 'î',
        "iacute" => 'í',
        "ocirc" => 'ô',
        "oacute" => 'ó',
        "ugrave" => 'ù',
        "ucirc" => 'û',
        "uacute" => 'ú',
        "ntilde" => 'ñ',
        "Eacute" => 'É',
        "Agrave" => 'À',
        "Ccedil" => 'Ç',
        "hellip" => '…',
        "ndash" => '–',
        "mdash" => '—',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "frac12" => '½',
        "middot" => '·',
        "times" => '×',
        "euro" => '€',
        "deg" => '°',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        _ => return None,
    })
}

/// Value of the first `<meta>` tag whose `name`/`property` matches one of
/// `keys` (case-insensitive), with entities decoded.
pub(crate) fn meta_content(html: &str, keys: &[&str]) -> Option<String> {
    for tag in META_RE.find_iter(html).map(|matched| matched.as_str()) {
        let Some(key) = attr_value(tag, "property").or_else(|| attr_value(tag, "name")) else {
            continue;
        };
        if keys.iter().any(|wanted| key.eq_ignore_ascii_case(wanted)) {
            if let Some(content) = attr_value(tag, "content") {
                let content = decode_entities(&content).trim().to_string();
                if !content.is_empty() {
                    return Some(content);
                }
            }
        }
    }
    None
}

/// Value of one HTML attribute, accepting single or double quotes.
fn attr_value(tag: &str, name: &str) -> Option<String> {
    let pattern = format!(r#"(?is)\b{name}\s*=\s*(?:"([^"]*)"|'([^']*)')"#);
    let regex = Regex::new(&pattern).ok()?;
    let captures = regex.captures(tag)?;
    captures
        .get(1)
        .or_else(|| captures.get(2))
        .map(|value| value.as_str().to_string())
}

/// Percent-decode a URL path segment as UTF-8 (invalid escapes are kept).
pub(crate) fn percent_decode(input: &str) -> String {
    let mut bytes = Vec::with_capacity(input.len());
    let raw = input.as_bytes();
    let mut index = 0;
    while index < raw.len() {
        if raw[index] == b'%'
            && index + 2 < raw.len()
            && raw[index + 1].is_ascii_hexdigit()
            && raw[index + 2].is_ascii_hexdigit()
        {
            let hex = &input[index + 1..index + 3];
            if let Ok(byte) = u8::from_str_radix(hex, 16) {
                bytes.push(byte);
                index += 3;
                continue;
            }
        }
        bytes.push(raw[index]);
        index += 1;
    }
    String::from_utf8_lossy(&bytes).into_owned()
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
            "ccc",
            "egghead:lesson",
            "nfb",
            "vimp",
            "webofstories",
            "wikimedia",
        ] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn meta_content_accepts_name_and_property() {
        let html = r#"<meta property='og:title' content='A &amp; B' />
            <meta name="description" content="&#x27;quoted&#x27;" />"#;
        assert_eq!(meta_content(html, &["og:title"]).as_deref(), Some("A & B"));
        assert_eq!(
            meta_content(html, &["description"]).as_deref(),
            Some("'quoted'")
        );
        assert!(meta_content(html, &["missing"]).is_none());
    }

    #[test]
    fn ext_from_url_ignores_query() {
        assert_eq!(ext_from_url("https://x.test/a.webm?x=1.mp4", "mp4"), "webm");
        assert_eq!(ext_from_url("https://x.test/a", "mp4"), "mp4");
    }

    #[test]
    fn percent_decode_handles_utf8() {
        assert_eq!(
            percent_decode("Two-toed_sloth_%E4%BA%8C"),
            "Two-toed_sloth_二"
        );
        assert_eq!(percent_decode("100%"), "100%");
    }
}
