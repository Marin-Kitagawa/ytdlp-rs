//! libsyn podcast episode embeds.
//!
//! Ported from `yt_dlp/extractor/libsyn.py` (`LibsynIE._real_extract`): the
//! HTML5 player page carries a `var playlistItem = {...};` JSON block with the
//! episode title, duration, thumbnail and up to three audio URLs (libsyn CDN,
//! generic `media_url`, and the download link).

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{host_is, parse_duration, path_segments, strip_html, text_at};
use crate::extractor::sites3::media_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{audio_codec, unescape_html};

static PLAYLIST_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)var\s+playlistItem\s*=\s*(\{.+?\});").expect("libsyn playlist regex")
});

static H3_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<h3[^>]*>([^<]+)</h3>").expect("libsyn h3 regex"));

static EPISODE_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?is)class=["'][^"']*episode-title[^"']*["'][^>]*>(?P<text>.+?)</(?:div|h[1-6])>"#,
    )
    .expect("libsyn episode-title regex")
});

static PODCAST_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?is)class=["'][^"']*podcast-title[^"']*["'][^>]*>(?P<text>.+?)</(?:div|h[1-6])>"#,
    )
    .expect("libsyn podcast-title regex")
});

static DATA_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)data-title=["']([^"']+)["']"#).expect("libsyn data-title regex")
});

static PAGE_TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<title[^>]*>(.+?)</title>").expect("libsyn page title regex"));

static DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<p\s+id=["']info_text_body["'][^>]*>(.+?)</p>"#)
        .expect("libsyn description regex")
});

pub struct LibsynExtractor;

impl Extractor for LibsynExtractor {
    fn key(&self) -> &'static str {
        "libsyn"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = episode_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a libsyn embed URL: {url}")))?;
        let page = crate::extractor::sites::request_text(ctx, url.trim(), &[], "libsyn player")?;
        parse_page(&page, &id, url)
    }
}

/// `https://html5-player.libsyn.com/embed/episode/id/{id}/...`
fn episode_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "html5-player.libsyn.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 4
        || segments[0] != "embed"
        || segments[1] != "episode"
        || segments[2] != "id"
    {
        return None;
    }
    let id = &segments[3];
    (!id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())).then_some(id.clone())
}

fn element_text(regex: &Regex, html: &str) -> Option<String> {
    regex
        .captures(html)
        .and_then(|captures| captures.name("text"))
        .map(|value| strip_html(value.as_str()))
        .filter(|text| !text.is_empty())
}

fn first_capture(regex: &Regex, html: &str) -> Option<String> {
    regex
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| unescape_html(value.as_str()))
        .filter(|text| !text.is_empty())
}

/// Map an embed page onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let data: Value = PLAYLIST_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "libsyn episode {id} has no playlistItem block (it may have been removed)"
            ))
        })
        .and_then(|json| {
            serde_json::from_str(json.as_str()).map_err(|err| {
                Error::NoMedia(format!(
                    "libsyn episode {id} has an invalid playlistItem: {err}"
                ))
            })
        })?;

    let episode_title = text_at(&data, &["item_title"])
        .map(|text| unescape_html(text.trim()))
        .filter(|text| !text.is_empty())
        .or_else(|| element_text(&EPISODE_TITLE_RE, html))
        .or_else(|| first_capture(&DATA_TITLE_RE, html))
        .or_else(|| first_capture(&PAGE_TITLE_RE, html))
        .ok_or_else(|| Error::NoMedia(format!("libsyn episode {id} has no title")))?;

    let podcast_title = first_capture(&H3_RE, html)
        .or_else(|| element_text(&PODCAST_TITLE_RE, html))
        .map(|text| unescape_html(&text))
        .filter(|text| !text.is_empty());

    let title = match podcast_title {
        Some(podcast) => format!("{podcast} - {episode_title}"),
        None => episode_title,
    };

    let mut formats = Vec::new();
    for (key, format_id) in [
        ("media_url_libsyn", "libsyn"),
        ("media_url", "main"),
        ("download_link", "download"),
    ] {
        let Some(media_url) = text_at(&data, &[key]).filter(|url| url.starts_with("http")) else {
            continue;
        };
        let ext = media_ext(&media_url, "mp3");
        formats.push(Format {
            format_id: format_id.into(),
            url: media_url,
            ext: ext.clone(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: Some(audio_codec(&ext)),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "libsyn episode {id} exposes no audio files"
        )));
    }

    let description = first_capture(&DESCRIPTION_RE, html)
        .map(|text| strip_html(&text).replace('\u{00a0}', " "))
        .filter(|text| !text.is_empty());

    let mut info = Info::new("libsyn", webpage_url);
    info.id = id.to_string();
    info.title = title;
    info.description = description;
    info.duration = text_at(&data, &["duration"]).and_then(|raw| parse_duration(&raw));
    info.thumbnail = text_at(&data, &["thumbnail_url"]).filter(|url| url.starts_with("http"));
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head><title>fallback title</title></head><body>
      <h3>Champion Minded</h3>
      <div class="col-lg-12 col-xs-12 episode-title nopadding">
        Developing a Growth Mindset
      </div>
      <p id="info_text_body">An episode about&nbsp;growth.</p>
      <script>
        var playlistItem = {"item_id":6385796,"item_title":"Developing a Growth Mindset ","duration":"00:13:54","media_url":"http:\/\/traffic.libsyn.com\/force-cdn\/highwinds\/championminded\/Growth_Mindset_Ep8.mp3","media_url_libsyn":"http:\/\/traffic.libsyn.com\/force-cdn\/highwinds\/championminded\/Growth_Mindset_Ep8.mp3","download_link":"http:\/\/traffic.libsyn.com\/forcedn\/championminded\/Growth_Mindset_Ep8.mp3","thumbnail_url":"https:\/\/assets.libsyn.com\/secure\/content\/19822497\/?height=90&width=90"};
      </script>
      </body></html>"#;

    #[test]
    fn url_matching() {
        assert!(
            LibsynExtractor.suitable("http://html5-player.libsyn.com/embed/episode/id/6385796/")
        );
        assert!(LibsynExtractor.suitable(
            "https://html5-player.libsyn.com/embed/episode/id/3727166/height/75/theme/standard/"
        ));
        assert!(!LibsynExtractor.suitable("https://html5-player.libsyn.com/embed/episode/id/abc"));
        assert!(!LibsynExtractor.suitable("https://html5-player.libsyn.com/"));
        assert!(!LibsynExtractor.suitable("https://example.com/embed/episode/id/6385796"));
    }

    #[test]
    fn extracts_episode_id() {
        assert_eq!(
            episode_id("https://html5-player.libsyn.com/embed/episode/id/6385796/").as_deref(),
            Some("6385796")
        );
    }

    #[test]
    fn parses_page() {
        let info = parse_page(
            PAGE,
            "6385796",
            "http://html5-player.libsyn.com/embed/episode/id/6385796/",
        )
        .expect("info");
        assert_eq!(info.id, "6385796");
        assert_eq!(info.title, "Champion Minded - Developing a Growth Mindset");
        assert_eq!(info.duration, Some(834.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://assets.libsyn.com/secure/content/19822497/?height=90&width=90")
        );
        assert_eq!(info.formats.len(), 3);
        assert!(info.formats.iter().all(|format| format.is_audio_only()
            && format.vcodec.as_deref() == Some("none")
            && format.acodec.as_deref() == Some("mp3")));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        assert_eq!(
            info.description.as_deref(),
            Some("An episode about growth.")
        );
    }
}
