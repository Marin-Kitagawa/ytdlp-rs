//! Dropbox shared files.
//!
//! Ported from `yt_dlp/extractor/dropbox.py` (`DropboxIE._real_extract`). The
//! page embeds a set of `Edison.registerStreamedPrefetch(...)` calls whose
//! second argument is base64. Decoding those blobs reveals the HLS transcode
//! URL, the `anonymous:\tanonymous` download flag, and the thumbnail token.
//!
//! Only single-file links are handled (`/s/`, `/sh/`, `/scl/fi/`). Folder
//! links (`/scl/fo/`) are playlists and are rejected by `suitable`.
//!
//! Live probe: the HLS transcode and `original` format are returned by the
//! current page (yt-dlp 2026.12.06 agrees). Password-protected links need
//! `--video-password`, which the engine does not expose, so they are reported
//! as unsupported instead of silently failing.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::request_text;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{base64_decode, decode_entities, percent_decode};

static PREFETCH_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"registerStreamedPrefetch\s*\(\s*"[^"]*"\s*,\s*"([\w/+=]+)""#)
        .expect("Dropbox prefetch regex")
});
static TRANSCODE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\n.?(https://[^\x03\x08\x12\n]+?\.m3u8(?:\?[^\s\x03\x08\x12]+)?)")
        .expect("Dropbox transcode regex")
});
static THUMB_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(https://www\.dropbox\.com/temp_thumb_from_token/[\w/?&=]+)")
        .expect("Dropbox thumbnail regex")
});

pub struct DropboxExtractor;

impl Extractor for DropboxExtractor {
    fn key(&self) -> &'static str {
        "dropbox"
    }

    fn suitable(&self, url: &str) -> bool {
        shared_file(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = shared_file(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Dropbox shared file URL: {url}")))?;
        let html = request_text(ctx, url, &[], "Dropbox shared file page")?;
        parse_page(&html, &id, url)
    }
}

/// Split a Dropbox shared-file URL into its token.
///
/// Upstream `_VALID_URL`: `dropbox.com/(?:(?:e/)?scl/f[io]|sh?)/(?P<id>\w+)`.
/// Folder links (`scl/fo`) are excluded because they need playlist results.
pub fn shared_file(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "dropbox.com" {
        return None;
    }
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    let token = match segments.as_slice() {
        ["scl", "fi", token, ..] => *token,
        ["s", token, ..] | ["sh", token, ..] => *token,
        ["e", "scl", "fi", token, ..] => *token,
        _ => return None,
    };
    let token = percent_decode(token);
    (!token.is_empty()
        && token
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_'))
    .then_some(token)
}

fn decoded_parts(html: &str) -> Vec<String> {
    let encoded: Vec<&str> = PREFETCH_RE
        .captures_iter(html)
        .filter_map(|capture| capture.get(1))
        .map(|capture| capture.as_str())
        .collect();
    encoded
        .into_iter()
        .rev()
        .filter_map(base64_decode)
        .map(|bytes| super::utf8_lossy_ignore(&bytes))
        .collect()
}

/// Map the embedded prefetch blobs plus the page metadata onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let parts = decoded_parts(html);

    if parts.iter().any(|part| part.contains("/sm/password")) {
        return Err(Error::NoMedia(format!(
            "Dropbox file {id} is password protected; video passwords are not supported"
        )));
    }

    let mut has_anonymous_download = false;
    let mut transcode_url = None;
    let mut thumbnail = None;
    for part in &parts {
        if !has_anonymous_download {
            has_anonymous_download = part.contains("anonymous:\tanonymous");
        }
        if let Some(capture) = TRANSCODE_RE.captures(part) {
            if let Some(url) = capture.get(1) {
                transcode_url = Some(url.as_str().trim().to_string());
                if let Some(capture) = THUMB_RE.captures(part) {
                    if let Some(url) = capture.get(1) {
                        thumbnail = Some(decode_entities(url.as_str()));
                    }
                }
                break;
            }
        }
    }

    let mut formats = Vec::new();
    if let Some(url) = transcode_url.filter(|url| url.starts_with("http")) {
        formats.push(Format {
            format_id: "hls".into(),
            url,
            ext: "mp4".into(),
            protocol: "m3u8_native".into(),
            format_note: Some("HLS".into()),
            ..Default::default()
        });
    }
    if has_anonymous_download {
        let original = with_download_query(webpage_url);
        formats.push(Format {
            format_id: "original".into(),
            url: original.clone(),
            ext: super::media_ext(&original, "mp4"),
            protocol: if original.starts_with("https://") {
                "https".into()
            } else {
                "http".into()
            },
            format_note: Some("Original".into()),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Dropbox file {id} exposes no downloadable stream (downloads may be disabled)"
        )));
    }

    if thumbnail.is_none() {
        thumbnail = super::meta_content(html, "og:image").or_else(|| {
            THUMB_RE
                .captures(html)
                .and_then(|capture| capture.get(1))
                .map(|url| decode_entities(url.as_str()))
        });
    }

    let title = url_basename(webpage_url)
        .map(|name| percent_decode(&name))
        .map(|name| match name.rsplit_once('.') {
            Some((stem, _)) if !stem.is_empty() => stem.to_string(),
            _ => name,
        })
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("Dropbox {id}"));

    let mut info = Info::new("dropbox", webpage_url);
    info.id = id.to_string();
    info.title = title;
    info.thumbnail = thumbnail;
    info.ext = Some(formats[0].ext.clone());
    info.formats = formats;
    Ok(info)
}

