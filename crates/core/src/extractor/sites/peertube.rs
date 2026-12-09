//! PeerTube instances.
//!
//! Ported from `yt_dlp/extractor/peertube.py` (`PeerTubeIE._real_extract`):
//! `GET https://{host}/api/v1/videos/{uuid}`. Formats come from `files` plus
//! `streamingPlaylists[].files`; a `0p` resolution is the audio-only file.
//! Instance detection mirrors the public instance list only loosely: known
//! hosts, hosts containing `peertube`, and the unambiguous
//! `/videos/watch/<uuid>` / `/w/<short>` paths.

use serde_json::Value;

use crate::extractor::direct::guess_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{absolute, f64_at, fetch_json, text_at, u32_at, u64_at};

const KNOWN_INSTANCES: [&str; 12] = [
    "framatube.org",
    "tilvids.com",
    "diode.zone",
    "peer.tube",
    "spectra.video",
    "makertube.net",
    "kolektiva.media",
    "video.ploud.fr",
    "tube.tchncs.de",
    "peertube.tv",
    "media.fsfe.org",
    "tv.fsfe.org",
];

pub struct PeerTubeExtractor;

impl Extractor for PeerTubeExtractor {
    fn key(&self) -> &'static str {
        "peertube"
    }

    fn suitable(&self, url: &str) -> bool {
        instance_and_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (host, id) = instance_and_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a recognized PeerTube video URL: {url}")))?;
        let video = fetch_json(
            ctx,
            &format!("https://{host}/api/v1/videos/{id}"),
            "PeerTube video API",
        )?;
        parse_video(&video, &host, &id, url)
    }
}

