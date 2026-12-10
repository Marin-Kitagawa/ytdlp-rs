//! TVW (Washington State's public-affairs network): on-demand events and the
//! live cable channels.
//!
//! Ported from `yt_dlp/extractor/tvw.py`:
//!
//! - `TvwIE` reads the `eventID`/`clientID` `<meta>` tags from the watch page,
//!   POSTs them to the Invintus event API and maps `streamingURIs` to HLS
//!   formats.
//! - `TvwTvChannelsIE` reads the `invintus-persistent-stream-frame` iframe,
//!   decodes the `encoder` query parameter (a JSON object) and lifts
//!   `live247URI` out of it.
//!
//! The Invintus API only asks for the public `embedder` authorization and a
//! fixed widget key; no signature is computed. The two playlist extractors
//! (`TvwNewsIE`, and the series pages of other batches) are not ported because
//! the shared model has no playlist entry list.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{json, Value};

use crate::extractor::sites::{host_is, path_segments, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{
    get_text, html_attr, manifest_format, meta_content, post_json, query_param, remove_end,
};

const EVENT_API: &str = "https://api.v3.invintus.com/v2/Event/getDetailed";
const EMBED_AUTH: &str = "embedder";
const EMBED_KEY: &str = "7WhiEBzijpritypp8bqcU7pfU9uicDR";

static IFRAME_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?is)<iframe\b[^>]*>").expect("iframe regex"));

pub struct TvwExtractor;

impl Extractor for TvwExtractor {
    fn key(&self) -> &'static str {
        "tvw"
    }

    fn suitable(&self, url: &str) -> bool {
        event_display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let _display_id = event_display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a TVW event URL: {url}")))?;

        let page = get_text(ctx, url, &[], "TVW page")?;
        let client_id = meta_content(&page, "clientID")
            .ok_or_else(|| Error::NoMedia("TVW page has no `clientID` meta tag".to_string()))?;
        let event_id = meta_content(&page, "eventID")
            .ok_or_else(|| Error::NoMedia("TVW page has no `eventID` meta tag".to_string()))?;

        let body = json!({
            "clientID": client_id,
            "eventID": event_id,
            "showStreams": true,
        })
        .to_string();
        let data = post_json(
            ctx,
            EVENT_API,
            &body,
            &[("authorization", EMBED_AUTH), ("wsc-api-key", EMBED_KEY)],
            "TVW event JSON",
        )?;
        let page_title = meta_content(&page, "og:title")
            .map(|title| remove_end(&title, " - TVW"))
            .filter(|title| !title.is_empty());
        let mut info = parse_event(&data, &event_id, page_title, url)?;
        info.id = event_id;
        info.extractor_key = "tvw".into();
        Ok(info)
    }
}

pub struct TvwTvChannelsExtractor;

impl Extractor for TvwTvChannelsExtractor {
    fn key(&self) -> &'static str {
        "tvw:tvchannels"
    }

    fn suitable(&self, url: &str) -> bool {
        channel_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let video_id = channel_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a TVW channel URL: {url}")))?;
        let page = get_text(ctx, url, &[], "TVW channel page")?;
        parse_channel(&page, &video_id, url)
    }
}

/// Event display id from `tvw.org/video/{slug}` or `tvw.org/watch?eventID={n}`.
pub fn event_display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "tvw.org") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.first().map(String::as_str) {
        Some("video") => segments.get(1).filter(|id| !id.is_empty()).cloned(),
        Some("watch") => super::query_param(input, "eventID")
            .filter(|id| id.chars().all(|ch| ch.is_ascii_digit())),
        _ => None,
    }
}

/// Channel id from `tvw.org/tvchannels/{id}`.
pub fn channel_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "tvw.org") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [channels, id, ..] if channels == "tvchannels" => (!id.is_empty()).then_some(id.clone()),
        _ => None,
    }
}

/// Map the Invintus `Event/getDetailed` response onto `Info`.
pub fn parse_event(
    root: &Value,
    event_id: &str,
    page_title: Option<String>,
    webpage_url: &str,
) -> Result<Info, Error> {
    let data = root
        .get("data")
        .filter(|value| !value.is_null())
        .ok_or_else(|| Error::NoMedia("TVW event API returned no `data` object".to_string()))?;

    let title = data
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_string)
        .or(page_title)
        .ok_or_else(|| Error::NoMedia(format!("TVW event {event_id} has no title")))?;

    let urls = streaming_urls(data.get("streamingURIs"));
    if urls.is_empty() {
        return Err(Error::NoMedia(format!(
            "TVW event {event_id} has no streaming URIs"
        )));
    }

    let formats: Vec<Format> = urls
        .iter()
        .enumerate()
        .map(|(index, url)| {
            manifest_format(
                if index == 0 {
                    "hls".to_string()
                } else {
                    format!("hls-{}", index + 1)
                },
                url,
                "m3u8_native",
                "mp4",
            )
        })
        .collect();

    let description = data
        .get("description")
        .and_then(Value::as_str)
        .map(strip_html)
        .filter(|text| !text.is_empty());
    let thumbnail = data
        .get("videoThumbnail")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("http"))
        .map(str::to_string);

    let mut info = Info::new("tvw", webpage_url);
    info.id = event_id.to_string();
    info.title = title;
    info.description = description;
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

