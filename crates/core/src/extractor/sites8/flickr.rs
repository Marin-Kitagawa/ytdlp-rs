//! Flickr videos.
//!
//! Ported from `yt_dlp/extractor/flickr.py` (`FlickrIE._real_extract`):
//!
//! 1. fetch the photo page (this sets the `ccc`/`xb` cookies the API expects),
//! 2. read the public API key from `hermes_error_beacon.gne`,
//! 3. call `flickr.photos.getInfo` and `flickr.video.getStreamInfo`.
//!
//! The API answers 502 when the beacon key is used without the page cookies,
//! so the page fetch is mandatory and every API call reuses the context jar.
//! Stream URLs are signed and download without cookies.
//!
//! The local `Info` model has no timestamp/view-count/license fields, so only
//! the mapping that has a home is kept.

use serde_json::Value;

use crate::extractor::sites::{f64_at, host_ends_with, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{fetch_json_cookies, media_ext, meta_image, request_text_cookies};

const API_BASE: &str = "https://api.flickr.com/services/rest";
const BEACON_URL: &str = "https://www.flickr.com/hermes_error_beacon.gne";

pub struct FlickrExtractor;

impl Extractor for FlickrExtractor {
    fn key(&self) -> &'static str {
        "flickr"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Flickr photo URL: {url}")))?;

        // The page response installs the cookies that make the API accept the
        // beacon key; everything below reuses `Ctx`'s jar.
        let page = request_text_cookies(ctx, url, "Flickr photo page")?;
        let thumbnail = meta_image(&page);

        let beacon = fetch_json_cookies(ctx, BEACON_URL, "Flickr API key")?;
        let api_key = text_at(&beacon, &["site_key"])
            .filter(|key| !key.is_empty())
            .ok_or_else(|| Error::NoMedia("Flickr: the beacon returned no site_key".to_string()))?;

        let info = call_api(ctx, "flickr.photos.getInfo", &id, &api_key, None)?;
        let photo = info
            .get("photo")
            .filter(|photo| photo.is_object())
            .ok_or_else(|| Error::NoMedia(format!("Flickr {id}: no photo object")))?;
        let secret = text_at(photo, &["secret"])
            .ok_or_else(|| Error::NoMedia(format!("Flickr {id}: no photo secret")))?;

        let streams = call_api(
            ctx,
            "flickr.video.getStreamInfo",
            &id,
            &api_key,
            Some(&secret),
        )?;
        parse_photo(photo, &streams, &id, url, thumbnail)
    }
}

/// `flickr.com/photos/{user}/{numeric-id}` (www/secure are accepted).
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "flickr.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 3 || segments[0] != "photos" {
        return None;
    }
    let id = &segments[2];
    (!id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit())).then_some(id.clone())
}

fn call_api(
    ctx: &Ctx,
    method: &str,
    photo_id: &str,
    api_key: &str,
    secret: Option<&str>,
) -> Result<Value, Error> {
    let mut url = url::Url::parse(API_BASE)
        .map_err(|err| Error::NoMedia(format!("Flickr: bad API base: {err}")))?;
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("method", method);
        query.append_pair("photo_id", photo_id);
        query.append_pair("api_key", api_key);
        query.append_pair("format", "json");
        query.append_pair("nojsoncallback", "1");
        if let Some(secret) = secret {
            query.append_pair("secret", secret);
        }
    }
    let data = fetch_json_cookies(ctx, url.as_str(), "Flickr API")?;
    if text_at(&data, &["stat"]).as_deref() != Some("ok") {
        let message = text_at(&data, &["message"]).unwrap_or_else(|| "unknown error".to_string());
        return Err(Error::NoMedia(format!("Flickr API: {message}")));
    }
    Ok(data)
}

