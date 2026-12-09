//! YouTube via the InnerTube `player` endpoint.
//!
//! Why the ANDROID client: it returns direct `googlevideo` URLs with no
//! `signatureCipher` and no `n` throttling parameter. The WEB client now needs
//! a PO token and nsig deciphering, which would require a JavaScript runtime;
//! that is deliberately out of scope. If YouTube changes this, the extractor
//! fails loudly instead of returning URLs that 403.

use std::collections::HashSet;

use once_cell::sync::Lazy;
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;

use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::playlist::PlaylistEntry;
use crate::Error;

/// visionOS is what upstream yt-dlp uses for JS-free playback: it needs no nsig
/// deciphering, and (with visitorData from the watch page) its media URLs allow
/// full-range downloads.
const VISIONOS_CLIENT_VERSION: &str = "1.02";
const VISIONOS_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";
const VISIONOS_OS_VERSION: &str = "26.5.23O471";
const VISIONOS_KEY: &str = "AIzaSyAO_FJ2SlqU8Q4STEHLGCilw_Y9_11qcW8";

/// ANDROID works without a visitor id, but its URLs are range-capped, so it is
/// only the fallback (e.g. for "made for kids" videos, where visionOS refuses).
const ANDROID_CLIENT_VERSION: &str = "20.10.38";
const ANDROID_UA: &str = "com.google.android.youtube/20.10.38 (Linux; U; Android 11) gzip";
const ANDROID_KEY: &str = "AIzaSyA8eiZmM1FaDVjRy-df2KTyQ_vz_yYM39w";

const WATCH_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

static VISITOR_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""visitorData":"([^"]+)""#).expect("visitorData regex"));

pub struct YoutubeExtractor;

impl Extractor for YoutubeExtractor {
    fn key(&self) -> &'static str {
        "youtube"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::Extractor(format!("not a YouTube video URL: {url}")))?;

        let visitor = fetch_visitor_data(ctx, &id);
        ctx.log(format!(
            "youtube: player request for {id} (visitorData: {})",
            if visitor.is_some() { "yes" } else { "none" }
        ));

        let primary = request_player(ctx, &id, visitor.as_deref(), Client::VisionOs);
        match primary {
            Ok(response) if response.playable() => {
                return parse_response(response, &id, url);
            }
            Ok(response) => {
                let reason = response
                    .playability_status
                    .as_ref()
                    .and_then(|status| status.reason.clone())
                    .unwrap_or_else(|| "unknown".into());
                ctx.log(format!(
                    "youtube: visionOS refused playback ({reason}); falling back to ANDROID"
                ));
            }
            Err(err) => {
                ctx.log(format!(
                    "youtube: visionOS request failed ({err}); trying ANDROID"
                ));
            }
        }

        // Fallback client. Without visitorData this still returns usable URLs.
        let fallback = request_player(ctx, &id, visitor.as_deref(), Client::Android)?;
        parse_response(fallback, &id, url)
    }
}

enum Client {
    VisionOs,
    Android,
}

impl Client {
    fn key(&self) -> &'static str {
        match self {
            Client::VisionOs => VISIONOS_KEY,
            Client::Android => ANDROID_KEY,
        }
    }

    fn identifiers(&self) -> (&'static str, &'static str, &'static str) {
        match self {
            Client::VisionOs => (VISIONOS_UA, "101", VISIONOS_CLIENT_VERSION),
            Client::Android => (ANDROID_UA, "3", ANDROID_CLIENT_VERSION),
        }
    }

    fn context(&self, visitor: Option<&str>) -> serde_json::Value {
        match self {
            Client::Android => serde_json::json!({
                "clientName": "ANDROID",
                "clientVersion": ANDROID_CLIENT_VERSION,
                "androidSdkVersion": 30,
                "hl": "en",
                "gl": "US",
                "visitorData": visitor,
            }),
            Client::VisionOs => serde_json::json!({
                "clientName": "VISIONOS",
                "clientVersion": VISIONOS_CLIENT_VERSION,
                "deviceMake": "Apple",
                "deviceModel": "RealityDevice17,1",
                "userAgent": VISIONOS_UA,
                "osName": "visionOS",
                "osVersion": VISIONOS_OS_VERSION,
                "hl": "en",
                "gl": "US",
                "visitorData": visitor,
            }),
        }
    }
}

