//! Stream.cz and Televize Seznam.
//!
//! Ported from `yt_dlp/extractor/streamcz.py` (`StreamCZIE._real_extract`).
//!
//! 1. POST a small GraphQL query to `televizeseznam.cz/api/graphql` with the
//!    numeric id from the page URL; the response carries the SPL playlist URL.
//! 2. Fetch `{spl}spl2,3` (following a `Location` redirect if present).
//! 3. Map `data.http_stream.qualities` (segmented `.ts`) and `data.mp4`
//!    (progressive MP4) to formats.
//!
//! The page URL's final segment is `{display_id}-{id}`.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, join_url, post_json};

const GRAPHQL_URL: &str = "https://www.televizeseznam.cz/api/graphql";
const QUERY: &str = r#"query LoadEpisode($urlName : String){ episode(urlName: $urlName){ ...VideoDetailFragmentOnEpisode } }
fragment VideoDetailFragmentOnEpisode on Episode {
    id
    spl
    urlName
    name
    perex
    duration
    views
}"#;

static SLUG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?P<display>.+)-(?P<id>[0-9]+)$").expect("StreamCZ slug regex"));

pub struct StreamCzExtractor;

impl Extractor for StreamCzExtractor {
    fn key(&self) -> &'static str {
        "streamcz"
    }

    fn suitable(&self, url: &str) -> bool {
        slug(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (_display_id, video_id) =
            slug(url).ok_or_else(|| Error::NoMedia(format!("not a Stream.cz URL: {url}")))?;

        let body = serde_json::json!({
            "variables": { "urlName": video_id },
            "query": QUERY,
        })
        .to_string();
        let response = post_json(
            ctx,
            GRAPHQL_URL,
            &body,
            &[("Content-Type", "application/json;charset=UTF-8")],
            "Stream.cz GraphQL",
        )?;
        let episode = response
            .get("data")
            .and_then(|data| data.get("episode"))
            .filter(|episode| !episode.is_null())
            .ok_or_else(|| {
                Error::NoMedia(format!(
                    "Stream.cz has no episode {video_id} (the page may be region-locked or removed)"
                ))
            })?;

        let spl = text_at(episode, &["spl"])
            .filter(|spl| spl.starts_with("http"))
            .ok_or_else(|| {
                Error::NoMedia(format!("Stream.cz episode {video_id} has no SPL URL"))
            })?;
        let spl_url = format!("{spl}spl2,3");
        let mut metadata = get_json(ctx, &spl_url, &[], "Stream.cz SPL playlist")?;
        let mut spl_url = spl_url;
        if let Some(location) = metadata
            .get("Location")
            .and_then(Value::as_str)
            .filter(|_| metadata.get("data").is_none())
        {
            spl_url = location.to_string();
            metadata = get_json(ctx, &spl_url, &[], "Stream.cz redirected SPL playlist")?;
        }
        let video = metadata
            .get("data")
            .ok_or_else(|| Error::NoMedia("Stream.cz SPL playlist has no `data`".to_string()))?;

        let mut info = parse_video(video, episode, &spl_url, &video_id, url)?;
        info.title = text_at(episode, &["name"]).unwrap_or(info.title);
        info.description = text_at(episode, &["perex"]).filter(|text| !text.is_empty());
        info.duration = f64_at(episode, &["duration"]);
        info.id = video_id;
        info.webpage_url = url.to_string();
        Ok(info)
    }
}

