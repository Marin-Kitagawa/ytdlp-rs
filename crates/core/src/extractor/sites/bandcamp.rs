//! Bandcamp tracks.
//!
//! Ported from `yt_dlp/extractor/bandcamp.py` (`BandcampIE._real_extract`):
//! the page embeds its player data in the `data-tralbum` attribute, which holds
//! `trackinfo[0].file` with `{format_id: url}` entries such as
//! `mp3-128: https://.../mp3-128/...`. `data-embed` supplies the artist.
//! Free-download bundles are not fetched (upstream adds those as extra
//! formats); only the streaming files are exposed.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{at, f64_at, html_unescape, json_object_at, request_text, text_at};

static OG_IMAGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:image["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:image regex")
});

pub struct BandcampExtractor;

impl Extractor for BandcampExtractor {
    fn key(&self) -> &'static str {
        "bandcamp"
    }

    fn suitable(&self, url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(url.trim()) else {
            return false;
        };
        super::host_ends_with(&parsed, "bandcamp.com")
            && super::path_segments(&parsed)
                .first()
                .map(|segment| segment == "track")
                .unwrap_or(false)
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let page = request_text(ctx, url, &[], "Bandcamp track page")?;
        parse_page(&page, url)
    }
}

/// Find a `data-<name>="{...}"` attribute and parse its JSON.
fn data_attribute(html: &str, name: &str) -> Option<Value> {
    let marker = format!("data-{name}=");
    let marker_start = html.find(&marker)?;
    let after_marker = marker_start + marker.len();
    let brace_offset = html[after_marker..].find('{')?;
    let start = after_marker + brace_offset;
    let object = json_object_at(html, start)?;
    serde_json::from_str(object).ok()
}

/// Map a track page onto `Info`.
pub fn parse_page(raw_html: &str, webpage_url: &str) -> Result<Info, Error> {
    // Attributes may HTML-encode their quotes; decoding first makes the
    // embedded JSON parseable either way.
    let html = html_unescape(raw_html);
    let tralbum = data_attribute(&html, "tralbum").ok_or_else(|| {
        Error::NoMedia(
            "Bandcamp page has no `data-tralbum` JSON; it may be an album or a non-track page"
                .to_string(),
        )
    })?;
    let track = at(&tralbum, &["trackinfo"])
        .and_then(Value::as_array)
        .and_then(|tracks| tracks.first())
        .filter(|track| track.is_object())
        .ok_or_else(|| Error::NoMedia("Bandcamp page has no trackinfo entry".to_string()))?;

    let mut formats = Vec::new();
    if let Some(files) = track.get("file").and_then(Value::as_object) {
        for (format_id, value) in files {
            let Some(url) = value.as_str().filter(|url| url.starts_with("http")) else {
                continue;
            };
            let mut parts = format_id.splitn(2, '-');
            let ext = parts.next().unwrap_or("mp3").to_string();
            let abr = parts.next().and_then(|value| value.parse::<f64>().ok());
            formats.push(Format {
                format_id: format_id.clone(),
                url: url.to_string(),
                ext: ext.clone(),
                protocol: "https".into(),
                vcodec: Some("none".into()),
                acodec: Some(ext),
                abr,
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(
            "Bandcamp track exposes no streaming files (the release may be paid or region-locked)"
                .to_string(),
        ));
    }

    let embed = data_attribute(&html, "embed");
    let artist = at(&tralbum, &["current", "artist"])
        .and_then(Value::as_str)
        .or_else(|| at(&tralbum, &["artist"]).and_then(Value::as_str))
        .or_else(|| {
            embed
                .as_ref()
                .and_then(|embed| at(embed, &["artist"]).and_then(Value::as_str))
        });

    let track_title = text_at(track, &["title"]).unwrap_or_else(|| "Bandcamp track".to_string());
    let title = artist
        .map(|artist| format!("{artist} - {track_title}"))
        .unwrap_or_else(|| track_title.clone());

    let track_id = text_at(track, &["track_id"])
        .or_else(|| text_at(track, &["id"]))
        .or_else(|| text_at(&tralbum, &["id"]))
        .unwrap_or_else(|| track_title.clone());

    let duration = f64_at(track, &["duration"]);
    let thumbnail = OG_IMAGE_RE
        .captures(&html)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string());

    let mut info = Info::new("bandcamp", webpage_url);
    info.id = track_id;
    info.title = title;
    info.uploader = artist.map(str::to_string);
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
      <meta property="og:image" content="https://f4.bcbits.test/img/fixture.jpg">
      </head><body>
      <div id="pagedata" data-tralbum='{"id": 1812978515, "artist": "Fixture Artist", "current": {"artist": "Fixture Artist"}, "trackinfo": [{"id": 1812978515, "track_id": 1812978515, "title": "Fixture Track", "track_num": 1, "duration": 9.8485, "file": {"mp3-128": "https://p4.bcbits.test/stream/mp3-128/fixture.mp3", "aac-hi": "https://p4.bcbits.test/stream/aac-hi/fixture.m4a"}}]}'></div>
      <script data-embed='{"artist": "Fixture Artist", "album_art": "https://f4.bcbits.test/img/fixture.jpg"}'></script>
      </body></html>"#;

    #[test]
    fn url_matching() {
        assert!(BandcampExtractor.suitable("https://benprunty.bandcamp.com/track/lanius-battle"));
        assert!(!BandcampExtractor.suitable("https://benprunty.bandcamp.com/album/ftl"));
        assert!(!BandcampExtractor.suitable("https://example.com/track/x"));
    }

    #[test]
    fn page_parses_streaming_files() {
        let info = parse_page(PAGE, "https://fixture.bandcamp.com/track/fixture").expect("info");
        assert_eq!(info.id, "1812978515");
        assert_eq!(info.title, "Fixture Artist - Fixture Track");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Artist"));
        assert_eq!(info.duration, Some(9.8485));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://f4.bcbits.test/img/fixture.jpg")
        );
        assert_eq!(info.formats.len(), 2);
        let mp3 = info
            .formats
            .iter()
            .find(|format| format.format_id == "mp3-128")
            .unwrap();
        assert!(mp3.is_audio_only());
        assert_eq!(mp3.ext, "mp3");
        assert_eq!(mp3.abr, Some(128.0));
        assert_eq!(mp3.acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn missing_tralbum_is_an_error() {
        let err = parse_page("<html></html>", "https://x.bandcamp.com/track/y").unwrap_err();
        assert!(err.to_string().contains("data-tralbum"));
    }
}
