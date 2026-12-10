//! AcFun videos.
//!
//! Ported from `yt_dlp/extractor/acfun.py` (`AcFunVideoIE._real_extract`):
//! the page embeds `window.videoInfo = {...}`. Its `currentVideoInfo.ksPlayJson`
//! is itself a JSON string whose `adaptationSet[0].representation` entries each
//! carry an HLS manifest, resolution, frame rate and bitrate.
//!
//! Bangumi (`/bangumi/aa...`) pages are not handled by this module.

use serde_json::Value;

use crate::extractor::sites::{
    f64_at, host_ends_with, json_object_at, path_segments, text_at, u32_at,
};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

pub struct AcfunExtractor;

impl Extractor for AcfunExtractor {
    fn key(&self) -> &'static str {
        "acfun"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an AcFun video URL: {url}")))?;
        let page = crate::extractor::sites::request_text(
            ctx,
            url,
            &[("Referer", "https://www.acfun.cn/")],
            "AcFun video page",
        )?;
        parse_page(&page, &id, url)
    }
}

fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "acfun.cn") {
        return None;
    }
    let segments = path_segments(&parsed);
    let rest = match segments.as_slice() {
        [section, id] if section.as_str() == "v" => id.strip_prefix("ac")?,
        _ => return None,
    };
    (!rest.is_empty() && rest.chars().all(|ch| ch.is_ascii_digit() || ch == '_'))
        .then(|| rest.to_string())
}

fn split_codecs(codecs: &str) -> (Option<String>, Option<String>) {
    let mut video = None;
    let mut audio = None;
    for codec in codecs
        .split(',')
        .map(str::trim)
        .filter(|codec| !codec.is_empty())
    {
        if codec.starts_with("mp4a") || codec.starts_with("opus") || codec.starts_with("ac-3") {
            audio = Some(codec.to_string());
        } else if video.is_none() {
            video = Some(codec.to_string());
        } else if audio.is_none() {
            audio = Some(codec.to_string());
        }
    }
    (video, audio)
}

