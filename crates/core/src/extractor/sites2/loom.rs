//! Loom.
//!
//! Ported from `yt_dlp/extractor/loom.py` (`LoomIE._real_extract`,
//! `_call_graphql_api`, `_call_url_api`, `_extract_formats`). Loom's public web
//! client posts two GraphQL operations to `https://www.loom.com/graphql`
//! (`GetVideoSSR` metadata, `GetVideoSource` CDN URL) and can additionally
//! exchange a session id for `raw-url` / `transcoded-url` URLs. Everything here
//! is unauthenticated; password-protected videos are detected and rejected.

use std::collections::HashSet;

use serde_json::{json, Value};

use crate::extractor::sites::{f64_at, text_at, u32_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::url_ext;

const GET_VIDEO_SSR: &str = r#"query GetVideoSSR($videoId: ID!, $password: String) {
  getVideo(id: $videoId, password: $password) {
    __typename
    ... on PrivateVideo {
      id
      status
      message
      __typename
    }
    ... on VideoPasswordMissingOrIncorrect {
      id
      message
      __typename
    }
    ... on RegularUserVideo {
      id
      __typename
      createdAt
      description
      download_enabled
      folder_id
      is_protected
      needs_password
      owner {
        display_name
        __typename
      }
      privacy
      s3_id
      name
      video_properties {
        avgBitRate
        client
        camera_enabled
        client_version
        duration
        durationMs
        format
        height
        microphone_enabled
        os
        os_version
        recordingClient
        recording_type
        recording_version
        screen_type
        tab_audio
        trim_duration
        width
        __typename
      }
      playable_duration
      source_duration
      visibility
    }
  }
}"#;

const GET_VIDEO_SOURCE: &str = r#"query GetVideoSource($videoId: ID!, $password: String, $acceptableMimes: [CloudfrontVideoAcceptableMime]) {
  getVideo(id: $videoId, password: $password) {
    ... on RegularUserVideo {
      id
      nullableRawCdnUrl(acceptableMimes: $acceptableMimes, password: $password) {
        url
        credentials {
          Policy
          Signature
          KeyPairId
          __typename
        }
        __typename
      }
      __typename
    }
    __typename
  }
}"#;

const APOLLO_GRAPHQL_VERSION: &str = "45a5bd4";

/// 32 lowercase hex characters from `share` / `embed` URLs.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !crate::extractor::sites::host_is(&parsed, "loom.com") {
        return None;
    }
    let segments = crate::extractor::sites::path_segments(&parsed);
    let id = match segments.as_slice() {
        [first, id, ..] if first == "share" || first == "embed" => id,
        _ => return None,
    };
    let valid = id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit());
    valid.then(|| id.to_ascii_lowercase())
}

pub struct LoomExtractor;

impl Extractor for LoomExtractor {
    fn key(&self) -> &'static str {
        "loom"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a Loom video URL: {url}")))?;

        let metadata = graphql(ctx, "GetVideoSSR", &id, false, GET_VIDEO_SSR)?;
        let get_video = metadata
            .get("data")
            .and_then(|data| data.get("getVideo"))
            .ok_or_else(|| Error::NoMedia(format!("Loom returned no video object for {id}")))?;
        check_video_state(get_video, &id)?;

        let source = graphql(ctx, "GetVideoSource", &id, true, GET_VIDEO_SOURCE)?;
        let cdn_url = source
            .get("data")
            .and_then(|data| data.get("getVideo"))
            .and_then(|video| video.get("nullableRawCdnUrl"))
            .and_then(|node| node.get("url"))
            .and_then(Value::as_str);

        // These endpoints are best-effort upstream too: they can return 401 or
        // an empty body for embed-only videos.
        let raw_url = call_url_api(ctx, &id, "raw-url").ok().flatten();
        let transcoded_url = call_url_api(ctx, &id, "transcoded-url").ok().flatten();

        parse_video(
            get_video,
            raw_url.as_deref(),
            transcoded_url.as_deref(),
            cdn_url,
            &id,
            url,
        )
    }
}

/// Reject private / password-protected videos and return other API messages.
pub fn check_video_state(get_video: &Value, id: &str) -> Result<(), Error> {
    match text_at(get_video, &["__typename"]).as_deref() {
        Some("VideoPasswordMissingOrIncorrect") => Err(Error::NoMedia(format!(
            "Loom video {id} is password-protected; this engine has no password option"
        ))),
        Some("PrivateVideo") => Err(Error::NoMedia(format!(
            "Loom video {id} is private: {}",
            text_at(get_video, &["message"]).unwrap_or_else(|| "no message".into())
        ))),
        _ => Ok(()),
    }
}

