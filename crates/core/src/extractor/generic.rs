//! Generic HTML extractor: OpenGraph, `<video>`/`<source>`, JSON-LD, and a
//! conservative scan for media URLs. This is the fallback every URL reaches
//! when no site-specific extractor claims it.

use std::collections::HashSet;

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::direct::{self, filename_from_url, is_audio_ext, is_media_url, protocol_for};
use crate::extractor::{Ctx, Extractor};
use crate::http;
use crate::model::{stable_id, Format, Info};
use crate::Error;

static META_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<meta\b[^>]*>").expect("meta regex"));
static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)([a-z_:][-a-z0-9_:.]*)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))"#)
        .expect("attribute regex")
});
static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").expect("title regex"));
static MEDIA_TAG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<(?:video|source|audio)\b[^>]*>").expect("tag regex"));
static JSONLD_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)"contentUrl"\s*:\s*"((?:[^"\\]|\\.)*)""#).expect("json-ld regex")
});
static SCAN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)https?://[^\s"'<>\\]+\.(?:mp4|m4v|webm|mov|m3u8|mpd|m4a|mp3|aac|opus|ogg)"#)
        .expect("scan regex")
});

fn html_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

fn attrs(tag: &str) -> Vec<(String, String)> {
    ATTR_RE
        .captures_iter(tag)
        .map(|cap| {
            let key = cap
                .get(1)
                .map(|m| m.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let value = cap
                .get(2)
                .or_else(|| cap.get(3))
                .or_else(|| cap.get(4))
                .map(|m| m.as_str())
                .unwrap_or("");
            (key, html_unescape(value))
        })
        .collect()
}

fn attr_map(tag: &str) -> Vec<(String, String)> {
    attrs(tag)
}

fn meta_pairs(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for m in META_RE.find_iter(body) {
        let map = attr_map(m.as_str());
        let key = map
            .iter()
            .find(|(k, _)| k == "property" || k == "name" || k == "itemprop")
            .map(|(_, v)| v.to_ascii_lowercase());
        let content = map
            .iter()
            .find(|(k, _)| k == "content")
            .map(|(_, v)| v.clone());
        if let (Some(k), Some(v)) = (key, content) {
            out.push((k, v));
        }
    }
    out
}

fn meta_value<'a>(metas: &'a [(String, String)], keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|key| {
        metas
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    })
}

fn absolutize(base: &str, href: &str) -> Option<String> {
    let href = href.trim();
    if href.is_empty() || href.starts_with("data:") || href.starts_with("blob:") {
        return None;
    }
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    if href.starts_with("//") {
        let scheme = base.split(':').next().unwrap_or("https");
        return Some(format!("{scheme}:{href}"));
    }
    let scheme = base.split(':').next().unwrap_or("https");
    if href.starts_with('/') {
        let after_scheme = base.split("//").nth(1).unwrap_or_default();
        let host = after_scheme.split('/').next().unwrap_or_default();
        return Some(format!("{scheme}://{host}{href}"));
    }
    let base_no_query = base.split(['?', '#']).next().unwrap_or(base);
    let dir = base_no_query.rsplit_once('/').map(|(d, _)| d)?;
    Some(format!("{dir}/{href}"))
}

fn clean_title(raw: &str) -> String {
    let unescaped = html_unescape(raw);
    let collapsed = unescaped.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = collapsed.trim();
    if trimmed.is_empty() {
        "Untitled".to_string()
    } else {
        trimmed.chars().take(300).collect()
    }
}

fn duration_from_metas(metas: &[(String, String)]) -> Option<f64> {
    if let Some(v) = meta_value(metas, &["video:duration", "og:video:duration", "duration"]) {
        if let Ok(secs) = v.trim().parse::<f64>() {
            return Some(secs);
        }
    }
    None
}

fn build_format(url: &str, id: usize) -> Format {
    let ext = direct::guess_ext(url);
    let audio = is_audio_ext(&ext);
    Format {
        format_id: id.to_string(),
        url: url.to_string(),
        ext: ext.clone(),
        protocol: protocol_for(&ext).into(),
        vcodec: if audio { Some("none".into()) } else { None },
        acodec: if audio { None } else { None },
        ..Default::default()
    }
}

pub struct GenericExtractor;

