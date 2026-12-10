//! Odnoklassniki (OK.ru) videos.
//!
//! Ported from `yt_dlp/extractor/odnoklassniki.py`
//! (`OdnoklassnikiIE._real_extract`): the page embeds the player as a
//! `data-options="{...}"` attribute. The player's `flashvars.metadata` carries
//! the movie fields and progressive `videos` URLs; when it is absent, the same
//! object is fetched from `flashvars.metadataUrl` with a form POST carrying
//! `st.location`.
//!
//! External players (Coub, VK, YouTube) are rejected: delegating to another
//! extractor is not part of this module.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, host_ends_with, html_unescape, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{media_ext, percent_decode, url_encode};

static PLAYER_ATTR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)data-options=(?:"(?P<double>[^"]*)"|'(?P<single>[^']*)')"#)
        .expect("OK.ru data-options regex")
});

pub struct OdnoklassnikiExtractor;

impl Extractor for OdnoklassnikiExtractor {
    fn key(&self) -> &'static str {
        "odnoklassniki"
    }

    fn suitable(&self, url: &str) -> bool {
        ok_target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (mode, id) = ok_target(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Odnoklassniki video URL: {url}")))?;
        let page_url = format!("https://ok.ru/{mode}/{id}");
        let page = crate::extractor::sites::request_text(
            ctx,
            &page_url,
            &[("Referer", "https://ok.ru/")],
            "Odnoklassniki video page",
        )?;
        let player = player_from_page(&page).or_else(|| {
            if mode != "video" {
                return None;
            }
            // The modern `/video/` page sometimes omits the player markup that
            // the embed page still serves.
            let embed_url = format!("https://ok.ru/videoembed/{id}");
            let embed = crate::extractor::sites::request_text(
                ctx,
                &embed_url,
                &[("Referer", page_url.as_str())],
                "Odnoklassniki embed page",
            )
            .ok()?;
            player_from_page(&embed)
        });

        let player = player.ok_or_else(|| {
            Error::NoMedia(format!(
                "Odnoklassniki video {id} has no player data (it may be removed or region-locked)"
            ))
        })?;

        let flashvars = player.get("flashvars").unwrap_or(&Value::Null);
        let metadata = match flashvars.get("metadata").filter(|value| value.is_object()) {
            Some(metadata) => metadata.clone(),
            None => {
                let metadata_url = text_at(flashvars, &["metadataUrl"]).ok_or_else(|| {
                    Error::NoMedia(format!(
                        "Odnoklassniki video {id} has neither metadata nor metadataUrl"
                    ))
                })?;
                fetch_metadata(ctx, &metadata_url, flashvars.get("location"))?
            }
        };
        parse_metadata(&metadata, &id, url)
    }
}

/// Find a `/video/`, `/videoembed/`, `/live/`, movie-player or `st.mvId` URL.
fn ok_target(input: &str) -> Option<(&'static str, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host_ok = host_ends_with(&parsed, "ok.ru") || host_ends_with(&parsed, "odnoklassniki.ru");
    if !host_ok {
        return None;
    }
    let segments = path_segments(&parsed);
    let (mode, id) = match segments.as_slice() {
        [video, id] if video.as_str() == "video" => ("video", id.clone()),
        [embed, id] if embed.as_str() == "videoembed" => ("videoembed", id.clone()),
        [live, id] if live.as_str() == "live" => ("live", id.clone()),
        [web, api, movie, id]
            if web.as_str() == "web-api"
                && api.as_str() == "video"
                && movie.as_str() == "moviePlayer" =>
        {
            ("web-api/video/moviePlayer", id.clone())
        }
        [dk] if dk.as_str() == "dk" => {
            let id = parsed
                .query_pairs()
                .find(|(key, _)| key == "st.mvId")
                .map(|(_, value)| value.into_owned())?;
            ("video", id)
        }
        _ => return None,
    };
    let id = id.trim();
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_digit() || ch == '-') {
        return None;
    }
    Some((mode, id.to_string()))
}

