//! Saarländischer Rundfunk media library (SR Mediathek).
//!
//! Ported from `yt_dlp/extractor/srmediathek.py` (`SRMediathekIE`) and the
//! shared ARD media-info parser in `yt_dlp/extractor/ard.py`
//! (`ARDMediathekBaseIE._extract_formats`).
//!
//! The article page embeds an ARD player URL in
//! `data-mediacollection-ardplayer`; that endpoint returns the same
//! `_mediaArray` JSON the ARD player consumes, including progressive MP4 files
//! and an HLS master playlist. Titles, description, duration and channel come
//! from the article HTML.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{absolute, fetch_json, host_is, parse_duration, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{html_attr, media_ext, meta_content};

static DIV_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"(?is)<div\b[^>]*>").expect("div tag regex"));
static TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<div[^>]*class\s*=\s*["'][^"']*ardplayer-title[^"']*["'][^>]*>(.*?)</div>"#)
        .expect("ardplayer title regex")
});
static CHANNEL_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?is)class\s*=\s*["'][^"']*teaser__image__caption__text--subheadline[^"']*["'][^>]*>(.*?)</"#,
    )
    .expect("channel regex")
});
static CLOCK_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b\d{2}:\d{2}:\d{2}\b").expect("clock regex"));
static SIZE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)_(\d{2,5})x(\d{2,5})\.mp4$").expect("stream size regex"));
static LEGACY_URLS_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)\bmediaURLs\s*=\s*\[(.*?)\]\s*;").expect("legacy media URLs regex")
});
static LEGACY_TITLES_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)\bmediaTitles\s*=\s*\[(.*?)\]\s*;").expect("legacy media titles regex")
});
static JS_STRING_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?s)['"]([^'"]*)['"]"#).expect("js string regex"));

const UNAVAILABLE: &str = "Der gewünschte Beitrag ist leider nicht mehr vorhanden.";

pub struct SrfMediathekExtractor;

impl Extractor for SrfMediathekExtractor {
    fn key(&self) -> &'static str {
        "sr:mediathek"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an SR Mediathek URL: {url}")))?;
        let webpage = crate::extractor::sites::request_text(
            ctx,
            url,
            &[("Accept", "text/html")],
            "SR Mediathek page",
        )?;

        let description = meta_content(&webpage, "og:description")
            .map(|text| crate::extractor::sites::html_unescape(&text))
            .unwrap_or_default();
        if description.trim() == UNAVAILABLE {
            return Err(Error::NoMedia(format!(
                "SR Mediathek item {id} is no longer available"
            )));
        }

        let player_url = player_url(&webpage, &id, url);
        if let Some(player_url) = player_url {
            let data = fetch_json(ctx, &player_url, "SR Mediathek media collection")?;
            return parse_media_page(&data, &webpage, &id, url);
        }
        // Older podcast entries predate the ARD player and list their media
        // files in a plain `var mediaURLs = [...]` script block.
        parse_legacy_page(&webpage, &id, url)
            .ok_or_else(|| Error::NoMedia(format!("SR Mediathek item {id} has no ARD player URL")))
    }
}

/// `https://[www.]sr-mediathek.de/index.php?...&id=123`.
fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "sr-mediathek.de") || parsed.path() != "/index.php" {
        return None;
    }
    parsed.query_pairs().find_map(|(key, value)| {
        if key == "id" && !value.is_empty() && value.chars().all(|ch| ch.is_ascii_digit()) {
            Some(value.to_string())
        } else {
            None
        }
    })
}

/// Find the `div` whose id is `player{id}` and read its ARD media collection.
pub fn player_url(webpage: &str, id: &str, base_url: &str) -> Option<String> {
    let wanted = format!("player{id}");
    for tag in DIV_RE.find_iter(webpage) {
        let tag = tag.as_str();
        if html_attr(tag, "id").as_deref() != Some(wanted.as_str()) {
            continue;
        }
        let raw = html_attr(tag, "data-mediacollection-ardplayer")?;
        return absolute(base_url, &raw);
    }
    None
}

