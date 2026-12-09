//! Direct-media extractor: a URL that already points at a file or manifest.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::{Ctx, Extractor};
use crate::http;
use crate::model::{Format, Info};
use crate::Error;

static MEDIA_EXT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\.(mp4|m4v|webm|mkv|mov|flv|ts|mp3|m4a|aac|opus|ogg|oga|wav|m3u8|mpd)(?:[?#]|$)",
    )
    .expect("valid media extension regex")
});

pub const AUDIO_EXTS: [&str; 7] = ["mp3", "m4a", "aac", "opus", "ogg", "oga", "wav"];

pub fn is_media_url(url: &str) -> bool {
    MEDIA_EXT_RE.is_match(url)
}

pub fn is_audio_ext(ext: &str) -> bool {
    AUDIO_EXTS.contains(&ext.to_ascii_lowercase().as_str())
}

/// Extension from the URL path, or `mp4` when it cannot be determined.
pub fn guess_ext(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let Some((_, ext)) = path.rsplit_once('.') else {
        return "mp4".into();
    };
    let ext = ext.to_ascii_lowercase();
    if ext.len() <= 4 && ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        ext
    } else {
        "mp4".into()
    }
}

pub fn protocol_for(ext: &str) -> &'static str {
    match ext {
        "m3u8" => "m3u8_native",
        "mpd" => "http_dash_segments",
        _ => "https",
    }
}

pub fn filename_from_url(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let raw = path
        .rsplit('/')
        .find(|part| !part.is_empty())
        .unwrap_or("media");
    raw.replace("%20", " ")
}

pub fn single_format(url: &str, meta: http::HeadMeta) -> Format {
    let ext = guess_ext(url);
    // A manifest assembles into a media container, never into the playlist
    // file itself, so name it after the container yt-dlp would produce.
    let container = if ext == "m3u8" || ext == "mpd" {
        "mp4".to_string()
    } else {
        ext.clone()
    };
    let audio = is_audio_ext(&ext)
        || meta
            .content_type
            .as_deref()
            .map(|ct| ct.starts_with("audio/"))
            .unwrap_or(false);
    Format {
        format_id: "0".into(),
        url: url.to_string(),
        ext: container,
        protocol: protocol_for(&ext).into(),
        vcodec: if audio { Some("none".into()) } else { None },
        acodec: None,
        filesize: meta.content_length,
        ..Default::default()
    }
}

pub struct DirectExtractor;

impl Extractor for DirectExtractor {
    fn key(&self) -> &'static str {
        "direct"
    }

    fn suitable(&self, url: &str) -> bool {
        is_media_url(url)
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let meta = http::head(&ctx.agent, url);
        let mut info = Info::new(self.key(), url);
        let name = filename_from_url(url);
        info.title = name
            .rsplit_once('.')
            .map(|(stem, _)| stem.to_string())
            .unwrap_or(name);
        info.ext = Some(guess_ext(url));
        info.formats = vec![single_format(url, meta)];
        Ok(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_media_urls() {
        assert!(is_media_url("https://x.test/a/b.mp4?token=1"));
        assert!(is_media_url("https://x.test/live/index.m3u8"));
        assert!(!is_media_url("https://x.test/watch?v=1"));
    }

    #[test]
    fn extensions() {
        assert_eq!(guess_ext("https://x.test/a/b.WEBM?x=1"), "webm");
        assert_eq!(guess_ext("https://x.test/a/segment"), "mp4");
        assert_eq!(protocol_for("m3u8"), "m3u8_native");
    }
}