fn fetch_visitor_data(ctx: &Ctx, id: &str) -> Option<String> {
    let url = format!("https://www.youtube.com/watch?v={id}&hl=en&gl=US");
    let html = ctx
        .agent
        .get(&url)
        .set("User-Agent", WATCH_UA)
        .set("Accept-Language", "en-US,en;q=0.9")
        .call()
        .ok()?
        .into_string()
        .ok()?;
    VISITOR_RE
        .captures(&html)
        .and_then(|caps| caps.get(1))
        .map(|value| value.as_str().to_string())
}

fn request_player(
    ctx: &Ctx,
    id: &str,
    visitor: Option<&str>,
    client: Client,
) -> Result<PlayerResponse, Error> {
    let (ua, name, version) = client.identifiers();
    let body = serde_json::json!({
        "context": { "client": client.context(visitor) },
        "videoId": id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    })
    .to_string();

    let url = format!(
        "https://www.youtube.com/youtubei/v1/player?key={}&prettyPrint=false",
        client.key()
    );
    let response = ctx
        .agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("User-Agent", ua)
        .set("X-Youtube-Client-Name", name)
        .set("X-Youtube-Client-Version", version)
        .set("Accept-Language", "en-US,en;q=0.9")
        .set("X-Goog-Visitor-Id", visitor.unwrap_or(""))
        .send_string(&body)?;
    let text = response.into_string()?;
    serde_json::from_str(&text).map_err(|e| Error::Extractor(format!("YouTube JSON: {e}")))
}

/// Extract the 11-character video id from the URL shapes YouTube uses.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host).to_string();

    let candidate = if host == "youtu.be" {
        parsed.path_segments()?.find(|s| !s.is_empty())?.to_string()
    } else if host == "youtube.com"
        || host == "m.youtube.com"
        || host == "music.youtube.com"
        || host == "youtube-nocookie.com"
    {
        if let Some((_, value)) = parsed.query_pairs().find(|(key, _)| key == "v") {
            value.to_string()
        } else {
            let segments: Vec<&str> = parsed.path_segments()?.collect();
            match segments.as_slice() {
                [prefix, id, ..] if matches!(*prefix, "shorts" | "embed" | "live" | "v") => {
                    (*id).to_string()
                }
                _ => return None,
            }
        }
    } else {
        return None;
    };

    let candidate = candidate.split(['&', '?']).next().unwrap_or("").to_string();
    if looks_like_video_id(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

fn looks_like_video_id(id: &str) -> bool {
    id.len() == 11
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Playlist id from `youtube.com/playlist?list=...` or a watch URL carrying
/// `list=...` (`youtu.be/ID?list=...` included). Returns `None` for any other
/// URL so the single-video path is never affected.
pub(crate) fn playlist_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let is_youtube = matches!(
        host,
        "youtube.com" | "m.youtube.com" | "music.youtube.com" | "youtube-nocookie.com"
    );
    if !is_youtube && host != "youtu.be" {
        return None;
    }

    let list = parsed
        .query_pairs()
        .find(|(key, _)| key == "list")
        .map(|(_, value)| value.to_string())?;
    if list.is_empty()
        || !list
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return None;
    }

    if host == "youtu.be" {
        return Some(list);
    }

    let path = parsed.path();
    let path_is_watch_or_playlist = path == "/playlist"
        || path.starts_with("/playlist/")
        || path == "/watch"
        || path.starts_with("/watch/");
    path_is_watch_or_playlist.then_some(list)
}

/// One `browse` response, reduced to what playlist extraction needs. The
/// parser tolerates the renderer churn YouTube does every few months: classic
/// `playlistVideoRenderer`, the `richItemRenderer` grid, and the newer
/// `lockupViewModel` are all accepted, and unknown shapes simply yield no
/// entries instead of failing.
#[derive(Debug, Default)]
pub(crate) struct BrowsePage {
    pub(crate) title: Option<String>,
    pub(crate) entries: Vec<PlaylistEntry>,
    pub(crate) continuation: Option<String>,
}