/// `(display_id, numeric id)` from `/{section}/{display-id}-{id}`.
pub fn slug(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !(host_is(&parsed, "stream.cz") || host_is(&parsed, "televizeseznam.cz")) {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 2 {
        return None;
    }
    let last = segments.last()?;
    let captures = SLUG_RE.captures(last)?;
    let display = captures.name("display")?.as_str().to_string();
    let id = captures.name("id")?.as_str().to_string();
    Some((display, id))
}

/// Map the SPL `data` object onto `Info`.
pub fn parse_video(
    video: &Value,
    episode: &Value,
    spl_url: &str,
    video_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let mut formats = Vec::new();

    if let Some(qualities) = video
        .get("http_stream")
        .and_then(|stream| stream.get("qualities"))
        .and_then(Value::as_object)
    {
        for (format_id, stream) in qualities {
            let Some(url) = text_at(stream, &["url"]).filter(|url| !url.is_empty()) else {
                continue;
            };
            let height = format_id
                .strip_suffix('p')
                .and_then(|value| value.parse::<u32>().ok());
            formats.push(Format {
                format_id: format!("{format_id}-ts"),
                url: join_url(spl_url, &url).unwrap_or(url),
                ext: "ts".into(),
                protocol: "https".into(),
                height,
                tbr: f64_at(stream, &["bandwidth"]).map(|value| value / 1000.0),
                ..Default::default()
            });
        }
    }

    if let Some(streams) = video.get("mp4").and_then(Value::as_object) {
        for (format_id, stream) in streams {
            let Some(url) = text_at(stream, &["url"]).filter(|url| !url.is_empty()) else {
                continue;
            };
            let (vcodec, acodec) = match text_at(stream, &["codec"]) {
                Some(codecs) => parse_codecs(&codecs),
                None => (None, None),
            };
            formats.push(Format {
                format_id: format!("{format_id}-mp4"),
                url: join_url(spl_url, &url).unwrap_or(url),
                ext: "mp4".into(),
                protocol: "https".into(),
                vcodec,
                acodec,
                width: stream
                    .get("resolution")
                    .and_then(Value::as_array)
                    .and_then(|resolution| resolution.first())
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok()),
                height: stream
                    .get("resolution")
                    .and_then(Value::as_array)
                    .and_then(|resolution| resolution.get(1))
                    .and_then(Value::as_u64)
                    .and_then(|value| u32::try_from(value).ok())
                    .or_else(|| {
                        format_id
                            .strip_suffix('p')
                            .and_then(|value| value.parse::<u32>().ok())
                    }),
                tbr: f64_at(stream, &["bandwidth"]).map(|value| value / 1000.0),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Stream.cz episode {video_id} lists no playable formats"
        )));
    }

    let mut info = Info::new("streamcz", webpage_url);
    info.id = video_id.to_string();
    info.title = text_at(episode, &["name"])
        .or_else(|| text_at(episode, &["urlName"]))
        .unwrap_or_else(|| video_id.to_string());
    info.description = text_at(episode, &["perex"]).filter(|text| !text.is_empty());
    info.duration = f64_at(episode, &["duration"]);
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

fn parse_codecs(codecs: &str) -> (Option<String>, Option<String>) {
    let parts: Vec<&str> = codecs
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    match parts.as_slice() {
        [video, audio] => (Some(video.to_string()), Some(audio.to_string())),
        [only] => {
            let audio_prefixes = ["mp4a", "opus", "vorbis", "ac-3", "ec-3"];
            if audio_prefixes
                .iter()
                .any(|prefix| only.to_ascii_lowercase().starts_with(prefix))
            {
                (Some("none".into()), Some(only.to_string()))
            } else {
                (Some(only.to_string()), None)
            }
        }
        _ => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPISODE: &str = r#"{
      "id": "RXBpc29kZTo2NDA4NzkzNw",
      "spl": "https://v11-a.sdn.cz/~SEC1~expire-1796984786~scope-video~FqeVbh-X2st/v_11/vmd/40048852?fl=mdk,350f4930|",
      "urlName": "kdo-to-mluvi-velke-odhaleni-prinasi-novy-porad-uz-od-25-srpna-64087937",
      "name": "Kdo to mluví? Velké odhalení přináší nový pořad už od 25. srpna",
      "perex": "K ikonickým tvářím obrazovek patří i jejich hlasy.",
      "duration": 50.2,
      "views": 1234
    }"#;

    const SPL: &str = r#"{
      "data": {
        "http_stream": {
          "end": 50.2,
          "qualities": {
            "1080p": {"url": "/http-streamer/v_11/vmd_ng_40048852/1597679431?fl=hd"},
            "360p": {"url": "/http-streamer/v_11/vmd_ng_40048852/1597679431?fl=sd"}
          },
          "start": 0
        },
        "mp4": {
          "1080p": {
            "bandwidth": 7780000,
            "codec": "avc1.4d401f,mp4a.40.2",
            "duration": 50200,
            "resolution": [1920, 1080],
            "url": "../vd_ng_40048852_1597679431/h264_aac_1080p_mp4/350f4930.mp4"
          },
          "360p": {
            "bandwidth": 934000,
            "codec": "avc1.4d401e,mp4a.40.2",
            "duration": 50200,
            "resolution": [640, 360],
            "url": "../vd_ng_40048852_1597679431/h264_aac_360p_mp4/350f4930.mp4"
          }
        }
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.televizeseznam.cz/video/lajna/buh-57953890",
            "https://www.stream.cz/kdo-to-mluvi/kdo-to-mluvi-velke-odhaleni-prinasi-novy-porad-uz-od-25-srpna-64087937",
            "https://stream.cz/tajemno/znicehonic-jim-skrz-strechu-prolitnul-zahadny-predmet-badatele-vse-objasnili-64147267",
        ] {
            assert!(StreamCzExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.stream.cz/",
            "https://www.stream.cz/kdo-to-mluvi/bez-cisla",
            "https://example.com/video/x-1",
        ] {
            assert!(!StreamCzExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn slug_splits_display_id_and_number() {
        let (display, id) = slug(
            "https://www.stream.cz/kdo-to-mluvi/kdo-to-mluvi-velke-odhaleni-prinasi-novy-porad-uz-od-25-srpna-64087937",
        )
        .expect("slug");
        assert_eq!(id, "64087937");
        assert_eq!(
            display,
            "kdo-to-mluvi-velke-odhaleni-prinasi-novy-porad-uz-od-25-srpna"
        );
    }

    #[test]
    fn parses_episode_and_spl_formats() {
        let episode: Value = serde_json::from_str(EPISODE).unwrap();
        let spl: Value = serde_json::from_str(SPL).unwrap();
        let info = parse_video(
            &spl["data"],
            &episode,
            "https://v11-a.sdn.cz/~SEC1~expire-1/v_11/vmd/40048852?fl=mdk,350f4930|",
            "64087937",
            "https://www.stream.cz/kdo-to-mluvi/x-64087937",
        )
        .expect("info");
        assert_eq!(info.id, "64087937");
        assert_eq!(
            info.title,
            "Kdo to mluví? Velké odhalení přináší nový pořad už od 25. srpna"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("K ikonickým tvářím obrazovek patří i jejich hlasy.")
        );
        assert_eq!(info.duration, Some(50.2));
        assert_eq!(info.formats.len(), 4);

        let mp4 = info
            .formats
            .iter()
            .find(|format| format.format_id == "1080p-mp4")
            .expect("1080p mp4");
        assert_eq!(mp4.ext, "mp4");
        assert_eq!(mp4.width, Some(1920));
        assert_eq!(mp4.height, Some(1080));
        assert_eq!(mp4.vcodec.as_deref(), Some("avc1.4d401f"));
        assert_eq!(mp4.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!(mp4.tbr, Some(7780.0));
        assert_eq!(
            mp4.url,
            "https://v11-a.sdn.cz/~SEC1~expire-1/v_11/vd_ng_40048852_1597679431/h264_aac_1080p_mp4/350f4930.mp4"
        );

        let ts = info
            .formats
            .iter()
            .find(|format| format.format_id == "360p-ts")
            .expect("360p ts");
        assert_eq!(ts.ext, "ts");
        assert_eq!(ts.height, Some(360));
        assert!(ts.url.starts_with("https://v11-a.sdn.cz/http-streamer/"));
    }

    #[test]
    fn empty_playlist_is_an_error() {
        let episode: Value = serde_json::from_str(r#"{"name":"x"}"#).unwrap();
        let spl: Value = serde_json::from_str(r#"{"data":{}}"#).unwrap();
        let err = parse_video(
            &spl["data"],
            &episode,
            "https://x.test/spl",
            "1",
            "https://x.test",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no playable formats"));
    }
}
