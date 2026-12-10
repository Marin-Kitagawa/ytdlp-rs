//! Wikimedia Commons video files.
//!
//! Ported from `yt_dlp/extractor/wikimedia.py` (`WikimediaIE._real_extract`).
//! The MediaWiki API's `videoinfo` prop returns the original file plus every
//! transcoded derivative and timed-text track. Wikimedia blocks browser-like
//! user agents per its robot policy, so requests carry the same descriptive
//! identifier upstream uses.
//!
//! Subtitles are not part of the media model and are dropped.

use serde_json::Value;

use crate::extractor::sites::{f64_at, path_segments, strip_html, text_at, u32_at, u64_at};
use crate::extractor::sites16::{decode_entities, ext_from_url, get_json, percent_decode};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

const API_URL: &str = "https://commons.wikimedia.org/w/api.php";
const USER_AGENT: &str = "ytdlp-rs/0.2 (https://github.com/yt-dlp/yt-dlp compatible)";

pub struct WikimediaExtractor;

impl Extractor for WikimediaExtractor {
    fn key(&self) -> &'static str {
        "wikimedia"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Wikimedia Commons file URL: {url}")))?;
        let title = format!("File:{}", percent_decode(&display_id));
        let query = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("action", "query")
            .append_pair("format", "json")
            .append_pair("titles", &title)
            .append_pair("prop", "videoinfo")
            .append_pair(
                "viprop",
                "timestamp|user|url|size|derivatives|timedtext|extmetadata",
            )
            .finish();
        let api = get_json(
            ctx,
            &format!("{API_URL}?{query}"),
            &[("User-Agent", USER_AGENT)],
            "Wikimedia Commons videoinfo JSON",
        )?;
        parse_api(&api, &display_id, url)
    }
}

/// Encoded file name after `/wiki/File:`.
pub fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    if host.strip_prefix("www.").unwrap_or(&host) != "commons.wikimedia.org" {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [wiki, title, ..] if wiki == "wiki" => {
            let name = title.strip_prefix("File:")?;
            (!name.is_empty()).then(|| name.to_string())
        }
        _ => None,
    }
}

/// Map one MediaWiki `videoinfo` response onto `Info`.
pub fn parse_api(api: &Value, display_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let pages = api
        .get("query")
        .and_then(|query| query.get("pages"))
        .and_then(Value::as_object)
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Wikimedia API returned no pages for File:{display_id}"
            ))
        })?;
    let page = pages
        .values()
        .next()
        .ok_or_else(|| Error::NoMedia("Wikimedia API returned an empty page map".to_string()))?;
    if page.get("missing").is_some() {
        return Err(Error::NoMedia(format!(
            "Wikimedia Commons file {display_id} does not exist"
        )));
    }
    let video = page
        .get("videoinfo")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Wikimedia Commons file {display_id} has no videoinfo"
            ))
        })?;

    let mut formats = Vec::new();
    if let Some(url) = text_at(video, &["url"]).filter(|url| url.starts_with("http")) {
        formats.push(Format {
            format_id: "source".into(),
            url: url.clone(),
            ext: ext_from_url(&url, "webm"),
            width: u32_at(video, &["width"]),
            height: u32_at(video, &["height"]),
            filesize: u64_at(video, &["size"]),
            ..Default::default()
        });
    }
    if let Some(derivatives) = video.get("derivatives").and_then(Value::as_array) {
        for (index, derivative) in derivatives.iter().enumerate() {
            let Some(url) = text_at(derivative, &["src"]).filter(|url| url.starts_with("http"))
            else {
                continue;
            };
            let mime = text_at(derivative, &["type"]).unwrap_or_default();
            let (mime_ext, vcodec, acodec) = parse_mime(&mime);
            let height = u32_at(derivative, &["height"]).filter(|height| *height > 0);
            formats.push(Format {
                format_id: match height {
                    Some(height) => format!("{height}p"),
                    None => format!("derivative-{index}"),
                },
                ext: mime_ext.unwrap_or_else(|| ext_from_url(&url, "webm")),
                url,
                vcodec,
                acodec,
                width: u32_at(derivative, &["width"]).filter(|width| *width > 0),
                height,
                tbr: derivative
                    .get("bandwidth")
                    .and_then(Value::as_f64)
                    .map(|bandwidth| bandwidth / 1000.0),
                ..Default::default()
            });
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Wikimedia Commons file {display_id} exposes no downloadable format"
        )));
    }

    let metadata = video.get("extmetadata");
    let title = metadata
        .and_then(|value| text_at(value, &["ObjectName", "value"]))
        .map(|title| strip_html(&decode_entities(&title)))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| display_id.to_string());
    let description = metadata
        .and_then(|value| text_at(value, &["ImageDescription", "value"]))
        .map(|text| strip_html(&decode_entities(&text)))
        .filter(|text| !text.is_empty());
    let page_id = text_at(api, &["query", "pageid"])
        .or_else(|| text_at(page, &["pageid"]))
        .unwrap_or_else(|| crate::model::stable_id(webpage_url));

    let mut info = Info::new("wikimedia", webpage_url);
    info.id = page_id;
    info.title = title;
    info.description = description;
    info.uploader = text_at(video, &["user"]).filter(|user| !user.is_empty());
    info.duration = f64_at(video, &["duration"]);
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

