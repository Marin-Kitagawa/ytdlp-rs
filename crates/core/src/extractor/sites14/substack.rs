//! Substack posts (podcast and native video).
//!
//! Ported from `yt_dlp/extractor/substack.py` (`SubstackIE._real_extract`).
//! Substack embeds its server state in a `preloads-json` script (current
//! pages) or a `window._preloads = JSON.parse("…")` literal (older pages).
//! A `podcast` post points at an extension-less audio endpoint that redirects
//! to the real audio file; a `video` post exposes an upload id that is served
//! as HLS and MP4 under `/api/v1/video/upload/{id}/src`.
//!
//! Only `*.substack.com/p/{slug}` URLs are matched, mirroring upstream's
//! `_VALID_URL`. Custom-domain posts are reached through embedding pages and
//! are handled by the generic fallback.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{at, host_ends_with, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{audio_codec, get_text, head_ext, manifest_format, path_ext, script_json};

static OLD_PRELOADS_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)window\._preloads\s*=\s*JSON\.parse\(\s*""#)
        .expect("Substack preloads literal regex")
});

pub struct SubstackExtractor;

impl Extractor for SubstackExtractor {
    fn key(&self) -> &'static str {
        "substack"
    }

    fn suitable(&self, url: &str) -> bool {
        post_slug(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let slug = post_slug(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Substack post URL: {url}")))?;
        let page = get_text(ctx, url, &[], "Substack post page")?;
        let preloads = parse_preloads(&page).ok_or_else(|| {
            Error::NoMedia(format!("Substack post {slug} has no parsable preloads"))
        })?;
        let ext_hint = at(&preloads, &["post", "podcast_url"])
            .and_then(Value::as_str)
            .and_then(|url| head_ext(ctx, url));
        parse_post(&preloads, url, ext_hint)
    }
}

/// `{sub}.substack.com/p/{slug}`; the bare `www.substack.com` host is not a
/// publication and is rejected.
pub fn post_slug(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "substack.com") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host == "substack.com" || host == "www.substack.com" {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [p, slug, ..] if p.as_str() == "p" && !slug.is_empty() => Some(slug.clone()),
        _ => None,
    }
}

/// Read the embedded server state from either page shape.
pub fn parse_preloads(html: &str) -> Option<Value> {
    if let Some(value) = script_json(html, "preloads-json") {
        return Some(value);
    }
    let matched = OLD_PRELOADS_RE.find(html)?;
    let rest = &html[matched.end()..];
    let mut raw = String::new();
    let mut chars = rest.chars();
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                raw.push('\\');
                if let Some(next) = chars.next() {
                    raw.push(next);
                }
            }
            '"' => break,
            _ => raw.push(ch),
        }
    }
    serde_json::from_str(&unescape_js(&raw)).ok()
}

fn unescape_js(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('t') => out.push('\t'),
            Some('b') => out.push('\u{0008}'),
            Some('f') => out.push('\u{000c}'),
            Some('u') => {
                let mut hex = String::new();
                for _ in 0..4 {
                    if let Some(next) = chars.next() {
                        hex.push(next);
                    }
                }
                if let Some(code) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(code);
                }
            }
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Replace the URL host with the publication's custom domain, as upstream
/// does for `webpage_url`.
fn canonical_url(page_url: &str, preloads: &Value) -> String {
    let domain = at(preloads, &["domainInfo", "customDomain"])
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|domain| !domain.is_empty());
    let (Some(domain), Ok(mut parsed)) = (domain, url::Url::parse(page_url)) else {
        return page_url.to_string();
    };
    if parsed.set_host(Some(domain)).is_ok() {
        parsed.to_string()
    } else {
        page_url.to_string()
    }
}

/// Map the embedded post state onto `Info`.
pub fn parse_post(
    preloads: &Value,
    page_url: &str,
    ext_hint: Option<String>,
) -> Result<Info, Error> {
    let post = at(preloads, &["post"])
        .filter(|value| value.is_object())
        .ok_or_else(|| Error::NoMedia("Substack preloads carry no `post`".to_string()))?;
    let post_id = text_at(post, &["id"])
        .ok_or_else(|| Error::NoMedia("Substack post has no `id`".to_string()))?;
    let post_type = text_at(post, &["type"]).unwrap_or_default();
    let canonical = canonical_url(page_url, preloads);

    let (formats, ext) = match post_type.as_str() {
        "podcast" => {
            let podcast_url = text_at(post, &["podcast_url"])
                .filter(|url| url.starts_with("http"))
                .ok_or_else(|| {
                    Error::NoMedia(format!("Substack post {post_id} has no `podcast_url`"))
                })?;
            let ext = ext_hint
                .or_else(|| path_ext(&podcast_url))
                .unwrap_or_else(|| "mp3".to_string());
            let format = Format {
                format_id: "audio".into(),
                url: podcast_url,
                ext: ext.clone(),
                protocol: "https".into(),
                vcodec: Some("none".into()),
                acodec: Some(audio_codec(&ext).into()),
                ..Default::default()
            };
            (vec![format], ext)
        }
        "video" => {
            let video_id = text_at(post, &["videoUpload", "id"]).ok_or_else(|| {
                Error::NoMedia(format!("Substack video post {post_id} has no upload id"))
            })?;
            (video_formats(&canonical, &video_id)?, "mp4".to_string())
        }
        other => {
            return Err(Error::NoMedia(format!(
                "Substack post type `{other}` is not supported"
            )))
        }
    };

    let mut info = Info::new("substack", &canonical);
    info.id = post_id;
    info.title = text_at(post, &["title"])
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "Substack post".to_string());
    info.description = text_at(post, &["description"]).filter(|text| !text.is_empty());
    info.thumbnail = text_at(post, &["cover_image"]).filter(|url| url.starts_with("http"));
    info.uploader = at(preloads, &["pub"])
        .and_then(|publication| text_at(publication, &["name"]))
        .filter(|name| !name.is_empty());
    info.ext = Some(ext);
    info.formats = formats;
    Ok(info)
}

