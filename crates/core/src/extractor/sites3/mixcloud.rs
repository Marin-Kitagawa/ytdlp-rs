//! Mixcloud cloudcasts (DJ mixes and radio shows).
//!
//! Ported from `yt_dlp/extractor/mixcloud.py` (`MixcloudIE._real_extract`):
//! the public GraphQL endpoint at `https://app.mixcloud.com/graphql` returns a
//! `cloudcastLookup` object whose `streamInfo` URLs are base64-encoded and XOR
//! enciphered with the fixed upstream key. `url`, `hlsUrl` and `dashUrl` are
//! exposed as a progressive URL plus HLS/DASH manifests.
//!
//! Playlist pages (`/user/uploads/`, favourites, listens, playlists) are out of
//! scope; only single cloudcasts are handled.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_ends_with, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{media_ext, url_encode};

/// Upstream `MixcloudIE._DECRYPTION_KEY`.
const DECRYPTION_KEY: &[u8] = b"IFYOUWANTTHEARTISTSTOGETPAIDDONOTDOWNLOADFROMMIXCLOUD";
const API_URL: &str = "https://app.mixcloud.com/graphql";
const RESERVED_SLUGS: [&str; 5] = ["stream", "uploads", "favorites", "listens", "playlists"];

/// Fields requested by upstream. Keeping the same selection means the response
/// shape in the tests and at runtime stay in sync.
const QUERY_FIELDS: &str = r#"audioLength
    description
    featuringArtistList
    isExclusive
    name
    owner { displayName url username }
    picture(width: 1024, height: 1024) { url }
    plays
    publishDate
    restrictedReason
    streamInfo { dashUrl hlsUrl url }
    tags { tag { name } }
    id"#;

pub struct MixcloudExtractor;

impl Extractor for MixcloudExtractor {
    fn key(&self) -> &'static str {
        "mixcloud"
    }

    fn suitable(&self, url: &str) -> bool {
        let Ok(parsed) = url::Url::parse(url.trim()) else {
            return false;
        };
        if !host_ends_with(&parsed, "mixcloud.com") {
            return false;
        }
        let segments = path_segments(&parsed);
        if segments.len() < 2 {
            return false;
        }
        // Upstream's negative lookahead skips playlist/user sub-pages.
        !RESERVED_SLUGS.contains(&segments[1].as_str())
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let parsed = url::Url::parse(url.trim())
            .map_err(|err| Error::NoMedia(format!("invalid Mixcloud URL: {err}")))?;
        let segments = path_segments(&parsed);
        let username = super::percent_decode(&segments[0]);
        let slug = super::percent_decode(&segments[1]);
        let track_id = format!("{username}_{slug}");

        let query = format!(
            "{{ cloudcastLookup(lookup: {{username: \"{}\", slug: \"{}\"}}) {{ {} }} }}",
            graphql_escape(&username),
            graphql_escape(&slug),
            QUERY_FIELDS
        );
        let api_url = format!("{API_URL}?query={}", url_encode(&query));
        let body = crate::extractor::sites::request_text(
            ctx,
            &api_url,
            &[
                ("Accept", "application/json"),
                ("User-Agent", super::COMPAT_UA),
            ],
            "Mixcloud GraphQL",
        )?;
        let data: Value = serde_json::from_str(&body)
            .map_err(|err| Error::NoMedia(format!("Mixcloud returned invalid JSON: {err}")))?;
        let cloudcast = at(&data, &["data", "cloudcastLookup"])
            .filter(|value| !value.is_null())
            .ok_or_else(|| Error::NoMedia(format!("Mixcloud track {track_id} was not found")))?;
        parse_cloudcast(cloudcast, &track_id, url)
    }
}

