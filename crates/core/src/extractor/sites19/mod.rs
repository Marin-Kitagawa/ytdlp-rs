//! Batch 19 of site-specific extractors: Asia-Pacific broadcasters plus a
//! Russian news archive and a Slovak video archive.
//!
//! Every module ports one upstream yt-dlp extractor (cited in the module
//! header) and keeps the parse step in a pure function so it can be tested
//! against an inline fixture offline.
//!
//! Batch notes - candidates that were read upstream and deliberately skipped:
//!
//! - **9Now** (`ninenow.py`): upstream is a thin `url_transparent` wrapper
//!   around `BrightcoveNewIE`; the page is a Next.js 13 RSC stream and the
//!   Brightcove account is geo-locked to AU. Porting it means shipping a
//!   second, generic Brightcove extractor, which is out of scope for this
//!   batch.
//! - **FPT Play** (`fptplay.py`): every stream request carries an `st` token
//!   derived from a hard-coded secret (`WEBv6Dkdsad90dasdjlALDDDS`) plus a
//!   timestamp. Request signing is out of scope.
//! - **VTVgo** (`vtv.py`, `VTVGoIE`): `vtvgo.vn` now answers with a client-side
//!   Next.js shell; the `link`/`addPlayer` markup the extractor greps no longer
//!   exists in the HTML and there is no server-rendered m3u8.
//! - **Life.ru** (`lifenews.py`): `LifeEmbedIE` is gone the other way - every
//!   `embed.life.ru` player answers "Видео недоступно для проигрывания" (the
//!   old `options = {...}` player JSON has been replaced by a static "video
//!   unavailable" page), and current articles embed those dead players.
//! - **First Channel VOD** (`firsttv.py`, `FirstTVIE`): the watch pages are now
//!   a React app with no `data-playlist-url` and no media markup at all; the
//!   content is fetched from `api.1tv.ru` by client-side code. The live
//!   extractor from the same module is ported below.
//! - **TVC articles** (`tvc.py`, `TVCArticleIE`): article pages no longer carry
//!   an `og:video`, so there is no route into the still-working player JSON.
//!
//! What remains are six extractors over six sites: TVC's player JSON, VTV.vn,
//! NTV.ru, the First Channel live stream, Mojevideo.sk and LiTV.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{html_unescape, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::Format;
use crate::Error;

pub mod firsttv;
pub mod litv;
pub mod mojevideo;
pub mod ntvru;
pub mod tvc;
pub mod vtv;

/// Every extractor added by this batch.
pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(firsttv::FirstTvLiveExtractor),
        Box::new(litv::LitvExtractor),
        Box::new(mojevideo::MojevideoExtractor),
        Box::new(ntvru::NtvRuExtractor),
        Box::new(tvc::TvcExtractor),
        Box::new(vtv::VtvExtractor),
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
pub(crate) fn post_json(ctx: &Ctx, url: &str, body: &str, what: &str) -> Result<Value, Error> {
    let response = ctx
        .agent
        .post(url)
        .set("Accept", "application/json, text/plain, */*")
        .set("Content-Type", "application/json")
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

/// Text content of the first `<meta>` tag whose `property` (or, failing that,
/// `name`) equals `key`.
pub(crate) fn meta_content(html: &str, key: &str) -> Option<String> {
    for tag in META_TAG_RE.find_iter(html) {
        let tag = tag.as_str();
        let name = tag_attribute(tag, "property").or_else(|| tag_attribute(tag, "name"));
        if name.as_deref() != Some(key) {
            continue;
        }
        if let Some(content) = tag_attribute(tag, "content") {
            let content = html_unescape(&content);
            let content = content.trim();
            if !content.is_empty() {
                return Some(content.to_string());
            }
        }
    }
    None
}

/// Every start tag in `html` whose `class` attribute contains `class`.
pub(crate) fn tags_with_class<'a>(html: &'a str, class: &str) -> Vec<&'a str> {
    TAG_RE
        .find_iter(html)
        .map(|tag| tag.as_str())
        .filter(|tag| {
            tag_attribute(tag, "class")
                .map(|value| value.split_whitespace().any(|token| token == class))
                .unwrap_or(false)
        })
        .collect()
}