fn player_from_page(html: &str) -> Option<Value> {
    PLAYER_ATTR_RE.captures_iter(html).find_map(|captures| {
        let json = captures
            .name("double")
            .or_else(|| captures.name("single"))?;
        let json = html_unescape(json.as_str());
        let value: Value = serde_json::from_str(&json).ok()?;
        value.get("flashvars").is_some().then_some(value)
    })
}

fn fetch_metadata(ctx: &Ctx, metadata_url: &str, location: Option<&Value>) -> Result<Value, Error> {
    let url = percent_decode(metadata_url);
    let location = location.and_then(Value::as_str).unwrap_or_default();
    let body = format!("st.location={}", url_encode(location));
    let response = ctx
        .agent
        .post(&url)
        .set("Content-Type", "application/x-www-form-urlencoded")
        .set("Referer", "https://ok.ru/")
        .send_string(&body)
        .map_err(|err| Error::NoMedia(format!("Odnoklassniki metadata request failed: {err}")))?;
    let text = response
        .into_string()
        .map_err(|err| Error::NoMedia(format!("Odnoklassniki metadata body unreadable: {err}")))?;
    serde_json::from_str(&text)
        .map_err(|err| Error::NoMedia(format!("Odnoklassniki metadata is invalid JSON: {err}")))
}

