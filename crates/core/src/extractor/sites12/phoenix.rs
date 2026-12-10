//! phoenix.de articles.
//!
//! Ported from `yt_dlp/extractor/phoenix.py` (`PhoenixIE._real_extract`) and
//! the PTMD reader it shares with zdf.py:
//!
//! 1. `response/id/{article_id}` returns the article's paragraphs; the first
//!    one names the video (`basename` or `content`).
//! 2. `beitrags_details.php` returns title/episode metadata and the Nielsen
//!    `assetid` used as the PTMD content id.
//! 3. `tmd.phoenix.de/.../vod/ptmd/phoenix/{content_id}` returns the stream
//!    list (`priorityList[].formitaeten[].qualities[].audio.tracks[].uri`).
//!
//! Phoenix serves both an HLS master playlist and progressive MP4 mirrors; all
//! distinct URIs are listed. YouTube-hosted articles cannot be represented as
//! a url-transparent result by this engine, so they return an explanatory
//! error instead of a fabricated media URL.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, manifest_format, url_ext};

const DETAILS_URL: &str = "https://www.phoenix.de/php/mediaplayer/data/beitrags_details.php";
const PTMD_BASE: &str = "https://tmd.phoenix.de/tmd/2/android_native_6/vod/ptmd/phoenix";
const REFERER: &str = "https://www.phoenix.de/";

static ARTICLE_URL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^https?://(?:www\.)?phoenix\.de/(?:[^/?#]+/)*[^/?#&]*-a-(\d+)\.html")
        .expect("phoenix article URL")
});
static TBR_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"_(\d+)k_").expect("phoenix tbr regex"));

pub struct PhoenixExtractor;

impl Extractor for PhoenixExtractor {
    fn key(&self) -> &'static str {
        "phoenix"
    }

    fn suitable(&self, url: &str) -> bool {
        article_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let article_id = article_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a phoenix.de page: {url}")))?;
        let headers = [("Referer", REFERER), ("Accept", "application/json")];

        let article = get_json(
            ctx,
            &format!("https://www.phoenix.de/response/id/{article_id}"),
            &headers,
            "phoenix article JSON",
        )?;
        let video = article
            .get("absaetze")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .filter(|value| value.is_object())
            .ok_or_else(|| {
                Error::NoMedia(format!(
                    "phoenix article {article_id} has no video paragraph"
                ))
            })?;
        if video.get("typ").and_then(Value::as_str) == Some("video-youtube") {
            return Err(Error::Extractor(format!(
                "phoenix article {article_id} embeds YouTube; open the YouTube URL directly"
            )));
        }

        let video_id = text_at(video, &["basename"])
            .or_else(|| text_at(video, &["content"]))
            .ok_or_else(|| {
                Error::NoMedia(format!(
                    "phoenix article {article_id} has no video `basename` or `content`"
                ))
            })?;
        let title = text_at(video, &["titel"])
            .filter(|text| !text.trim().is_empty())
            .or_else(|| text_at(&article, &["subtitel"]).filter(|text| !text.trim().is_empty()));

        let details = get_json(
            ctx,
            &format!("{DETAILS_URL}?ak=web&ptmd=true&id={video_id}&profile=player2"),
            &headers,
            "phoenix details JSON",
        )?;
        let content_id = text_at(&details, &["tracking", "nielsen", "content", "assetid"])
            .ok_or_else(|| {
                Error::NoMedia(format!("phoenix video {video_id} has no Nielsen `assetid`"))
            })?;
        let ptmd = get_json(
            ctx,
            &format!("{PTMD_BASE}/{content_id}"),
            &headers,
            "phoenix PTMD JSON",
        )?;
        parse_ptmd(&ptmd, &details, &content_id, title, url)
    }
}

/// Article id from `phoenix.de/...-a-{id}.html`.
pub fn article_id(input: &str) -> Option<String> {
    let captures = ARTICLE_URL_RE.captures(input.trim())?;
    Some(captures.get(1)?.as_str().to_string())
}

/// Map PTMD plus details JSON onto `Info`.
pub fn parse_ptmd(
    ptmd: &Value,
    details: &Value,
    content_id: &str,
    title: Option<String>,
    webpage_url: &str,
) -> Result<Info, Error> {
    let formats = ptmd_formats(ptmd);
    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "phoenix PTMD for {content_id} has no usable streams"
        )));
    }

    let title = title
        .or_else(|| text_at(details, &["title"]))
        .filter(|text| !text.trim().is_empty())
        .unwrap_or_else(|| content_id.to_string());
    let description = text_at(details, &["leadParagraph"])
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty());
    let uploader = text_at(details, &["tvService"]).filter(|text| !text.trim().is_empty());
    let duration = f64_at(details, &["tracking", "nielsen", "content", "length"]);
    let thumbnail = details
        .get("teaserImageRef")
        .and_then(|value| value.get("layouts"))
        .and_then(best_thumbnail);

    let ext = formats.first().map(|format| format.ext.clone());
    let mut info = Info::new("phoenix", webpage_url);
    info.id = content_id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = uploader;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = ext;
    info.formats = formats;
    Ok(info)
}

