//! StreetVoice songs.
//!
//! Ported from `yt_dlp/extractor/streetvoice.py` (`StreetVoiceIE._real_extract`):
//! `https://streetvoice.com/api/v4/song/{id}/` returns one song; the audio URL
//! is then requested from `hls/file/`, `file/` and `file/original/` (the latter
//! two are best-effort and often require a login).

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, host_ends_with, path_segments, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::audio_codec;

const API_BASE: &str = "https://streetvoice.com/api/v4/song";
const FIELDS: &str = "album,comments_count,created_at,id,image,length,likes_count,name,nickname,plays_count,profile,share_count,synopsis,user,username";

static BITRATE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\.mp3\.(\d+)k").expect("StreetVoice bitrate regex"));

pub struct StreetVoiceExtractor;

impl Extractor for StreetVoiceExtractor {
    fn key(&self) -> &'static str {
        "streetvoice"
    }

    fn suitable(&self, url: &str) -> bool {
        song_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = song_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a StreetVoice song URL: {url}")))?;
        let api_url = format!("{API_BASE}/{id}/?fields={FIELDS}");
        let song = crate::extractor::sites::fetch_json(ctx, &api_url, "StreetVoice song API")?;
        if song.get("error").is_some() {
            return Err(Error::NoMedia(format!(
                "StreetVoice song {id} is unavailable: {}",
                crate::extractor::sites::snippet(&song)
            )));
        }

        let mut format_urls = Vec::new();
        for (suffix, format_id) in [
            ("hls/file", "hls"),
            ("file", "http"),
            ("file/original", "original"),
        ] {
            let endpoint = format!("{API_BASE}/{id}/{suffix}/");
            let Ok(response) = post_empty_json(ctx, &endpoint) else {
                continue;
            };
            if let Some(media_url) =
                text_at(&response, &["file"]).filter(|url| url.starts_with("http"))
            {
                format_urls.push((format_id.to_string(), media_url));
            }
        }

        parse_song(&song, &format_urls, &id, url)
    }
}

fn post_empty_json(ctx: &Ctx, url: &str) -> Result<Value, Error> {
    let response = ctx
        .agent
        .post(url)
        .set("Accept", "application/json")
        .send_string("")
        .map_err(|err| {
            Error::NoMedia(format!(
                "StreetVoice format request for {url} failed: {err}"
            ))
        })?;
    let text = response
        .into_string()
        .map_err(|err| Error::NoMedia(format!("StreetVoice returned no body for {url}: {err}")))?;
    serde_json::from_str(&text)
        .map_err(|err| Error::NoMedia(format!("StreetVoice returned unexpected JSON: {err}")))
}

/// `https://(sub.)streetvoice.com/{user}/songs/{id}`
fn song_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "streetvoice.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 3 || segments[1] != "songs" {
        return None;
    }
    let id = &segments[2];
    (!id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())).then_some(id.clone())
}

/// Map the song metadata plus the resolved format URLs onto `Info`.
pub fn parse_song(
    song: &Value,
    format_urls: &[(String, String)],
    id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let mut formats = Vec::new();
    for (format_id, media_url) in format_urls {
        let is_hls = format_id == "hls";
        let ext = if is_hls {
            "mp3".to_string()
        } else {
            crate::extractor::sites3::media_ext(media_url, "mp3")
        };
        let bitrate = BITRATE_RE
            .captures(media_url)
            .and_then(|captures| captures.get(1))
            .and_then(|value| value.as_str().parse::<f64>().ok());
        formats.push(Format {
            format_id: format_id.clone(),
            url: media_url.clone(),
            ext: ext.clone(),
            protocol: if is_hls { "m3u8_native" } else { "https" }.into(),
            vcodec: Some("none".into()),
            acodec: Some(audio_codec(&ext)),
            abr: bitrate,
            tbr: bitrate,
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "StreetVoice song {id} exposes no audio files"
        )));
    }

    let user = song.get("user").unwrap_or(&Value::Null);
    let description = text_at(song, &["synopsis"])
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());

    let mut info = Info::new("streetvoice", webpage_url);
    info.id = id.to_string();
    info.title = text_at(song, &["name"]).unwrap_or_else(|| format!("StreetVoice {id}"));
    info.description = description;
    info.uploader =
        text_at(user, &["profile", "nickname"]).or_else(|| text_at(user, &["username"]));
    info.duration = f64_at(song, &["length"]);
    info.thumbnail = text_at(song, &["image"]).filter(|url| url.starts_with("http"));
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SONG: &str = r#"{
      "id": 123688,
      "name": "流浪",
      "image": "https://akstatic.streetvoice.com/music_albums/sk/ip/skippylu/fixture.jpg",
      "length": 270,
      "synopsis": "這個暑假我和丁丁組成了Crispy脆樂團\r\n\r\n流浪著\r\n\r\n",
      "plays_count": 35659,
      "likes_count": 735,
      "created_at": "2010-09-24T01:07:41+0800",
      "user": {
        "id": 627810,
        "username": "crispytheband",
        "profile": {"nickname": "Crispy脆樂團"}
      },
      "album": {"id": 9788, "name": "2010"}
    }"#;

    #[test]
    fn url_matching() {
        assert!(StreetVoiceExtractor.suitable("https://streetvoice.com/skippylu/songs/123688/"));
        assert!(StreetVoiceExtractor.suitable("http://tw.streetvoice.com/skippylu/songs/94440/"));
        assert!(!StreetVoiceExtractor.suitable("https://streetvoice.com/skippylu/songs/abc/"));
        assert!(!StreetVoiceExtractor.suitable("https://streetvoice.com/skippylu/"));
        assert!(!StreetVoiceExtractor.suitable("https://example.com/skippylu/songs/123688/"));
    }

    #[test]
    fn extracts_song_id() {
        assert_eq!(
            song_id("http://tw.streetvoice.com/skippylu/songs/94440/").as_deref(),
            Some("94440")
        );
    }

    #[test]
    fn parses_hls_format_and_bitrate() {
        let song: Value = serde_json::from_str(SONG).unwrap();
        let formats = vec![(
            "hls".to_string(),
            "https://akhls.streetvoice.com/music/sk/ip/skippylu/fixture.mp3.192khls.mp3.m3u8"
                .to_string(),
        )];
        let info = parse_song(
            &song,
            &formats,
            "123688",
            "https://streetvoice.com/skippylu/songs/123688/",
        )
        .expect("info");
        assert_eq!(info.id, "123688");
        assert_eq!(info.title, "流浪");
        assert_eq!(info.uploader.as_deref(), Some("Crispy脆樂團"));
        assert_eq!(info.duration, Some(270.0));
        let format = &info.formats[0];
        assert_eq!(format.format_id, "hls");
        assert_eq!(format.protocol, "m3u8_native");
        assert_eq!(format.ext, "mp3");
        assert_eq!(format.abr, Some(192.0));
        assert_eq!(format.tbr, Some(192.0));
        assert!(format.is_audio_only());
        assert!(info.description.as_deref().unwrap().contains("流浪著"));
    }

    #[test]
    fn no_audio_is_an_error() {
        let song: Value = serde_json::from_str(SONG).unwrap();
        let err = parse_song(
            &song,
            &[],
            "123688",
            "https://streetvoice.com/x/songs/123688/",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no audio files"));
    }
}
