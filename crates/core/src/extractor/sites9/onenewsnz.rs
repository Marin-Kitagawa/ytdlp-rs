//! 1News (TVNZ) article videos.
//!
//! Ported from `yt_dlp/extractor/onenewsnz.py` (`OneNewsNZIE._real_extract`):
//! the article embeds an Arc XP `Fusion.globalContent` JSON object whose
//! `content_elements` list video items. Brightcove items carry the account and
//! video id; YouTube items carry the id (or a URL). Upstream returns a playlist
//! of those entries. The engine's `Info` model is single-video, so this port
//! resolves articles with exactly one video and reports a clear error for
//! multi-video articles.
//!
//! Live probe: the Fusion metadata is present on current 1News pages and the
//! extracted Brightcove id matches upstream.

use serde_json::Value;

use crate::extractor::sites::{json_object_at, request_text};
use crate::extractor::sites2::brightcove::BrightcoveExtractor;
use crate::extractor::youtube::YoutubeExtractor;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::json_string;

const DEFAULT_BRIGHTCOVE_ACCOUNT: &str = "963482464001";

pub struct OneNewsNzExtractor;

impl Extractor for OneNewsNzExtractor {
    fn key(&self) -> &'static str {
        "onenewsnz"
    }

    fn suitable(&self, url: &str) -> bool {
        article_slug(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let slug = article_slug(url)
            .ok_or_else(|| Error::NoMedia(format!("not a 1News article URL: {url}")))?;
        let html = request_text(ctx, url, &[], "1News article page")?;
        let fusion = fusion_content(&html).ok_or_else(|| {
            Error::NoMedia(format!("1News article {slug} has no Fusion global content"))
        })?;
        let entry = select_single(&fusion, &slug)?;
        let mut info = match entry {
            Entry::Brightcove { account, video_id } => {
                BrightcoveExtractor.extract(ctx, &brightcove_url(&account, &video_id))?
            }
            Entry::Youtube { id_or_url } => {
                YoutubeExtractor.extract(ctx, &youtube_url(&id_or_url))?
            }
        };
        info.webpage_url = url.to_string();
        info.extractor_key = "onenewsnz".into();
        info.extractor = "1News (ytdlp-rs)".into();
        Ok(info)
    }
}