fn url_basename(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    parsed
        .path_segments()?
        .rfind(|segment| !segment.is_empty())
        .map(str::to_string)
}

/// Upstream `update_url_query(url, {'dl': '1'})`.
fn with_download_query(url: &str) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    let pairs: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(key, _)| key != "dl")
        .map(|(key, value)| (key.into_owned(), value.into_owned()))
        .collect();
    {
        let mut serializer = parsed.query_pairs_mut();
        serializer.clear();
        for (key, value) in &pairs {
            serializer.append_pair(key, value);
        }
        serializer.append_pair("dl", "1");
    }
    parsed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    // base64 of "\nanonymous:\tanonymous\n\x03https://cdn.example.test/master.m3u8?token=1\x12\x04"
    const PAYLOAD: &str = "CmFub255bW91czoJYW5vbnltb3VzCgNodHRwczovL2Nkbi5leGFtcGxlLnRlc3QvbWFzdGVyLm0zdTg/dG9rZW49MRIE";

    fn page() -> String {
        format!(
            r#"<html><head>
<meta content="https://www.dropbox.com/temp_thumb_from_token/c/abc?size=1200x600&amp;size_mode=4" property="og:image">
</head><body><script>
window.addEdisonLoadCallback(Edison => Edison.registerStreamedPrefetch("Zml4dHVyZQ==", "{PAYLOAD}"));
</script></body></html>"#
        )
    }

    #[test]
    fn url_matrix() {
        for url in [
            "https://www.dropbox.com/s/nelirfsxnmcfbfh/youtube-dl%20test%20video%20%27%C3%A4%22BaW_jenozKc.mp4?dl=0",
            "https://www.dropbox.com/s/nelirfsxnmcfbfh",
            "https://www.dropbox.com/sh/2mgpiuq7kv8nqdf/AABy-fW4dkydT4GmWi2mdOUDa?dl=0&preview=Drone+Shot.mp4",
            "https://www.dropbox.com/scl/fi/r2kd2skcy5ylbbta5y1pz/DJI_0003.MP4?dl=0&rlkey=wcdgqangn7t3lnmmv6li9mu9h",
            "https://www.dropbox.com/e/scl/fi/r2kd2skcy5ylbbta5y1pz/DJI_0003.MP4?dl=0",
        ] {
            assert!(DropboxExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.dropbox.com/scl/fo/zjfqse5txqfd7twa8iewj/AOfZzSYWUSKle2HD7XF7kzQ/A-BEAT%20C.mp4?rlkey=6tg3jkp4tv6a5vt58a6dag0mm&dl=0",
            "https://www.dropbox.com/home",
            "https://example.com/s/token/file.mp4",
        ] {
            assert!(!DropboxExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_hls_and_original() {
        let html = page();
        let info = parse_page(
            &html,
            "nelirfsxnmcfbfh",
            "https://www.dropbox.com/s/nelirfsxnmcfbfh/youtube-dl%20test%20video.mp4?dl=0",
        )
        .expect("info");
        assert_eq!(info.id, "nelirfsxnmcfbfh");
        assert_eq!(info.title, "youtube-dl test video");
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(
            info.formats[0].url,
            "https://cdn.example.test/master.m3u8?token=1"
        );
        assert_eq!(info.formats[1].format_id, "original");
        assert!(info.formats[1].url.ends_with("dl=1"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://www.dropbox.com/temp_thumb_from_token/c/abc?size=1200x600&size_mode=4")
        );
    }

    #[test]
    fn password_page_is_reported() {
        let encoded = base64_encode(b"\n/sm/password?content_id=abc\n");
        let html = format!(r#"<script>registerStreamedPrefetch("x", "{encoded}")</script>"#);
        let err = parse_page(&html, "id", "https://www.dropbox.com/s/id/x.mp4").unwrap_err();
        assert!(err.to_string().contains("password protected"));
    }

    #[test]
    fn no_stream_without_download_flag() {
        let encoded = base64_encode(b"\nhttps://www.dropbox.com/s/id/x.mp4?dl=0\n");
        let html = format!(r#"<script>registerStreamedPrefetch("x", "{encoded}")</script>"#);
        let err = parse_page(&html, "id", "https://www.dropbox.com/s/id/x.mp4").unwrap_err();
        assert!(err.to_string().contains("no downloadable stream"));
    }

    fn base64_encode(bytes: &[u8]) -> String {
        const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let a = chunk[0];
            let b = chunk.get(1).copied().unwrap_or(0);
            let c = chunk.get(2).copied().unwrap_or(0);
            out.push(TABLE[(a >> 2) as usize] as char);
            out.push(TABLE[(((a & 0b11) << 4) | (b >> 4)) as usize] as char);
            out.push(if chunk.len() > 1 {
                TABLE[(((b & 0b1111) << 2) | (c >> 6)) as usize] as char
            } else {
                '='
            });
            out.push(if chunk.len() > 2 {
                TABLE[(c & 0b11_1111) as usize] as char
            } else {
                '='
            });
        }
        out
    }
}
