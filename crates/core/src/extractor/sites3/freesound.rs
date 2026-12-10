//! Freesound sound pages.
//!
//! Ported from `yt_dlp/extractor/freesound.py` (`FreesoundIE._real_extract`):
//! the page's `og:audio` meta tag points at the low-quality mp3 preview, and
//! replacing `-lq.mp3` with `-hq.mp3` adds the high-quality preview. The
//! description and duration selectors follow the current page as well as the
//! older markup upstream targets.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_ends_with, html_unescape, path_segments, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

static OG_AUDIO_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:audio["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:audio regex")
});
static OG_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:audio:title["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:audio:title regex")
});
static OG_ARTIST_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:audio:artist["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:audio:artist regex")
});
static OG_DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:description["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:description regex")
});
static DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)id=["']sound_description["'][^>]*>(.+?)</div>"#)
        .expect("sound_description regex")
});
static DURATION_ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)\bdata-duration=["']([0-9.]+)["']"#).expect("data-duration regex")
});
static DURATION_OLD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)class=["'][^"']*\bduration\b[^"']*["'][^>]*>\s*([0-9:.]+)"#)
        .expect("duration regex")
});

pub struct FreesoundExtractor;

impl Extractor for FreesoundExtractor {
    fn key(&self) -> &'static str {
        "freesound"
    }

    fn suitable(&self, url: &str) -> bool {
        sound_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = sound_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Freesound sound URL: {url}")))?;
        let page = crate::extractor::sites::request_text(ctx, url, &[], "Freesound sound page")?;
        parse_page(&page, &id, url)
    }
}

fn sound_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "freesound.org") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [people, _user, sounds, id]
            if people.as_str() == "people" && sounds.as_str() == "sounds" =>
        {
            Some(id.clone())
        }
        _ => None,
    }
}

fn first_capture(regex: &Regex, text: &str) -> Option<String> {
    regex
        .captures(text)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()))
}

/// Map a Freesound sound page onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let raw_audio = first_capture(&OG_AUDIO_RE, html)
        .ok_or_else(|| Error::NoMedia(format!("Freesound sound {id} has no og:audio URL")))?;
    // Current pages emit `https://freesound.orghttps://cdn...`.
    let audio_url = raw_audio
        .strip_prefix("https://freesound.org")
        .or_else(|| raw_audio.strip_prefix("http://freesound.org"))
        .unwrap_or(&raw_audio)
        .to_string();
    let mut audio_urls = vec![audio_url.clone()];
    if audio_url.contains("-lq.mp3") {
        audio_urls.push(audio_url.replace("-lq.mp3", "-hq.mp3"));
    }

    let formats: Vec<Format> = audio_urls
        .into_iter()
        .enumerate()
        .map(|(quality, url)| Format {
            format_id: if quality == 0 {
                "lq".into()
            } else {
                "hq".into()
            },
            url,
            ext: "mp3".into(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: Some("mp3".into()),
            ..Default::default()
        })
        .collect();

    let title = first_capture(&OG_TITLE_RE, html).unwrap_or_else(|| format!("Freesound {id}"));
    let description = first_capture(&DESCRIPTION_RE, html)
        .map(|text| strip_html(&text))
        .or_else(|| first_capture(&OG_DESCRIPTION_RE, html))
        .filter(|text| !text.is_empty());
    let duration = first_capture(&DURATION_ATTR_RE, html)
        .and_then(|value| value.parse::<f64>().ok())
        .or_else(|| {
            first_capture(&DURATION_OLD_RE, html)
                .and_then(|value| crate::extractor::sites::parse_duration(&value))
        });

    let mut info = Info::new("freesound", webpage_url);
    info.id = id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = first_capture(&OG_ARTIST_RE, html);
    info.duration = duration;
    info.ext = Some("mp3".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
      <meta property="og:audio" content="https://freesound.orghttps://cdn.freesound.org/previews/194/194503_224081-lq.mp3" />
      <meta property="og:audio:artist" content="miklovan" />
      <meta property="og:audio:title" content="gulls in the city.wav" />
      <meta property="og:description" content="the sounds of seagulls in the city" />
      </head><body>
      <div data-duration="130.233"></div>
      </body></html>"#;

    #[test]
    fn url_matching() {
        assert!(FreesoundExtractor.suitable("https://freesound.org/people/miklovan/sounds/194503/"));
        assert!(FreesoundExtractor.suitable("https://www.freesound.org/people/a/sounds/1/"));
        assert!(!FreesoundExtractor.suitable("https://freesound.org/people/miklovan/"));
        assert!(!FreesoundExtractor.suitable("https://example.com/people/a/sounds/1/"));
    }

    #[test]
    fn parses_previews() {
        let info = parse_page(
            PAGE,
            "194503",
            "https://freesound.org/people/miklovan/sounds/194503/",
        )
        .expect("info");
        assert_eq!(info.id, "194503");
        assert_eq!(info.title, "gulls in the city.wav");
        assert_eq!(info.uploader.as_deref(), Some("miklovan"));
        assert_eq!(info.duration, Some(130.233));
        assert_eq!(info.formats.len(), 2);
        assert_eq!(
            info.formats[0].url,
            "https://cdn.freesound.org/previews/194/194503_224081-lq.mp3"
        );
        assert_eq!(
            info.formats[1].url,
            "https://cdn.freesound.org/previews/194/194503_224081-hq.mp3"
        );
        assert!(info.formats.iter().all(|format| format.is_audio_only()));
    }

    #[test]
    fn missing_audio_is_an_error() {
        let err = parse_page(
            "<html></html>",
            "1",
            "https://freesound.org/people/a/sounds/1/",
        )
        .unwrap_err();
        assert!(err.to_string().contains("og:audio"));
    }
}