/// Slug of `/YYYY/MM/DD/{slug}` article URLs.
pub fn article_slug(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "1news.co.nz" && host != "onenews.co.nz" {
        return None;
    }
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    let [year, month, day, slug, ..] = segments.as_slice() else {
        return None;
    };
    if !year.chars().all(|c| c.is_ascii_digit())
        || !month.chars().all(|c| c.is_ascii_digit())
        || !day.chars().all(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(super::percent_decode(slug))
}

/// The `Fusion.globalContent = {...}` value from the article HTML.
pub fn fusion_content(html: &str) -> Option<Value> {
    let marker = html.find("Fusion.globalContent")?;
    let brace = html[marker..].find('{')? + marker;
    let object = json_object_at(html, brace)?;
    serde_json::from_str(object).ok()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Entry {
    Brightcove { account: String, video_id: String },
    Youtube { id_or_url: String },
}

/// Video entries in document order, skipping non-video content elements.
pub fn entries(fusion: &Value) -> Vec<Entry> {
    let mut entries = Vec::new();
    let Some(items) = fusion.get("content_elements").and_then(Value::as_array) else {
        return entries;
    };
    for item in items {
        match item.get("subtype").and_then(Value::as_str) {
            Some("video") => {
                let config = item.get("embed").and_then(|embed| embed.get("config"));
                let account = config
                    .and_then(|config| json_string(config.get("brightcoveAccount")))
                    .unwrap_or_else(|| DEFAULT_BRIGHTCOVE_ACCOUNT.to_string());
                if let Some(video_id) =
                    config.and_then(|config| json_string(config.get("brightcoveVideoId")))
                {
                    entries.push(Entry::Brightcove { account, video_id });
                }
            }
            Some("youtube") => {
                let id_or_url = item
                    .get("referent")
                    .and_then(|referent| json_string(referent.get("id")))
                    .or_else(|| {
                        item.get("raw_oembed")
                            .and_then(|oembed| json_string(oembed.get("_id")))
                    });
                if let Some(id_or_url) = id_or_url {
                    entries.push(Entry::Youtube { id_or_url });
                }
            }
            _ => {}
        }
    }
    entries
}

/// Upstream requires exactly one playable entry for this single-video port.
pub fn select_single(fusion: &Value, slug: &str) -> Result<Entry, Error> {
    let entries = entries(fusion);
    match entries.len() {
        0 => Err(Error::NoMedia(format!(
            "1News article {slug} does not have a video"
        ))),
        1 => Ok(entries.into_iter().next().expect("one entry")),
        count => Err(Error::NoMedia(format!(
            "1News article {slug} has {count} videos; multi-video playlists are not supported"
        ))),
    }
}

fn brightcove_url(account: &str, video_id: &str) -> String {
    format!(
        "http://players.brightcove.net/{account}/0xpHIR6IB_default/index.html?videoId={video_id}"
    )
}

fn youtube_url(id_or_url: &str) -> String {
    if id_or_url.starts_with("http://") || id_or_url.starts_with("https://") {
        id_or_url.to_string()
    } else {
        format!("https://www.youtube.com/watch?v={id_or_url}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head><title>Article</title></head><body>
<script>window.Fusion = {}; Fusion.globalContent = {
  "headlines": {"basic": "'Cows' painted green on Parliament lawn"},
  "content_elements": [
    {"subtype": "text", "content": "<p>Intro</p>"},
    {"subtype": "video", "embed": {"config": {"brightcoveAccount": "963482464001", "brightcoveVideoId": "6312993358112"}}},
    {"subtype": "youtube", "referent": {"id": "s4wEB9neTfU"}}
  ]
};</script></body></html>"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://www.1news.co.nz/2022/09/29/cows-painted-green-on-parliament-lawn-in-climate-protest/",
            "https://1news.co.nz/2022/09/30/now-is-the-time-to-care-about-womens-rugby/",
            "https://www.onenews.co.nz/2022/09/29/cows-painted-green-on-parliament-lawn-in-climate-protest/",
        ] {
            assert!(OneNewsNzExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.1news.co.nz/",
            "https://www.1news.co.nz/2022/09/29/",
            "https://example.com/2022/09/29/story",
            "https://www.1news.co.nz/news/2022/09/29/story",
        ] {
            assert!(!OneNewsNzExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_fusion_entries() {
        let fusion = fusion_content(PAGE).expect("fusion");
        assert_eq!(
            entries(&fusion),
            vec![
                Entry::Brightcove {
                    account: "963482464001".into(),
                    video_id: "6312993358112".into(),
                },
                Entry::Youtube {
                    id_or_url: "s4wEB9neTfU".into(),
                },
            ]
        );
    }

    #[test]
    fn single_entry_is_selected() {
        let fusion = fusion_content(PAGE).unwrap();
        let single = serde_json::json!({
            "content_elements": [{
                "subtype": "video",
                "embed": {"config": {"brightcoveVideoId": "123"}}
            }]
        });
        assert_eq!(
            select_single(&single, "story").unwrap(),
            Entry::Brightcove {
                account: DEFAULT_BRIGHTCOVE_ACCOUNT.into(),
                video_id: "123".into(),
            }
        );
        let err = select_single(&fusion, "story").unwrap_err();
        assert!(err.to_string().contains("2 videos"));
    }

    #[test]
    fn article_without_video_is_an_error() {
        let fusion = serde_json::json!({"content_elements": [{"subtype": "text"}]});
        let err = select_single(&fusion, "story").unwrap_err();
        assert!(err.to_string().contains("does not have a video"));
    }

    #[test]
    fn url_builders() {
        assert_eq!(
            brightcove_url("963482464001", "6312993358112"),
            "http://players.brightcove.net/963482464001/0xpHIR6IB_default/index.html?videoId=6312993358112"
        );
        assert_eq!(
            youtube_url("s4wEB9neTfU"),
            "https://www.youtube.com/watch?v=s4wEB9neTfU"
        );
        assert_eq!(youtube_url("https://youtu.be/x"), "https://youtu.be/x");
    }
}