fn video_formats(canonical: &str, video_id: &str) -> Result<Vec<Format>, Error> {
    let base = url::Url::parse(canonical)
        .map_err(|err| Error::NoMedia(format!("Substack canonical URL is invalid: {err}")))?;
    let make = |kind: &str| {
        let mut url = base.clone();
        url.set_path(&format!("/api/v1/video/upload/{video_id}/src"));
        url.set_query(Some(&format!("type={kind}")));
        url.to_string()
    };
    Ok(vec![
        manifest_format("hls", make("hls"), "m3u8_native", "mp4"),
        Format {
            format_id: "http".into(),
            url: make("mp4"),
            ext: "mp4".into(),
            protocol: "https".into(),
            ..Default::default()
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><body>
      <script type="application/json" id="preloads-json">{
        "domainInfo": {"customDomain": "www.persuasion.community"},
        "pub": {"name": "Persuasion"},
        "post": {
          "id": 141970405,
          "type": "podcast",
          "title": "Larry Summers on What Went Wrong on Campus",
          "description": "Yascha Mounk and Larry Summers also discuss AI.",
          "cover_image": "https://substackcdn.com/image/x.jpeg",
          "podcast_url": "https://api.substack.com/api/v1/audio/upload/a98d2387/src"
        }
      }</script>
      </body></html>"#;

    const VIDEO_PAGE: &str = r#"
      <html><body>
      <script type="application/json" id="preloads-json">{
        "domainInfo": {},
        "pub": {"name": "Maybe Baby"},
        "post": {
          "id": 47660949,
          "type": "video",
          "title": "I MADE A VLOG",
          "videoUpload": {"id": "abc-123"}
        }
      }</script>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://haleynahman.substack.com/p/i-made-a-vlog?s=r",
            "https://persuasion1.substack.com/p/summers",
            "https://andrewzimmern.substack.com/p/mussels-with-black-bean-sauce-recipe",
        ] {
            assert!(SubstackExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://substack.com/p/summers",
            "https://www.substack.com/p/summers",
            "https://haleynahman.substack.com/",
            "https://example.com/p/summers",
        ] {
            assert!(!SubstackExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_script_preloads_and_podcast() {
        let preloads = parse_preloads(PAGE).expect("preloads");
        let info = parse_post(
            &preloads,
            "https://persuasion1.substack.com/p/summers",
            Some("mp3".into()),
        )
        .expect("info");
        assert_eq!(info.id, "141970405");
        assert_eq!(info.title, "Larry Summers on What Went Wrong on Campus");
        assert_eq!(info.uploader.as_deref(), Some("Persuasion"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://substackcdn.com/image/x.jpeg")
        );
        assert_eq!(
            info.webpage_url,
            "https://www.persuasion.community/p/summers"
        );
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
        assert_eq!(info.formats[0].acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn parses_video_post_as_manifest_and_mp4() {
        let preloads = parse_preloads(VIDEO_PAGE).expect("preloads");
        let info = parse_post(
            &preloads,
            "https://haleynahman.substack.com/p/i-made-a-vlog",
            None,
        )
        .expect("info");
        assert_eq!(info.id, "47660949");
        assert_eq!(info.ext.as_deref(), Some("mp4"));
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(
            info.formats[0].url,
            "https://haleynahman.substack.com/api/v1/video/upload/abc-123/src?type=hls"
        );
        assert_eq!(
            info.formats[1].url,
            "https://haleynahman.substack.com/api/v1/video/upload/abc-123/src?type=mp4"
        );
    }

    #[test]
    fn old_preloads_literal_is_unescaped() {
        let html = r#"<script>window._preloads = JSON.parse("{\"post\":{\"id\":1,\"type\":\"podcast\",\"title\":\"T\",\"podcast_url\":\"https://api.substack.com/x/src\"},\"pub\":{\"name\":\"P\"},\"domainInfo\":{}}")</script>"#;
        let preloads = parse_preloads(html).expect("preloads");
        assert_eq!(preloads["post"]["id"], 1);
        let info = parse_post(&preloads, "https://p.substack.com/p/x", Some("mp3".into())).unwrap();
        assert_eq!(info.title, "T");
    }

    #[test]
    fn unsupported_post_type_is_an_error() {
        let preloads = serde_json::json!({"post": {"id": 1, "type": "text"}, "pub": {"name": "P"}});
        let err = parse_post(&preloads, "https://p.substack.com/p/x", None).unwrap_err();
        assert!(err.to_string().contains("not supported"));
    }
}