/// POST a `browse` request with the ANDROID client, matching the request style
/// used by the `player` endpoint.
pub(crate) fn request_browse(
    ctx: &Ctx,
    browse_id: Option<&str>,
    continuation: Option<&str>,
) -> Result<BrowsePage, Error> {
    let (ua, name, version) = Client::Android.identifiers();
    let mut body = serde_json::json!({
        "context": { "client": Client::Android.context(None) },
    });
    if let Some(token) = continuation {
        body["continuation"] = Value::String(token.to_string());
    } else if let Some(id) = browse_id {
        body["browseId"] = Value::String(id.to_string());
    } else {
        return Err(Error::Extractor(
            "YouTube browse needs a playlist id or a continuation token".into(),
        ));
    }

    let url = format!(
        "https://www.youtube.com/youtubei/v1/browse?key={}&prettyPrint=false",
        Client::Android.key()
    );
    let response = ctx
        .agent
        .post(&url)
        .set("Content-Type", "application/json")
        .set("User-Agent", ua)
        .set("X-Youtube-Client-Name", name)
        .set("X-Youtube-Client-Version", version)
        .set("Accept-Language", "en-US,en;q=0.9")
        .send_string(&body.to_string())?;
    let text = response.into_string()?;
    parse_browse_page(&text)
}

/// Parse a saved `browse` response. Split out for fixture tests.
pub(crate) fn parse_browse_page(json: &str) -> Result<BrowsePage, Error> {
    let value: Value = serde_json::from_str(json)
        .map_err(|e| Error::Extractor(format!("YouTube browse JSON: {e}")))?;
    Ok(parse_browse_value(&value))
}

fn parse_browse_value(value: &Value) -> BrowsePage {
    let mut page = BrowsePage {
        title: playlist_title(value),
        ..Default::default()
    };
    let mut continuation = None;
    collect_entries(value, &mut page.entries, &mut continuation);
    page.continuation = continuation;
    page
}

/// Depth-first walk in document order. Recognised renderers are consumed at
/// their own node so the same entry cannot be counted twice, while everything
/// else keeps being searched — YouTube nests content under several wrappers
/// (`twoColumnBrowseResultsRenderer`, `sectionListRenderer`, ...) and the depth
/// changes without notice.
fn collect_entries(
    value: &Value,
    entries: &mut Vec<PlaylistEntry>,
    continuation: &mut Option<String>,
) {
    match value {
        Value::Object(map) => {
            for (key, child) in map {
                match key.as_str() {
                    "playlistVideoRenderer" => {
                        if let Some(entry) = playlist_video_entry(child) {
                            entries.push(entry);
                        }
                        continue;
                    }
                    "richItemRenderer" => {
                        if let Some(entry) = rich_item_entry(child) {
                            entries.push(entry);
                            continue;
                        }
                    }
                    "lockupViewModel" => {
                        if let Some(entry) = lockup_entry(child) {
                            entries.push(entry);
                            continue;
                        }
                    }
                    "continuationItemRenderer" => {
                        if continuation.is_none() {
                            *continuation = child
                                .pointer("/continuationEndpoint/continuationCommand/token")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        }
                        continue;
                    }
                    // Classic pages (and some continuation responses) put the
                    // token in `continuations[].nextContinuationData` instead
                    // of a `continuationItemRenderer`.
                    "nextContinuationData" | "reloadContinuationData" => {
                        if continuation.is_none() {
                            *continuation = child
                                .get("continuation")
                                .and_then(Value::as_str)
                                .map(str::to_string);
                        }
                        continue;
                    }
                    _ => {}
                }
                collect_entries(child, entries, continuation);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_entries(item, entries, continuation);
            }
        }
        _ => {}
    }
}

fn entry(id: &str, title: Option<String>, duration: Option<f64>) -> PlaylistEntry {
    let title = title
        .map(|title| title.trim().to_string())
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("YouTube video {id}"));
    PlaylistEntry {
        id: id.to_string(),
        title,
        url: format!("https://www.youtube.com/watch?v={id}"),
        duration,
    }
}

fn playlist_video_entry(value: &Value) -> Option<PlaylistEntry> {
    let id = value
        .get("videoId")
        .and_then(Value::as_str)
        .or_else(|| {
            value
                .pointer("/navigationEndpoint/watchEndpoint/videoId")
                .and_then(Value::as_str)
        })
        .filter(|id| looks_like_video_id(id))?;
    let title = value.get("title").and_then(text_value);
    let duration = value
        .get("lengthText")
        .and_then(text_value)
        .and_then(|label| parse_duration_label(&label));
    Some(entry(id, title, duration))
}