/// Walk the PTMD stream tree, de-duplicating mirror URLs.
pub fn ptmd_formats(ptmd: &Value) -> Vec<Format> {
    let mut formats: Vec<Format> = Vec::new();
    let mut seen: Vec<String> = Vec::new();

    let Some(priorities) = ptmd.get("priorityList").and_then(Value::as_array) else {
        return formats;
    };
    for priority in priorities {
        let Some(forms) = priority.get("formitaeten").and_then(Value::as_array) else {
            continue;
        };
        for form in forms {
            let Some(qualities) = form.get("qualities").and_then(Value::as_array) else {
                continue;
            };
            for quality in qualities {
                let height = quality
                    .get("highestVerticalResolution")
                    .and_then(Value::as_u64)
                    .and_then(|height| u32::try_from(height).ok());
                let mime = quality
                    .get("mimeCodec")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let Some(tracks) = quality
                    .get("audio")
                    .and_then(|value| value.get("tracks"))
                    .and_then(Value::as_array)
                else {
                    continue;
                };
                for track in tracks {
                    let Some(uri) = track.get("uri").and_then(Value::as_str) else {
                        continue;
                    };
                    if !uri.starts_with("http") || seen.iter().any(|seen| seen == uri) {
                        continue;
                    }
                    let Some(ext) = url_ext(uri) else {
                        continue;
                    };
                    if !matches!(ext.as_str(), "m3u8" | "mp4" | "webm") {
                        continue;
                    }
                    seen.push(uri.to_string());

                    if ext == "m3u8" {
                        let format_id = unique_id("hls", &formats);
                        formats.push(manifest_format(format_id, uri, "m3u8_native", "mp4"));
                        continue;
                    }

                    let (vcodec, acodec) = split_codecs(mime);
                    let base = match height {
                        Some(height) => format!("http-{height}p"),
                        None => "http".to_string(),
                    };
                    let format_id = unique_id(&base, &formats);
                    let tbr = TBR_RE
                        .captures(uri)
                        .and_then(|captures| captures.get(1))
                        .and_then(|value| value.as_str().parse::<f64>().ok());
                    formats.push(Format {
                        format_id,
                        url: uri.to_string(),
                        ext,
                        protocol: "https".into(),
                        vcodec,
                        acodec,
                        height,
                        tbr,
                        ..Default::default()
                    });
                }
            }
        }
    }
    formats
}

fn unique_id(base: &str, formats: &[Format]) -> String {
    if formats.iter().all(|format| format.format_id != base) {
        return base.to_string();
    }
    let mut index = 2;
    loop {
        let candidate = format!("{base}-{index}");
        if formats.iter().all(|format| format.format_id != candidate) {
            return candidate;
        }
        index += 1;
    }
}

/// Split a `mimeCodec` such as `avc1.4d401f, mp4a.40.2` into codec strings.
fn split_codecs(mime: &str) -> (Option<String>, Option<String>) {
    let mut video = None;
    let mut audio = None;
    for part in mime.split(',') {
        let codec = part.trim();
        if codec.is_empty() {
            continue;
        }
        let lower = codec.to_ascii_lowercase();
        if lower.starts_with("mp4a")
            || lower.starts_with("ac-3")
            || lower.starts_with("ec-3")
            || lower.starts_with("opus")
            || lower.starts_with("vorbis")
        {
            audio = Some(codec.to_string());
        } else {
            video = Some(codec.to_string());
        }
    }
    if video.is_none() && audio.is_some() {
        video = Some("none".into());
    }
    (video, audio)
}

