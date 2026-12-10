//! Kaltura.
//!
//! Ported from `yt_dlp/extractor/kaltura.py` (`KalturaIE._real_extract`,
//! `_get_video_info_html5`, `_kaltura_api_call`, `_per_video_extract`):
//! a JSON `multirequest` posted to
//! `https://cdnapi.kaltura.com/api_v3/service/multirequest` starts a widget
//! session, lists the base entry, its flavor assets and captions.
//!
//! The html5 player request shape is used for every URL family; the kwidget
//! variant differs only in redundant session actions. Playlists and
//! `flashvars[referenceId]` lookups are out of scope.

use std::collections::HashMap;

use serde_json::{json, Value};

use crate::extractor::sites::{f64_at, path_segments, strip_html, text_at, u32_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

/// `(partner id, entry id)` from a Kaltura player URL.
pub fn target(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if !(host == "kaltura.com" || host.ends_with(".kaltura.com")) {
        return None;
    }
    let path = parsed.path();
    let is_player = path.contains("/index.php/kwidget")
        || path.contains("/index.php/extwidget/preview")
        || path.contains("mwEmbedFrame.php");
    if !is_player {
        return None;
    }

    let mut params: HashMap<String, String> = parsed
        .query_pairs()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    let segments = path_segments(&parsed);
    // Path pairs are authoritative (upstream merges them over the query).
    for pair in segments.windows(2) {
        params.insert(pair[0].clone(), pair[1].clone());
    }

    let partner_id = params
        .get("wid")
        .map(|value| value.trim_start_matches('_').to_string())
        .or_else(|| params.get("p").cloned())
        .or_else(|| params.get("partner_id").cloned())?;
    let entry_id = params.get("entry_id").cloned()?;
    if partner_id.is_empty() || entry_id.is_empty() {
        return None;
    }
    Some((partner_id, entry_id))
}

pub struct KalturaExtractor;

impl Extractor for KalturaExtractor {
    fn key(&self) -> &'static str {
        "kaltura"
    }

    fn suitable(&self, url: &str) -> bool {
        target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (partner_id, entry_id) = target(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Kaltura player URL: {url}")))?;
        let body = multirequest_body(&partner_id, &entry_id);
        let response = super::post_json(
            ctx,
            "https://cdnapi.kaltura.com/api_v3/service/multirequest",
            &body,
            &[("Accept", "application/json")],
            "Kaltura multirequest",
        )?;
        parse_multirequest(&response, &entry_id, url)
    }
}

/// The five-action html5 `multirequest` payload. `{1:result:ks}` is expanded by
/// Kaltura on the server, so the literal strings are sent unchanged.
pub fn multirequest_body(partner_id: &str, entry_id: &str) -> Value {
    let widget_id = if partner_id.contains('_') {
        partner_id.to_string()
    } else {
        format!("_{partner_id}")
    };
    json!({
        "apiVersion": "3.3.0",
        "clientTag": "html5:v3.1.0",
        "format": 1,
        "ks": "",
        "partnerId": partner_id,
        "1": {
            "expiry": 86400,
            "service": "session",
            "action": "startWidgetSession",
            "widgetId": widget_id,
        },
        "2": {
            "action": "list",
            "filter": {"redirectFromEntryId": entry_id},
            "service": "baseentry",
            "ks": "{1:result:ks}",
            "responseProfile": {
                "type": 1,
                "fields": "createdAt,dataUrl,duration,name,plays,thumbnailUrl,userId",
            },
        },
        "3": {
            "action": "getbyentryid",
            "entryId": entry_id,
            "service": "flavorAsset",
            "ks": "{1:result:ks}",
        },
        "4": {
            "action": "list",
            "filter:entryIdEqual": entry_id,
            "service": "caption_captionasset",
            "ks": "{1:result:ks}",
        },
    })
}

fn api_objects(response: &Value) -> Option<&Value> {
    if let Some(objects) = response.get("objects") {
        return Some(objects);
    }
    None
}

/// Map a `multirequest` response onto `Info`.
pub fn parse_multirequest(
    response: &Value,
    entry_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let calls = response
        .as_array()
        .ok_or_else(|| Error::NoMedia("Kaltura multirequest did not return an array".into()))?;
    for call in calls {
        if call.get("objectType").and_then(Value::as_str) == Some("KalturaAPIException") {
            let message = text_at(call, &["message"]).unwrap_or_else(|| "unknown error".into());
            return Err(Error::NoMedia(format!("Kaltura said: {message}")));
        }
    }

    // Kaltura returns one element per numbered call (the request header is not
    // echoed): [session, base-entry list, flavor assets, captions].
    let info = calls
        .get(1)
        .and_then(|call| {
            call.get("objects")
                .and_then(Value::as_array)
                .and_then(|objects| objects.first())
                .or_else(|| call.is_object().then_some(call))
        })
        .ok_or_else(|| Error::NoMedia(format!("Kaltura returned no base entry for {entry_id}")))?;

    let assets: Vec<&Value> = match calls.get(2) {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(_)) => calls
            .get(2)
            .and_then(api_objects)
            .and_then(Value::as_array)
            .map(|items| items.iter().collect())
            .unwrap_or_default(),
        _ => Vec::new(),
    };

    let data_url = text_at(info, &["dataUrl"]).unwrap_or_default();
    let data_url = if data_url.contains("/flvclipper/") {
        data_url
            .split("/flvclipper/")
            .next()
            .map(|head| format!("{head}/serveFlavor"))
            .unwrap_or(data_url)
    } else {
        data_url
    };

    let mut formats = Vec::new();
    for asset in assets {
        if data_url.is_empty() {
            break;
        }
        if u64_at(asset, &["status"]) != Some(2) {
            continue;
        }
        let file_ext = text_at(asset, &["fileExt"]);
        if file_ext.as_deref() == Some("chun") || file_ext.as_deref() == Some("wvm") {
            continue;
        }
        let Some(asset_id) = text_at(asset, &["id"]) else {
            continue;
        };
        let ext = file_ext.unwrap_or_else(|| {
            if text_at(asset, &["containerFormat"]).as_deref() == Some("qt") {
                "mov".into()
            } else {
                "mp4".into()
            }
        });
        let bitrate = u64_at(asset, &["bitrate"]).unwrap_or(0);
        let frame_rate = f64_at(asset, &["frameRate"]).unwrap_or(0.0);
        let has_video_codec = text_at(asset, &["videoCodecId"]).is_some();
        let vcodec = if !has_video_codec && frame_rate == 0.0 {
            Some("none".into())
        } else {
            text_at(asset, &["videoCodecId"])
        };

        formats.push(Format {
            format_id: format!("{ext}-{bitrate}"),
            url: format!("{data_url}/flavorId/{asset_id}"),
            ext,
            protocol: "https".into(),
            vcodec,
            acodec: None,
            width: u32_at(asset, &["width"]),
            height: u32_at(asset, &["height"]),
            fps: (frame_rate > 0.0).then_some(frame_rate as f32),
            tbr: (bitrate > 0).then_some(bitrate as f64),
            filesize_approx: u64_at(asset, &["size"]).map(|kib| kib.saturating_mul(1024)),
            ..Default::default()
        });
    }

    if data_url.contains("/playManifest/") {
        formats.push(Format {
            format_id: "hls".into(),
            url: data_url.replace("format/url", "format/applehttp"),
            ext: "mp4".into(),
            protocol: "m3u8_native".into(),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Kaltura entry {entry_id} exposes no ready flavor assets"
        )));
    }

    let mut result = Info::new("kaltura", webpage_url);
    result.id = text_at(info, &["id"]).unwrap_or_else(|| entry_id.to_string());
    result.title = text_at(info, &["name"]).unwrap_or_else(|| format!("Kaltura entry {entry_id}"));
    result.description = text_at(info, &["description"]).map(|text| strip_html(&text));
    result.duration = f64_at(info, &["duration"]);
    result.thumbnail = text_at(info, &["thumbnailUrl"]);
    result.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    result.formats = formats;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RESPONSE: &str = r#"[
      {"partnerId": "1770401", "ks": "djJ8MTExfHh8", "objectType": "KalturaStartWidgetSessionResponse"},
      {"totalCount": 1, "objects": [{
        "id": "1_plr1syf3",
        "name": "Fixture Kaltura title",
        "description": "<p>Fixture description</p>",
        "duration": 3608,
        "dataUrl": "https://cdnapisec.kaltura.test/p/557781/sp/55778100/playManifest/entryId/1_plr1syf3/format/url/protocol/http/a.mp4",
        "thumbnailUrl": "https://cfvod.kaltura.test/thumb.jpg",
        "userId": "fixture@example.test"
      }]},
      [
        {"id": "1_abc", "status": 2, "fileExt": "mp4", "bitrate": 5000, "frameRate": 30, "videoCodecId": "avc1", "width": 1920, "height": 1080, "size": 2048},
        {"id": "1_def", "status": 2, "fileExt": "mp4", "bitrate": 56, "frameRate": 0, "height": 0, "width": 0},
        {"id": "1_ghi", "status": 2, "fileExt": "chun"},
        {"id": "1_jkl", "status": 1, "fileExt": "mp4"}
      ],
      {"objects": []}
    ]"#;

    #[test]
    fn urls() {
        for url in [
            "http://www.kaltura.com/index.php/kwidget/cache_st/1300318621/wid/_269692/uiconf_id/3873291/entry_id/1_1jc2y3e4",
            "https://cdnapisec.kaltura.com/index.php/kwidget/wid/_557781/uiconf_id/22845202/entry_id/1_plr1syf3",
            "https://cdnapisec.kaltura.com/html5/html5lib/v2.30.2/mwEmbedFrame.php/p/1337/uiconf_id/20540612/entry_id/1_sf5ovm7u?wid=_243342",
            "https://www.kaltura.com/index.php/extwidget/preview/partner_id/1770401/uiconf_id/37307382/entry_id/0_58u8kme7/embed/iframe?&flashvars[streamerType]=auto",
        ] {
            assert!(target(url).is_some(), "{url}");
        }
        assert_eq!(
            target("https://cdnapisec.kaltura.com/index.php/kwidget/wid/_557781/uiconf_id/22845202/entry_id/1_plr1syf3"),
            Some(("557781".into(), "1_plr1syf3".into()))
        );
        assert_eq!(
            target("https://www.kaltura.com/index.php/kwidget/entry_id/1_x"),
            None
        );
        assert_eq!(
            target("https://example.com/index.php/kwidget/wid/_1/entry_id/2"),
            None
        );
    }

    #[test]
    fn multirequest_shape() {
        let body = multirequest_body("557781", "1_plr1syf3");
        // The header is merged at the top level; numbered calls start at 1, so
        // Kaltura returns exactly four result elements.
        assert_eq!(body["partnerId"], "557781");
        assert_eq!(body["format"], 1);
        assert!(body.get("0").is_none());
        assert_eq!(body["1"]["widgetId"], "_557781");
        assert_eq!(body["2"]["filter"]["redirectFromEntryId"], "1_plr1syf3");
        assert_eq!(body["2"]["ks"], "{1:result:ks}");
        assert_eq!(body["3"]["action"], "getbyentryid");
    }

    #[test]
    fn response_parses_formats() {
        let response: Value = serde_json::from_str(RESPONSE).unwrap();
        let info = parse_multirequest(
            &response,
            "1_plr1syf3",
            "https://cdnapisec.kaltura.com/index.php/kwidget/wid/_557781/entry_id/1_plr1syf3",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture Kaltura title");
        assert_eq!(info.description.as_deref(), Some("Fixture description"));
        assert_eq!(info.duration, Some(3608.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cfvod.kaltura.test/thumb.jpg")
        );
        // Two ready assets + one HLS manifest.
        assert_eq!(info.formats.len(), 3);
        let video = info
            .formats
            .iter()
            .find(|format| format.height == Some(1080))
            .unwrap();
        assert_eq!(video.ext, "mp4");
        assert_eq!(video.tbr, Some(5000.0));
        assert_eq!(video.filesize_approx, Some(2048 * 1024));
        assert_eq!(video.vcodec.as_deref(), Some("avc1"));
        let audio = info
            .formats
            .iter()
            .find(|format| format.vcodec.as_deref() == Some("none"))
            .unwrap();
        assert_eq!(audio.tbr, Some(56.0));
        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .unwrap();
        assert!(hls.url.contains("format/applehttp"));
    }

    #[test]
    fn api_exception_is_an_error() {
        let response = json!([
            {"objectType": "KalturaAPIException", "message": "partner blocked"}
        ]);
        let err = parse_multirequest(&response, "1_x", "https://x.test/").unwrap_err();
        assert!(err.to_string().contains("partner blocked"));
    }
}
