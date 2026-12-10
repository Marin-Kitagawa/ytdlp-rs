//! BoxCast live and recorded broadcasts.
//!
//! Ported from `yt_dlp/extractor/boxcast.py` (`BoxCastVideoIE._real_extract`).
//! The viewer page embeds a `BOXCAST_PRELOAD` JavaScript object; its `broadcast`
//! and `view` values are plain JSON and carry the broadcast id plus the recorded
//! HLS playlist. The public JSON API used by upstream as its fallback
//! (`/broadcasts/{id}` and `/broadcasts/{id}/view`) is queried when the preload
//! is absent. Recorded broadcasts expose one HLS playlist; live/upcoming ones
//! expose no downloadable format.

use serde_json::Value;

use crate::extractor::sites::{fetch_json, host_is, json_object_at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

pub struct BoxcastExtractor;

impl Extractor for BoxcastExtractor {
    fn key(&self) -> &'static str {
        "boxcast"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a BoxCast video URL: {url}")))?;
        let page = crate::extractor::sites::request_text(ctx, url, &[], "BoxCast viewer page")?;
        let (preload_broadcast, preload_view) = parse_preload(&page);

        let broadcast = match preload_broadcast {
            Some(broadcast) => broadcast,
            None => fetch_json(
                ctx,
                &format!("https://api.boxcast.com/broadcasts/{id}"),
                "BoxCast broadcast API",
            )?,
        };
        let broadcast_id = text_at(&broadcast, &["id"]).unwrap_or_else(|| id.clone());
        let view = match preload_view {
            Some(view) => view,
            None => match fetch_json(
                ctx,
                &format!("https://api.boxcast.com/broadcasts/{broadcast_id}/view"),
                "BoxCast view API",
            ) {
                Ok(view) => view,
                Err(err) => {
                    ctx.log(format!(
                        "boxcast: view API failed for {broadcast_id}: {err}"
                    ));
                    Value::Null
                }
            },
        };
        parse_broadcast(&broadcast, &view, &id, url)
    }
}

/// `broadcast.data` and `view.data` from the page's `BOXCAST_PRELOAD` object.
///
/// The object is JavaScript (`channel:` keys are unquoted) but each nested value
/// is plain JSON, so the two values can be sliced out with a balanced-brace scan
/// instead of a full JS-to-JSON translator.
pub fn parse_preload(html: &str) -> (Option<Value>, Option<Value>) {
    let Some(marker) = html.find("BOXCAST_PRELOAD") else {
        return (None, None);
    };
    let Some(open) = html[marker..].find('{').map(|offset| marker + offset) else {
        return (None, None);
    };
    let Some(object) = json_object_at(html, open) else {
        return (None, None);
    };
    (
        preload_data(object, "broadcast"),
        preload_data(object, "view"),
    )
}

fn preload_data(object: &str, key: &str) -> Option<Value> {
    let pattern = format!(r"(?m)^\s*{key}\s*:");
    let regex = regex::Regex::new(&pattern).ok()?;
    let marker = regex.find(object)?;
    let open = object[marker.end()..].find('{')? + marker.end();
    let wrapper: Value = serde_json::from_str(json_object_at(object, open)?).ok()?;
    wrapper.get("data").cloned()
}

/// `view-embed/{id}`, `video-portal/{a}/{b}/{id}` and `channel/{channel}?b={id}`.
pub fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "boxcast.tv") {
        return None;
    }
    let segments = path_segments(&parsed);
    let candidate = match segments.as_slice() {
        [first, id, ..] if first == "view-embed" => id.clone(),
        [first, second, third, id, ..]
            if first == "video-portal" && !second.is_empty() && !third.is_empty() =>
        {
            id.clone()
        }
        [first, _channel, ..] if first == "channel" => parsed
            .query_pairs()
            .find(|(key, _)| key == "b")
            .map(|(_, value)| value.into_owned())?,
        _ => return None,
    };
    is_id(&candidate).then_some(candidate)
}

fn is_id(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_' || ch == '-')
}

