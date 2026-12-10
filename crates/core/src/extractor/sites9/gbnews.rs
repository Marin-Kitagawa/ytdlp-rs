//! GB News clips, features and live streams.
//!
//! Ported from `yt_dlp/extractor/gbnews.py` (`GBNewsIE._real_extract`):
//! the article embeds a `<div class="simplestream" data-uvid=...
//! data-id=... data-env=... data-key=...>` element. The Simplestream SSMP
//! API resolves the player host, and `{host}/api/{type}/stream/{uvid}` returns
//! the HLS master playlist.
//!
//! Live probes from this network: the SSMP endpoint answers normally, but the
//! article pages return a Varnish 403 (upstream yt-dlp fails here too), so the
//! page-side parse is covered by the fixture below. No JavaScript, login or
//! signing is needed on the extraction path.

use serde_json::Value;

use crate::extractor::sites::{fetch_json, request_text};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{attribute, json_string, meta_content, query, tags};

const SSMP_URL: &str = "https://mm-v2.simplestream.com/ssmp/api.php";

pub struct GbNewsExtractor;

impl Extractor for GbNewsExtractor {
    fn key(&self) -> &'static str {
        "gbnews"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a GB News article URL: {url}")))?;
        let html = request_text(ctx, url, &[], "GB News article page")?;
        let element = video_element(&html).ok_or_else(|| {
            Error::NoMedia(format!(
                "GB News article {display_id} has no Simplestream video element"
            ))
        })?;

        let ssmp_url = format!(
            "{}?{}",
            SSMP_URL,
            query(&[
                ("id", element.data_id.as_deref().unwrap_or("GB003")),
                ("env", element.data_env.as_deref().unwrap_or("production")),
            ])
        );
        let ssmp = fetch_json(ctx, &ssmp_url, "Simplestream SSMP metadata")?;
        let endpoint = parse_endpoint(&ssmp).ok_or_else(|| {
            Error::NoMedia("Simplestream SSMP response has no api_hostname".to_string())
        })?;

        let mut pairs = Vec::new();
        if let Some(key) = element.key.as_deref() {
            pairs.push(("key", key));
        }
        pairs.push(("platform", "safari"));
        let stream_url = format!(
            "{}/api/{}/stream/{}?{}",
            endpoint.trim_end_matches('/'),
            element.video_type,
            element.uvid,
            query(&pairs)
        );
        let stream = fetch_json(ctx, &stream_url, "Simplestream stream metadata")?;
        let stream_url = parse_stream(&stream)?;

        Ok(build_info(&element, &stream_url, &html, url))
    }
}

/// Last path segment of a GB News URL (`gbnews.uk` or `gbnews.com`).
pub fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "gbnews.uk" && host != "gbnews.com" {
        return None;
    }
    parsed
        .path_segments()?
        .rfind(|segment| !segment.is_empty())
        .map(super::percent_decode)
        .filter(|segment| !segment.is_empty())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamElement {
    pub data_id: Option<String>,
    pub data_env: Option<String>,
    pub uvid: String,
    pub key: Option<String>,
    pub video_type: String,
}

/// The last non-sidebar element carrying the `simplestream` class. When a page
/// has both an article VOD and a live widget (GB News does), the VOD wins;
/// upstream's "last element" rule would otherwise pick the live sidebar.
pub fn video_element(html: &str) -> Option<StreamElement> {
    let mut candidates = Vec::new();
    for tag in tags(html) {
        let Some(class) = attribute(tag, "class") else {
            continue;
        };
        if class.split_whitespace().all(|name| name != "simplestream")
            || class.split_whitespace().any(|name| name == "sidebar")
        {
            continue;
        }
        let Some(uvid) = attribute(tag, "data-uvid").filter(|uvid| !uvid.is_empty()) else {
            continue;
        };
        let video_type = attribute(tag, "data-type")
            .filter(|kind| kind != "vod" && !kind.is_empty())
            .unwrap_or_else(|| "show".to_string());
        candidates.push(StreamElement {
            data_id: attribute(tag, "data-id"),
            data_env: attribute(tag, "data-env"),
            uvid,
            key: attribute(tag, "data-key"),
            video_type,
        });
    }
    candidates
        .iter()
        .rev()
        .find(|element| element.video_type != "live")
        .cloned()
        .or_else(|| candidates.pop())
}

pub fn parse_endpoint(data: &Value) -> Option<String> {
    json_string(
        data.get("response")
            .and_then(|value| value.get("api_hostname")),
    )
    .filter(|url| url.starts_with("http"))
}