/// Map the player metadata object onto `Info`.
pub fn parse_metadata(metadata: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let provider = text_at(metadata, &["provider"]).unwrap_or_default();
    if provider == "USER_YOUTUBE" {
        return Err(Error::NoMedia(
            "Odnoklassniki: this is an embedded YouTube video; use its YouTube URL".to_string(),
        ));
    }
    let movie = metadata
        .get("movie")
        .ok_or_else(|| Error::NoMedia(format!("Odnoklassniki video {video_id} has no movie")))?;

    let mut formats = Vec::new();
    if let Some(videos) = metadata.get("videos").and_then(Value::as_array) {
        for video in videos {
            let Some(url) = video
                .get("url")
                .and_then(Value::as_str)
                .filter(|url| url.starts_with("http"))
            else {
                continue;
            };
            formats.push(Format {
                format_id: text_at(video, &["name"]).unwrap_or_else(|| "video".into()),
                url: url.to_string(),
                ext: media_ext(url, "mp4"),
                protocol: "https".into(),
                ..Default::default()
            });
        }
    }
    for (key, format_id, protocol, ext) in [
        ("hlsManifestUrl", "hls", "m3u8_native", "mp4"),
        ("ondemandHls", "hls", "m3u8_native", "mp4"),
        ("ondemandDash", "dash", "http_dash_segments", "mp4"),
        ("metadataWebmUrl", "webm", "http_dash_segments", "webm"),
    ] {
        let Some(url) = metadata
            .get(key)
            .and_then(Value::as_str)
            .filter(|url| url.starts_with("http"))
        else {
            continue;
        };
        formats.push(Format {
            format_id: format_id.to_string(),
            url: url.to_string(),
            ext: ext.to_string(),
            protocol: protocol.to_string(),
            ..Default::default()
        });
    }
    if let Some(rtmp_url) = metadata
        .get("rtmpUrl")
        .and_then(Value::as_str)
        .filter(|url| url.starts_with("rtmp"))
    {
        formats.push(Format {
            format_id: "rtmp".into(),
            url: rtmp_url.to_string(),
            ext: "flv".into(),
            protocol: "rtmp".into(),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        if metadata.get("paymentInfo").is_some() {
            return Err(Error::NoMedia(
                "Odnoklassniki: this video is paid; subscribe to download it".to_string(),
            ));
        }
        return Err(Error::NoMedia(format!(
            "Odnoklassniki video {video_id} exposes no formats"
        )));
    }

    let author = metadata.get("author").unwrap_or(&Value::Null);
    let id = text_at(movie, &["id"]).unwrap_or_else(|| video_id.to_string());
    let mut info = Info::new("odnoklassniki", webpage_url);
    info.id = id;
    info.title = text_at(movie, &["title"]).unwrap_or_else(|| format!("OK {video_id}"));
    info.thumbnail = text_at(movie, &["poster"]);
    info.duration = f64_at(movie, &["duration"]);
    info.uploader = text_at(author, &["name"]);
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><body>
      <div id="video-player" data-options='{"provider":"UPLOADED_ODKL","flashvars":{"metadata":{"movie":{"id":"9178551814752","title":"Fixture OK video","poster":"https://iv.okcdn.ru/videoPreview?id=1","duration":"3260"},"author":{"id":"42","name":"Fixture Author"},"provider":"UPLOADED_ODKL","videos":[{"name":"lowest","url":"https://vd196.okcdn.ru/?type=0&id=1"},{"name":"sd","url":"https://vd196.okcdn.ru/?type=2&id=1"}],"hlsManifestUrl":"https://vd196.okcdn.ru/video.m3u8?cmd=videoPlayerCdn&id=1"}}}'></div>
    </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://ok.ru/video/1484130554189",
            "https://www.ok.ru/videoembed/20648036891",
            "https://ok.ru/live/484531969818",
            "https://ok.ru/web-api/video/moviePlayer/20079905452",
            "https://ok.ru/dk?st.cmd=video&st.mvId=123456",
        ] {
            assert!(OdnoklassnikiExtractor.suitable(url), "{url}");
        }
        assert!(!OdnoklassnikiExtractor.suitable("https://ok.ru/video"));
        assert!(!OdnoklassnikiExtractor.suitable("https://ok.ru/feed"));
        assert!(!OdnoklassnikiExtractor.suitable("https://example.com/video/1"));
    }

    #[test]
    fn parses_player_metadata() {
        let player = player_from_page(PAGE).expect("player");
        let metadata = &player["flashvars"]["metadata"];
        let info = parse_metadata(
            metadata,
            "9178551814752",
            "https://ok.ru/videoembed/9178551814752",
        )
        .expect("info");
        assert_eq!(info.id, "9178551814752");
        assert_eq!(info.title, "Fixture OK video");
        assert_eq!(info.uploader.as_deref(), Some("Fixture Author"));
        assert_eq!(info.duration, Some(3260.0));
        assert_eq!(info.formats.len(), 3);
        let hls = info
            .formats
            .iter()
            .find(|format| format.format_id == "hls")
            .unwrap();
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://iv.okcdn.ru/videoPreview?id=1")
        );
    }

    #[test]
    fn escaped_data_options_are_decoded() {
        // Real pages HTML-escape the attribute's JSON quotes.
        let escaped = r#"{&quot;flashvars&quot;:{&quot;metadata&quot;:{&quot;movie&quot;:{&quot;id&quot;:&quot;1&quot;,&quot;title&quot;:&quot;T&quot;},&quot;videos&quot;:[{&quot;url&quot;:&quot;https://vd.okcdn.ru/?type=0&quot;}]}}}"#;
        let html = format!(r#"<div data-options="{escaped}"></div>"#);
        let player = player_from_page(&html).expect("escaped player");
        let info = parse_metadata(
            &player["flashvars"]["metadata"],
            "1",
            "https://ok.ru/video/1",
        )
        .expect("info");
        assert_eq!(info.title, "T");
        assert_eq!(info.formats.len(), 1);
    }

    #[test]
    fn youtube_embed_is_rejected() {
        let metadata: Value = serde_json::from_str(
            r#"{"provider":"USER_YOUTUBE","movie":{"contentId":"abc","title":"x"}}"#,
        )
        .unwrap();
        let err = parse_metadata(&metadata, "1", "https://ok.ru/video/1").unwrap_err();
        assert!(err.to_string().contains("embedded YouTube"));
    }
}