/// Split a MIME type such as `video/webm; codecs="vp9, opus"` into extension
/// and codecs.
pub fn parse_mime(raw: &str) -> (Option<String>, Option<String>, Option<String>) {
    if raw.trim().is_empty() {
        return (None, None, None);
    }
    let (mime, parameters) = raw.split_once(';').unwrap_or((raw, ""));
    let mime = mime.trim().to_ascii_lowercase();
    let ext = match mime.as_str() {
        "video/webm" | "audio/webm" => "webm",
        "video/mp4" | "audio/mp4" => "mp4",
        "video/quicktime" => "mov",
        "video/x-matroska" => "mkv",
        "audio/ogg" | "application/ogg" => "ogg",
        "audio/opus" => "opus",
        "audio/mpeg" => "mp3",
        _ => return (None, None, None),
    }
    .to_string();

    let codecs = parameters
        .split_once("codecs=")
        .map(|(_, rest)| rest.trim().trim_matches('"'))
        .filter(|rest| !rest.is_empty());
    let mut vcodec = None;
    let mut acodec = None;
    if let Some(codecs) = codecs {
        let mut parts = codecs
            .split(',')
            .map(str::trim)
            .filter(|part| !part.is_empty());
        if mime.starts_with("audio/") {
            acodec = parts.next().map(str::to_string);
        } else {
            vcodec = parts.next().map(str::to_string);
            acodec = parts.next().map(str::to_string);
        }
    }
    (Some(ext), vcodec, acodec)
}

#[cfg(test)]
mod tests {
    use super::*;

