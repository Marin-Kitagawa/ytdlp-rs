//! Vbox7 (Bulgarian video portal).
//!
//! Ported from `yt_dlp/extractor/vbox7.py` (`Vbox7IE._real_extract`): `GET
//! https://www.vbox7.com/aj/player/item/options?vid={id}` returns
//! `{"options": {"src": ..., "resolutions": [...], ...}}`. The stream base is
//! the `src` file name with the quality suffix and extension removed; the HLS
//! master is `{base}.m3u8` and each advertised height is `{base}_{height}.mp4`.
//! Title, uploader and duration come from the same options object; the poster
//! and any extra metadata come from the play page's JSON-LD block.
//!
//! Geo restriction (`vn` CDN) is reported as an error, as upstream does.

use serde_json::Value;

use crate::extractor::sites::{f64_at, parse_duration, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{base_url, fetch_json, json_ld, request_text, url_basename, BROWSER_UA};

/// Video ID from `play:{id}`, `emb/external.php?vid=` or `player/ext.swf?vid=`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "vbox7.com" && !host.ends_with(".vbox7.com") {
        return None;
    }

    let segments = parsed
        .path_segments()
        .map(|segments| {
            segments
                .filter(|segment| !segment.is_empty())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let raw = if let Some(play) = segments
        .first()
        .and_then(|segment| segment.strip_prefix("play:"))
    {
        play.to_string()
    } else if matches!(
        segments.as_slice(),
        ["emb", "external.php"] | ["player", "ext.swf"]
    ) {
        parsed
            .query_pairs()
            .find(|(key, _)| key == "vid")
            .map(|(_, value)| value.into_owned())?
    } else {
        return None;
    };

    let usable = !raw.is_empty() && raw.chars().all(|ch| ch.is_ascii_hexdigit());
    usable.then_some(raw)
}

pub struct Vbox7Extractor;

impl Extractor for Vbox7Extractor {
    fn key(&self) -> &'static str {
        "vbox7"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a Vbox7 video URL: {url}")))?;
        let api = format!("https://www.vbox7.com/aj/player/item/options?vid={id}");
        let data = fetch_json(
            ctx,
            &api,
            &[("Accept", "application/json"), ("User-Agent", BROWSER_UA)],
            "Vbox7 player options",
        )?;
        let options = data
            .get("options")
            .filter(|value| value.is_object())
            .ok_or_else(|| Error::NoMedia(format!("Vbox7 video {id}: no player options")))?;

        // The play page is best-effort: it only contributes the poster.
        let poster = request_text(
            ctx,
            &format!("https://www.vbox7.com/play:{id}"),
            &[("User-Agent", BROWSER_UA), ("Accept", "text/html")],
            "Vbox7 play page",
        )
        .ok()
        .and_then(|html| json_ld(&html))
        .and_then(|ld| {
            text_at(&ld, &["thumbnailUrl"]).or_else(|| text_at(&ld, &["thumbnail", "url"]))
        });

        parse_options(options, &id, url, poster.as_deref())
    }
}

/// File-name stem with the extension and `_quality` suffix removed.
pub fn stream_stem(src: &str) -> Option<String> {
    let name = url_basename(src)?;
    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    let stem = stem.rsplit_once('_').map(|(stem, _)| stem).unwrap_or(stem);
    (!stem.is_empty()).then(|| stem.to_string())
}

/// Stream base: `https://host/` + [`stream_stem`].
pub fn stream_base(src: &str) -> Option<String> {
    Some(format!("{}{}", base_url(src)?, stream_stem(src)?))
}

