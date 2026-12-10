//! DVTV (video.aktualne.cz).
//!
//! Ported from `yt_dlp/extractor/dvtv.py` (`DVTVIE._real_extract`). The page
//! embeds the player state as a JSON object inside a JavaScript call:
//!
//! ```text
//! BBXPlayer.setup({...});
//! playlist.push({...});   // older multi-clip show pages
//! ```
//!
//! Both shapes are parsed with a brace scanner (the state is plain JSON)
//! instead of upstream's regex plus `js_to_json`. `tracks` groups the sources
//! by protocol; HLS and DASH masters become manifest formats and progressive
//! files keep their label-derived height. Multi-clip `playlist.push` pages are
//! reduced to their first clip because [`Info`] is single-video.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{f64_at, html_unescape, json_object_at, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, manifest_format, mime_ext, url_ext};

static PUSH_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"playlist\.push\(\s*\{").expect("playlist.push regex"));
static SETUP_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"BBXPlayer\.setup\(\s*\{").expect("BBXPlayer.setup regex"));

pub struct DvtvExtractor;

impl Extractor for DvtvExtractor {
    fn key(&self) -> &'static str {
        "dvtv"
    }

    fn suitable(&self, url: &str) -> bool {
        video_key(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let key = video_key(url).ok_or_else(|| Error::NoMedia(format!("not a DVTV URL: {url}")))?;
        let page = get_text(ctx, url, &[], "DVTV page")?;
        let states = player_states(&page);
        let state = states.first().ok_or_else(|| {
            Error::NoMedia(format!(
                "DVTV page {key} has neither BBXPlayer.setup nor playlist.push state"
            ))
        })?;
        parse_state(state, &key, url)
    }
}

/// 32-hex id from the `r~<id>` path segment.
pub fn video_key(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "video.aktualne.cz" {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 2 {
        return None;
    }
    let key = segments.last()?.strip_prefix("r~")?;
    (key.len() == 32 && key.chars().all(|ch| ch.is_ascii_hexdigit())).then(|| key.to_string())
}

/// Every player state object in page order: `playlist.push` clips, or the
/// single `BBXPlayer.setup` state.
pub fn player_states(html: &str) -> Vec<Value> {
    let mut states = states_after(html, &PUSH_RE);
    if states.is_empty() {
        states = states_after(html, &SETUP_RE);
    }
    states
}

fn states_after(html: &str, pattern: &Regex) -> Vec<Value> {
    let mut states = Vec::new();
    for hit in pattern.find_iter(html) {
        let Some(brace) = hit.as_str().rfind('{') else {
            continue;
        };
        let Some(object) = json_object_at(html, hit.start() + brace) else {
            continue;
        };
        if let Ok(state) = serde_json::from_str::<Value>(object) {
            states.push(state);
        }
    }
    states
}

/// Map one player state onto `Info`.
pub fn parse_state(state: &Value, fallback_id: &str, webpage_url: &str) -> Result<Info, Error> {
    // `plugins.liveStarter` is merged over the state upstream; it carries the
    // `tracks` map for live streams.
    let live = state
        .pointer("/plugins/liveStarter")
        .filter(|node| node.is_object());
    let source = live.unwrap_or(state);

    let mut formats = Vec::new();
    if let Some(tracks) = source.get("tracks").and_then(Value::as_object) {
        for videos in tracks.values() {
            let Some(videos) = videos.as_array() else {
                continue;
            };
            for video in videos {
                let Some(url) = text_at(video, &["src"]).filter(|url| !url.is_empty()) else {
                    continue;
                };
                if formats.iter().any(|format: &Format| format.url == url) {
                    continue;
                }
                let declared = text_at(video, &["type"]).unwrap_or_default();
                let ext = mime_ext(&declared)
                    .map(str::to_string)
                    .or_else(|| url_ext(&url));
                let label = text_at(video, &["label"]).filter(|label| !label.is_empty());
                let height = label.as_deref().and_then(label_height);

                let mut format = match ext.as_deref() {
                    Some("m3u8") => manifest_format(
                        label.clone().unwrap_or_else(|| "hls".into()),
                        url,
                        "m3u8_native",
                        "mp4",
                    ),
                    Some("mpd") => manifest_format(
                        label.clone().unwrap_or_else(|| "dash".into()),
                        url,
                        "http_dash_segments",
                        "mp4",
                    ),
                    Some(ext) => Format {
                        format_id: join_id(ext, label.as_deref()),
                        url,
                        ext: ext.to_string(),
                        protocol: "https".into(),
                        height,
                        ..Default::default()
                    },
                    None => continue,
                };
                if format.format_id.is_empty() {
                    format.format_id = formats.len().to_string();
                }
                formats.push(format);
            }
        }
    }

    let id = text_at(state, &["mediaid"])
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| fallback_id.to_string());
    let title = text_at(state, &["title"])
        .map(|title| html_unescape(&title))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| id.clone());

    let mut info = Info::new("dvtv", webpage_url);
    info.id = id;
    info.title = title;
    info.description = text_at(state, &["description"]).filter(|text| !text.is_empty());
    info.thumbnail = text_at(state, &["image"]).filter(|url| url.starts_with("http"));
    info.duration = f64_at(state, &["duration"]).filter(|seconds| *seconds > 0.0);
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