/// `(instance host, video uuid)` for watch/embed URLs on a known instance.
pub fn instance_and_id(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();
    let recognized = KNOWN_INSTANCES.contains(&host.as_str()) || host.contains("peertube");
    if !recognized {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let id = match segments.as_slice() {
        [first, second, third, ..]
            if first == "videos" && (second == "watch" || second == "embed") =>
        {
            third.clone()
        }
        [first, second, ..] if first == "w" => second.clone(),
        _ => return None,
    };
    let valid = id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    valid.then_some((host, id))
}

/// Map a PeerTube video API object onto `Info`.
pub fn parse_video(video: &Value, host: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut files: Vec<&Value> = Vec::new();
    if let Some(items) = video.get("files").and_then(Value::as_array) {
        files.extend(items.iter());
    }
    if let Some(playlists) = video.get("streamingPlaylists").and_then(Value::as_array) {
        for playlist in playlists {
            if let Some(items) = playlist.get("files").and_then(Value::as_array) {
                files.extend(items.iter());
            }
        }
    }

    let mut formats = Vec::new();
    for file in files {
        let Some(raw_url) = text_at(file, &["fileUrl"]) else {
            continue;
        };
        let url = absolute(&format!("https://{host}/"), &raw_url).unwrap_or(raw_url);
        let label = text_at(file, &["resolution", "label"]).unwrap_or_default();
        let height = label
            .strip_suffix('p')
            .and_then(|value| value.parse::<u32>().ok())
            .or_else(|| u32_at(file, &["resolution", "height"]))
            .filter(|height| *height > 0);
        let audio_only = label == "0p" || u32_at(file, &["resolution", "id"]) == Some(0);
        let ext = guess_ext(&url);
        formats.push(Format {
            format_id: if label.is_empty() {
                formats.len().to_string()
            } else {
                label
            },
            url,
            ext,
            protocol: "https".into(),
            vcodec: audio_only.then(|| "none".to_string()),
            acodec: None,
            width: u32_at(file, &["resolution", "width"]),
            height,
            fps: f64_at(file, &["fps"]).map(|fps| fps as f32),
            filesize: u64_at(file, &["size"]),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        let live = video
            .get("streamingPlaylists")
            .and_then(Value::as_array)
            .map(|playlists| !playlists.is_empty())
            .unwrap_or(false);
        let reason = if live {
            "it only offers an HLS playlist, and this engine does not enumerate manifests"
        } else {
            "the API returned no downloadable files"
        };
        return Err(Error::NoMedia(format!(
            "PeerTube video {id} has no direct formats: {reason}"
        )));
    }

    formats.sort_by(|a, b| {
        let key = |format: &Format| {
            (
                format.height.unwrap_or(0),
                (format.tbr.unwrap_or(0.0) * 100.0) as i64,
            )
        };
        key(a).cmp(&key(b))
    });

    let thumbnail = text_at(video, &["thumbnailPath"])
        .and_then(|path| absolute(&format!("https://{host}/"), &path));

    let mut info = Info::new("peertube", webpage_url);
    info.id = id.to_string();
    info.title = text_at(video, &["name"]).unwrap_or_else(|| format!("PeerTube video {id}"));
    info.description = text_at(video, &["description"]);
    info.uploader = text_at(video, &["account", "displayName"])
        .or_else(|| text_at(video, &["channel", "displayName"]));
    info.duration = f64_at(video, &["duration"]);
    info.thumbnail = thumbnail;
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = r#"{
      "uuid": "abc123",
      "name": "Fixture PeerTube title",
      "description": "Fixture description",
      "duration": 120,
      "thumbnailPath": "/lazy-static/thumbnails/fixture.jpg",
      "account": {"displayName": "Fixture Account"},
      "channel": {"displayName": "Fixture Channel"},
      "files": [
        {"fileUrl": "https://video.test/static/webseed/1080.mp4", "size": 9000000, "fps": 30, "resolution": {"id": 1080, "label": "1080p", "width": 1920, "height": 1080}},
        {"fileUrl": "https://video.test/static/webseed/0.mp4", "size": 100000, "resolution": {"id": 0, "label": "0p", "width": 0, "height": 0}}
      ],
      "streamingPlaylists": [
        {"playlistUrl": "https://video.test/static/streaming-playlists/hls/master.m3u8", "files": [
          {"fileUrl": "https://video.test/static/streaming-playlists/720.mp4", "size": 4000000, "resolution": {"id": 720, "label": "720p", "width": 1280, "height": 720}}
        ]}
      ]
    }"#;

    #[test]
    fn urls() {
        for url in [
            "https://framatube.org/videos/watch/abc-123",
            "https://tilvids.com/w/abc-123",
            "https://framatube.org/videos/embed/abc-123",
        ] {
            assert!(instance_and_id(url).is_some(), "{url}");
        }
        assert!(instance_and_id("https://framatube.org/videos/watch/abc123").is_some());
        assert!(instance_and_id("https://example.com/videos/watch/abc-123").is_none());
    }

    #[test]
    fn video_parses_files() {
        let video: Value = serde_json::from_str(VIDEO).unwrap();
        let info = parse_video(
            &video,
            "framatube.org",
            "abc123",
            "https://framatube.org/w/abc123",
        )
        .expect("info");
        assert_eq!(info.title, "Fixture PeerTube title");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Account"));
        assert_eq!(info.duration, Some(120.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://framatube.org/lazy-static/thumbnails/fixture.jpg")
        );
        assert_eq!(info.formats.len(), 3);
        let audio = info.formats.iter().find(|f| f.format_id == "0p").unwrap();
        assert!(audio.is_audio_only());
        let top = info
            .formats
            .iter()
            .find(|f| f.format_id == "1080p")
            .unwrap();
        assert_eq!(top.height, Some(1080));
        assert_eq!(top.width, Some(1920));
        assert_eq!(top.fps, Some(30.0));
        assert_eq!(top.filesize, Some(9_000_000));
    }

    #[test]
    fn hls_only_is_an_explicit_error() {
        let video: Value = serde_json::from_str(
            r#"{"name":"live","streamingPlaylists":[{"playlistUrl":"https://x.test/master.m3u8"}]}"#,
        )
        .unwrap();
        let err =
            parse_video(&video, "framatube.org", "x", "https://framatube.org/w/x").unwrap_err();
        assert!(err.to_string().contains("HLS"));
    }
}
