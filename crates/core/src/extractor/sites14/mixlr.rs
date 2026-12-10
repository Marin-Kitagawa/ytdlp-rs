//! Mixlr live events and recordings.
//!
//! Ported from `yt_dlp/extractor/mixlr.py` (`MixlrIE` and
//! `MixlrRecoringIE`). Both call the public v3 JSON API on `api.mixlr.com`.
//! A live event exposes `included[0].attributes.progressive_stream_url`; the
//! extractor HEADs it to learn the container (the CDN often omits an
//! extension), falling back to MP3. Recordings carry `file_format` and a
//! signed R2 URL.
//!
//! Ended events have no progressive stream; upstream reports that expected
//! condition, and so does this port.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{audio_codec, get_json, head_ext, path_ext};

pub struct MixlrEventExtractor;
pub struct MixlrRecordingExtractor;

impl Extractor for MixlrEventExtractor {
    fn key(&self) -> &'static str {
        "mixlr"
    }

    fn suitable(&self, url: &str) -> bool {
        event_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (username, event_id) = event_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Mixlr event URL: {url}")))?;
        let payload = get_json(
            ctx,
            &format!("https://api.mixlr.com/v3/channels/{username}/events/{event_id}"),
            &[("Accept", "application/json")],
            "Mixlr event JSON",
        )?;
        let stream = at(&payload, &["included"])
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| text_at(item, &["attributes", "progressive_stream_url"]));
        let ext = stream
            .as_deref()
            .and_then(|url| head_ext(ctx, url))
            .or_else(|| stream.as_deref().and_then(path_ext));
        parse_event(&payload, &username, &event_id, url, ext)
    }
}

impl Extractor for MixlrRecordingExtractor {
    fn key(&self) -> &'static str {
        "mixlr:recording"
    }

    fn suitable(&self, url: &str) -> bool {
        recording_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (username, recording_id) = recording_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Mixlr recording URL: {url}")))?;
        let payload = get_json(
            ctx,
            &format!("https://api.mixlr.com/v3/channels/{username}/recordings/{recording_id}"),
            &[("Accept", "application/json")],
            "Mixlr recording JSON",
        )?;
        parse_recording(&payload, &username, &recording_id, url)
    }
}

/// Split `<username>.mixlr.com` into the channel name and path segments.
fn channel(input: &str) -> Option<(String, Vec<String>)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let prefix = host.strip_suffix(".mixlr.com")?;
    if prefix.is_empty() {
        return None;
    }
    let username = prefix.rsplit('.').next()?.to_string();
    if username.is_empty() {
        return None;
    }
    Some((username, path_segments(&parsed)))
}

pub fn event_parts(input: &str) -> Option<(String, String)> {
    let (username, segments) = channel(input)?;
    match segments.as_slice() {
        [events, id, ..] if events.as_str() == "events" => (!id.is_empty()
            && id.chars().all(|ch| ch.is_ascii_digit()))
        .then_some((username, id.clone())),
        _ => None,
    }
}

pub fn recording_parts(input: &str) -> Option<(String, String)> {
    let (username, segments) = channel(input)?;
    match segments.as_slice() {
        [recordings, id, ..] if recordings.as_str() == "recordings" => (!id.is_empty()
            && id.chars().all(|ch| ch.is_ascii_digit()))
        .then_some((username, id.clone())),
        _ => None,
    }
}

/// Map a live-event JSON document onto `Info`.
pub fn parse_event(
    payload: &Value,
    username: &str,
    event_id: &str,
    webpage_url: &str,
    resolved_ext: Option<String>,
) -> Result<Info, Error> {
    let data = at(payload, &["data", "attributes"])
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!("Mixlr event {event_id} has no `data.attributes`"))
        })?;
    let included = at(payload, &["included"])
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| at(item, &["attributes"]));

    let stream = included
        .and_then(|value| text_at(value, &["progressive_stream_url"]))
        .filter(|url| url.starts_with("http"));
    let Some(stream) = stream else {
        let starts_at = text_at(data, &["starts_at"]).unwrap_or_default();
        return Err(Error::NoMedia(if starts_at.is_empty() {
            format!("Mixlr event {event_id} has no progressive stream")
        } else {
            format!("Mixlr event {event_id} will start at {starts_at}")
        }));
    };

    let ext = resolved_ext
        .or_else(|| path_ext(&stream))
        .unwrap_or_else(|| "mp3".to_string());

    let mut info = Info::new("mixlr", webpage_url);
    info.id = event_id.to_string();
    info.title = included
        .and_then(|value| text_at(value, &["title"]))
        .or_else(|| text_at(data, &["title"]))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| event_id.to_string());
    info.description = text_at(data, &["description"]).filter(|text| !text.is_empty());
    info.thumbnail = text_at(data, &["artwork_url"]).filter(|url| url.starts_with("http"));
    info.uploader = Some(username.to_string());
    info.ext = Some(ext.clone());
    info.formats = vec![Format {
        format_id: "live".into(),
        url: stream,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(audio_codec(&ext).into()),
        ..Default::default()
    }];
    Ok(info)
}