/// `http-<ext>[-<label>]`, matching upstream's `join_nonempty`.
fn join_id(ext: &str, label: Option<&str>) -> String {
    match label {
        Some(label) => format!("http-{ext}-{label}"),
        None => format!("http-{ext}"),
    }
}

/// `720p` / `1080P` -> `Some(720)`.
fn label_height(label: &str) -> Option<u32> {
    let digits: String = label.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    let rest = &label[digits.len()..];
    if digits.is_empty() || !(rest.starts_with('p') || rest.starts_with('P')) {
        return None;
    }
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATE: &str = r#"{
      "autoplay": true,
      "duration": 1484,
      "title": "Vondra o Ceskem stoleti: Pri pohledu na Havla mi bylo trapne",
      "mediaid": "dc0768de855511e49e4b0025900fea04",
      "description": "Rozhovor s Alexandrem Vondrou.",
      "image": "https://cdn.example/dvtv.jpg",
      "tracks": {
        "HLS": [{"src": "https://cdn.example/master.m3u8", "type": "application/vnd.apple.mpegurl", "label": "auto"}],
        "DASH": [{"src": "https://cdn.example/manifest.mpd", "type": "application/dash+xml", "label": "auto"}],
        "MP4": [
          {"src": "https://cdn.example/720.mp4", "type": "video/mp4", "label": "720p"},
          {"src": "https://cdn.example/360.mp4", "type": "video/mp4", "label": "360p", "default": true}
        ]
      },
      "plugins": {}
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "http://video.aktualne.cz/dvtv/vondra-o-ceskem-stoleti-pri-pohledu-na-havla-mi-bylo-trapne/r~e5efe9ca855511e4833a0025900fea04/",
            "http://video.aktualne.cz/v-cechach-poprve-zazni-zelenkova-zrestaurovana-mse/r~45b4b00483ec11e4883b002590604f2e/",
            "https://video.aktualne.cz/dvtv/zive-mistryne-sveta-eva-samkova-po-navratu-ze-sampionatu/r~182654c2288811e990fd0cc47ab5f122/",
        ] {
            assert!(DvtvExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://video.aktualne.cz/",
            "https://video.aktualne.cz/dvtv/",
            "https://video.aktualne.cz/dvtv/no-id/",
            "https://video.aktualne.cz/dvtv/r~e5efe9ca855511e4833a0025900fea0/",
            "https://www.aktualne.cz/dvtv/r~e5efe9ca855511e4833a0025900fea04/",
            "https://example.com/dvtv/r~e5efe9ca855511e4833a0025900fea04/",
        ] {
            assert!(!DvtvExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_track_groups() {
        let state: Value = serde_json::from_str(STATE).unwrap();
        let info = parse_state(
            &state,
            "e5efe9ca855511e4833a0025900fea04",
            "http://video.aktualne.cz/dvtv/x/r~e5efe9ca855511e4833a0025900fea04/",
        )
        .expect("info");
        assert_eq!(info.id, "dc0768de855511e49e4b0025900fea04");
        assert_eq!(
            info.title,
            "Vondra o Ceskem stoleti: Pri pohledu na Havla mi bylo trapne"
        );
        assert_eq!(info.duration, Some(1484.0));
        assert_eq!(info.formats.len(), 4);
        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .expect("hls");
        assert_eq!(hls.ext, "mp4");
        let dash = info
            .formats
            .iter()
            .find(|format| format.protocol == "http_dash_segments")
            .expect("dash");
        assert_eq!(dash.ext, "mp4");
        let hd = info
            .formats
            .iter()
            .find(|format| format.format_id == "http-mp4-720p")
            .expect("720p");
        assert_eq!(hd.height, Some(720));
        assert_eq!(hd.ext, "mp4");
        let sd = info
            .formats
            .iter()
            .find(|format| format.format_id == "http-mp4-360p")
            .expect("360p");
        assert_eq!(sd.height, Some(360));
    }

    #[test]
    fn scanner_and_playlist_shape() {
        let page = format!(
            "<html><script>playlist.push({STATE}); playlist.push({STATE});</script></html>"
        );
        let states = player_states(&page);
        assert_eq!(states.len(), 2);
        assert!(player_states("<html></html>").is_empty());
    }

    #[test]
    fn live_starter_overrides_tracks() {
        let state: Value = serde_json::from_str(
            r#"{"duration": 0, "title": "Live", "tracks": {"MP4": []},
                 "plugins": {"liveStarter": {"tracks": {"MP4": [{"src": "https://cdn.example/live.mp4", "type": "video/mp4", "label": "1080p"}]}}}}"#,
        )
        .unwrap();
        let info = parse_state(&state, "abc", "https://video.aktualne.cz/x/r~abc/").unwrap();
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].height, Some(1080));
        assert_eq!(info.duration, None);
    }
}
