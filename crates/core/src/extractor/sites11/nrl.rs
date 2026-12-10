//! NRL.com Watch.
//!
//! Ported from `yt_dlp/extractor/nrl.py` (`NRLTVIE._real_extract`). The watch
//! page carries the player state in a `q-data` HTML attribute; its
//! `streams.hls` entry is the manifest. Public highlights need no login, so
//! the upstream anonymous-sign-in form dance is not reproduced. Pages that
//! render the locked-content wrapper need cookies and are reported as such.
//!
//! The manifest is behind an Akamai token; it is copied verbatim from the
//! page, exactly as upstream does.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{absolute, f64_at, host_is, html_unescape, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{get_text, manifest_format};

static Q_DATA_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?s)\bq-data="([^"]*)""#).expect("NRL q-data regex"));

pub struct NrlTvExtractor;

impl Extractor for NrlTvExtractor {
    fn key(&self) -> &'static str {
        "nrl"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not an NRL Watch URL: {url}")))?;
        let page = get_text(ctx, url, &[], "NRL Watch page")?;
        parse_page(&page, &id, url)
    }
}

/// Id is the last path segment after `/watch/`, matching upstream's
/// `watch(?:/[^/?#]+)*/(?P<id>[^/?#]+)`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "nrl.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.first().map(String::as_str) != Some("watch") || segments.len() < 2 {
        return None;
    }
    let id = segments.last()?.clone();
    (!id.is_empty()).then_some(id)
}

/// Map a watch page onto `Info`.
pub fn parse_page(html: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    if html.contains("locked-content-video-wrapper") {
        return Err(Error::Extractor(format!(
            "NRL video {video_id} is locked and needs an account cookie"
        )));
    }

    let data = Q_DATA_RE
        .captures(html)
        .and_then(|captures| {
            serde_json::from_str::<Value>(&html_unescape(captures.get(1)?.as_str())).ok()
        })
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "NRL Watch page for {video_id} has no parsable `q-data` player state"
            ))
        })?;

    let hls = text_at(&data, &["streams", "hls"])
        .filter(|url| url.starts_with("https://"))
        .ok_or_else(|| Error::NoMedia(format!("NRL video {video_id} has no HLS stream")))?;

    let mut info = Info::new("nrl", webpage_url);
    info.id = video_id.to_string();
    info.title = text_at(&data, &["name"]).unwrap_or_else(|| video_id.to_string());
    info.description = text_at(&data, &["summary"]).filter(|text| !text.is_empty());
    info.duration = f64_at(&data, &["duration"]);
    info.thumbnail = text_at(&data, &["imageUrl"])
        .and_then(|url| absolute("https://www.nrl.com/", &url))
        .filter(|url| url.starts_with("https://"));
    info.ext = Some("mp4".into());
    info.formats = vec![manifest_format("hls", hls, "m3u8_native", "mp4")];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><body>
      <div class="q-data-placeholder"></div>
      <div
        q-data="{&quot;contentId&quot;:862805,&quot;imageUrl&quot;:&quot;/remote.axd?https://imageproxy-prod.nrl.digital/api/assets/28839369/keyframes/273128/image?center=0.427%2C0.513&quot;,&quot;name&quot;:&quot;Match Highlights: Titans v Knights&quot;,&quot;summary&quot;:&quot;The Gold Coast host Newcastle in round 6 of the 2019 NRL Telstra Premiership&quot;,&quot;duration&quot;:270,&quot;tags&quot;:{&quot;season&quot;:{&quot;id&quot;:&quot;2019&quot;,&quot;name&quot;:&quot;2019&quot;}},&quot;streams&quot;:{&quot;hls&quot;:&quot;https://vcdn-prod.nrl.com/vod/28839369-1574917756/manifest.m3u8?hdnea=exp=1796896613~acl=/vod/28839369-1574917756/*~hmac=820CAF84&quot;}}"
      ></div>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.nrl.com/watch/news/match-highlights-titans-v-knights-862805/",
            "https://www.nrl.com/watch/matches/telstra-premiership/2025/grand-final/full-match-replay-storm-v-broncos---grand-final-2025/",
            "https://nrl.com/watch/news/news-story-1?x=1",
        ] {
            assert!(NrlTvExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.nrl.com/watch",
            "https://www.nrl.com/news/match-highlights/",
            "https://example.com/watch/news/x/",
        ] {
            assert!(!NrlTvExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_q_data_and_manifest() {
        let info = parse_page(
            PAGE,
            "match-highlights-titans-v-knights-862805",
            "https://www.nrl.com/watch/news/match-highlights-titans-v-knights-862805/",
        )
        .expect("info");
        assert_eq!(info.id, "match-highlights-titans-v-knights-862805");
        assert_eq!(info.title, "Match Highlights: Titans v Knights");
        assert_eq!(
            info.description.as_deref(),
            Some("The Gold Coast host Newcastle in round 6 of the 2019 NRL Telstra Premiership")
        );
        assert_eq!(info.duration, Some(270.0));
        assert_eq!(info.thumbnail.as_deref(), Some(
            "https://www.nrl.com/remote.axd?https://imageproxy-prod.nrl.digital/api/assets/28839369/keyframes/273128/image?center=0.427%2C0.513"
        ));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.protocol, "m3u8_native");
        assert_eq!(format.ext, "mp4");
        assert!(format
            .url
            .contains("/vod/28839369-1574917756/manifest.m3u8"));
    }

    #[test]
    fn locked_video_is_reported() {
        let err = parse_page(
            r#"<div class="locked-content-video-wrapper"></div>"#,
            "x",
            "https://www.nrl.com/watch/x/",
        )
        .unwrap_err();
        assert!(err.to_string().contains("locked"));
    }

    #[test]
    fn missing_q_data_is_an_error() {
        let err = parse_page("<html></html>", "x", "https://www.nrl.com/watch/x/").unwrap_err();
        assert!(err.to_string().contains("q-data"));
    }
}
