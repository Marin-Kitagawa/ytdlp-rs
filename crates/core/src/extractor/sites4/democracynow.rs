//! Democracy Now! daily shows and stories.
//!
//! Ported from `yt_dlp/extractor/democracynow.py` (`DemocracynowIE`). Every
//! show and story page carries a `<script type="text/json">` block with the
//! title, image, mp4 renditions, audio file and captions. The extractor keeps
//! the four media keys upstream reads (`file`, `audio`, `video`,
//! `high_res_video`) and derives the id from the first file name exactly as
//! upstream does (`dn2015-0703-001.mp4` becomes `2015-0703-001`).

use std::collections::HashSet;

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{absolute, host_is, json_object_at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{media_ext, meta_content};

static JSON_SCRIPT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?i)<script[^>]*\btype\s*=\s*["']text/json["'][^>]*>"#)
        .expect("Democracy Now JSON script regex")
});

pub struct DemocracyNowExtractor;

impl Extractor for DemocracyNowExtractor {
    fn key(&self) -> &'static str {
        "democracynow"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Democracy Now! show URL: {url}")))?;
        let page = crate::extractor::sites::request_text(ctx, url, &[], "Democracy Now! page")?;
        parse_page(&page, &display, url)
    }
}

/// Path of a show/story page: `shows/2026/12/9` or `2026/12/9/slug`.
fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "democracynow.org") {
        return None;
    }
    let segments = path_segments(&parsed);
    let start = if segments.first().map(String::as_str) == Some("shows") {
        1
    } else {
        0
    };
    let date = segments.get(start..start + 3)?;
    let [year, month, day] = date else {
        return None;
    };
    let numeric = |part: &str, max: usize| {
        !part.is_empty() && part.len() <= max && part.chars().all(|ch| ch.is_ascii_digit())
    };
    if year.len() != 4 || !numeric(year, 4) || !numeric(month, 2) || !numeric(day, 2) {
        return None;
    }
    Some(segments[start..].join("/"))
}

/// The first `text/json` script block, as parsed JSON.
fn json_block(html: &str) -> Option<Value> {
    let marker = JSON_SCRIPT_RE.find(html)?;
    let start = marker.end() + html.get(marker.end()..)?.find('{')?;
    let object = json_object_at(html, start)?;
    serde_json::from_str(object).ok()
}

/// Map a Democracy Now! page onto `Info`.
pub fn parse_page(html: &str, display: &str, webpage_url: &str) -> Result<Info, Error> {
    let data = json_block(html).ok_or_else(|| {
        Error::NoMedia(format!(
            "Democracy Now! page {display} has no text/json block"
        ))
    })?;

    let mut formats = Vec::new();
    let mut seen = HashSet::new();
    for key in ["file", "audio", "video", "high_res_video"] {
        let Some(raw) = text_at(&data, &[key]).filter(|value| !value.is_empty()) else {
            continue;
        };
        let without_query = raw.split('?').next().unwrap_or(&raw);
        let Some(url) = absolute(webpage_url, without_query) else {
            continue;
        };
        if !seen.insert(url.clone()) {
            continue;
        }
        let ext = media_ext(&url, if key == "audio" { "m4a" } else { "mp4" });
        let audio_only = key == "audio";
        formats.push(Format {
            format_id: key.to_string(),
            url,
            ext: ext.clone(),
            protocol: "https".into(),
            vcodec: audio_only.then(|| "none".to_string()),
            acodec: audio_only.then(|| ext),
            format_note: Some(key.replace('_', " ")),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Democracy Now! page {display} exposes no media files"
        )));
    }

    let id = formats
        .first()
        .and_then(|format| {
            let base = format.url.split(['?', '#']).next()?.rsplit('/').next()?;
            let stem = base.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(base);
            Some(stem.strip_prefix("dn").unwrap_or(stem).to_string())
        })
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| display.replace('/', "-"));

    let mut info = Info::new("democracynow", webpage_url);
    info.id = id;
    info.title = text_at(&data, &["title"]).unwrap_or_else(|| format!("Democracy Now! {display}"));
    info.description = meta_content(html, "og:description");
    info.thumbnail = text_at(&data, &["image"]);
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .or_else(|| formats.first())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
      <meta property="og:description" content="The stories and guests from the December 9, 2026 show.">
      </head><body>
      <script type="text/json" data-page="show">{"file":"https://democracynow.cachefly.net/democracynow/360/dn2026-1209.mp4","high_res_video":"https://democracynow.cachefly.net/democracynow/720/dn2026-1209.mp4","audio":"https://democracynow.cachefly.net/democracynow/audio-m4a/dn2026-1209.m4a","image":"https://assets.democracynow.org/assets/default_content_image.jpg","title":"Daily Show for December 09, 2026"}</script>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.democracynow.org/shows/2026/12/9",
            "http://www.democracynow.org/2015/7/3/this_flag_comes_down_today_bree",
            "https://democracynow.org/shows/2015/7/3",
        ] {
            assert!(DemocracyNowExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.democracynow.org/",
            "https://www.democracynow.org/about",
            "https://www.democracynow.org/topics/iran",
            "https://www.democracynow.org/shows",
            "https://example.com/shows/2026/12/9",
        ] {
            assert!(!DemocracyNowExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_show_page() {
        let info = parse_page(
            PAGE,
            "shows/2026/12/9",
            "https://www.democracynow.org/shows/2026/12/9",
        )
        .expect("info");
        assert_eq!(info.id, "2026-1209");
        assert_eq!(info.title, "Daily Show for December 09, 2026");
        assert_eq!(
            info.description.as_deref(),
            Some("The stories and guests from the December 9, 2026 show.")
        );
        assert_eq!(info.formats.len(), 3);
        assert_eq!(info.formats[0].ext, "mp4");
        assert!(info.formats[0].has_video());
        let audio = info
            .formats
            .iter()
            .find(|format| format.format_id == "audio")
            .expect("audio format");
        assert!(audio.is_audio_only());
        assert_eq!(audio.acodec.as_deref(), Some("m4a"));
        assert_eq!(info.ext.as_deref(), Some("mp4"));
    }

    #[test]
    fn strips_query_from_media_urls() {
        let page = r#"<script type="text/json">{"title":"T","file":"/media/dn2020-0101.mp4?sig=abc"}</script>"#;
        let info =
            parse_page(page, "2020/1/1", "https://www.democracynow.org/2020/1/1").expect("info");
        assert_eq!(
            info.formats[0].url,
            "https://www.democracynow.org/media/dn2020-0101.mp4"
        );
        assert_eq!(info.id, "2020-0101");
    }

    #[test]
    fn page_without_media_is_an_error() {
        let page = r#"<script type="text/json">{"title":"T"}</script>"#;
        let err =
            parse_page(page, "2020/1/1", "https://www.democracynow.org/2020/1/1").unwrap_err();
        assert!(err.to_string().contains("no media files"));
    }
}