/// Map the embedded `window.videoInfo` object onto `Info`.
pub fn parse_video_info(
    json_all: &Value,
    video_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let current = json_all
        .get("currentVideoInfo")
        .ok_or_else(|| Error::NoMedia(format!("AcFun video {video_id} has no currentVideoInfo")))?;
    let play_json = current
        .get("ksPlayJson")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::NoMedia(format!("AcFun video {video_id} has no ksPlayJson")))?;
    let play: Value = serde_json::from_str(play_json)
        .map_err(|err| Error::NoMedia(format!("AcFun ksPlayJson is invalid: {err}")))?;

    let mut formats = Vec::new();
    let representations = play
        .get("adaptationSet")
        .and_then(Value::as_array)
        .and_then(|sets| sets.first())
        .and_then(|set| set.get("representation"))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for (index, representation) in representations.iter().enumerate() {
        let Some(url) = representation
            .get("url")
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("http"))
        else {
            continue;
        };
        let (video_codec, audio_codec) = split_codecs(
            representation
                .get("codecs")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        );
        let is_hls = url.contains(".m3u8");
        let format_id = text_at(representation, &["id"])
            .map(|id| format!("hls-{id}"))
            .unwrap_or_else(|| format!("hls-{index}"));
        formats.push(Format {
            format_id,
            url: url.to_string(),
            ext: "mp4".into(),
            protocol: if is_hls {
                "m3u8_native".into()
            } else {
                "https".into()
            },
            vcodec: video_codec,
            acodec: audio_codec,
            width: u32_at(representation, &["width"]),
            height: u32_at(representation, &["height"]),
            fps: f64_at(representation, &["frameRate"]).map(|fps| fps as f32),
            tbr: f64_at(representation, &["avgBitrate"]),
            format_note: text_at(representation, &["qualityLabel"]),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "AcFun video {video_id} exposes no HLS renditions"
        )));
    }

    let mut title = text_at(json_all, &["title"]).unwrap_or_else(|| format!("AcFun {video_id}"));
    let current_id = text_at(current, &["id"]);
    if let (Some(current_id), Some(video_list)) = (
        current_id,
        json_all.get("videoList").and_then(Value::as_array),
    ) {
        if video_list.len() > 1 {
            if let Some((index, part)) = video_list
                .iter()
                .enumerate()
                .find(|(_, part)| text_at(part, &["id"]).as_deref() == Some(current_id.as_str()))
            {
                let part_title = text_at(part, &["title"]).unwrap_or_default();
                title = format!("{title} P{:02} {part_title}", index + 1);
            }
        }
    }

    let mut info = Info::new("acfun", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description =
        text_at(json_all, &["description"]).filter(|description| !description.is_empty());
    info.uploader = text_at(json_all, &["user", "name"]);
    info.thumbnail = text_at(json_all, &["coverUrl"]);
    info.duration = f64_at(current, &["durationMillis"]).map(|millis| millis / 1000.0);
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

/// Find `window.videoInfo = {...}` in the page and map it.
pub fn parse_page(html: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let marker = html
        .find("window.videoInfo")
        .ok_or_else(|| Error::NoMedia("AcFun page has no `window.videoInfo`".to_string()))?;
    let start = marker
        + html[marker..]
            .find('{')
            .ok_or_else(|| Error::NoMedia("AcFun page has no videoInfo object".to_string()))?;
    let object = json_object_at(html, start)
        .ok_or_else(|| Error::NoMedia("AcFun videoInfo object is unbalanced".to_string()))?;
    let json_all: Value = serde_json::from_str(object)
        .map_err(|err| Error::NoMedia(format!("AcFun videoInfo is invalid JSON: {err}")))?;
    parse_video_info(&json_all, video_id, webpage_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><body><script>
      window.videoInfo = {
        "title": "1 8 ? ? ?",
        "description": "\"????!??????!\"",
        "coverUrl": "https://tx-free-imgs.acfun.cn/newUpload/fixture.jpeg",
        "user": {"name": "??game", "href": "51246077"},
        "videoList": [{"id": 28296782, "title": "part one"}],
        "currentVideoInfo": {
          "id": 28296782,
          "durationMillis": 174208,
          "ksPlayJson": "{\"version\":\"1.0.0\",\"adaptationSet\":[{\"id\":0,\"representation\":[{\"id\":1,\"url\":\"https://tx-safety-video.acfun.cn/mediacloud/acfun/acfun_video/fixture-hls_1080p_h264_60_1.m3u8?pkey=x\",\"width\":1080,\"height\":1920,\"frameRate\":59.988518,\"avgBitrate\":6382,\"codecs\":\"avc1.640028,mp4a.40.2\",\"qualityLabel\":\"1080P60\"}]}]}"
        }
      };
    </script></body></html>"#;

    #[test]
    fn url_matching() {
        assert!(AcfunExtractor.suitable("https://www.acfun.cn/v/ac35457073"));
        assert!(AcfunExtractor.suitable("https://www.acfun.cn/v/ac35468952_2"));
        assert!(!AcfunExtractor.suitable("https://www.acfun.cn/bangumi/aa6002917"));
        assert!(!AcfunExtractor.suitable("https://www.acfun.cn/v/35457073"));
        assert!(!AcfunExtractor.suitable("https://example.com/v/ac35457073"));
    }

    #[test]
    fn parses_video_info() {
        let info = parse_page(PAGE, "35457073", "https://www.acfun.cn/v/ac35457073").expect("info");
        assert_eq!(info.id, "35457073");
        assert_eq!(info.title, "1 8 ? ? ?");
        assert_eq!(info.uploader.as_deref(), Some("??game"));
        assert_eq!(info.duration, Some(174.208));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.protocol, "m3u8_native");
        assert_eq!(format.ext, "mp4");
        assert_eq!(format.width, Some(1080));
        assert_eq!(format.height, Some(1920));
        assert_eq!(format.vcodec.as_deref(), Some("avc1.640028"));
        assert_eq!(format.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!(format.tbr, Some(6382.0));
        assert_eq!(format.fps, Some(59.988518));
    }

    #[test]
    fn multipart_titles_get_part_suffix() {
        let page = PAGE.replace(
            r#""videoList": [{"id": 28296782, "title": "part one"}]"#,
            r#""videoList": [{"id": 1, "title": "first"}, {"id": 28296782, "title": "second"}]"#,
        );
        let info = parse_page(&page, "35468952_2", "https://www.acfun.cn/v/ac35468952_2").unwrap();
        assert_eq!(info.title, "1 8 ? ? ? P02 second");
    }
}
