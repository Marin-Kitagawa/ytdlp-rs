//! Expressen and Dagens Industri TV (expressen.se, di.se).
//!
//! Ported from `yt_dlp/extractor/expressen.py` (`ExpressenIE._real_extract`).
//! The article page carries two HTML-escaped JSON attributes:
//! `data-video-tracking-info` (content id, title, duration, publish date) and
//! `data-article-data` (the stream URL and fallback metadata). The stream is
//! normally an HLS playlist.

use serde_json::Value;

use crate::extractor::sites::{host_is, html_unescape, path_segments, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{html_attr, manifest_format, media_ext, meta_content};

pub struct ExpressenExtractor;

impl Extractor for ExpressenExtractor {
    fn key(&self) -> &'static str {
        "expressen"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an Expressen video URL: {url}")))?;
        let webpage = crate::extractor::sites::request_text(
            ctx,
            url,
            &[("Accept", "text/html")],
            "Expressen page",
        )?;
        parse_page(&webpage, &display_id, url)
    }
}

/// Accepts the article, embed and `di.se` shapes from upstream `_VALID_URL`.
fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "expressen.se") && !host_is(&parsed, "di.se") {
        return None;
    }
    let segments = path_segments(&parsed);
    let rest = match segments.as_slice() {
        [first, second, ..] if first == "tvspelare" && second == "video" => &segments[2..],
        [first, second, ..] if first == "videoplayer" && second == "embed" => &segments[2..],
        [first, second, ..] if first == "video-player" && second == "embed" => &segments[2..],
        _ => segments.as_slice(),
    };
    if rest.len() < 2 || (rest[0] != "tv" && rest[0] != "nyheter") {
        return None;
    }
    rest.last().cloned()
}

fn attribute_json(webpage: &str, name: &str) -> Result<Value, Error> {
    let raw = html_attr(webpage, name)
        .ok_or_else(|| Error::NoMedia(format!("Expressen page has no `{name}` attribute")))?;
    serde_json::from_str(&html_unescape(&raw))
        .map_err(|err| Error::NoMedia(format!("Expressen `{name}` is not valid JSON: {err}")))
}

/// Map the two embedded JSON blobs onto `Info`.
pub fn parse_page(webpage: &str, display_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let tracking = attribute_json(webpage, "data-video-tracking-info")?;
    let article = attribute_json(webpage, "data-article-data")?;

    let stream = text_at(&article, &["stream"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia("Expressen article has no stream URL".to_string()))?;

    let format = if stream.contains(".m3u8") || media_ext(&stream, "") == "m3u8" {
        manifest_format("hls", &stream, "m3u8_native", None, None)
    } else {
        Format {
            format_id: "http".into(),
            url: stream.clone(),
            ext: media_ext(&stream, "mp4"),
            protocol: "https".into(),
            ..Default::default()
        }
    };

    let title = text_at(&tracking, &["titleRaw"])
        .filter(|title| !title.trim().is_empty())
        .or_else(|| text_at(&article, &["title"]))
        .or_else(|| meta_content(webpage, "og:title"))
        .unwrap_or_else(|| display_id.to_string());

    let description = text_at(&tracking, &["descriptionRaw"])
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());

    let thumbnail = text_at(&tracking, &["socialMediaImage"])
        .or_else(|| text_at(&article, &["image"]))
        .or_else(|| meta_content(webpage, "og:image"))
        .filter(|url| url.starts_with("http"));

    let duration = crate::extractor::sites::f64_at(&tracking, &["videoTotalSecondsDuration"])
        .or_else(|| crate::extractor::sites::f64_at(&article, &["totalSecondsDuration"]));

    let id = text_at(&tracking, &["contentId"]).unwrap_or_else(|| display_id.to_string());
    let mut info = Info::new("expressen", webpage_url);
    info.id = id;
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some(format.ext.clone());
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
      <meta property="og:title" content="Ledarsnack | Expressen" />
      </head><body>
      <div class="article__video">
        <figure data-article-data="{&quot;linkUrl&quot;:&quot;/tv/ledare/ledarsnack/&quot;,&quot;type&quot;:&quot;webtv-article&quot;,&quot;image&quot;:null,&quot;stream&quot;:&quot;https://cdn.test/live/_definst_/playlist.m3u8&quot;,&quot;title&quot;:&quot;Ledarsnack&quot;,&quot;totalSecondsDuration&quot;:788}"></figure>
        <div data-video-tracking-info="{&quot;domain&quot;:&quot;expressen.se&quot;,&quot;contentId&quot;:&quot;ba90f5a9-78d1-4511-aa02-c177b9c99136&quot;,&quot;videoTotalSecondsDuration&quot;:788,&quot;publishDate&quot;:&quot;2018-05-18T10:25:09.387Z&quot;,&quot;titleRaw&quot;:&quot;Ledarsnack: Om arbetslösheten&quot;,&quot;descriptionRaw&quot;:&quot;Ett samtal om jobb.&quot;,&quot;socialMediaImage&quot;:&quot;https://image.test/ledarsnack.jpg&quot;}"></div>
      </div>
      </body></html>"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://www.expressen.se/tv/ledare/ledarsnack/ledarsnack-om-arbetslosheten-bland-kvinnor-i-speciellt-utsatta-omraden/",
            "https://www.expressen.se/tv/kultur/kulturdebatt-med-expressens-karin-olsson/",
            "https://www.expressen.se/tvspelare/video/tv/ditv/ekonomistudion/experterna-har-ar-fragorna-som-avgor-valet/?embed=true",
            "https://www.expressen.se/videoplayer/embed/tv/ditv/ekonomistudion/experterna-har-ar-fragorna-som-avgor-valet/",
            "https://www.expressen.se/video-player/embed/tv/nyheter/ekero-fodda-olof-gustafsson",
            "https://www.expressen.se/nyheter/efter-egna-telefonbluffen-escobar-stammer-klarna/",
            "https://www.di.se/videoplayer/embed/tv/ditv/borsmorgon/implantica-rusar-70/",
        ] {
            assert!(ExpressenExtractor.suitable(url), "{url}");
        }
        assert!(!ExpressenExtractor.suitable("https://www.expressen.se/tv/"));
        assert!(!ExpressenExtractor.suitable("https://www.expressen.se/nyheter/"));
        assert!(!ExpressenExtractor.suitable("https://example.com/tv/a/b"));
    }

    #[test]
    fn parses_embedded_json() {
        let info = parse_page(
            PAGE,
            "ledarsnack-om-arbetslosheten",
            "https://www.expressen.se/tv/ledare/ledarsnack/ledarsnack-om-arbetslosheten/",
        )
        .expect("info");
        assert_eq!(info.id, "ba90f5a9-78d1-4511-aa02-c177b9c99136");
        assert_eq!(info.title, "Ledarsnack: Om arbetslösheten");
        assert_eq!(info.description.as_deref(), Some("Ett samtal om jobb."));
        assert_eq!(info.duration, Some(788.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://image.test/ledarsnack.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn missing_attributes_are_errors() {
        let err = parse_page("<html></html>", "x", "https://www.expressen.se/tv/a/x/").unwrap_err();
        assert!(err.to_string().contains("data-video-tracking-info"));
    }
}
