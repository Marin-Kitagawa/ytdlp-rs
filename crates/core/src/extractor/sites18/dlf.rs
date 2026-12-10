//! Deutschlandfunk (DLF) audio articles.
//!
//! Ported from `yt_dlp/extractor/dlf.py` (`DLFIE._real_extract`). Article pages
//! render an audio player button carrying every field in `data-*` attributes:
//! the stream/download URL, id, title, duration, artwork, producer and series.
//! The first `Anhören` button on the page is the article's own recording,
//! exactly like upstream's `_BUTTON_REGEX`.
//!
//! `DLFCorpusIE` (multi-feed archive pages) is not ported: those pages list a
//! playlist of many buttons, which the single-video `Info` model cannot hold.

use std::collections::HashMap;

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, html_unescape};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, manifest_format, media_ext};

static AUDIO_ID_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)-dlf-([0-9a-f]{8})-100\.html$").expect("DLF id regex"));
static BUTTON_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<button[^>]+alt="Anhören"[^>]+data-audio-diraid[^>]*>"#)
        .expect("DLF button regex")
});
static ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"([A-Za-z_:][-A-Za-z0-9_:.]*)\s*=\s*"([^"]*)""#).expect("HTML attribute regex")
});

pub struct DlfExtractor;

impl Extractor for DlfExtractor {
    fn key(&self) -> &'static str {
        "dlf"
    }

    fn suitable(&self, url: &str) -> bool {
        audio_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let audio_id =
            audio_id(url).ok_or_else(|| Error::NoMedia(format!("not a DLF article URL: {url}")))?;
        let page = get_text(ctx, url, &[], "DLF article page")?;
        parse_page(&page, &audio_id, url)
    }
}

/// Eight-hex audio id from `deutschlandfunk.de/<slug>-dlf-<id>-100.html`.
pub fn audio_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "deutschlandfunk.de") {
        return None;
    }
    let captures = AUDIO_ID_RE.captures(parsed.path())?;
    let id = captures.get(1)?.as_str().to_ascii_lowercase();
    (!id.is_empty()).then_some(id)
}

/// `data-*` attributes of the first play button.
pub fn parse_button(html: &str) -> Option<HashMap<String, String>> {
    let button = BUTTON_RE.captures(html)?.get(0)?.as_str();
    let mut attrs = HashMap::new();
    for captures in ATTR_RE.captures_iter(button) {
        let name = captures.get(1)?.as_str().to_ascii_lowercase();
        let value = html_unescape(captures.get(2)?.as_str());
        attrs.entry(name).or_insert(value);
    }
    Some(attrs)
}

/// Map a DLF article page onto `Info`.
pub fn parse_page(html: &str, audio_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let attrs = parse_button(html).ok_or_else(|| {
        Error::NoMedia(format!(
            "DLF article {audio_id} has no `Anhören` audio button"
        ))
    })?;

    let url = first_url(
        &attrs,
        &[
            "data-audio-download-src",
            "data-audio",
            "data-audioreference",
            "data-audio-src",
        ],
    )
    .ok_or_else(|| {
        Error::NoMedia(format!(
            "DLF audio button for {audio_id} carries no media URL"
        ))
    })?;

    let ext = media_ext(&url, "mp3");
    let formats = if ext == "m3u8" {
        let mut format = manifest_format("hls", url, "m3u8_native", "mp4");
        format.vcodec = Some("none".into());
        vec![format]
    } else {
        vec![Format {
            format_id: "audio".into(),
            url,
            ext: ext.clone(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: (ext == "mp3").then(|| "mp3".to_string()),
            ..Default::default()
        }]
    };

    let title = first_text(
        &attrs,
        &[
            "data-audiotitle",
            "data-audio-title",
            "data-audio-download-tracking-title",
        ],
    )
    .unwrap_or_else(|| audio_id.to_string());
    let duration = first_text(&attrs, &["data-audioduration", "data-audio-duration"])
        .and_then(|raw| raw.trim().parse::<f64>().ok());

    let mut info = Info::new("dlf", webpage_url);
    info.id = audio_id.to_string();
    info.title = title;
    info.duration = duration;
    info.thumbnail = first_url(&attrs, &["data-audioimage"]);
    info.uploader = first_text(
        &attrs,
        &["data-audio-producer", "data-audio-origin-site-name"],
    );
    info.ext = Some(formats[0].ext.clone());
    info.formats = formats;
    Ok(info)
}

fn first_text(attrs: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        attrs
            .get(*key)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    })
}