impl Extractor for GenericExtractor {
    fn key(&self) -> &'static str {
        "generic"
    }

    fn suitable(&self, url: &str) -> bool {
        (url.starts_with("http://") || url.starts_with("https://")) && !is_media_url(url)
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let response = ctx.agent.get(url).call()?;
        let content_type = response
            .header("content-type")
            .unwrap_or("")
            .to_ascii_lowercase();

        // A URL without a media extension can still resolve directly to bytes.
        if content_type.starts_with("video/") || content_type.starts_with("audio/") {
            let meta = http::HeadMeta {
                content_type: Some(content_type),
                content_length: response
                    .header("content-length")
                    .and_then(|v| v.trim().parse().ok()),
            };
            let mut info = Info::new(self.key(), url);
            info.title = clean_title(&filename_from_url(url));
            info.formats = vec![direct::single_format(url, meta)];
            return Ok(info);
        }
        if content_type.contains("mpegurl") {
            let mut info = Info::new(self.key(), url);
            info.title = clean_title(&filename_from_url(url));
            info.formats = vec![build_format(url, 0)];
            return Ok(info);
        }

        let body = response
            .into_string()
            .map_err(|e| Error::Unsupported(format!("could not read page body at {url}: {e}")))?;

        let metas = meta_pairs(&body);
        let mut candidates: Vec<String> = Vec::new();
        for key in [
            "og:video:secure_url",
            "og:video:url",
            "og:video",
            "twitter:player:stream",
            "og:audio:secure_url",
            "og:audio",
        ] {
            if let Some(v) = meta_value(&metas, &[key]) {
                if let Some(abs) = absolutize(url, v) {
                    candidates.push(abs);
                }
            }
        }

        for cap in JSONLD_URL_RE.captures_iter(&body) {
            if let Some(m) = cap.get(1) {
                let unescaped = m.as_str().replace("\\/", "/");
                if let Some(abs) = absolutize(url, &unescaped) {
                    candidates.push(abs);
                }
            }
        }

        for tag in MEDIA_TAG_RE.find_iter(&body) {
            let map = attr_map(tag.as_str());
            for key in ["src", "data-src"] {
                if let Some((_, value)) = map.iter().find(|(k, _)| k == key) {
                    if let Some(abs) = absolutize(url, value) {
                        candidates.push(abs);
                    }
                }
            }
        }

        for m in SCAN_RE.find_iter(&body) {
            candidates.push(m.as_str().to_string());
        }

        let mut seen = HashSet::new();
        let mut formats = Vec::new();
        for candidate in candidates {
            if !seen.insert(candidate.clone()) {
                continue;
            }
            formats.push(build_format(&candidate, formats.len()));
        }

        if formats.is_empty() {
            let title = meta_value(&metas, &["og:title", "twitter:title"])
                .map(clean_title)
                .unwrap_or_else(|| clean_title(&filename_from_url(url)));
            return Err(Error::NoMedia(format!(
                "no media URL found on `{}` ({title}); the page may need JavaScript or a site-specific extractor",
                url
            )));
        }

        let mut info = Info::new(self.key(), url);
        if let Some(t) = meta_value(&metas, &["og:title", "twitter:title"]) {
            info.title = clean_title(t);
        } else if let Some(cap) = TITLE_RE.captures(&body) {
            info.title = clean_title(&cap[1]);
        }
        info.thumbnail =
            meta_value(&metas, &["og:image", "twitter:image"]).and_then(|v| absolutize(url, v));
        info.description = meta_value(&metas, &["og:description", "description"])
            .map(|v| html_unescape(v).trim().to_string());
        info.uploader = meta_value(&metas, &["og:site_name"]).map(str::to_string);
        info.duration = duration_from_metas(&metas);
        info.id = stable_id(url);
        info.ext = Some(formats[0].ext.clone());
        info.formats = formats;
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_urls_resolve() {
        assert_eq!(
            absolutize("https://a.test/watch/x", "/media/v.mp4").as_deref(),
            Some("https://a.test/media/v.mp4")
        );
        assert_eq!(
            absolutize("https://a.test/watch/x", "v.mp4").as_deref(),
            Some("https://a.test/watch/v.mp4")
        );
        assert_eq!(
            absolutize("https://a.test", "//cdn.test/v.mp4").as_deref(),
            Some("https://cdn.test/v.mp4")
        );
        assert!(absolutize("https://a.test", "data:video/mp4;base64,AA").is_none());
    }

    #[test]
    fn titles_are_collapsed_and_unescaped() {
        assert_eq!(clean_title("  A &amp; B \n c "), "A & B c");
        assert_eq!(clean_title("   "), "Untitled");
    }

    #[test]
    fn audio_extension_marks_vcodec_none() {
        let f = build_format("https://x.test/a.mp3", 0);
        assert_eq!(f.vcodec.as_deref(), Some("none"));
        assert!(f.is_audio_only());
    }
}
