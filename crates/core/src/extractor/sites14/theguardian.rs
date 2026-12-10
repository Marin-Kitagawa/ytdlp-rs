//! The Guardian podcast episodes.
//!
//! Ported from `yt_dlp/extractor/theguardian.py`
//! (`TheGuardianPodcastIE._real_extract`). The page exposes the usual Open
//! Graph metadata plus an `<audio>` element whose `<source src>` is the MP3.
//! Older pages used a `podcast__player` element with a `data-source`
//! attribute; both shapes are accepted.
//!
//! The series listing is a playlist extractor upstream and is not ported.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, path_segments, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{attrs, get_text, meta_content, path_ext};

static AUDIO_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<audio\b[^>]*>(.*?)</audio>").expect("audio block regex"));
static SOURCE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<source\b[^>]*\bsrc\s*=\s*["']([^"']+)["']"#).expect("source regex")
});
static PLAYER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?is)<[^>]*\bpodcast__player\b[^>]*>").expect("podcast player regex")
});
static HEADLINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<h1[^>]*\bcontent__headline\b[^>]*>(.*?)</h1>"#).expect("headline regex")
});

pub struct TheGuardianPodcastExtractor;

impl Extractor for TheGuardianPodcastExtractor {
    fn key(&self) -> &'static str {
        "theguardian:podcast"
    }

    fn suitable(&self, url: &str) -> bool {
        podcast_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let podcast_id = podcast_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Guardian audio URL: {url}")))?;
        let page = get_text(ctx, url, &[], "The Guardian podcast page")?;
        parse_page(&page, &podcast_id, url)
    }
}

/// Slug from `theguardian.com/{section}/audio/{yyyy}/{mon}/{d}/{slug}`.
pub fn podcast_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "theguardian.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    let [section, audio, year, month, day, slug, ..] = segments.as_slice() else {
        return None;
    };
    let shape_ok = !section.is_empty()
        && audio.as_str() == "audio"
        && year.len() == 4
        && year.chars().all(|ch| ch.is_ascii_digit())
        && month.len() == 3
        && month.chars().all(|ch| ch.is_ascii_alphabetic())
        && (1..=2).contains(&day.len())
        && day.chars().all(|ch| ch.is_ascii_digit())
        && !slug.is_empty();
    shape_ok.then(|| slug.clone())
}

/// MP3 advertised by the page's `<audio>` player, or the legacy
/// `podcast__player` `data-source`.
pub fn audio_url(html: &str) -> Option<String> {
    if let Some(block) = AUDIO_RE.captures(html) {
        if let Some(source) = block.get(1) {
            if let Some(url) = SOURCE_RE
                .captures(source.as_str())
                .and_then(|captures| captures.get(1))
                .map(|value| crate::extractor::sites::html_unescape(value.as_str()))
                .filter(|url| url.starts_with("http"))
            {
                return Some(url);
            }
        }
    }
    let tag = PLAYER_RE.find(html)?.as_str();
    attrs(tag)
        .get("data-source")
        .cloned()
        .filter(|url| url.starts_with("http"))
}

/// Map a podcast page onto `Info`.
pub fn parse_page(html: &str, podcast_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let url = audio_url(html).ok_or_else(|| {
        Error::NoMedia(format!(
            "Guardian page for {podcast_id} carries no audio player"
        ))
    })?;
    let title = meta_content(html, "og:title")
        .or_else(|| {
            HEADLINE_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|value| strip_html(value.as_str()))
                .filter(|title| !title.is_empty())
        })
        .unwrap_or_else(|| podcast_id.to_string());
    let ext = path_ext(&url).unwrap_or_else(|| "mp3".to_string());

    let mut info = Info::new("theguardian:podcast", webpage_url);
    info.id = podcast_id.to_string();
    info.title = title;
    info.description =
        meta_content(html, "og:description").or_else(|| meta_content(html, "description"));
    info.uploader = meta_content(html, "author");
    info.thumbnail = meta_content(html, "og:image");
    info.ext = Some(ext.clone());
    info.formats = vec![Format {
        format_id: "audio".into(),
        url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(super::audio_codec(&ext).into()),
        ..Default::default()
    }];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
      <meta property="og:title" content="`We are just getting started': the plastic-eating bacteria - podcast">
      <meta property="og:description" content="When a microbe was found munching on a plastic bottle.">
      <meta property="og:image" content="https://i.guim.co.uk/img/media/x/5000.jpg?width=1200">
      <meta name="author" content="Stephen Buranyi">
      <meta property="article:published_time" content="2023-11-03T05:00:01.000Z">
      </head><body>
      <div data-media-id="gu-audio-65300d118f080ddf6ee14545">
        <audio data-media-id="gu-audio-65300d118f080ddf6ee14545" preload="none">
          <source src="https://audio.guim.co.uk/2023/10/18-61020-gdn.alr.031123.NA_STEPHEN_BURANYI_PLASTICS.mp3" type="audio/mpeg"/>
        </audio>
      </div>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.theguardian.com/news/audio/2023/nov/03/we-are-just-getting-started-the-plastic-eating-bacteria-that-could-change-the-world-podcast",
            "https://theguardian.com/football/audio/2023/nov/06/arsenal-feel-hard-done-by-and-luton-hold-liverpool-football-weekly",
            "https://www.theguardian.com/news/audio/2023/nov/03/x?CMP=share_btn_url",
        ] {
            assert!(TheGuardianPodcastExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.theguardian.com/news/series/todayinfocus",
            "https://www.theguardian.com/news/audio/2023/nov/03/",
            "https://example.com/news/audio/2023/nov/03/x",
        ] {
            assert!(!TheGuardianPodcastExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_page_and_audio_source() {
        let info = parse_page(
            PAGE,
            "we-are-just-getting-started-the-plastic-eating-bacteria",
            "https://www.theguardian.com/news/audio/2023/nov/03/we-are-just-getting-started-the-plastic-eating-bacteria",
        )
        .expect("info");
        assert_eq!(
            info.title,
            "`We are just getting started': the plastic-eating bacteria - podcast"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("When a microbe was found munching on a plastic bottle.")
        );
        assert_eq!(info.uploader.as_deref(), Some("Stephen Buranyi"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://i.guim.co.uk/img/media/x/5000.jpg?width=1200")
        );
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        assert_eq!(
            info.formats[0].url,
            "https://audio.guim.co.uk/2023/10/18-61020-gdn.alr.031123.NA_STEPHEN_BURANYI_PLASTICS.mp3"
        );
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
    }

    #[test]
    fn legacy_player_attribute_is_accepted() {
        let html = r#"<div class="podcast__player other" data-source="https://audio.guim.co.uk/legacy.mp3"></div>"#;
        let info = parse_page(
            html,
            "x",
            "https://www.theguardian.com/news/audio/2023/nov/03/x",
        )
        .expect("info");
        assert_eq!(info.formats[0].url, "https://audio.guim.co.uk/legacy.mp3");
    }

    #[test]
    fn missing_player_is_an_error() {
        let err = parse_page(
            "<html></html>",
            "x",
            "https://www.theguardian.com/news/audio/2023/nov/03/x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("audio player"));
    }
}