/// Map the broadcast and view documents onto `Info`.
pub fn parse_broadcast(
    broadcast: &Value,
    view: &Value,
    fallback_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let id = text_at(broadcast, &["id"]).unwrap_or_else(|| fallback_id.to_string());
    let mut formats = Vec::new();
    let status = text_at(view, &["status"]).unwrap_or_default();
    if status == "recorded" {
        if let Some(url) = text_at(view, &["playlist"]).filter(|url| url.starts_with("http")) {
            formats.push(Format {
                format_id: "hls".into(),
                url,
                ext: "mp4".into(),
                protocol: "m3u8_native".into(),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "BoxCast broadcast {id} has no recorded playlist (status: {})",
            if status.is_empty() {
                "unknown"
            } else {
                &status
            }
        )));
    }

    let mut info = Info::new("boxcast", webpage_url);
    info.id = id.clone();
    info.title = text_at(broadcast, &["name"])
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| format!("BoxCast {id}"));
    info.description =
        text_at(broadcast, &["description"]).filter(|description| !description.is_empty());
    info.thumbnail = text_at(broadcast, &["preview"])
        .or_else(|| text_at(broadcast, &["poster"]))
        .or_else(|| text_at(broadcast, &["content_settings", "poster"]))
        .filter(|url| url.starts_with("http"));
    info.uploader = text_at(broadcast, &["account_name"]).filter(|name| !name.is_empty());
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BROADCAST: &str = r##"{
      "id": "da1eqqgkacngd5djlqld",
      "name": "In the Midst of Darkness Light Prevails: An Interdisciplinary Symposium",
      "description": "Gold Standard Covid Science In Practice",
      "preview": "https://uploads.boxcast.com/re8w0v8hohhvpqtbskpe/2022-12/hqdqxvxvatokpsy9rs7e/doctors4covidethics.png",
      "poster": "https://uploads.boxcast.com/re8w0v8hohhvpqtbskpe/2022-12/hqdqxvxvatokpsy9rs7e/doctors4covidethics.png",
      "account_id": "re8w0v8hohhvpqtbskpe",
      "account_name": "Children's Health Defense",
      "streamed_at": "2022-12-10T15:40:12Z"
    }"##;

    const VIEW: &str = r##"{
      "status": "recorded",
      "playlist": "https://play.boxcast.com/p/x/v/all.m3u8?Expires=1797062656&Signature=x",
      "fallbacks": []
    }"##;

    #[test]
    fn url_matrix() {
        assert!(BoxcastExtractor.suitable(
            "https://boxcast.tv/view-embed/in-the-midst-of-darkness-light-prevails-an-interdisciplinary-symposium-ozmq5eclj50ujl4bmpwx"
        ));
        assert!(BoxcastExtractor
            .suitable("https://boxcast.tv/channel/z03fqwaeaby5lnaawox2?b=ssihlw5gvfij2by8tkev"));
        assert!(BoxcastExtractor.suitable(
            "https://boxcast.tv/video-portal/vctwevwntun3o0ikq7af/rvyblnn0fxbfjx5nwxhl/otbpltj2kzkveo2qz3ad"
        ));
        assert!(!BoxcastExtractor.suitable("https://boxcast.tv/channel/z03fqwaeaby5lnaawox2"));
        assert!(!BoxcastExtractor.suitable("https://boxcast.tv/view-embed/"));
        assert!(!BoxcastExtractor.suitable("https://example.com/view-embed/abc"));
    }

    const PRELOAD_PAGE: &str = r##"<!doctype html><html><body><script>
      var BOXCAST_PRELOAD = {
        channel: {"Date":"Thu, 10 Dec 2026 09:47:27 GMT","data":{"id":"slug","name":"Channel"}},
        broadcast: {"Date":"Thu, 10 Dec 2026 09:47:28 GMT","data":{
          "id": "da1eqqgkacngd5djlqld",
          "name": "In the Midst of Darkness Light Prevails: An Interdisciplinary Symposium",
          "description": "Gold Standard Covid Science In Practice",
          "preview": "https://uploads.boxcast.com/re8w0v8hohhvpqtbskpe/2022-12/x/doctors4covidethics.png",
          "account_name": "Children's Health Defense"
        }},
        view: {"Date":"Thu, 10 Dec 2026 09:47:28 GMT","data":{
          "status": "recorded",
          "playlist": "https://play.boxcast.com/p/x/v/all.m3u8?Expires=1\u0026Signature=x"
        }}
      };
    </script></body></html>"##;

    #[test]
    fn parses_view_embed_preload() {
        let (broadcast, view) = parse_preload(PRELOAD_PAGE);
        let broadcast = broadcast.expect("broadcast");
        let view = view.expect("view");
        assert_eq!(
            broadcast.get("id").and_then(Value::as_str),
            Some("da1eqqgkacngd5djlqld")
        );
        assert_eq!(view.get("status").and_then(Value::as_str), Some("recorded"));
        let info = parse_broadcast(
            &broadcast,
            &view,
            "slug",
            "https://boxcast.tv/view-embed/slug",
        )
        .expect("info");
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
    }

    #[test]
    fn parses_recorded_broadcast() {
        let broadcast: Value = serde_json::from_str(BROADCAST).unwrap();
        let view: Value = serde_json::from_str(VIEW).unwrap();
        let info = parse_broadcast(
            &broadcast,
            &view,
            "in-the-midst-of-darkness-light-prevails-an-interdisciplinary-symposium-ozmq5eclj50ujl4bmpwx",
            "https://boxcast.tv/view-embed/in-the-midst-of-darkness-light-prevails-an-interdisciplinary-symposium-ozmq5eclj50ujl4bmpwx",
        )
        .expect("info");
        assert_eq!(info.id, "da1eqqgkacngd5djlqld");
        assert!(info.title.starts_with("In the Midst of Darkness"));
        assert_eq!(
            info.description.as_deref(),
            Some("Gold Standard Covid Science In Practice")
        );
        assert_eq!(info.uploader.as_deref(), Some("Children's Health Defense"));
        assert!(info.thumbnail.as_deref().unwrap().ends_with(".png"));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.ext.as_deref(), Some("mp4"));
    }

    #[test]
    fn live_broadcast_has_no_format() {
        let broadcast: Value = serde_json::from_str(BROADCAST).unwrap();
        let view = serde_json::json!({"status": "live", "playlist": null});
        let parsed = parse_broadcast(&broadcast, &view, "id", "https://boxcast.tv/view-embed/id");
        assert!(parsed.is_err());
    }

    #[test]
    fn channel_query_id() {
        assert_eq!(
            display_id("https://boxcast.tv/channel/z03fqwaeaby5lnaawox2?b=ssihlw5gvfij2by8tkev")
                .as_deref(),
            Some("ssihlw5gvfij2by8tkev")
        );
    }
}