/// Map the live-channel page onto `Info`.
pub fn parse_channel(page: &str, channel_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let frame = IFRAME_RE
        .find_iter(page)
        .map(|tag| tag.as_str())
        .find(|tag| html_attr(tag, "id").as_deref() == Some("invintus-persistent-stream-frame"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "TVW channel {channel_id} has no Invintus stream frame"
            ))
        })?;
    let src = html_attr(frame, "src")
        .ok_or_else(|| Error::NoMedia(format!("TVW channel {channel_id} frame has no src")))?;
    let encoder = query_param(&src, "encoder")
        .ok_or_else(|| Error::NoMedia(format!("TVW channel {channel_id} has no encoder")))?;
    let encoder: Value = serde_json::from_str(&encoder).map_err(|err| {
        Error::NoMedia(format!(
            "TVW channel {channel_id} encoder is not JSON: {err}"
        ))
    })?;
    let m3u8 = encoder
        .get("live247URI")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("TVW channel {channel_id} has no `live247URI`")))?;

    let title = meta_content(page, "og:title")
        .map(|title| remove_end(&title, " - TVW"))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("TVW channel {channel_id}"));

    let mut info = Info::new("tvw:tvchannels", webpage_url);
    info.id = channel_id.to_string();
    info.title = title;
    info.thumbnail = meta_content(page, "og:image");
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", m3u8, "m3u8_native", "mp4")];
    Ok(info)
}

/// Flatten `streamingURIs`, which is an object of `{main, backup, ...}` URLs.
fn streaming_urls(value: Option<&Value>) -> Vec<String> {
    fn collect(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::String(url) if url.starts_with("http") => {
                if !out.contains(url) {
                    out.push(url.clone());
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect(item, out);
                }
            }
            Value::Object(map) => {
                for item in map.values() {
                    collect(item, out);
                }
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    if let Some(value) = value {
        collect(value, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EVENT: &str = r#"{
      "errors": {"hasError": false, "message": null},
      "data": {
        "eventID": "2024011211",
        "clientID": "9375922947",
        "title": "Billy Frank Jr. Statue Maquette Unveiling Ceremony",
        "description": "<p>An unveiling ceremony is held in the State Reception Room.</p>",
        "videoThumbnail": "https://invintus-client-images.s3.amazonaws.com/9375922947/x.jpg",
        "startDateTime": "2024-01-10 16:00:00",
        "locationName": "Legislative Building",
        "eventStatus": "published",
        "streamingURIs": {
          "main": "https://api.v3.invintus.com/StreamURI/hls/9375922947/2024011211/media.m3u8",
          "backup": null
        },
        "captionPath": "https://invintus-client-transcripts.s3.amazonaws.com/9375922947/2024011211.vtt"
      },
      "meta": "Event does not exist."
    }"#;

    const CHANNEL: &str = r#"
      <html><head>
      <meta property="og:title" content="TVW Cable Channel Live Stream - TVW" />
      <meta property="og:image" content="https://tvw.org/logo.png" />
      </head><body>
      <iframe id="invintus-persistent-stream-frame" src="https://player.invintus.com/index.html?clientID=9375922947&#038;encoder=%7B%22encoderID%22%3A%22TVWAIR%22%2C%22streamName%22%3A%22TVWAIR%22%2C%22live247URI%22%3A%22https%3A%2F%2Fapi.v3.invintus.com%2FStreamURI%2Fpersis%2F9375922947%2FTVWAIR%2Fmedia.m3u8%22%7D&#038;model=%7B%22key%22%3A%22encoder%22%7D" width="100%" height="720px" frameborder="0" allowfullscreen></iframe>
      </body></html>
    "#;

    #[test]
    fn url_matching() {
        for url in [
            "https://tvw.org/video/billy-frank-jr-statue-maquette-unveiling-ceremony-2024011211/",
            "https://tvw.org/video/home-warranties-workgroup-2",
            "https://tvw.org/watch?eventID=2025041235",
            "https://www.tvw.org/watch?foo=1&eventID=2022041111",
        ] {
            assert!(TvwExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://tvw.org/",
            "https://tvw.org/tvchannels/air/",
            "https://tvw.org/2024/01/the-impact-issues-to-watch/",
            "https://example.com/video/x",
        ] {
            assert!(!TvwExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://tvw.org/tvchannels/air/",
            "https://www.tvw.org/tvchannels/tvw2",
        ] {
            assert!(TvwTvChannelsExtractor.suitable(url), "{url}");
        }
        for url in ["https://tvw.org/tvchannels/", "https://tvw.org/video/x"] {
            assert!(!TvwTvChannelsExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_event_and_formats() {
        let root: Value = serde_json::from_str(EVENT).unwrap();
        let info = parse_event(
            &root,
            "2024011211",
            Some("Billy Frank Jr. Statue Maquette Unveiling Ceremony".into()),
            "https://tvw.org/video/billy-frank-jr-statue-maquette-unveiling-ceremony-2024011211/",
        )
        .expect("info");
        assert_eq!(info.id, "2024011211");
        assert_eq!(
            info.title,
            "Billy Frank Jr. Statue Maquette Unveiling Ceremony"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("An unveiling ceremony is held in the State Reception Room.")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(
            info.formats[0].url,
            "https://api.v3.invintus.com/StreamURI/hls/9375922947/2024011211/media.m3u8"
        );
    }

    #[test]
    fn missing_event_data_is_an_error() {
        let root: Value = serde_json::from_str(r#"{"data": null}"#).unwrap();
        let err = parse_event(&root, "1", None, "https://tvw.org/watch?eventID=1").unwrap_err();
        assert!(err.to_string().contains("no `data`"));
    }

    #[test]
    fn parses_live_channel() {
        let info = parse_channel(CHANNEL, "air", "https://tvw.org/tvchannels/air/").expect("info");
        assert_eq!(info.id, "air");
        assert_eq!(info.title, "TVW Cable Channel Live Stream");
        assert_eq!(info.thumbnail.as_deref(), Some("https://tvw.org/logo.png"));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(
            info.formats[0].url,
            "https://api.v3.invintus.com/StreamURI/persis/9375922947/TVWAIR/media.m3u8"
        );
    }
}