/// Map a recording JSON document onto `Info`.
pub fn parse_recording(
    payload: &Value,
    username: &str,
    recording_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let data = at(payload, &["data", "attributes"])
        .filter(|value| value.is_object())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Mixlr recording {recording_id} has no `data.attributes`"
            ))
        })?;
    let url = text_at(data, &["url"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!("Mixlr recording {recording_id} has no media URL"))
        })?;
    let ext = text_at(data, &["file_format"])
        .map(|value| value.to_ascii_lowercase())
        .filter(|value| !value.is_empty())
        .or_else(|| path_ext(&url))
        .unwrap_or_else(|| "mp3".to_string());

    let mut info = Info::new("mixlr:recording", webpage_url);
    info.id = recording_id.to_string();
    info.title = text_at(data, &["title"])
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| recording_id.to_string());
    info.description = text_at(data, &["description"]).filter(|text| !text.is_empty());
    info.duration = f64_at(data, &["duration"]);
    info.thumbnail = text_at(data, &["artwork_url"]).filter(|url| url.starts_with("http"));
    info.uploader = Some(username.to_string());
    info.ext = Some(ext.clone());
    info.formats = vec![Format {
        format_id: "audio".into(),
        url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(audio_codec(&ext).into()),
        ..Default::default()
    }];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENT: &str = r#"{
      "data": {"id": "5473976", "type": "event", "attributes": {
        "title": "eastlondonmosque's live event",
        "description": "Friday khutbah",
        "starts_at": "2026-04-12T13:16:50.000Z",
        "artwork_url": "https://imagescdn.mixlr.com/abc.jpg?w=2048"
      }},
      "included": [{"id": "1", "type": "event", "attributes": {
        "title": "eastlondonmosque's live event",
        "live": true,
        "progressive_stream_url": "https://listen.mixlr.com/f5be03c7e293850a36c9f5184af55184"
      }}]
    }"#;

    const RECORDING: &str = r#"{
      "data": {"id": "3278468", "type": "recording", "attributes": {
        "title": "Solution Night's live event",
        "description": "",
        "duration": 10358,
        "file_format": "mp3",
        "url": "https://mixlr-recordings-production.example.r2.cloudflarestorage.com/audio/x/base.aac?response-content-type=application%2Fmp3",
        "artwork_url": "https://imagescdn.mixlr.com/abc.jpg?w=2048",
        "user_id": "8643484"
      }}
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://suncity-104-9fm.mixlr.com/events/4387115",
            "https://www.brcountdown.mixlr.com/events/4395480",
            "https://biblewayng.mixlr.com/recordings/2375193",
            "https://solution.mixlr.com/recordings/3278468?x=1",
        ] {
            let ok = MixlrEventExtractor.suitable(url) || MixlrRecordingExtractor.suitable(url);
            assert!(ok, "{url}");
        }
        for url in [
            "https://mixlr.com/events/4387115",
            "https://suncity.mixlr.com/",
            "https://example.com/events/4387115",
            "https://suncity.mixlr.com/events/not-a-number",
        ] {
            assert!(!MixlrEventExtractor.suitable(url), "{url}");
            assert!(!MixlrRecordingExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_live_event_stream() {
        let payload: Value = serde_json::from_str(EVENT).unwrap();
        let info = parse_event(
            &payload,
            "eastlondonmosque",
            "5473976",
            "https://eastlondonmosque.mixlr.com/events/5473976",
            Some("mp3".into()),
        )
        .expect("info");
        assert_eq!(info.id, "5473976");
        assert_eq!(info.title, "eastlondonmosque's live event");
        assert_eq!(info.description.as_deref(), Some("Friday khutbah"));
        assert_eq!(info.uploader.as_deref(), Some("eastlondonmosque"));
        assert_eq!(
            info.formats[0].url,
            "https://listen.mixlr.com/f5be03c7e293850a36c9f5184af55184"
        );
        assert_eq!(info.formats[0].ext, "mp3");
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
    }

    #[test]
    fn ended_event_without_stream_is_reported() {
        let payload = serde_json::json!({
          "data": {"attributes": {"title": "x", "starts_at": "2026-01-01T00:00:00Z"}},
          "included": [{"attributes": {}}]
        });
        let err =
            parse_event(&payload, "u", "1", "https://u.mixlr.com/events/1", None).unwrap_err();
        assert!(err.to_string().contains("will start at"));
    }

    #[test]
    fn parses_recording() {
        let payload: Value = serde_json::from_str(RECORDING).unwrap();
        let info = parse_recording(
            &payload,
            "solution",
            "3278468",
            "https://solution.mixlr.com/recordings/3278468",
        )
        .expect("info");
        assert_eq!(info.id, "3278468");
        assert_eq!(info.title, "Solution Night's live event");
        assert_eq!(info.duration, Some(10358.0));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        assert_eq!(info.uploader.as_deref(), Some("solution"));
        assert!(info.formats[0]
            .url
            .ends_with("base.aac?response-content-type=application%2Fmp3"));
        assert_eq!(info.formats[0].acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn recording_without_url_is_an_error() {
        let payload = serde_json::json!({"data": {"attributes": {"title": "x"}}});
        let err =
            parse_recording(&payload, "u", "1", "https://u.mixlr.com/recordings/1").unwrap_err();
        assert!(err.to_string().contains("media URL"));
    }
}
