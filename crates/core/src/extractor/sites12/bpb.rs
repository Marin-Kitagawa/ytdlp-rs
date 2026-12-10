//! bpb.de (Bundeszentrale für politische Bildung) mediathek pages.
//!
//! Ported from `yt_dlp/extractor/bpb.py` (`BpbIE._real_extract`). The page
//! embeds a `<bpb-player>` custom element whose `:sources` attribute is a
//! JavaScript array of `{src, type, label}` objects pointing at progressive
//! MP4/MP3 files. Around it, the `opening-header__title` heading and the
//! OpenGraph metadata carry the human title and description.
//!
//! `js_to_json` is not available, so the small, well-formed `:sources` array is
//! read field by field. No URLs are constructed: every format URL comes from
//! the page.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{absolute, host_is, path_segments, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{decode_entities, get_text, html_attr, meta_content, remove_end};

static PLAYER_TAG_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<bpb-player\b(?:[^>"']|"[^"]*"|'[^']*')*>"#).expect("bpb player tag")
});
static SOURCE_OBJECT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)\{[^{}]*\}").expect("bpb source object"));
static TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<h2[^>]*class=["'][^"']*opening-header__title[^"']*["'][^>]*>(.*?)</h2>"#)
        .expect("bpb title")
});

pub struct BpbExtractor;

impl Extractor for BpbExtractor {
    fn key(&self) -> &'static str {
        "bpb"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a bpb.de page: {url}")))?;
        let page = get_text(ctx, url, &[], "bpb page")?;
        parse_page(&page, &id, url)
    }
}

/// First all-digit path segment, matching upstream's `(?P<id>\d+)` group.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !(host_is(&parsed, "bpb.de") || host_is(&parsed, "m.bpb.de")) {
        return None;
    }
    let segments = path_segments(&parsed);
    for (index, segment) in segments.iter().enumerate() {
        if segment.is_empty() || !segment.chars().all(|ch| ch.is_ascii_digit()) {
            continue;
        }
        // Reject numeric path components that are just a cache shard
        // (`/cache/images/4/522184_teaser_16x9.png`); upstream's regex is
        // looser, but a file name is never an article slug.
        match segments.get(index + 1) {
            None => return Some(segment.clone()),
            Some(next)
                if !next.contains('_')
                    && !next.contains('.')
                    && !next.chars().all(|ch| ch.is_ascii_digit()) =>
            {
                return Some(segment.clone())
            }
            Some(_) => continue,
        }
    }
    None
}

/// Map the bpb page onto `Info`.
pub fn parse_page(page: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let tag = PLAYER_TAG_RE
        .find(page)
        .map(|tag| tag.as_str())
        .ok_or_else(|| Error::NoMedia(format!("bpb page {video_id} has no <bpb-player>")))?;
    let sources = html_attr(tag, ":sources")
        .ok_or_else(|| Error::NoMedia(format!("bpb page {video_id} has no `:sources`")))?;

    let mut formats = Vec::new();
    for object in SOURCE_OBJECT_RE.find_iter(&sources) {
        let object = object.as_str();
        let Some(src) = js_field(object, "src") else {
            continue;
        };
        if !src.starts_with("http") {
            continue;
        }
        let mime = js_field(object, "type").unwrap_or_default();
        let Some(ext) = media_ext(&mime, &src) else {
            continue;
        };
        let label = js_field(object, "label").unwrap_or_default();
        let height = label
            .trim_end_matches(['p', 'P'])
            .parse::<u32>()
            .ok()
            .filter(|height| *height > 0);

        let is_audio = mime.trim_start().to_ascii_lowercase().starts_with("audio");
        let codec = mime
            .split_once("codecs=")
            .map(|(_, codec)| codec.trim().trim_matches(['"', '\'', ' ']))
            .and_then(|codec| codec.split('.').next())
            .map(|codec| codec.to_ascii_lowercase())
            .filter(|codec| !codec.is_empty());

        let mut format_id = if label.is_empty() {
            ext.clone()
        } else {
            format!("{ext}-{label}")
        };
        if let Some(codec) = codec.as_deref() {
            format_id.push('-');
            format_id.push_str(codec);
        }

        formats.push(Format {
            format_id,
            url: src,
            ext,
            protocol: "https".into(),
            vcodec: if is_audio {
                Some("none".into())
            } else {
                codec.clone()
            },
            acodec: if is_audio { Some("mp3".into()) } else { None },
            height,
            format_note: (!label.is_empty()).then_some(label),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "bpb page {video_id} exposed no usable media sources"
        )));
    }

    let title = page_title(page)
        .or_else(|| meta_content(page, "og:title").map(|title| remove_end(&title, " | bpb.de")))
        .ok_or_else(|| Error::NoMedia(format!("bpb page {video_id} has no title")))?;
    let description = meta_content(page, "og:description")
        .or_else(|| meta_content(page, "description"))
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());
    let thumbnail = html_attr(tag, "poster")
        .filter(|poster| !poster.is_empty())
        .and_then(|poster| absolute(webpage_url, &poster));

    let ext = formats.first().map(|format| format.ext.clone());
    let mut info = Info::new("bpb", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = meta_content(page, "publisher");
    info.thumbnail = thumbnail;
    info.ext = ext;
    info.formats = formats;
    Ok(info)
}

/// Text before the first nested tag inside `opening-header__title`.
fn page_title(page: &str) -> Option<String> {
    let inner = TITLE_RE.captures(page)?.get(1)?.as_str();
    let title = inner.split('<').next().unwrap_or(inner);
    let title = decode_entities(title);
    let title = title.trim();
    (!title.is_empty()).then(|| title.to_string())
}