pub fn parse_stream(data: &Value) -> Result<String, Error> {
    let has_drm = match data.get("drm") {
        None | Some(Value::Null) | Some(Value::Bool(false)) => false,
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Object(map)) => !map.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(_) => true,
    };
    if has_drm {
        return Err(Error::NoMedia(
            "GB News stream is DRM protected".to_string(),
        ));
    }
    json_string(data.get("response").and_then(|value| value.get("stream")))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia("Simplestream stream response has no URL".to_string()))
}

pub fn build_info(
    element: &StreamElement,
    stream_url: &str,
    html: &str,
    webpage_url: &str,
) -> Info {
    let title = meta_content(html, "og:title")
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| format!("GB News {}", element.uvid));
    let mut info = Info::new("gbnews", webpage_url);
    info.id = element.uvid.clone();
    info.title = title;
    info.description = meta_content(html, "og:description").filter(|text| !text.is_empty());
    info.thumbnail = meta_content(html, "og:image");
    info.ext = Some("mp4".into());
    info.formats = vec![Format {
        format_id: "hls".into(),
        url: stream_url.to_string(),
        ext: "mp4".into(),
        protocol: "m3u8_native".into(),
        format_note: Some(element.video_type.clone()),
        ..Default::default()
    }];
    info
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
<meta property="og:title" content="BBC deletes post after backlash">
<meta property="og:description" content="The post was criticised by former employers.">
<meta property="og:image" content="https://www.gbnews.uk/article.jpg">
</head><body>
<div class="video sidebar simplestream" data-uvid="wrong" data-id="GB003" data-env="production" data-type="vod"></div>
<div class="simplestream vod" data-uvid="52264136" data-id="GB003" data-env="production" data-key="abc123" data-type="show"></div>
<div class="simplestream live_player" data-uvid="1069" data-id="GB004" data-env="production" data-key="abc123" data-type="live"></div>
</body></html>"#;

    const SSMP: &str = r#"{"response":{"api_hostname":"https:\/\/v2-streams-elb.simplestreamcdn.com","player_external_id":"GB003"}}"#;

    const STREAM: &str = r#"{"response":{"stream":"https://v2-streams-elb.simplestreamcdn.com/live/GB003/playlist.m3u8?token=x"}}"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://www.gbnews.com/news/bbc-claudine-gay-harvard-university-antisemitism-row",
            "https://gbnews.uk/watchlive",
            "https://www.gbnews.com/royal/prince-harry-in-love-with-kate",
        ] {
            assert!(GbNewsExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.gbnews.com/",
            "https://example.com/news/story",
            "https://gbnews.com",
        ] {
            assert!(!GbNewsExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn picks_the_non_sidebar_element() {
        let element = video_element(PAGE).expect("element");
        assert_eq!(
            element,
            StreamElement {
                data_id: Some("GB003".into()),
                data_env: Some("production".into()),
                uvid: "52264136".into(),
                key: Some("abc123".into()),
                video_type: "show".into(),
            }
        );
    }

    #[test]
    fn live_only_page_uses_the_live_element() {
        let html = r#"<div class="simplestream live_player" data-uvid="1069" data-id="GB004" data-env="production" data-type="live"></div>"#;
        let element = video_element(html).expect("element");
        assert_eq!(element.uvid, "1069");
        assert_eq!(element.video_type, "live");
    }

    #[test]
    fn parses_api_responses() {
        let ssmp: Value = serde_json::from_str(SSMP).unwrap();
        assert_eq!(
            parse_endpoint(&ssmp).as_deref(),
            Some("https://v2-streams-elb.simplestreamcdn.com")
        );
        let stream: Value = serde_json::from_str(STREAM).unwrap();
        assert_eq!(
            parse_stream(&stream).unwrap(),
            "https://v2-streams-elb.simplestreamcdn.com/live/GB003/playlist.m3u8?token=x"
        );
    }

    #[test]
    fn drm_streams_are_rejected() {
        let data: Value = serde_json::from_str(r#"{"drm":{"type":"widevine"}}"#).unwrap();
        assert!(parse_stream(&data).unwrap_err().to_string().contains("DRM"));
        let clear: Value = serde_json::from_str(
            r#"{"drm":null,"response":{"stream":"https://cdn.test/master.m3u8"}}"#,
        )
        .unwrap();
        assert_eq!(
            parse_stream(&clear).unwrap(),
            "https://cdn.test/master.m3u8"
        );
    }

    #[test]
    fn builds_info() {
        let element = video_element(PAGE).unwrap();
        let info = build_info(
            &element,
            "https://cdn.test/master.m3u8",
            PAGE,
            "https://www.gbnews.com/news/story",
        );
        assert_eq!(info.id, "52264136");
        assert_eq!(info.title, "BBC deletes post after backlash");
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://www.gbnews.uk/article.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }
}