fn graphql_escape(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    }

    let bytes: Vec<u8> = input
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .take_while(|byte| *byte != b'=')
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.chunks(4) {
        if chunk.len() < 2 {
            return None;
        }
        let a = value(chunk[0])? as u32;
        let b = value(chunk[1])? as u32;
        let c = chunk.get(2).and_then(|byte| value(*byte)).unwrap_or(0) as u32;
        let d = chunk.get(3).and_then(|byte| value(*byte)).unwrap_or(0) as u32;
        let triple = (a << 18) | (b << 12) | (c << 6) | d;
        out.push((triple >> 16) as u8);
        if chunk.len() > 2 {
            out.push((triple >> 8) as u8);
        }
        if chunk.len() > 3 {
            out.push(triple as u8);
        }
    }
    Some(out)
}

/// Decrypt one `streamInfo` value: base64, then XOR with the fixed key.
pub fn decrypt_stream_url(encoded: &str) -> Option<String> {
    let ciphertext = decode_base64(encoded.trim())?;
    let bytes: Vec<u8> = ciphertext
        .iter()
        .zip(DECRYPTION_KEY.iter().cycle())
        .map(|(byte, key)| byte ^ key)
        .collect();
    let url = String::from_utf8(bytes).ok()?;
    url.starts_with("http").then_some(url)
}