/// Read one `key: 'value'` field from a small JavaScript object literal.
fn js_field(object: &str, key: &str) -> Option<String> {
    let pattern = format!(
        r#"(?is)\b{}\s*:\s*(?:'([^']*)'|"([^"]*)"|([^,}}\s]+))"#,
        regex::escape(key)
    );
    let regex = Regex::new(&pattern).ok()?;
    let captures = regex.captures(object)?;
    captures
        .get(1)
        .or_else(|| captures.get(2))
        .or_else(|| captures.get(3))
        .map(|value| value.as_str().trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Extension from a mime type, falling back to the URL suffix.
fn media_ext(mime: &str, url: &str) -> Option<String> {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let ext = match base.as_str() {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/ogg" => "ogv",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/mp4" => "m4a",
        "audio/aac" => "aac",
        "audio/ogg" => "ogg",
        "audio/webm" => "weba",
        _ => "",
    };
    if !ext.is_empty() {
        return Some(ext.to_string());
    }
    super::url_ext(url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
        <meta name="publisher" content="Bundeszentrale f&uuml;r politische Bildung" />
        <meta name="author" content="Institute for Strategic Dialogue Germany gGmbH (ISD) " />
        <meta property="og:title" content="Krieg, Flucht und Falschmeldungen | bpb.de" />
        <meta property="og:description" content="Ein Video &uuml;ber Desinformation." />
      </head><body>
        <h2 class="opening-header__title">Krieg, Flucht und Falschmeldungen: #wirstattDesinformation 2 <span class="opening-header__subtitle">Narrative &uuml;ber den Krieg </span></h2>
        <bpb-player
            :share="{'mail': 'mailto:?subject=x&amp;body=y'}"
            :sources="[
              {src:'https://mediathek.bpb.de/video/1/522184/mp4-av1-high.mp4', type: 'video/mp4; codecs=av01.0.09M.08', label: '1080p' }
              ,{src:'https://mediathek.bpb.de/video/1/522184/mp4-h264-high.mp4', type: 'video/mp4', label: '1080p' }
              ,{src:'https://mediathek.bpb.de/video/1/522184/mp4-h264-low.mp4', type: 'video/mp4', label: '720p' }
            ]"
            poster="/cache/images/4/522184_teaser_16x9_1240.png?DD6E5"
        ></bpb-player>
      </body></html>
    "#;

    const AUDIO_PAGE: &str = r#"
      <html><head><meta property="og:title" content="Folge 1 | bpb.de" /></head><body>
      <h2 class="opening-header__title">Folge 1: Eine Einf&uuml;hrung</h2>
      <bpb-player :sources="[{src:'https://mediathek.bpb.de/audio/1/315813/mp3-high.mp3', type: 'audio/mpeg', label: '128k' }]" poster="/x.png"></bpb-player>
      </body></html>
    "#;

    #[test]
    fn url_matching() {
        for url in [
            "http://www.bpb.de/mediathek/297/joachim-gauck-zu-1989-und-die-erinnerung-an-die-ddr",
            "https://www.bpb.de/mediathek/video/522184/krieg-flucht-und-falschmeldungen-wirstattdesinformation-2/",
            "https://www.bpb.de/517806/die-weltanschauung-der-neuen-rechten/",
            "https://m.bpb.de/mediathek/audio/315813/folge-1-eine-einfuehrung/",
        ] {
            assert!(BpbExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.bpb.de/",
            "https://www.bpb.de/mediathek/",
            "https://www.bpb.de/cache/images/4/522184_teaser_16x9_1240.png",
            "https://example.com/mediathek/522184/x",
        ] {
            assert!(!BpbExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_video_sources() {
        let info = parse_page(
            PAGE,
            "522184",
            "https://www.bpb.de/mediathek/video/522184/krieg-flucht-und-falschmeldungen-wirstattdesinformation-2/",
        )
        .expect("info");
        assert_eq!(info.id, "522184");
        assert_eq!(
            info.title,
            "Krieg, Flucht und Falschmeldungen: #wirstattDesinformation 2"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("Ein Video über Desinformation.")
        );
        assert_eq!(
            info.uploader.as_deref(),
            Some("Bundeszentrale für politische Bildung")
        );
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://www.bpb.de/cache/images/4/522184_teaser_16x9_1240.png?DD6E5")
        );
        assert_eq!(info.formats.len(), 3);
        let av1 = &info.formats[0];
        assert_eq!(av1.format_id, "mp4-1080p-av01");
        assert_eq!(av1.vcodec.as_deref(), Some("av01"));
        assert_eq!(av1.height, Some(1080));
        assert_eq!(
            av1.url,
            "https://mediathek.bpb.de/video/1/522184/mp4-av1-high.mp4"
        );
        assert_eq!(info.formats[2].height, Some(720));
    }

    #[test]
    fn parses_audio_source_as_audio_only() {
        let info = parse_page(
            AUDIO_PAGE,
            "315813",
            "https://www.bpb.de/mediathek/audio/315813/x/",
        )
        .expect("info");
        assert_eq!(info.formats.len(), 1);
        let audio = &info.formats[0];
        assert_eq!(audio.ext, "mp3");
        assert_eq!(audio.vcodec.as_deref(), Some("none"));
        assert_eq!(audio.acodec.as_deref(), Some("mp3"));
        assert!(audio.is_audio_only());
    }

    #[test]
    fn missing_player_is_an_error() {
        let err = parse_page("<html></html>", "1", "https://www.bpb.de/1/x/").unwrap_err();
        assert!(err.to_string().contains("<bpb-player>"));
    }
}