/// Prefer the largest teaser layout, then any absolute URL.
fn best_thumbnail(layouts: &Value) -> Option<String> {
    let object = layouts.as_object()?;
    for key in ["original", "1280x720", "812x457", "352x198", "120x68"] {
        if let Some(url) = object.get(key).and_then(Value::as_str) {
            if url.starts_with("http") {
                return Some(url.to_string());
            }
        }
    }
    object
        .values()
        .filter_map(Value::as_str)
        .find(|url| url.starts_with("http"))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DETAILS: &str = r#"{
      "title": "Aktuelle Stunde über den Schutz der Demokratie",
      "leadParagraph": "Aktuelle Stunde im Bundestag über den Schutz der Demokratie",
      "contentType": "episode",
      "tvService": "Phoenix",
      "teaserImageRef": {"layouts": {
        "352x198": "https://www.phoenix.de/thumb-352.jpg",
        "1280x720": "https://www.phoenix.de/thumb-1280.jpg"
      }},
      "tracking": {"nielsen": {"content": {
        "assetid": "261209_phx_bt_aktstunde",
        "length": "4307",
        "program": "phoenix parlament"
      }}}
    }"#;

    const PTMD: &str = r#"{
      "basename": "261209_phx_bt_aktstunde",
      "attributes": {"duration": {"value": 4307000}},
      "captions": [],
      "priorityList": [{
        "formitaeten": [{
          "type": "h264",
          "qualities": [
            {
              "highestVerticalResolution": 720,
              "mimeCodec": "avc1.4d401f, mp4a.40.2",
              "audio": {"tracks": [
                {"uri": "https://nrodlzdf-a.akamaihd.net/de/phoenix/x_3296k_p15v13.mp4"},
                {"uri": "https://rodlzdf-a.akamaihd.net/de/phoenix/x_3296k_p15v13.mp4"}
              ]}
            },
            {
              "mimeCodec": "application/vnd.apple.mpegurl",
              "audio": {"tracks": [
                {"uri": "https://zdfvod.akamaized.net/i/mp4/de/phoenix/x/master.m3u8"}
              ]}
            },
            {
              "highestVerticalResolution": 360,
              "mimeCodec": "avc1.4d401e, mp4a.40.2",
              "audio": {"tracks": [
                {"uri": "https://nrodlzdf-a.akamaihd.net/de/phoenix/x_1496k_p13v13.mp4"}
              ]}
            }
          ]
        }]
      }]
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.phoenix.de/sendungen/dokumentationen/spitzbergen-a-893349.html",
            "https://www.phoenix.de/entwicklungen-in-russland-a-2044720.html",
            "https://phoenix.de/sendungen/x/gesten-der-maechtigen-i-a-89468.html?ref=suche",
        ] {
            assert!(PhoenixExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.phoenix.de/",
            "https://www.phoenix.de/sendungen/dokumentationen/",
            "https://www.phoenix.de/response/id/893349",
            "https://example.com/spitzbergen-a-893349.html",
        ] {
            assert!(!PhoenixExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_ptmd_and_details() {
        let ptmd: Value = serde_json::from_str(PTMD).unwrap();
        let details: Value = serde_json::from_str(DETAILS).unwrap();
        let info = parse_ptmd(
            &ptmd,
            &details,
            "261209_phx_bt_aktstunde",
            Some("Aktuelle Stunde über den Schutz der Demokratie".into()),
            "https://www.phoenix.de/aktuelle-stunde-a-5253407.html",
        )
        .expect("info");
        assert_eq!(info.id, "261209_phx_bt_aktstunde");
        assert_eq!(info.duration, Some(4307.0));
        assert_eq!(info.uploader.as_deref(), Some("Phoenix"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://www.phoenix.de/thumb-1280.jpg")
        );
        assert_eq!(info.formats.len(), 4);

        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .expect("hls");
        assert_eq!(hls.ext, "mp4");

        let http = &info.formats[0];
        assert_eq!(http.format_id, "http-720p");
        assert_eq!(http.vcodec.as_deref(), Some("avc1.4d401f"));
        assert_eq!(http.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!(http.height, Some(720));
        assert_eq!(http.tbr, Some(3296.0));
        assert_eq!(info.formats[1].format_id, "http-720p-2");
    }

    #[test]
    fn duplicate_uris_are_skipped() {
        let mut ptmd: Value = serde_json::from_str(PTMD).unwrap();
        let track =
            &mut ptmd["priorityList"][0]["formitaeten"][0]["qualities"][0]["audio"]["tracks"][1];
        track["uri"] =
            Value::String("https://nrodlzdf-a.akamaihd.net/de/phoenix/x_3296k_p15v13.mp4".into());
        let formats = ptmd_formats(&ptmd);
        assert_eq!(formats.len(), 3);
    }

    #[test]
    fn missing_streams_is_an_error() {
        let ptmd = serde_json::json!({"priorityList": []});
        let details = serde_json::json!({});
        let err = parse_ptmd(
            &ptmd,
            &details,
            "x",
            None,
            "https://www.phoenix.de/a-a-1.html",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no usable streams"));
    }
}