fn graphql(
    ctx: &Ctx,
    operation: &str,
    video_id: &str,
    with_mimes: bool,
    query: &str,
) -> Result<Value, Error> {
    let mut variables = json!({"videoId": video_id, "password": Value::Null});
    if with_mimes {
        variables["acceptableMimes"] = json!(["DASH", "M3U8", "MP4", "WEBM"]);
    }
    let body = json!({
        "operationName": operation,
        "variables": variables,
        "query": query,
    });
    let request_source = format!("loom_web_{APOLLO_GRAPHQL_VERSION}");
    super::post_json(
        ctx,
        "https://www.loom.com/graphql",
        &body,
        &[
            ("Accept", "application/json"),
            ("x-loom-request-source", request_source.as_str()),
            ("apollographql-client-name", "web"),
            ("apollographql-client-version", APOLLO_GRAPHQL_VERSION),
            ("graphql-operation-name", operation),
            ("Origin", "https://www.loom.com"),
        ],
        "Loom GraphQL",
    )
}

fn call_url_api(ctx: &Ctx, video_id: &str, endpoint: &str) -> Result<Option<String>, Error> {
    let body = json!({
        "anonID": pseudo_uuid(video_id, endpoint),
        "deviceID": Value::Null,
        "force_original": false,
        "password": Value::Null,
    });
    let value = super::post_json(
        ctx,
        &format!("https://www.loom.com/api/campaigns/sessions/{video_id}/{endpoint}"),
        &body,
        &[("Accept", "application/json")],
        "Loom session URL",
    )?;
    Ok(text_at(&value, &["url"]))
}

/// Deterministic UUID-shaped token for `anonID`. Loom does not tie it to a
/// session; using a hash keeps extraction reproducible and avoids a `uuid`
/// dependency.
fn pseudo_uuid(seed: &str, salt: &str) -> String {
    fn hash(input: &str, offset: u64) -> u64 {
        let mut state = 0xcbf2_9ce4_8422_2325u64 ^ offset;
        for byte in input.as_bytes() {
            state ^= *byte as u64;
            state = state.wrapping_mul(0x0000_0100_0000_01b3);
        }
        state
    }
    let left = hash(seed, 0);
    let right = hash(salt, 0x9e37_79b9_7f4a_7c15);
    format!(
        "{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}",
        (left >> 32) as u32,
        (left >> 16) as u16,
        (left & 0x0fff) as u16,
        ((right >> 48) as u16 & 0x3fff) | 0x8000,
        right & 0x0000_ffff_ffff_ffff
    )
}