fn rich_item_entry(value: &Value) -> Option<PlaylistEntry> {
    let video = value.pointer("/content/videoRenderer")?;
    let id = video
        .get("videoId")
        .and_then(Value::as_str)
        .filter(|id| looks_like_video_id(id))?;
    let title = video.get("title").and_then(text_value);
    let duration = video
        .get("lengthText")
        .and_then(text_value)
        .and_then(|label| parse_duration_label(&label));
    Some(entry(id, title, duration))
}

fn lockup_entry(value: &Value) -> Option<PlaylistEntry> {
    let id = value
        .get("contentId")
        .and_then(Value::as_str)
        .filter(|id| looks_like_video_id(id))?;
    if let Some(kind) = value.get("contentType").and_then(Value::as_str) {
        if kind != "LOCKUP_CONTENT_TYPE_VIDEO" {
            return None;
        }
    }
    let title = value
        .pointer("/metadata/lockupMetadataViewModel/title")
        .and_then(text_value);
    let duration = value.pointer("/metadata").and_then(find_duration_in);
    Some(entry(id, title, duration))
}

/// Pick the first duration-looking text anywhere in a lockup's metadata. The
/// newer layout does not label the duration field.
fn find_duration_in(value: &Value) -> Option<f64> {
    match value {
        Value::String(text) => parse_duration_label(text),
        Value::Array(items) => items.iter().find_map(find_duration_in),
        Value::Object(map) => map.values().find_map(find_duration_in),
        _ => None,
    }
}

/// Unwrap the several shapes a title/text node can take.
fn text_value(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => {
            if let Some(text) = map.get("simpleText").and_then(Value::as_str) {
                return Some(text.to_string());
            }
            if let Some(text) = map.get("content").and_then(Value::as_str) {
                return Some(text.to_string());
            }
            if let Some(runs) = map.get("runs").and_then(Value::as_array) {
                let joined: String = runs
                    .iter()
                    .filter_map(|run| run.get("text").and_then(Value::as_str))
                    .collect();
                if !joined.is_empty() {
                    return Some(joined);
                }
            }
            if let Some(text) = map.get("text").and_then(text_value) {
                return Some(text);
            }
            map.get("dynamicTextViewModel").and_then(text_value)
        }
        _ => None,
    }
}

fn playlist_title(value: &Value) -> Option<String> {
    if let Some(title) = value
        .pointer("/metadata/playlistMetadataRenderer/title")
        .and_then(Value::as_str)
    {
        if !title.trim().is_empty() {
            return Some(title.to_string());
        }
    }
    for pointer in [
        "/header/playlistHeaderRenderer/title",
        "/header/pageHeaderRenderer/pageTitle",
        "/header/pageHeaderRenderer/title",
        "/header/pageHeaderViewModel/title",
    ] {
        if let Some(title) = value.pointer(pointer).and_then(text_value) {
            if !title.trim().is_empty() {
                return Some(title);
            }
        }
    }
    // ANDROID buries the header several wrappers deep; the key is stable even
    // when the path is not.
    find_depth(value, "pageHeaderViewModel")
        .and_then(|header| header.get("title").and_then(text_value))
}

fn find_depth<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    match value {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|child| find_depth(child, key))),
        Value::Array(items) => items.iter().find_map(|child| find_depth(child, key)),
        _ => None,
    }
}