/// Value of one attribute inside a start tag. Handles double quotes, single
/// quotes and unquoted values, and ignores attributes whose name merely ends
/// with `name` (e.g. `data-name` when looking for `name`).
pub(crate) fn tag_attribute(tag: &str, name: &str) -> Option<String> {
    let bytes = tag.as_bytes();
    let mut offset = 0usize;
    while let Some(found) = tag[offset..].find(name) {
        let start = offset + found;
        offset = start + name.len();

        let boundary = start
            .checked_sub(1)
            .and_then(|index| bytes.get(index))
            .map(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'<'))
            .unwrap_or(false);
        if !boundary {
            continue;
        }

        let mut index = start + name.len();
        while matches!(
            bytes.get(index),
            Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
        ) {
            index += 1;
        }
        if bytes.get(index) != Some(&b'=') {
            continue;
        }
        index += 1;
        while matches!(
            bytes.get(index),
            Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
        ) {
            index += 1;
        }

        match bytes.get(index) {
            Some(&quote) if quote == b'"' || quote == b'\'' => {
                let rest = &tag[index + 1..];
                return rest.find(quote as char).map(|end| rest[..end].to_string());
            }
            Some(_) => {
                let rest = &tag[index..];
                let end = rest
                    .find(|ch: char| ch.is_whitespace() || ch == '>')
                    .unwrap_or(rest.len());
                return Some(rest[..end].to_string());
            }
            None => return None,
        }
    }
    None
}

/// Text of the page's `<title>` element, unescaped and trimmed.
pub(crate) fn page_title(html: &str) -> Option<String> {
    let raw = TITLE_RE.captures(html)?.get(1)?.as_str();
    let title = strip_html(raw);
    (!title.is_empty()).then_some(title)
}

static META_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("meta tag regex"));
static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title regex"));
static TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<[a-zA-Z][^>]*>").expect("start tag regex"));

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
        for key in ["1tv:live", "litv", "mojevideo", "ntvru", "tvc", "vtv"] {
            assert!(keys.contains(&key), "missing key {key}");
        }
    }

    #[test]
    fn tag_attribute_reads_quoted_and_bare_values() {
        let tag = r#"<meta property="og:title" content='A &amp; B' data-x=1>"#;
        assert_eq!(tag_attribute(tag, "property").as_deref(), Some("og:title"));
        assert_eq!(tag_attribute(tag, "content").as_deref(), Some("A &amp; B"));
        assert_eq!(tag_attribute(tag, "data-x").as_deref(), Some("1"));
        assert_eq!(tag_attribute(tag, "title"), None);
        assert_eq!(tag_attribute(tag, "og:title"), None);
    }

    #[test]
    fn meta_content_matches_property_or_name() {
        let html = r#"<html><head>
            <meta content="first" name="og:description">
            <meta property="og:title" content="A &amp; B">
        </head></html>"#;
        assert_eq!(meta_content(html, "og:title").as_deref(), Some("A & B"));
        assert_eq!(
            meta_content(html, "og:description").as_deref(),
            Some("first")
        );
        assert_eq!(meta_content(html, "og:image"), None);
    }

    #[test]
    fn tags_with_class_scopes_by_token() {
        let html = r#"<div class="VCSortableInPreviewMode video" data-vid="1"></div>
            <div class="VCSortableInPreviewMode-extra" data-vid="2"></div>"#;
        let tags = tags_with_class(html, "VCSortableInPreviewMode");
        assert_eq!(tags.len(), 1);
        assert_eq!(tag_attribute(tags[0], "data-vid").as_deref(), Some("1"));
    }
}