/// Map the ARD media-collection document plus the article HTML onto `Info`.
pub fn parse_media_page(
    data: &Value,
    webpage: &str,
    video_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let mut formats = Vec::new();
    let type_ = text_at(data, &["_type"]).unwrap_or_default();

    if let Some(media_array) = data.get("_mediaArray").and_then(Value::as_array) {
        for (index, media) in media_array.iter().enumerate() {
            let Some(streams) = media.get("_mediaStreamArray").and_then(Value::as_array) else {
                continue;
            };
            for stream in streams {
                let quality = text_at(stream, &["_quality"]).unwrap_or_default();
                let server = text_at(stream, &["_server"]).unwrap_or_default();
                let Some(stream_value) = stream.get("_stream") else {
                    continue;
                };
                let urls: Vec<String> = match stream_value {
                    Value::String(url) => vec![url.clone()],
                    Value::Array(items) => items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                    _ => Vec::new(),
                };
                for url in urls {
                    if !url.starts_with("http") || server.starts_with("rtmp") {
                        continue;
                    }
                    let ext = media_ext(&url, "mp4");
                    // Upstream skips adaptive formats at a fixed quality; the
                    // `auto` entry is the master playlist.
                    if quality != "auto" && (ext == "f4m" || ext == "m3u8") {
                        continue;
                    }
                    if ext == "f4m" {
                        continue;
                    }
                    if ext == "m3u8" {
                        formats.push(Format {
                            format_id: format!("a{index}-hls-{quality}"),
                            url,
                            ext: "mp4".into(),
                            protocol: "m3u8_native".into(),
                            vcodec: if type_ == "audio" {
                                Some("none".into())
                            } else {
                                None
                            },
                            ..Default::default()
                        });
                        continue;
                    }

                    let path = url.split(['?', '#']).next().unwrap_or(&url);
                    let (width, height) = SIZE_RE
                        .captures(path)
                        .map(|captures| {
                            (
                                captures.get(1).and_then(|m| m.as_str().parse().ok()),
                                captures.get(2).and_then(|m| m.as_str().parse().ok()),
                            )
                        })
                        .unwrap_or((None, None));
                    let audio = type_ == "audio";
                    formats.push(Format {
                        format_id: format!("a{index}-{ext}-{quality}"),
                        url,
                        ext: ext.clone(),
                        protocol: "https".into(),
                        vcodec: if audio { Some("none".into()) } else { None },
                        acodec: if audio { Some(ext) } else { None },
                        width,
                        height,
                        ..Default::default()
                    });
                }
            }
        }
    }

    if formats.is_empty() {
        if data.get("_geoblocked").and_then(Value::as_bool) == Some(true) {
            return Err(Error::NoMedia(
                "SR Mediathek: this item is geoblocked (DE only)".to_string(),
            ));
        }
        return Err(Error::NoMedia(format!(
            "SR Mediathek item {video_id} has no playable stream"
        )));
    }

    let title = TITLE_RE
        .captures(webpage)
        .and_then(|captures| captures.get(1))
        .map(|inner| strip_html(inner.as_str()))
        .filter(|title| !title.is_empty())
        .or_else(|| text_at(data, &["_title"]))
        .unwrap_or_else(|| format!("SR Mediathek {video_id}"));

    let channel = CHANNEL_RE
        .captures(webpage)
        .and_then(|captures| captures.get(1))
        .map(|inner| strip_html(inner.as_str()))
        .and_then(|text| {
            text.split('|')
                .next()
                .map(str::trim)
                .filter(|channel| !channel.is_empty())
                .map(str::to_string)
        });

    let description = meta_content(webpage, "og:description")
        .map(|text| {
            crate::extractor::sites::html_unescape(&text)
                .trim()
                .to_string()
        })
        .filter(|text| !text.is_empty());

    let duration = duration_from_article(webpage)
        .or_else(|| text_at(data, &["_duration"]).and_then(|raw| parse_duration(&raw)));

    let thumbnail = meta_content(webpage, "og:image")
        .or_else(|| text_at(data, &["_previewImage"]))
        .map(|url| {
            let url = super::normalize_media_url(&url);
            absolute(webpage_url, &url).unwrap_or(url)
        });

    let ext = formats.first().map(|format| format.ext.clone());
    let mut info = Info::new("sr:mediathek", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = channel;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = ext;
    info.formats = formats;
    Ok(info)
}

/// Older podcast entries list their media files in a plain script block
/// (`var mediaURLs = ['...']`) instead of the ARD media collection.
pub fn parse_legacy_page(webpage: &str, video_id: &str, webpage_url: &str) -> Option<Info> {
    let block = LEGACY_URLS_RE
        .captures(webpage)
        .and_then(|captures| captures.get(1))
        .map(|mat| mat.as_str())?;
    let urls: Vec<String> = js_strings(block)
        .into_iter()
        .filter(|url| url.starts_with("http"))
        .collect();
    if urls.is_empty() {
        return None;
    }

    let formats: Vec<Format> = urls
        .iter()
        .enumerate()
        .map(|(index, url)| {
            let ext = media_ext(url, "mp3");
            let audio = crate::extractor::direct::is_audio_ext(&ext);
            Format {
                format_id: format!("legacy-{index}"),
                url: url.clone(),
                ext: ext.clone(),
                protocol: "https".into(),
                vcodec: if audio { Some("none".into()) } else { None },
                acodec: if audio { Some(ext) } else { None },
                ..Default::default()
            }
        })
        .collect();

    let title = LEGACY_TITLES_RE
        .captures(webpage)
        .and_then(|captures| captures.get(1))
        .and_then(|mat| js_strings(mat.as_str()).into_iter().next())
        .filter(|title| !title.trim().is_empty())
        .or_else(|| {
            TITLE_RE
                .captures(webpage)
                .and_then(|captures| captures.get(1))
                .map(|inner| strip_html(inner.as_str()))
                .filter(|title| !title.is_empty())
        })
        .or_else(|| meta_content(webpage, "og:title"))
        .unwrap_or_else(|| video_id.to_string());

    let channel = CHANNEL_RE
        .captures(webpage)
        .and_then(|captures| captures.get(1))
        .map(|inner| strip_html(inner.as_str()))
        .and_then(|text| {
            text.split('|')
                .next()
                .map(str::trim)
                .filter(|channel| !channel.is_empty())
                .map(str::to_string)
        });

    let ext = formats.first().map(|format| format.ext.clone());
    let mut info = Info::new("sr:mediathek", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = meta_content(webpage, "og:description")
        .map(|text| {
            crate::extractor::sites::html_unescape(&text)
                .trim()
                .to_string()
        })
        .filter(|text| !text.is_empty());
    info.uploader = channel;
    info.duration = duration_from_article(webpage);
    info.thumbnail = meta_content(webpage, "og:image").and_then(|url| absolute(webpage_url, &url));
    info.ext = ext;
    info.formats = formats;
    Some(info)
}

fn js_strings(block: &str) -> Vec<String> {
    JS_STRING_RE
        .captures_iter(block)
        .filter_map(|captures| captures.get(1).map(|mat| mat.as_str().to_string()))
        .collect()
}

fn duration_from_article(webpage: &str) -> Option<f64> {
    let start = webpage.find("class=\"article__content\"")?;
    let end = (start + 8000).min(webpage.len());
    let article = &webpage[start..end];
    CLOCK_RE
        .find(article)
        .and_then(|clock| parse_duration(clock.as_str()))
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATA: &str = r#"{
      "_title": "Kärnten, da will ich hin!",
      "_type": "video",
      "_isLive": false,
      "_previewImage": "//www.sr-mediathek.de/mediathek-images/thumb512/fixture.jpg",
      "_mediaArray": [{
        "_mediaStreamArray": [
          {"_quality": "auto", "_server": "", "_stream": "https://cdn.test/master.m3u8"},
          {"_quality": 3, "_server": "", "_stream": [
            "https://cdn.test/high.m3u8",
            "https://cdn.test/fixture_1280x720.mp4"
          ]}
        ]
      }]
    }"#;

    const PAGE: &str = r#"<html><head>
      <meta property="og:description" content="Die Berge der Ostalpen - eine Reise." />
      <meta property="og:image" content="http://sr-mediathek.sr-online.de/fixture.jpg" />
      </head><body>
      <div class="col-md-8">
        <div data-config-ardplayer="/sr_player/pc.php?player=5.7.1&id=141317"
             data-mediacollection-ardplayer="/sr_player/mc.php?id=141317&tbl=&pnr=0"
             id="player141317">
          <div class="ardplayer-title">Kärnten, da will ich hin!</div>
        </div>
      </div>
      <div class="teaser__image__caption__text teaser__image__caption__text--subheadline">
        SR Fernsehen | 25.05.
      </div>
      <div class="article__content"><p>Video | 00:29:48 | 25.05.</p></div>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.sr-mediathek.de/index.php?seite=7&id=141317",
            "https://sr-mediathek.de/index.php?seite=7&id=153853&pnr=",
            "http://www.sr-mediathek.de/index.php?id=31406",
        ] {
            assert!(SrfMediathekExtractor.suitable(url), "{url}");
        }
        assert!(!SrfMediathekExtractor.suitable("https://www.sr-mediathek.de/index.php?seite=7"));
        assert!(!SrfMediathekExtractor.suitable("https://www.sr-mediathek.de/index.php?id=abc"));
        assert!(!SrfMediathekExtractor.suitable("https://example.com/index.php?id=1"));
    }

    #[test]
    fn finds_player_div_and_resolves_url() {
        assert_eq!(
            player_url(
                PAGE,
                "141317",
                "https://www.sr-mediathek.de/index.php?seite=7&id=141317"
            )
            .as_deref(),
            Some("https://www.sr-mediathek.de/sr_player/mc.php?id=141317&tbl=&pnr=0")
        );
        assert_eq!(
            player_url(PAGE, "999", "https://www.sr-mediathek.de/"),
            None
        );
    }

    #[test]
    fn parses_media_and_article() {
        let data: Value = serde_json::from_str(DATA).unwrap();
        let info = parse_media_page(
            &data,
            PAGE,
            "141317",
            "https://www.sr-mediathek.de/index.php?seite=7&id=141317",
        )
        .expect("info");

        assert_eq!(info.id, "141317");
        assert_eq!(info.title, "Kärnten, da will ich hin!");
        assert_eq!(info.uploader.as_deref(), Some("SR Fernsehen"));
        assert_eq!(info.duration, Some(1788.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("http://sr-mediathek.sr-online.de/fixture.jpg")
        );
        assert_eq!(info.formats.len(), 2);

        let hls = info
            .formats
            .iter()
            .find(|format| format.protocol == "m3u8_native")
            .unwrap();
        assert_eq!(hls.url, "https://cdn.test/master.m3u8");
        assert_eq!(hls.ext, "mp4");

        let mp4 = info
            .formats
            .iter()
            .find(|format| format.ext == "mp4" && format.protocol == "https")
            .unwrap();
        assert_eq!(mp4.url, "https://cdn.test/fixture_1280x720.mp4");
        assert_eq!(mp4.width, Some(1280));
        assert_eq!(mp4.height, Some(720));
        // The fixed-quality HLS sibling is skipped, matching upstream.
        assert!(!info
            .formats
            .iter()
            .any(|f| f.url == "https://cdn.test/high.m3u8"));
    }

    #[test]
    fn audio_stream_has_no_video() {
        let data: Value = serde_json::from_str(
            r#"{"_type":"audio","_mediaArray":[{"_mediaStreamArray":[
                 {"_quality":0,"_server":"","_stream":"https://cdn.test/a.mp3"}]}]}"#,
        )
        .unwrap();
        let info = parse_media_page(&data, "<html></html>", "1", "https://www.sr-mediathek.de/")
            .expect("info");
        let format = &info.formats[0];
        assert_eq!(format.vcodec.as_deref(), Some("none"));
        assert_eq!(format.acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn legacy_inline_playlist_is_supported() {
        let page = r#"<html><head>
          <meta property="og:title" content="SR Mediathek :: Abendrot" />
          <meta property="og:description" content="Zu Gast im Abendrot-Talk." />
          <meta property="og:image" content="https://sr.test/abendrot.jpg" />
          </head><body>
          <script>
            var mediaURLs = ['https://storage01.sr.de/podcast/SR1_AB_P_31406.mp3'];
            var mediaTitles = ['Das Leben schwer nehmen, ist einfach zu anstrengend'];
            var mediaThumbs = ['https://sr.test/abendrot.jpg'];
            var playerId = 'player31406';
          </script>
          </body></html>"#;
        let info = parse_legacy_page(
            page,
            "31406",
            "https://www.sr-mediathek.de/index.php?seite=7&id=31406",
        )
        .expect("legacy info");
        assert_eq!(
            info.title,
            "Das Leben schwer nehmen, ist einfach zu anstrengend"
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].ext, "mp3");
        assert!(info.formats[0].is_audio_only());
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://sr.test/abendrot.jpg")
        );
    }
}