    const API: &str = r#"{
      "query": {
        "pageid": 83227919,
        "pages": {
          "83227919": {
            "pageid": 83227919,
            "title": "File:Die Temperaturkurve der Erde (ZDF, Terra X) 720p HD 50FPS.webm",
            "videoinfo": [{
              "timestamp": "2020-08-19T14:54:06Z",
              "user": "ZDF Terra X Redaktion",
              "size": 48727669,
              "width": 1920,
              "height": 1080,
              "duration": 45.327,
              "url": "https://upload.wikimedia.org/wikipedia/commons/d/d7/Die_Temperaturkurve.webm",
              "extmetadata": {
                "ObjectName": {"value": "Die Temperaturkurve der Erde (ZDF, Terra X) 720p HD 50FPS"},
                "ImageDescription": {"value": "<p>Climate change, Temperature in history of Earth.</p>"}
              },
              "derivatives": [
                {
                  "src": "https://upload.wikimedia.org/wikipedia/commons/transcoded/d/d7/Die_Temperaturkurve.webm.240p.vp9.webm",
                  "type": "video/webm; codecs=\"vp9, opus\"",
                  "width": 426,
                  "height": 240,
                  "bandwidth": 264024
                },
                {
                  "src": "https://upload.wikimedia.org/wikipedia/commons/transcoded/d/d7/Die_Temperaturkurve.webm.360p.mpeg4.mov",
                  "type": "video/quicktime; codecs=\"mp4v\"",
                  "width": 640,
                  "height": 360,
                  "bandwidth": 962680
                }
              ]
            }]
          }
        }
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://commons.wikimedia.org/wiki/File:Die_Temperaturkurve_der_Erde_(ZDF,_Terra_X)_720p_HD_50FPS.webm",
            "https://commons.wikimedia.org/wiki/File:Two-toed_sloth_rail_walking_%E4%BA%8C%E8%B6%BE%E6%A8%B9%E7%8D%BA%E7%88%AC%E8%A1%8C_(HD).webm",
            "https://commons.wikimedia.org/wiki/File:Example.ogv#t=1",
        ] {
            assert!(WikimediaExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://commons.wikimedia.org/wiki/Category:Videos",
            "https://commons.wikimedia.org/wiki/File:",
            "https://upload.wikimedia.org/wikipedia/commons/a/ab/X.webm",
            "https://example.com/wiki/File:X.webm",
        ] {
            assert!(!WikimediaExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_api_and_codecs() {
        let api: Value = serde_json::from_str(API).unwrap();
        let info = parse_api(
            &api,
            "Die_Temperaturkurve_der_Erde_(ZDF,_Terra_X)_720p_HD_50FPS.webm",
            "https://commons.wikimedia.org/wiki/File:Die_Temperaturkurve",
        )
        .unwrap();
        assert_eq!(info.id, "83227919");
        assert_eq!(
            info.title,
            "Die Temperaturkurve der Erde (ZDF, Terra X) 720p HD 50FPS"
        );
        assert_eq!(
            info.description.as_deref(),
            Some("Climate change, Temperature in history of Earth.")
        );
        assert_eq!(info.uploader.as_deref(), Some("ZDF Terra X Redaktion"));
        assert_eq!(info.duration, Some(45.327));
        assert_eq!(info.formats.len(), 3);

        let source = &info.formats[0];
        assert_eq!(source.format_id, "source");
        assert_eq!(source.ext, "webm");
        assert_eq!(source.width, Some(1920));
        assert_eq!(source.filesize, Some(48727669));

        let vp9 = &info.formats[1];
        assert_eq!(vp9.format_id, "240p");
        assert_eq!(vp9.ext, "webm");
        assert_eq!(vp9.vcodec.as_deref(), Some("vp9"));
        assert_eq!(vp9.acodec.as_deref(), Some("opus"));
        assert_eq!(vp9.tbr, Some(264.024));

        let mp4v = &info.formats[2];
        assert_eq!(mp4v.ext, "mov");
        assert_eq!(mp4v.vcodec.as_deref(), Some("mp4v"));
        assert_eq!(mp4v.acodec, None);
    }

    #[test]
    fn missing_file_is_an_error() {
        let api: Value =
            serde_json::from_str(r#"{"query":{"pages":{"-1":{"missing":""}}}}"#).unwrap();
        let err = parse_api(
            &api,
            "Nope.webm",
            "https://commons.wikimedia.org/wiki/File:Nope.webm",
        )
        .unwrap_err();
        assert!(err.to_string().contains("does not exist"));
    }

    #[test]
    fn mime_parsing_edge_cases() {
        assert_eq!(parse_mime("audio/mpeg"), (Some("mp3".into()), None, None));
        assert_eq!(
            parse_mime("audio/ogg; codecs=\"opus\""),
            (Some("ogg".into()), None, Some("opus".into()))
        );
        assert_eq!(parse_mime("image/png"), (None, None, None));
    }
}
