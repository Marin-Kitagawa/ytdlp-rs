//! Clyp audio clips.
//!
//! Ported from `yt_dlp/extractor/clyp.py` (`ClypIE._real_extract`): the clip
//! metadata comes from `https://api.clyp.it/{id}` and the page may expose an
//! additional WAV stream through the `wavStreamUrl` JavaScript variable.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, host_ends_with, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::url_encode;

static WAV_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)var\s*wavStreamUrl\s*=\s*["'](https?://[^"']+)["']"#).expect("Clyp WAV regex")
});

pub struct ClypExtractor;

impl Extractor for ClypExtractor {
    fn key(&self) -> &'static str {
        "clyp"
    }

    fn suitable(&self, url: &str) -> bool {
        clip_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = clip_id(url).ok_or_else(|| Error::NoMedia(format!("not a Clyp URL: {url}")))?;
        let token = url::Url::parse(url.trim()).ok().and_then(|parsed| {
            parsed
                .query_pairs()
                .find(|(key, _)| key == "token")
                .map(|(_, value)| value.into_owned())
        });
        let mut api_url = format!("https://api.clyp.it/{id}");
        if let Some(token) = token {
            api_url.push_str(&format!("?token={}", url_encode(&token)));
        }
        let metadata = crate::extractor::sites::fetch_json(ctx, &api_url, "Clyp API")?;
        let page = crate::extractor::sites::request_text(ctx, url, &[], "Clyp page")?;
        let wav_url = WAV_RE
            .captures(&page)
            .and_then(|captures| captures.get(1))
            .map(|value| value.as_str().to_string());
        parse_metadata(&metadata, wav_url.as_deref(), &id, url)
    }
}

fn clip_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "clyp.it") {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = segments.first()?;
    (id.chars().all(|ch| ch.is_ascii_alphanumeric()) && !id.is_empty()).then_some(id.clone())
}

/// Map a Clyp API response (plus an optional WAV URL) onto `Info`.
pub fn parse_metadata(
    metadata: &Value,
    wav_url: Option<&str>,
    id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let mut formats = Vec::new();
    for (secure, name, ext) in [
        ("", "Ogg", "ogg"),
        ("", "Mp3", "mp3"),
        ("Secure", "Ogg", "ogg"),
        ("Secure", "Mp3", "mp3"),
    ] {
        let key = format!("{secure}{name}Url");
        let Some(url) = text_at(metadata, &[key.as_str()]).filter(|url| url.starts_with("http"))
        else {
            continue;
        };
        formats.push(Format {
            format_id: format!("{secure}{name}"),
            url,
            ext: ext.into(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: Some(ext.into()),
            ..Default::default()
        });
    }
    if let Some(wav_url) = wav_url.filter(|url| url.starts_with("http")) {
        formats.push(Format {
            format_id: "wavStreamUrl".into(),
            url: wav_url.to_string(),
            ext: "wav".into(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: Some("wav".into()),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Clyp clip {id} exposes no audio files"
        )));
    }

    let mut info = Info::new("clyp", webpage_url);
    info.id = id.to_string();
    info.title = text_at(metadata, &["Title"]).unwrap_or_else(|| format!("Clyp {id}"));
    info.description = text_at(metadata, &["Description"]).filter(|text| !text.is_empty());
    info.duration = f64_at(metadata, &["Duration"]);
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = r##"{
      "Status": "DownloadDisabled",
      "AudioFileId": "iynkjk4b",
      "Title": "research",
      "Description": "#Research",
      "Duration": 51.278,
      "Url": "https://clyp.it/iynkjk4b",
      "Mp3Url": "https://a.clyp.it/iynkjk4b.mp3",
      "SecureMp3Url": "https://a.clyp.it/iynkjk4b.mp3",
      "OggUrl": "https://a.clyp.it/iynkjk4b.ogg",
      "SecureOggUrl": "https://a.clyp.it/iynkjk4b.ogg",
      "DateCreated": "2015-06-28T20:56:21.547Z"
    }"##;

    #[test]
    fn url_matching() {
        assert!(ClypExtractor.suitable("https://clyp.it/iynkjk4b"));
        assert!(ClypExtractor.suitable("https://www.clyp.it/b04p1odi?token=abc"));
        assert!(!ClypExtractor.suitable("https://clyp.it/"));
        assert!(!ClypExtractor.suitable("https://example.com/iynkjk4b"));
    }

    #[test]
    fn parses_formats() {
        let metadata: Value = serde_json::from_str(METADATA).unwrap();
        let info = parse_metadata(
            &metadata,
            Some("https://a.clyp.it/iynkjk4b.wav"),
            "iynkjk4b",
            "https://clyp.it/iynkjk4b",
        )
        .expect("info");
        assert_eq!(info.id, "iynkjk4b");
        assert_eq!(info.title, "research");
        assert_eq!(info.duration, Some(51.278));
        assert_eq!(info.formats.len(), 5);
        assert!(info
            .formats
            .iter()
            .all(|format| format.is_audio_only() && format.vcodec.as_deref() == Some("none")));
        let wav = info
            .formats
            .iter()
            .find(|format| format.format_id == "wavStreamUrl")
            .unwrap();
        assert_eq!(wav.ext, "wav");
    }

    #[test]
    fn extracts_wav_from_page() {
        let page = r#"<script>var wavStreamUrl = "https://a.clyp.it/x.wav";</script>"#;
        assert_eq!(
            WAV_RE
                .captures(page)
                .and_then(|captures| captures.get(1))
                .map(|value| value.as_str()),
            Some("https://a.clyp.it/x.wav")
        );
    }
}
