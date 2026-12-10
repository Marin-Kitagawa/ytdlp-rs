//! Shared Akamai AMP media-feed parser.
//!
//! Ported from `yt_dlp/extractor/amp.py` (`AMPIE._extract_feed_info`), the base
//! class used by the ABC News and Fox News video extractors. The feed is the
//! MRSS-like JSON document behind `.../video-player/{id}?callback=...` and
//! `abcnews.go.com/video/itemfeed?id=...`:
//!
//! ```text
//! channel.item.guid
//! channel.item["media-group"]["media-content"]  // [{ "@attributes": { url, type } }]
//! ```
//!
//! Media entries are listed as formats: HLS masters become one `m3u8_native`
//! manifest format, DASH masters one `http_dash_segments` format, and
//! progressive `.mp4`/`.m4a` sources plain HTTP formats. Flash `f4m` sources
//! are skipped because the engine cannot download them. Subtitles and the
//! `thumbnails` list have no slot in the single-video [`Info`] model; the first
//! thumbnail is used.

use serde_json::Value;

use crate::extractor::sites::{absolute, parse_duration, text_at};
use crate::model::{Format, Info};
use crate::Error;

use super::{manifest_format, mime_ext, url_ext};

/// Strip a JSONP wrapper (`callback(...)`), leaving the JSON text.
pub fn strip_jsonp(body: &str) -> &str {
    let trimmed = body.trim();
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return trimmed;
    }
    if let (Some(start), Some(end)) = (trimmed.find('('), trimmed.rfind(')')) {
        if start < end {
            return trimmed[start + 1..end].trim();
        }
    }
    trimmed
}

/// One AMP feed reduced to an `Info`.
pub fn feed_info(
    feed: &Value,
    fallback_id: &str,
    webpage_url: &str,
    extractor_key: &str,
) -> Result<Info, Error> {
    let item = feed
        .get("channel")
        .and_then(|channel| channel.get("item"))
        .filter(|item| item.is_object());
    let Some(item) = item else {
        let message = text_at(feed, &["error"])
            .unwrap_or_else(|| "feed has no `channel.item` object".to_string());
        return Err(Error::NoMedia(format!(
            "{extractor_key} feed error: {message}"
        )));
    };

    let id = text_at(item, &["guid"]).unwrap_or_else(|| fallback_id.to_string());
    let title = media_text(item, "title")
        .or_else(|| text_at(item, &["title"]))
        .unwrap_or_else(|| format!("{extractor_key} media {id}"));
    let description = media_text(item, "description")
        .or_else(|| text_at(item, &["description"]))
        .or_else(|| text_at(item, &["dc-description"]))
        .or_else(|| text_at(item, &["itunes-summary"]))
        .filter(|text| !text.is_empty());

    let contents = media_nodes(item, "content");
    let duration = contents
        .first()
        .and_then(|node| node.pointer("/@attributes/duration"))
        .and_then(json_f64)
        .or_else(|| {
            text_at(item, &["itunes-duration"])
                .as_deref()
                .and_then(parse_duration)
        })
        .or_else(|| {
            text_at(item, &["duration"])
                .as_deref()
                .and_then(parse_duration)
        });

    let mut formats: Vec<Format> = Vec::new();
    for node in &contents {
        let attributes = node.get("@attributes").unwrap_or(node);
        let Some(url) = text_at(attributes, &["url"]).filter(|url| !url.is_empty()) else {
            continue;
        };
        if formats.iter().any(|format| format.url == url) {
            continue;
        }
        let declared = text_at(attributes, &["type"]).unwrap_or_default();
        let ext = mime_ext(&declared)
            .map(str::to_string)
            .or_else(|| url_ext(&url));
        let label = node
            .pointer("/media-category/@attributes/label")
            .and_then(Value::as_str)
            .filter(|label| !label.is_empty())
            .map(str::to_string);
        let tbr = attributes.get("bitrate").and_then(json_f64);
        let filesize = attributes.get("fileSize").and_then(|value| {
            value
                .as_u64()
                .or_else(|| value.as_str().and_then(|text| text.trim().parse().ok()))
        });

        let mut format = match ext.as_deref() {
            Some("f4m") => continue,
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
                format_id: label.clone().unwrap_or_else(|| ext.to_string()),
                url,
                ext: ext.to_string(),
                protocol: "https".into(),
                ..Default::default()
            },
            None => continue,
        };
        if format.format_id.is_empty() {
            format.format_id = formats.len().to_string();
        }
        format.tbr = tbr;
        format.filesize = filesize;
        formats.push(format);
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "{extractor_key} feed for {id} exposes no playable media"
        )));
    }

    let thumbnail = media_nodes(item, "thumbnail").into_iter().find_map(|node| {
        node.pointer("/@attributes/url")
            .and_then(Value::as_str)
            .and_then(|url| proto_url(webpage_url, url))
    });

    let mut info = Info::new(extractor_key, webpage_url);
    info.id = id;
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = formats
        .iter()
        .find(|format| format.has_video())
        .map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

/// `item["media-{name}"]`, `item["media-group"]["media-{name}"]`, then
/// `item[name]`, matching `AMPIE.get_media_node`.
fn media_node<'a>(item: &'a Value, name: &str) -> Option<&'a Value> {
    let media_name = format!("media-{name}");
    item.get("media-group")
        .and_then(|group| group.get(&media_name))
        .or_else(|| item.get(&media_name))
        .or_else(|| item.get(name))
}

/// A media node as a list (the feed uses both a single object and an array).
fn media_nodes<'a>(item: &'a Value, name: &str) -> Vec<&'a Value> {
    match media_node(item, name) {
        Some(Value::Array(nodes)) => nodes.iter().collect(),
        Some(node) => vec![node],
        None => Vec::new(),
    }
}

/// Text of a media node that may itself be a string (`media-title`).
fn media_text(item: &Value, name: &str) -> Option<String> {
    match media_node(item, name)? {
        Value::String(text) => (!text.is_empty()).then(|| text.clone()),
        Value::Object(_) => None,
        _ => None,
    }
}

fn json_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        _ => None,
    }
}

/// Resolve a scheme-relative thumbnail URL against the page URL.
fn proto_url(base: &str, url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    if let Some(rest) = url.strip_prefix("//") {
        return Some(format!("https://{rest}"));
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return Some(url.to_string());
    }
    absolute(base, url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn jsonp_wrapper_is_stripped() {
        assert_eq!(strip_jsonp("uid_1({\"a\":1})"), "{\"a\":1}");
        assert_eq!(strip_jsonp("  {\"a\":1}  "), "{\"a\":1}");
        assert_eq!(strip_jsonp("no jsonp"), "no jsonp");
    }
}