/// Map a `cloudcastLookup` object onto `Info`.
pub fn parse_cloudcast(
    cloudcast: &Value,
    track_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    if let Some(reason) = text_at(cloudcast, &["restrictedReason"]) {
        let message = match reason.as_str() {
            "tracklist" => "track unavailable in your country due to licensing restrictions",
            "repeat_play" => "you have reached your play limit for this track",
            _ => "track is restricted",
        };
        return Err(Error::NoMedia(format!("Mixcloud: {message}")));
    }

    let stream_info = cloudcast.get("streamInfo").unwrap_or(&Value::Null);
    let mut formats = Vec::new();
    for (key, format_id, protocol, ext, acodec) in [
        ("url", "http", "https", None, true),
        ("hlsUrl", "hls", "m3u8_native", Some("mp4"), false),
        ("dashUrl", "dash", "http_dash_segments", Some("mp4"), false),
    ] {
        let Some(encoded) = stream_info.get(key).and_then(Value::as_str) else {
            continue;
        };
        let Some(stream_url) = decrypt_stream_url(encoded) else {
            continue;
        };
        let ext = match ext {
            Some(ext) => ext.to_string(),
            None => media_ext(&stream_url, "m4a"),
        };
        formats.push(Format {
            format_id: format_id.to_string(),
            url: stream_url,
            ext: ext.clone(),
            protocol: protocol.to_string(),
            // Cloudcasts are audio-only, including their HLS/DASH manifests.
            vcodec: Some("none".into()),
            acodec: if acodec { Some(ext) } else { None },
            ..Default::default()
        });
    }

    if formats.is_empty() {
        let exclusive = cloudcast
            .get("isExclusive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        return Err(Error::NoMedia(if exclusive {
            "Mixcloud: this exclusive cloudcast needs a logged-in account".to_string()
        } else {
            "Mixcloud: the cloudcast exposes no playable stream".to_string()
        }));
    }

    let mut info = Info::new("mixcloud", webpage_url);
    info.id = track_id.to_string();
    info.title = text_at(cloudcast, &["name"])
        .or_else(|| text_at(cloudcast, &["id"]))
        .unwrap_or_else(|| track_id.to_string());
    info.description = text_at(cloudcast, &["description"]);
    info.uploader = text_at(cloudcast, &["owner", "displayName"]);
    info.thumbnail = text_at(cloudcast, &["picture", "url"]);
    info.duration = f64_at(cloudcast, &["audioLength"]);
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BASE64_HTTP: &str = "ITItPyZtbmEwOGYoKCo3JTwhN3osKCh7IyQqMTYqYSx7KXs2YXp7bnJpNGAuYi13J3p+ZWkrf2oreGNxK2F5cXV5ZHktZGdiZHx/dWVpJXBqKXsvcCctKGoUIxk7C38TFxUADRMTeCgtBn8/ajoE";
    const BASE64_HLS: &str = "ITItPyZtbmE1OyxrLDssKj87JjBhJCo5fzIsJzE9K2A8KDx4eGMpbidpNmApe3hobi52ZiBkcmkqYHp4fmxiZSF2YWV5YGxjZXYjfHo9dShrLSEqKixqImQ7dA==";

    const DATA: &str = r#"{
      "data": {
        "cloudcastLookup": {
          "name": "Cryptkeeper",
          "audioLength": 3723,
          "description": "A fixture drum'n'bass mix",
          "isExclusive": false,
          "plays": 1234,
          "restrictedReason": null,
          "id": "dholbach_cryptkeeper",
          "owner": {"displayName": "dholbach", "username": "dholbach", "url": "https://www.mixcloud.com/dholbach/"},
          "picture": {"url": "https://thumbnailer.mixcloud.com/unsafe/1024x1024/extaudio/fixture.jpg"},
          "streamInfo": {
            "url": "ITItPyZtbmEwOGYoKCo3JTwhN3osKCh7IyQqMTYqYSx7KXs2YXp7bnJpNGAuYi13J3p+ZWkrf2oreGNxK2F5cXV5ZHktZGdiZHx/dWVpJXBqKXsvcCctKGoUIxk7C38TFxUADRMTeCgtBn8/ajoE",
            "hlsUrl": "ITItPyZtbmE1OyxrLDssKj87JjBhJCo5fzIsJzE9K2A8KDx4eGMpbidpNmApe3hobi52ZiBkcmkqYHp4fmxiZSF2YWV5YGxjZXYjfHo9dShrLSEqKixqImQ7dA==",
            "dashUrl": null
          }
        }
      }
    }"#;

    #[test]
    fn url_matching() {
        assert!(MixcloudExtractor.suitable("https://www.mixcloud.com/dholbach/cryptkeeper/"));
        assert!(MixcloudExtractor.suitable("https://beta.mixcloud.com/RedLightRadio/nosedrip-15/"));
        assert!(!MixcloudExtractor.suitable("https://www.mixcloud.com/dholbach/"));
        assert!(!MixcloudExtractor.suitable("https://www.mixcloud.com/dholbach/uploads/"));
        assert!(!MixcloudExtractor.suitable("https://example.com/dholbach/cryptkeeper/"));
    }

    #[test]
    fn decrypts_stream_urls() {
        assert_eq!(
            decrypt_stream_url(BASE64_HTTP).as_deref(),
            Some("https://dl.mixcloud.com/secure/c/m4a/64/6/f/c/d/d610-b93d-40e5-9086-d731038019d9.m4a?sig=ZoVzO9AXXMDKP4gxB6y3uQ")
        );
        assert!(decrypt_stream_url(BASE64_HLS)
            .as_deref()
            .unwrap()
            .contains(".m3u8"));
        assert_eq!(decrypt_stream_url("not base64"), None);
    }

    #[test]
    fn parses_cloudcast_metadata_and_formats() {
        let data: Value = serde_json::from_str(DATA).unwrap();
        let cloudcast = at(&data, &["data", "cloudcastLookup"]).unwrap();
        let info = parse_cloudcast(
            cloudcast,
            "dholbach_cryptkeeper",
            "https://www.mixcloud.com/dholbach/cryptkeeper/",
        )
        .expect("info");
        assert_eq!(info.id, "dholbach_cryptkeeper");
        assert_eq!(info.title, "Cryptkeeper");
        assert_eq!(info.uploader.as_deref(), Some("dholbach"));
        assert_eq!(info.duration, Some(3723.0));
        assert_eq!(info.formats.len(), 2);
        let http = info
            .formats
            .iter()
            .find(|format| format.format_id == "http")
            .unwrap();
        assert_eq!(http.ext, "m4a");
        assert_eq!(http.protocol, "https");
        assert!(http.is_audio_only());
        let hls = info
            .formats
            .iter()
            .find(|format| format.format_id == "hls")
            .unwrap();
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
    }

    #[test]
    fn restricted_cloudcast_is_an_error() {
        let data: Value =
            serde_json::from_str(r#"{"restrictedReason": "tracklist", "streamInfo": {}}"#).unwrap();
        let err = parse_cloudcast(&data, "x_y", "https://www.mixcloud.com/x/y/").unwrap_err();
        assert!(err.to_string().contains("licensing restrictions"));
    }
}