/// Map the `options` object onto `Info`.
pub fn parse_options(
    options: &Value,
    id: &str,
    webpage_url: &str,
    poster: Option<&str>,
) -> Result<Info, Error> {
    let src = text_at(options, &["src"]).unwrap_or_default();
    let src = src.trim();
    if src.is_empty() || src == "blank" {
        return Err(Error::NoMedia(format!(
            "Vbox7 video {id} is unavailable in this region"
        )));
    }

    let stem = stream_stem(src)
        .ok_or_else(|| Error::NoMedia(format!("Vbox7 video {id}: unusable stream base")))?;
    if stem == "vn" {
        return Err(Error::NoMedia(format!(
            "Vbox7 video {id} is geo-restricted outside Bulgaria"
        )));
    }
    let base = format!(
        "{}{}",
        base_url(src)
            .ok_or_else(|| Error::NoMedia(format!("Vbox7 video {id}: unusable stream base")))?,
        stem
    );

    let mut formats = vec![Format {
        format_id: "hls".into(),
        url: format!("{base}.m3u8"),
        ext: "mp4".into(),
        protocol: "m3u8_native".into(),
        ..Default::default()
    }];
    if let Some(resolutions) = options.get("resolutions").and_then(Value::as_array) {
        for resolution in resolutions {
            let Some(height) = resolution
                .as_u64()
                .or_else(|| resolution.as_str().and_then(|text| text.parse().ok()))
                .filter(|height| *height > 0 && *height <= 4320)
            else {
                continue;
            };
            formats.push(Format {
                format_id: format!("http-{height}"),
                url: format!("{base}_{height}.mp4"),
                ext: "mp4".into(),
                protocol: "https".into(),
                height: Some(height as u32),
                ..Default::default()
            });
        }
    }

    let mut info = Info::new("vbox7", webpage_url);
    info.id = id.to_string();
    info.title = text_at(options, &["title"]).unwrap_or_else(|| id.to_string());
    info.uploader = text_at(options, &["uploader"]);
    info.duration = text_at(options, &["duration"])
        .and_then(|raw| parse_duration(&raw))
        .or_else(|| f64_at(options, &["duration"]));
    info.thumbnail = poster.map(str::to_string);
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const OPTIONS: &str = r#"{
      "options": {
        "title": "Борисов: Притеснен съм за бъдещето на България",
        "uploader": "zdraveibulgaria",
        "duration": 2640,
        "src": "https://i49.vbox7.com/s/094/0946fff23c_240p.mp4",
        "resolutions": [240, 360, 480, 0]
      }
    }"#;

    #[test]
    fn url_matrix() {
        assert_eq!(
            video_id("http://vbox7.com/play:0946fff23c").as_deref(),
            Some("0946fff23c")
        );
        assert_eq!(
            video_id("http://vbox7.com/emb/external.php?vid=a240d20f9c&autoplay=1").as_deref(),
            Some("a240d20f9c")
        );
        assert_eq!(
            video_id("http://i49.vbox7.com/player/ext.swf?vid=0946fff23c&autoplay=1").as_deref(),
            Some("0946fff23c")
        );
        assert_eq!(
            video_id("https://www.vbox7.com/play:0946fff23c?start=10").as_deref(),
            Some("0946fff23c")
        );
        assert_eq!(video_id("https://www.vbox7.com/play:not-hex"), None);
        assert_eq!(video_id("https://www.vbox7.com/video/0946fff23c"), None);
        assert_eq!(video_id("https://example.com/play:0946fff23c"), None);
    }

    #[test]
    fn builds_stream_base() {
        assert_eq!(
            stream_base("https://i49.vbox7.com/s/094/0946fff23c_240p.mp4").as_deref(),
            Some("https://i49.vbox7.com/s/094/0946fff23c")
        );
        assert_eq!(
            stream_base("https://i49.vbox7.com/s/094/0946fff23c.mp4").as_deref(),
            Some("https://i49.vbox7.com/s/094/0946fff23c")
        );
        assert_eq!(stream_base("https://i49.vbox7.com/"), None);
    }

    #[test]
    fn parses_formats_and_metadata() {
        let data: Value = serde_json::from_str(OPTIONS).unwrap();
        let info = parse_options(
            &data["options"],
            "0946fff23c",
            "http://vbox7.com/play:0946fff23c",
            Some("https://i49.vbox7.com/o/094/0946fff23c.jpg"),
        )
        .expect("info");
        assert_eq!(info.title, "Борисов: Притеснен съм за бъдещето на България");
        assert_eq!(info.uploader.as_deref(), Some("zdraveibulgaria"));
        assert_eq!(info.duration, Some(2640.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://i49.vbox7.com/o/094/0946fff23c.jpg")
        );
        assert_eq!(info.formats.len(), 4);
        assert_eq!(
            info.formats[0].url,
            "https://i49.vbox7.com/s/094/0946fff23c.m3u8"
        );
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        let mp4 = info
            .formats
            .iter()
            .find(|format| format.format_id == "http-480")
            .unwrap();
        assert_eq!(mp4.height, Some(480));
        assert_eq!(mp4.url, "https://i49.vbox7.com/s/094/0946fff23c_480.mp4");
        // The `0` sentinel and heights above the cap are skipped.
        assert!(!info
            .formats
            .iter()
            .any(|format| format.format_id == "http-0"));
    }

    #[test]
    fn geo_and_unavailable_streams_are_errors() {
        let geo: Value = serde_json::from_str(
            r#"{"src":"https://i49.vbox7.com/s/vn_240p.mp4","resolutions":[240]}"#,
        )
        .unwrap();
        let err = parse_options(&geo, "0946fff23c", "http://vbox7.com/play:0946fff23c", None)
            .unwrap_err();
        assert!(err.to_string().contains("geo-restricted"));

        let blank: Value = serde_json::from_str(r#"{"src":"blank"}"#).unwrap();
        let err = parse_options(
            &blank,
            "0946fff23c",
            "http://vbox7.com/play:0946fff23c",
            None,
        )
        .unwrap_err();
        assert!(err.to_string().contains("unavailable"));
    }
}