fn parse_duration_label(label: &str) -> Option<f64> {
    let label = label.trim();
    if label.is_empty() {
        return None;
    }
    let parts: Vec<&str> = label.split(':').collect();
    if parts.len() > 3
        || parts
            .iter()
            .any(|part| part.is_empty() || !part.chars().all(|c| c.is_ascii_digit()))
    {
        return None;
    }
    let mut total = 0.0;
    for part in parts {
        total = total * 60.0 + part.parse::<f64>().ok()?;
    }
    Some(total)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PlayerResponse {
    #[serde(default)]
    playability_status: Option<Playability>,
    #[serde(default)]
    video_details: Option<VideoDetails>,
    #[serde(default)]
    streaming_data: Option<StreamingData>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Playability {
    #[serde(default)]
    status: String,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VideoDetails {
    #[serde(default)]
    video_id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    author: String,
    #[serde(default)]
    length_seconds: Option<String>,
    #[serde(default)]
    thumbnail: Option<ThumbnailSet>,
}

#[derive(Debug, Deserialize)]
struct ThumbnailSet {
    #[serde(default)]
    thumbnails: Vec<Thumbnail>,
}

#[derive(Debug, Deserialize)]
struct Thumbnail {
    url: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StreamingData {
    #[serde(default)]
    formats: Vec<RawFormat>,
    #[serde(default)]
    adaptive_formats: Vec<RawFormat>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFormat {
    itag: u32,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    signature_cipher: Option<String>,
    #[serde(default)]
    mime_type: String,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    #[serde(default)]
    fps: Option<f64>,
    #[serde(default)]
    average_bitrate: Option<u64>,
    #[serde(default)]
    bitrate: Option<u64>,
    #[serde(default)]
    content_length: Option<NumStr>,
    #[serde(default)]
    quality_label: Option<String>,
    #[serde(default)]
    audio_sample_rate: Option<NumStr>,
    #[serde(default)]
    audio_quality: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum NumStr {
    Num(u64),
    Str(String),
}

impl NumStr {
    fn parse(&self) -> Option<u64> {
        match self {
            NumStr::Num(value) => Some(*value),
            NumStr::Str(value) => value.trim().parse().ok(),
        }
    }
}

struct Mime {
    ext: &'static str,
    vcodec: String,
    acodec: String,
}

fn parse_mime(mime: &str) -> Mime {
    let (kind, params) = mime.split_once(';').unwrap_or((mime, ""));
    let kind = kind.trim().to_ascii_lowercase();
    let ext = match kind.as_str() {
        "video/webm" => "webm",
        "audio/webm" => "webm",
        "audio/mp4" => "m4a",
        "audio/mpeg" => "mp3",
        "video/3gpp" => "3gp",
        _ => "mp4",
    };

    let codecs = params
        .split_once("codecs=")
        .map(|(_, value)| value.trim().trim_matches('"').to_string())
        .unwrap_or_default();
    let mut parts = codecs.split(',').map(|part| part.trim().to_string());

    if kind.starts_with("audio/") {
        return Mime {
            ext,
            vcodec: "none".into(),
            acodec: parts.next().filter(|c| !c.is_empty()).unwrap_or_default(),
        };
    }

    let vcodec = parts.next().filter(|c| !c.is_empty()).unwrap_or_default();
    let acodec = parts
        .next()
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| "none".into());
    Mime {
        ext,
        vcodec,
        acodec,
    }
}

fn height_from_label(label: &str) -> Option<u32> {
    let digits: String = label.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

fn to_format(raw: &RawFormat) -> Option<Format> {
    // Without nsig deciphering a ciphered URL is unusable; drop it.
    let url = raw.url.clone()?;
    // Manifest formats need variant/segment enumeration, which the downloader
    // does not implement; exposing them would save a playlist as a video.
    if url.contains(".m3u8") || url.contains(".mpd") {
        return None;
    }
    let mime = parse_mime(&raw.mime_type);
    let height = raw
        .height
        .or_else(|| raw.quality_label.as_deref().and_then(height_from_label));
    let tbr = raw
        .average_bitrate
        .or(raw.bitrate)
        .map(|b| b as f64 / 1000.0);
    let is_audio = mime.vcodec == "none";
    let is_video_only = !is_audio && mime.acodec == "none";
    let protocol = if url.contains("m3u8") {
        "m3u8_native"
    } else {
        "https"
    };

    Some(Format {
        format_id: raw.itag.to_string(),
        url,
        ext: mime.ext.to_string(),
        protocol: protocol.to_string(),
        vcodec: Some(mime.vcodec),
        acodec: Some(mime.acodec),
        width: raw.width,
        height,
        fps: raw.fps.map(|f| f as f32),
        tbr,
        abr: if is_audio { tbr } else { None },
        vbr: if is_video_only { tbr } else { None },
        asr: raw
            .audio_sample_rate
            .as_ref()
            .and_then(NumStr::parse)
            .map(|v| v as u32),
        filesize: raw.content_length.as_ref().and_then(NumStr::parse),
        format_note: raw
            .quality_label
            .clone()
            .or_else(|| raw.audio_quality.clone()),
        ..Default::default()
    })
}

impl PlayerResponse {
    fn playable(&self) -> bool {
        self.playability_status
            .as_ref()
            .map(|status| status.status == "OK")
            .unwrap_or(false)
    }
}

/// Parse a `player` response. Split out for fixture tests.
pub fn parse_player(json: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let response: PlayerResponse =
        serde_json::from_str(json).map_err(|e| Error::Extractor(format!("YouTube JSON: {e}")))?;
    parse_response(response, video_id, webpage_url)
}

fn parse_response(
    response: PlayerResponse,
    video_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    if let Some(playability) = &response.playability_status {
        if playability.status != "OK" {
            let reason = playability
                .reason
                .clone()
                .unwrap_or_else(|| "no reason given".into());
            return Err(Error::Extractor(format!(
                "YouTube refused playback ({}): {reason}",
                playability.status
            )));
        }
    }

    let details = response.video_details.unwrap_or(VideoDetails {
        video_id: video_id.to_string(),
        title: "YouTube video".into(),
        author: String::new(),
        length_seconds: None,
        thumbnail: None,
    });

    let streaming = response.streaming_data.unwrap_or_default();
    let raw_formats: Vec<RawFormat> = streaming
        .formats
        .into_iter()
        .chain(streaming.adaptive_formats)
        .collect();
    let ciphered = raw_formats
        .iter()
        .filter(|f| f.url.is_none() && f.signature_cipher.is_some())
        .count();

    let mut seen: HashSet<(u32, String)> = HashSet::new();
    let mut formats: Vec<Format> = Vec::new();
    for raw in &raw_formats {
        if !seen.insert((raw.itag, raw.mime_type.clone())) {
            continue;
        }
        if let Some(format) = to_format(raw) {
            formats.push(format);
        }
    }

    if formats.is_empty() {
        if ciphered > 0 {
            return Err(Error::Extractor(
                "YouTube returned only signatureCipher URLs; nsig deciphering is not implemented"
                    .into(),
            ));
        }
        return Err(Error::Extractor(
            "YouTube returned no streaming formats (live, private, or region-blocked video)".into(),
        ));
    }

    // Video first (ascending height), then audio (ascending bitrate). The
    // selector re-ranks by quality, so this is presentation order only.
    formats.sort_by(|a, b| {
        let key = |format: &Format| {
            (
                if format.has_video() { 0u8 } else { 1u8 },
                format.height.unwrap_or(0),
                (format.tbr.unwrap_or(0.0) * 100.0) as i64,
            )
        };
        key(a).cmp(&key(b))
    });

    let mut info = Info::new("youtube", webpage_url);
    info.id = if details.video_id.is_empty() {
        video_id.to_string()
    } else {
        details.video_id
    };
    info.title = details.title;
    info.uploader = (!details.author.is_empty()).then_some(details.author);
    info.duration = details
        .length_seconds
        .and_then(|value| value.trim().parse::<f64>().ok());
    info.thumbnail = details
        .thumbnail
        .and_then(|set| set.thumbnails.last().map(|thumb| thumb.url.clone()));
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

    #[test]
    fn video_ids_from_url_shapes() {
        for (url, expected) in [
            ("https://www.youtube.com/watch?v=4TqZZrLD6jI", "4TqZZrLD6jI"),
            ("https://youtu.be/4TqZZrLD6jI?t=10", "4TqZZrLD6jI"),
            ("https://www.youtube.com/shorts/4TqZZrLD6jI", "4TqZZrLD6jI"),
            ("https://www.youtube.com/embed/4TqZZrLD6jI", "4TqZZrLD6jI"),
            (
                "https://m.youtube.com/watch?v=4TqZZrLD6jI&feature=x",
                "4TqZZrLD6jI",
            ),
        ] {
            assert_eq!(video_id(url).as_deref(), Some(expected), "{url}");
        }
        for bad in [
            "https://www.youtube.com/",
            "https://www.youtube.com/watch?v=short",
            "https://example.com/watch?v=4TqZZrLD6jI",
            "not a url",
        ] {
            assert!(video_id(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn mime_codecs() {
        let video = parse_mime("video/mp4; codecs=\"avc1.640028\"");
        assert_eq!(video.ext, "mp4");
        assert_eq!(video.vcodec, "avc1.640028");
        assert_eq!(video.acodec, "none");

        let combined = parse_mime("video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"");
        assert_eq!(combined.acodec, "mp4a.40.2");

        let audio = parse_mime("audio/webm; codecs=\"opus\"");
        assert_eq!(audio.ext, "webm");
        assert_eq!(audio.vcodec, "none");
        assert_eq!(audio.acodec, "opus");
    }

    const FIXTURE: &str = r#"{
      "playabilityStatus": {"status": "OK"},
      "videoDetails": {
        "videoId": "4TqZZrLD6jI",
        "title": "Fixture title",
        "author": "Fixture author",
        "lengthSeconds": "10164",
        "thumbnail": {"thumbnails": [{"url": "https://img.test/a.jpg"}, {"url": "https://img.test/b.jpg"}]}
      },
      "streamingData": {
        "formats": [
          {"itag": 18, "url": "https://cdn.test/18", "mimeType": "video/mp4; codecs=\"avc1.42001E, mp4a.40.2\"", "width": 640, "height": 360, "fps": 25, "bitrate": 500000, "contentLength": "1000"}
        ],
        "adaptiveFormats": [
          {"itag": 137, "url": "https://cdn.test/137", "mimeType": "video/mp4; codecs=\"avc1.640028\"", "width": 1920, "height": 1080, "fps": 25, "averageBitrate": 2332000, "contentLength": "2760000000"},
          {"itag": 251, "url": "https://cdn.test/251", "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 143000, "contentLength": "170000000", "audioSampleRate": "48000", "audioQuality": "AUDIO_QUALITY_MEDIUM"},
          {"itag": 140, "signatureCipher": "s=abc&url=https%3A%2F%2Fcdn.test%2F140", "mimeType": "audio/mp4; codecs=\"mp4a.40.2\""},
          {"itag": 251, "url": "https://cdn.test/251", "mimeType": "audio/webm; codecs=\"opus\"", "bitrate": 143000},
          {"itag": 602, "url": "https://cdn.test/index.m3u8", "mimeType": "video/mp4; codecs=\"vp09.00.10.08\""}
        ]
      }
    }"#;

    #[test]
    fn parses_formats_and_skips_cipher() {
        let info = parse_player(
            FIXTURE,
            "4TqZZrLD6jI",
            "https://www.youtube.com/watch?v=4TqZZrLD6jI",
        )
        .expect("fixture should parse");
        assert_eq!(info.title, "Fixture title");
        assert_eq!(info.duration, Some(10164.0));
        assert_eq!(info.thumbnail.as_deref(), Some("https://img.test/b.jpg"));
        // 18 + 137 + 251 (duplicate 251 dropped, ciphered 140 dropped,
        // m3u8 602 dropped because manifests are not downloadable yet)
        assert_eq!(info.formats.len(), 3);
        assert_eq!(info.formats[0].format_id, "18");
        let audio = info.formats.iter().find(|f| f.format_id == "251").unwrap();
        assert!(audio.is_audio_only());
        assert_eq!(audio.asr, Some(48000));
        assert_eq!(audio.filesize, Some(170_000_000));
        assert!(info.formats.iter().all(|f| f.format_id != "140"));
    }

    #[test]
    fn refuses_non_ok_playability() {
        let json = r#"{"playabilityStatus":{"status":"LOGIN_REQUIRED","reason":"Sign in"}}"#;
        let err = parse_player(json, "4TqZZrLD6jI", "https://youtu.be/4TqZZrLD6jI").unwrap_err();
        assert!(err.to_string().contains("LOGIN_REQUIRED"));
    }

    #[test]
    fn ciphered_only_is_an_explicit_error() {
        let json = r#"{
          "playabilityStatus": {"status": "OK"},
          "streamingData": {"adaptiveFormats": [
            {"itag": 137, "signatureCipher": "s=abc&url=https%3A%2F%2Fcdn.test%2F137", "mimeType": "video/mp4; codecs=\"avc1\""}
          ]}
        }"#;
        let err = parse_player(json, "4TqZZrLD6jI", "https://youtu.be/4TqZZrLD6jI").unwrap_err();
        assert!(err.to_string().contains("signatureCipher"));
    }
}
