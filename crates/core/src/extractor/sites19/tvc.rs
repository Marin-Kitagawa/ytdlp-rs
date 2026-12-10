//! TVC (tvc.ru) video player.
//!
//! Ported from `yt_dlp/extractor/tvc.py` (`TVCIE._real_extract`). The embed URL
//! `tvc.ru/video/iframe/id/{id}` is backed by a plain JSON endpoint
//! (`/video/json/id/{id}`) that lists one progressive `.mp4` per quality.
//!
//! The `TVCArticleIE` companion is not ported: current article pages no longer
//! expose an `og:video`, so there is no way in to the player any more.
//!
//! Upstream derives a format id from the CDN path (`cdnvideo/([^/]+?)/`), which
//! resolves to the ambiguous `_cdn_auth` segment on today's URLs. The quality
//! directory (`high-wide`, `medium-wide`, `low-wide`, ...) is used instead so
//! the formats stay distinguishable.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, path_segments, text_at, u32_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::get_json;

static QUALITY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"mp4_cdnvideo/([^/?#]+)").expect("TVC quality regex"));

pub struct TvcExtractor;

impl Extractor for TvcExtractor {
    fn key(&self) -> &'static str {
        "tvc"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a TVC player URL: {url}")))?;
        let video = get_json(
            ctx,
            &format!("https://www.tvc.ru/video/json/id/{id}"),
            &[("Accept", "application/json")],
            "TVC video JSON",
        )?;
        parse_video(&video, &id, url)
    }
}

/// Player id from `tvc.ru/video/iframe/id/{digits}` (trailing path segments such
/// as `/isPlay/false/...` are ignored, matching upstream's `_match_id`).
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "tvc.ru") {
        return None;
    }
    let segments = path_segments(&parsed);
    let [video, iframe, id, video_id, ..] = segments.as_slice() else {
        return None;
    };
    if video != "video" || iframe != "iframe" || id != "id" {
        return None;
    }
    video_id
        .chars()
        .all(|ch| ch.is_ascii_digit())
        .then(|| video_id.clone())
}

/// Map the player JSON onto `Info`.
pub fn parse_video(video: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut formats = Vec::new();
    if let Some(qualities) = at(video, &["path", "quality"]).and_then(Value::as_array) {
        for quality in qualities {
            let Some(url) = text_at(quality, &["url"]).filter(|url| url.starts_with("http")) else {
                continue;
            };
            let format_id = QUALITY_RE
                .captures(&url)
                .and_then(|captures| captures.get(1))
                .map(|label| label.as_str().to_string())
                .unwrap_or_else(|| format!("http-{}", formats.len() + 1));
            formats.push(Format {
                format_id,
                protocol: if url.starts_with("https://") {
                    "https".into()
                } else {
                    "http".into()
                },
                url,
                ext: "mp4".into(),
                width: u32_at(quality, &["width"]),
                height: u32_at(quality, &["height"]),
                tbr: f64_at(quality, &["bitrate"]),
                ..Default::default()
            });
        }
    }
    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "TVC video {video_id} has no progressive formats"
        )));
    }

    let mut info = Info::new("tvc", webpage_url);
    info.id = video_id.to_string();
    info.title = text_at(video, &["title"])
        .map(|title| title.trim().to_string())
        .filter(|title| !title.is_empty())
        // yt-dlp fills a missing title as `{IE_NAME} video #{id}`.
        .unwrap_or_else(|| format!("TVC video #{video_id}"));
    info.thumbnail = text_at(video, &["picture"]).filter(|url| url.starts_with("http"));
    info.duration = f64_at(video, &["duration"]);
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIDEO: &str = r#"{
      "title": "",
      "duration": "1122",
      "mediascope": {"cat_id": "28", "tmsec": "tvc_tvc-hb30"},
      "picture": "https://cdn.tvc.ru/pictures/o/166/071.jpg",
      "path": {"quality": [
        {"url": "https://tvccdn4.cdnvideo.ru/_cdn_auth/mp4_cdnvideo/high-wide/074/622.mp4?id=74622", "width": "704", "height": "396", "bitrate": "1296"},
        {"url": "https://tvccdn4.cdnvideo.ru/_cdn_auth/mp4_cdnvideo/medium-wide/074/622.mp4?id=74622", "width": "640", "height": "360", "bitrate": "780"},
        {"url": "https://tvccdn4.cdnvideo.ru/_cdn_auth/mp4_cdnvideo/low-wide/074/622.mp4?id=74622", "width": "448", "height": "252", "bitrate": "448"}
      ]},
      "rights": true,
      "message": "OK"
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "http://www.tvc.ru/video/iframe/id/74622/isPlay/false/id_stat/channel/?acc_video_id=/channel/brand/id/17/show/episodes/episode_id/39702",
            "https://www.tvc.ru/video/iframe/id/123378",
            "https://tvc.ru/video/iframe/id/2185/",
        ] {
            assert!(TvcExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.tvc.ru/video/iframe/id/",
            "https://www.tvc.ru/video/iframe/id/abc",
            "https://www.tvc.ru/news/show/id/69944",
            "https://example.com/video/iframe/id/74622",
        ] {
            assert!(!TvcExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_player_json() {
        let video: Value = serde_json::from_str(VIDEO).unwrap();
        let info =
            parse_video(&video, "74622", "http://www.tvc.ru/video/iframe/id/74622").expect("info");
        assert_eq!(info.id, "74622");
        assert_eq!(info.title, "TVC video #74622");
        assert_eq!(info.duration, Some(1122.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://cdn.tvc.ru/pictures/o/166/071.jpg")
        );
        assert_eq!(info.formats.len(), 3);

        let best = &info.formats[0];
        assert_eq!(best.format_id, "high-wide");
        assert_eq!(best.protocol, "https");
        assert_eq!(best.ext, "mp4");
        assert_eq!(best.width, Some(704));
        assert_eq!(best.height, Some(396));
        assert_eq!(best.tbr, Some(1296.0));
        assert!(best.url.ends_with("/high-wide/074/622.mp4?id=74622"));
        assert_eq!(info.formats[2].format_id, "low-wide");
    }

    #[test]
    fn missing_qualities_is_an_error() {
        let video: Value =
            serde_json::from_str(r#"{"title": "x", "path": {"quality": []}}"#).unwrap();
        let err = parse_video(&video, "1", "https://www.tvc.ru/video/iframe/id/1").unwrap_err();
        assert!(err.to_string().contains("no progressive formats"));
    }
}
