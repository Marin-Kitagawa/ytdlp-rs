//! Omny.fm podcast episodes.
//!
//! Ported from `yt_dlp/extractor/omnyfm.py` (`OmnyfmIE._real_extract`). The
//! episode page is a Next.js app: the clip metadata lives under
//! `props.pageProps.clip` in the `__NEXT_DATA__` JSON. `AudioUrl` is a direct
//! progressive MP3.
//!
//! Playlist and show pages (`/shows/{id}` and `/shows/{id}/playlists`) are
//! handled upstream as playlists; the Rust model has no entries array, so only
//! single episodes are ported.

use crate::extractor::sites::{at, f64_at, host_is, path_segments, strip_html, text_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, path_ext, script_json, without_query};

pub struct OmnyfmExtractor;

impl Extractor for OmnyfmExtractor {
    fn key(&self) -> &'static str {
        "omnyfm"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (uploader_id, audio_id) = episode_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Omny.fm episode URL: {url}")))?;
        let page = get_text(ctx, url, &[], "Omny.fm page")?;
        parse_page(&page, &uploader_id, &audio_id, url)
    }
}

/// `omny.fm/shows/{uploader}/{id}[/embed]`, with `playlists` reserved for the
/// playlist extractor upstream.
pub fn episode_parts(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "omny.fm") {
        return None;
    }
    let segments = path_segments(&parsed);
    let (uploader, id, rest) = match segments.as_slice() {
        [shows, uploader, id, rest @ ..] if shows.as_str() == "shows" => (uploader, id, rest),
        _ => return None,
    };
    if id.as_str() == "playlists" || !rest.is_empty() && (rest.len() != 1 || rest[0] != "embed") {
        return None;
    }
    if uploader.is_empty() || id.is_empty() {
        return None;
    }
    Some((uploader.clone(), id.clone()))
}

/// Map the Next.js page data onto `Info`.
pub fn parse_page(
    html: &str,
    _uploader_id: &str,
    audio_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let next_data = script_json(html, "__NEXT_DATA__").ok_or_else(|| {
        Error::NoMedia(format!(
            "Omny.fm page for {audio_id} has no parsable `__NEXT_DATA__`"
        ))
    })?;
    let clip = at(&next_data, &["props", "pageProps", "clip"])
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Omny.fm page for {audio_id} carries no clip metadata"
            ))
        })?;

    let audio_url = text_at(clip, &["AudioUrl"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("Omny.fm clip {audio_id} has no `AudioUrl`")))?;

    let ext = path_ext(&audio_url).unwrap_or_else(|| "mp3".to_string());
    let filesize = u64_at(clip, &["PublishedAudioSizeInBytes"]);
    let mut info = Info::new("omnyfm", webpage_url);
    info.id = audio_id.to_string();
    info.title = text_at(clip, &["Title"])
        .map(|title| strip_html(&title))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| audio_id.to_string());
    info.description = text_at(clip, &["Description"])
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());
    info.duration = f64_at(clip, &["DurationSeconds"]);
    info.thumbnail = text_at(clip, &["ImageUrl"])
        .filter(|url| url.starts_with("http"))
        .map(|url| without_query(&url));
    info.uploader = at(clip, &["Program"])
        .and_then(|program| text_at(program, &["Name"]))
        .map(|name| strip_html(&name))
        .filter(|name| !name.is_empty());
    info.ext = Some(ext.clone());
    info.formats = vec![Format {
        format_id: "audio".into(),
        url: audio_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(super::audio_codec(&ext).into()),
        filesize,
        ..Default::default()
    }];
    // Upstream also records the uploader id, which the model has no field for;
    // the webpage URL already carries it.
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><body>
      <script id="__NEXT_DATA__" type="application/json">
      {"props":{"pageProps":{"clip":{
        "Title":"Cannabinoids <b>and</b> Sleep",
        "Description":"<p>A talk about sleep.</p>",
        "DurationSeconds":1840.274,
        "Episode":48,
        "ImageUrl":"https://www.omnycontent.com/d/clips/x/image.jpg?t=1573882046&size=Medium",
        "AudioUrl":"https://traffic.omny.fm/d/clips/x/audio.mp3",
        "PublishedAudioSizeInBytes":44123456,
        "PublishedUrl":"https://omny.fm/shows/sleep-hub/cannabinoids-and-sleep",
        "Program":{"Name":"Sleep Talk","Categories":["Health"]}
      },"type":"clip"}},"page":"/shows/[uploader]/[id]"}
      </script>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://omny.fm/shows/sleep-hub/cannabinoids-and-sleep",
            "https://omny.fm/shows/the-origin-of-things/a-song-of-hope/embed",
            "http://omny.fm/shows/asahi/sdgs-271?t=30",
            "https://omny.fm/shows/asahi/sdgs-271#x",
        ] {
            assert!(OmnyfmExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://omny.fm/shows/sleep-hub/playlists/sleep-talk",
            "https://omny.fm/shows/sleep-hub/playlists",
            "https://omny.fm/shows/sleep-hub",
            "https://example.com/shows/sleep-hub/episode",
        ] {
            assert!(!OmnyfmExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_clip_and_audio_format() {
        let info = parse_page(
            PAGE,
            "sleep-hub",
            "cannabinoids-and-sleep",
            "https://omny.fm/shows/sleep-hub/cannabinoids-and-sleep",
        )
        .expect("info");
        assert_eq!(info.id, "cannabinoids-and-sleep");
        assert_eq!(info.title, "Cannabinoids and Sleep");
        assert_eq!(info.description.as_deref(), Some("A talk about sleep."));
        assert_eq!(info.duration, Some(1840.274));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://www.omnycontent.com/d/clips/x/image.jpg")
        );
        assert_eq!(info.uploader.as_deref(), Some("Sleep Talk"));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.url, "https://traffic.omny.fm/d/clips/x/audio.mp3");
        assert_eq!(format.vcodec.as_deref(), Some("none"));
        assert_eq!(format.acodec.as_deref(), Some("mp3"));
        assert_eq!(format.filesize, Some(44_123_456));
    }

    #[test]
    fn missing_next_data_is_an_error() {
        let err = parse_page(
            "<html></html>",
            "sleep-hub",
            "x",
            "https://omny.fm/shows/sleep-hub/x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("__NEXT_DATA__"));
    }

    #[test]
    fn missing_audio_url_is_an_error() {
        let page =
            r#"<script id="__NEXT_DATA__">{"props":{"pageProps":{"clip":{"Title":"x"}}}}</script>"#;
        let err = parse_page(page, "u", "x", "https://omny.fm/shows/u/x").unwrap_err();
        assert!(err.to_string().contains("AudioUrl"));
    }
}