fn first_url(attrs: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    first_text(attrs, keys).filter(|value| value.starts_with("http"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><body>
      <button title="Audio abspielen" alt="Anhören" type="button"
        aria-label="Audio abspielen" class="b-button js-audio"
        data-audioreference="https://ondemand-mp3.dradio.de/file/dradio/2022/09/29/merkel_jahre_16_die_perle_der_uckermark_dlf_20220929_0020_c3edc065.mp3"
        data-audio-diraid="c3edc065"
        data-audio="https://ondemand-mp3.dradio.de/file/dradio/2022/09/29/merkel_jahre_16_die_perle_der_uckermark_dlf_20220929_0020_c3edc065.mp3"
        data-audioduration="2152"
        data-audiotitle="Der unwahrscheinliche Weg der Angela M. / Merkel-Jahre (1/6) - Die Perle der Uckermark"
        data-audioimage="https://bilder.deutschlandfunk.de/FI/LE/_9/bc/FILE_9bcca1ca64f1d621b03ce3d0b77d0b2b/8885580-jpg-100-512x512.jpg"
        data-audio-src="https://ondemand-mp3.dradio.de/file/dradio/2022/09/29/merkel_jahre_16_die_perle_der_uckermark_dlf_20220929_0020_c3edc065.mp3"
        data-audio-download-src="https://download.deutschlandfunk.de/file/dradio/2022/09/29/merkel_jahre_16_die_perle_der_uckermark_dlf_20220929_0020_c3edc065.mp3"
        data-audio-title="Der unwahrscheinliche Weg der Angela M. / Merkel-Jahre (1/6) - Die Perle der Uckermark"
        data-audio-producer="Deutschlandfunk"
        data-audio-series="Feature"
        data-audio-origin-site-name="deutschlandfunk"
        data-share-links="{&quot;__typename&quot;:&quot;ShareLinks&quot;}"></button>
      </body></html>"#;

    const HLS_PAGE: &str = r#"
      <html><body>
      <button alt="Anhören" data-audio-diraid="03a3eb19"
        data-audio="https://cdn.example.test/audio/03a3eb19/playlist.m3u8"
        data-audiotitle="Tanz der Saiteninstrumente"></button>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.deutschlandfunk.de/merkel-jahre-1-6-die-perle-der-uckermark-dlf-c3edc065-100.html",
            "https://deutschlandfunk.de/russische-athleten-kehren-zurueck-auf-die-sportbuehne-ein-gefaehrlicher-tueroeffner-dlf-d9cc1856-100.html",
            "https://www.deutschlandfunk.de/foo-dlf-03A3EB19-100.html?x=1",
        ] {
            assert!(DlfExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.deutschlandfunk.de/kommentare-und-themen-der-woche-100.html",
            "https://www.deutschlandfunk.de/tanz-der-saiteninstrumente-dlf-03a3eb1-100.html",
            "https://example.com/foo-dlf-c3edc065-100.html",
        ] {
            assert!(!DlfExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_mp3_button() {
        let info = parse_page(
            PAGE,
            "c3edc065",
            "https://www.deutschlandfunk.de/merkel-jahre-1-6-die-perle-der-uckermark-dlf-c3edc065-100.html",
        )
        .expect("info");
        assert_eq!(info.id, "c3edc065");
        assert_eq!(
            info.title,
            "Der unwahrscheinliche Weg der Angela M. / Merkel-Jahre (1/6) - Die Perle der Uckermark"
        );
        assert_eq!(info.duration, Some(2152.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://bilder.deutschlandfunk.de/FI/LE/_9/bc/FILE_9bcca1ca64f1d621b03ce3d0b77d0b2b/8885580-jpg-100-512x512.jpg")
        );
        assert_eq!(info.uploader.as_deref(), Some("Deutschlandfunk"));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(
            format.url,
            "https://download.deutschlandfunk.de/file/dradio/2022/09/29/merkel_jahre_16_die_perle_der_uckermark_dlf_20220929_0020_c3edc065.mp3"
        );
        assert_eq!(format.ext, "mp3");
        assert_eq!(format.vcodec.as_deref(), Some("none"));
        assert_eq!(format.acodec.as_deref(), Some("mp3"));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
    }

    #[test]
    fn parses_hls_button_as_single_manifest() {
        let info = parse_page(
            HLS_PAGE,
            "03a3eb19",
            "https://www.deutschlandfunk.de/x-dlf-03a3eb19-100.html",
        )
        .expect("info");
        assert_eq!(info.title, "Tanz der Saiteninstrumente");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
    }

    #[test]
    fn missing_button_is_an_error() {
        let err = parse_page(
            "<html><body>no player</body></html>",
            "c3edc065",
            "https://www.deutschlandfunk.de/x-dlf-c3edc065-100.html",
        )
        .unwrap_err();
        assert!(err.to_string().contains("Anhören"));
    }
}