/// Map `photos.getInfo` + `video.getStreamInfo` onto `Info`.
pub fn parse_photo(
    photo: &Value,
    streams: &Value,
    id: &str,
    webpage_url: &str,
    thumbnail: Option<String>,
) -> Result<Info, Error> {
    if text_at(photo, &["media"]).as_deref() != Some("video") {
        return Err(Error::NoMedia(format!("Flickr {id} is not a video")));
    }
    let mut info = Info::new("flickr", webpage_url);
    info.id = id.to_string();
    info.title = text_at(photo, &["title", "_content"])
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| format!("Flickr {id}"));
    info.description = text_at(photo, &["description", "_content"])
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    info.uploader = text_at(photo, &["owner", "realname"])
        .filter(|name| !name.is_empty())
        .or_else(|| text_at(photo, &["owner", "username"]));
    info.duration = f64_at(photo, &["video", "duration"]).filter(|duration| *duration > 0.0);
    info.thumbnail = thumbnail;

    let entries = streams
        .get("streams")
        .and_then(|streams| streams.get("stream"))
        .and_then(Value::as_array)
        .or_else(|| streams.get("stream").and_then(Value::as_array))
        .or_else(|| streams.as_array());
    let mut formats = Vec::new();
    for stream in entries.into_iter().flatten() {
        let Some(type_id) = text_at(stream, &["type"]).filter(|value| !value.is_empty()) else {
            continue;
        };
        let Some(url) = text_at(stream, &["_content"]).filter(|url| url.starts_with("http")) else {
            continue;
        };
        if formats
            .iter()
            .any(|format: &Format| format.format_id == type_id)
        {
            continue;
        }
        let path = url
            .split(['?', '#'])
            .next()
            .unwrap_or(&url)
            .to_ascii_lowercase();
        if path.ends_with(".m3u8") {
            formats.push(Format {
                format_id: type_id,
                url,
                ext: "mp4".into(),
                protocol: "m3u8_native".into(),
                ..Default::default()
            });
        } else {
            let ext = media_ext(&url, "mp4");
            formats.push(Format {
                format_id: type_id.clone(),
                url,
                ext,
                protocol: "https".into(),
                height: height_from_type(&type_id),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Flickr {id}: video.getStreamInfo returned no streams"
        )));
    }
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

/// `288p`/`720p`/`1080p` encode the height in the stream type.
fn height_from_type(type_id: &str) -> Option<u32> {
    type_id
        .strip_suffix('p')
        .filter(|height| !height.is_empty() && height.chars().all(|ch| ch.is_ascii_digit()))
        .and_then(|height| height.parse().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHOTO: &str = r#"{
      "id":"5645318632","secret":"09ff5eef3b","server":"5066",
      "owner":{"nsid":"10922353@N03","username":"ForestWander.com","realname":"Forest Wander"},
      "title":{"_content":"Dark Hollow Waterfalls"},
      "description":{"_content":"Waterfalls in the Springtime at Dark Hollow Waterfalls."},
      "media":"video",
      "video":{"ready":1,"failed":0,"pending":0,"duration":"19","width":"640","height":"363"}
    }"#;

    const STREAMS: &str = r#"{
      "streams":{"stream":[
        {"type":"appletv","_content":"https://live.staticflickr.com/video/5645318632/09ff5eef3b/appletv.mp4?s=a"},
        {"type":700,"_content":"https://live.staticflickr.com/video/5645318632/09ff5eef3b/700.mp4?s=b"},
        {"type":"720p","_content":"https://live.staticflickr.com/video/5645318632/09ff5eef3b/720p.mp4?s=c"},
        {"type":"hls","_content":"https://live.staticflickr.com/stream/5645318632/09ff5eef3b/master.m3u8?s=d"}
      ]}
    }"#;

    #[test]
    fn url_matrix() {
        assert!(FlickrExtractor.suitable(
            "http://www.flickr.com/photos/forestwander-nature-pictures/5645318632/in/photostream/"
        ));
        assert!(FlickrExtractor.suitable("https://secure.flickr.com/photos/someone/12345"));
        assert!(!FlickrExtractor.suitable("https://www.flickr.com/photos/someone/"));
        assert!(!FlickrExtractor.suitable("https://www.flickr.com/photos/someone/abc"));
        assert!(!FlickrExtractor.suitable("https://example.com/photos/someone/12345"));
    }

    #[test]
    fn parses_streams_and_metadata() {
        let photo: Value = serde_json::from_str(PHOTO).unwrap();
        let streams: Value = serde_json::from_str(STREAMS).unwrap();
        let info = parse_photo(
            &photo,
            &streams,
            "5645318632",
            "https://www.flickr.com/photos/forestwander-nature-pictures/5645318632/",
            Some("https://live.staticflickr.com/5066/5645318632_09ff5eef3b_b.jpg".into()),
        )
        .unwrap();
        assert_eq!(info.id, "5645318632");
        assert_eq!(info.title, "Dark Hollow Waterfalls");
        assert_eq!(info.uploader.as_deref(), Some("Forest Wander"));
        assert_eq!(info.duration, Some(19.0));
        assert_eq!(info.formats.len(), 4);
        let hls = info
            .formats
            .iter()
            .find(|format| format.format_id == "hls")
            .unwrap();
        assert_eq!(hls.protocol, "m3u8_native");
        let p720 = info
            .formats
            .iter()
            .find(|format| format.format_id == "720p")
            .unwrap();
        assert_eq!(p720.height, Some(720));
        assert_eq!(p720.ext, "mp4");
    }

    #[test]
    fn rejects_non_video_photos() {
        let mut photo: Value = serde_json::from_str(PHOTO).unwrap();
        photo["media"] = Value::String("photo".into());
        let streams: Value = serde_json::from_str(STREAMS).unwrap();
        let err = parse_photo(&photo, &streams, "1", "https://www.flickr.com/x", None).unwrap_err();
        assert!(err.to_string().contains("not a video"));
    }
}