/// Map `getVideo` metadata plus the candidate URLs onto `Info`.
pub fn parse_video(
    metadata: &Value,
    raw_url: Option<&str>,
    transcoded_url: Option<&str>,
    cdn_url: Option<&str>,
    id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    check_video_state(metadata, id)?;

    let width = u32_at(metadata, &["video_properties", "width"]).filter(|value| *value > 0);
    let height = u32_at(metadata, &["video_properties", "height"]).filter(|value| *value > 0);
    let video_only = metadata
        .get("video_properties")
        .and_then(|properties| properties.get("microphone_enabled"))
        .and_then(Value::as_bool)
        == Some(false);

    let mut formats = Vec::new();
    let mut seen = HashSet::new();
    for (kind, candidate) in [
        ("raw", raw_url),
        ("transcoded", transcoded_url),
        ("cdn", cdn_url),
    ] {
        let Some(candidate) = candidate else {
            continue;
        };
        let key = candidate.split(['?', '#']).next().unwrap_or(candidate);
        if !seen.insert(key.to_string()) {
            continue;
        }
        let declared = url_ext(candidate);
        let is_hls = declared.as_deref() == Some("m3u8");
        let is_dash = declared.as_deref() == Some("mpd");
        // Upstream rewrites `-split.m3u8` to the pre-merged playlist: split
        // manifests separate video and audio and confuse variant selection.
        let normalized;
        let url = if is_hls {
            normalized = candidate.replace("-split.m3u8", ".m3u8");
            normalized.as_str()
        } else {
            candidate
        };
        let (prefix, ext, protocol) = if is_hls {
            ("hls", "mp4", "m3u8_native")
        } else if is_dash {
            ("dash", "mp4", "http_dash_segments")
        } else {
            ("http", declared.as_deref().unwrap_or("mp4"), "https")
        };
        formats.push(Format {
            format_id: format!("{prefix}-{kind}"),
            url: url.to_string(),
            ext: ext.to_string(),
            protocol: protocol.to_string(),
            // A direct file with the microphone disabled is video-only.
            acodec: (video_only && protocol == "https").then(|| "none".to_string()),
            width,
            height,
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Loom video {id} returned no raw, transcoded or CDN URL"
        )));
    }

    let mut info = Info::new("loom", webpage_url);
    info.id = text_at(metadata, &["id"]).unwrap_or_else(|| id.to_string());
    info.title = text_at(metadata, &["name"]).unwrap_or_else(|| format!("Loom video {id}"));
    info.description = text_at(metadata, &["description"]);
    info.uploader = text_at(metadata, &["owner", "display_name"]);
    info.duration = f64_at(metadata, &["video_properties", "duration"])
        .or_else(|| f64_at(metadata, &["playable_duration"]))
        .or_else(|| f64_at(metadata, &["source_duration"]));
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = r#"{
      "__typename": "RegularUserVideo",
      "id": "43d05f362f734614a2e81b4694a3a523",
      "name": "A Ruler for Windows - 28 March 2022",
      "description": "Fixture description",
      "createdAt": "2022-03-28T06:37:18.000Z",
      "owner": {"display_name": "wILLIAM PIP"},
      "video_properties": {"width": 1920, "height": 1080, "duration": 27, "microphone_enabled": false}
    }"#;

    #[test]
    fn urls() {
        for url in [
            "https://www.loom.com/share/43d05f362f734614a2e81b4694a3a523",
            "https://loom.com/embed/43d05f362f734614a2e81b4694a3a523",
            "https://www.loom.com/share/43d05f362f734614a2e81b4694a3a523?sid=abc",
        ] {
            assert_eq!(
                video_id(url).as_deref(),
                Some("43d05f362f734614a2e81b4694a3a523"),
                "{url}"
            );
        }
        assert_eq!(
            video_id("https://www.loom.com/share/folder/997db4db046f43e5912f10dc5f817b5c"),
            None
        );
        assert_eq!(video_id("https://www.loom.com/share/not-a-video"), None);
        assert_eq!(
            video_id("https://example.com/share/43d05f362f734614a2e81b4694a3a523"),
            None
        );
    }

    #[test]
    fn metadata_and_urls_become_formats() {
        let metadata: Value = serde_json::from_str(METADATA).unwrap();
        let info = parse_video(
            &metadata,
            Some("https://cdn.loom.test/raw-split.m3u8?token=abc"),
            Some("https://cdn.loom.test/transcoded.mp4"),
            // Same as raw once the query string is ignored: must be deduped.
            Some("https://cdn.loom.test/raw-split.m3u8?token=def"),
            "43d05f362f734614a2e81b4694a3a523",
            "https://www.loom.com/share/43d05f362f734614a2e81b4694a3a523",
        )
        .expect("info");
        assert_eq!(info.title, "A Ruler for Windows - 28 March 2022");
        assert_eq!(info.uploader.as_deref(), Some("wILLIAM PIP"));
        assert_eq!(info.duration, Some(27.0));
        assert_eq!(info.formats.len(), 2);
        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .unwrap();
        assert_eq!(hls.format_id, "hls-raw");
        assert_eq!(hls.ext, "mp4");
        assert_eq!(hls.height, Some(1080));
        assert_eq!(hls.url, "https://cdn.loom.test/raw.m3u8?token=abc");
        let mp4 = info
            .formats
            .iter()
            .find(|format| format.format_id == "http-transcoded")
            .unwrap();
        assert_eq!(mp4.ext, "mp4");
        assert_eq!(mp4.acodec.as_deref(), Some("none"));
    }

    #[test]
    fn password_protected_is_rejected() {
        let metadata: Value =
            serde_json::from_str(r#"{"__typename":"VideoPasswordMissingOrIncorrect","id":"x"}"#)
                .unwrap();
        let err = parse_video(
            &metadata,
            None,
            None,
            None,
            "x",
            "https://www.loom.com/share/x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("password"));
    }

    #[test]
    fn uuid_shape_is_stable() {
        let first = pseudo_uuid("video", "raw-url");
        let second = pseudo_uuid("video", "raw-url");
        assert_eq!(first, second);
        assert_eq!(first.len(), 36);
        assert_eq!(first.as_bytes()[14], b'4');
    }
}
