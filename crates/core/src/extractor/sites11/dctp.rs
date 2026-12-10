//! dctp.tv films.
//!
//! Ported from `yt_dlp/extractor/dctp.py` (`DctpTvIE._real_extract`). The site
//! stores its catalogue in a versioned S3 REST API:
//!
//! 1. `version.json` names the current catalogue version;
//! 2. `{version}/restapi/slugs/{slug}.json` maps a page slug to a media id;
//! 3. `{version}/restapi/media/{id}.json` carries the media metadata.
//!
//! Media is served as an HLS playlist plus two progressive `.m4v` mirrors
//! (S3 and the dctp CDN). All three are listed, matching upstream.

use serde_json::Value;

use crate::extractor::sites::{absolute, at, f64_at, host_is, path_segments, text_at, u64_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, manifest_format};

const BASE_URL: &str = "https://dctp-ivms2-restapi.s3.amazonaws.com";

pub struct DctpTvExtractor;

impl Extractor for DctpTvExtractor {
    fn key(&self) -> &'static str {
        "dctp"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a dctp.tv film URL: {url}")))?;

        let version = get_json(
            ctx,
            &format!("{BASE_URL}/version.json"),
            &[],
            "dctp version JSON",
        )?;
        let version_name = text_at(&version, &["version_name"])
            .ok_or_else(|| Error::NoMedia("dctp version JSON has no `version_name`".to_string()))?;
        let restapi = format!("{BASE_URL}/{version_name}/restapi");

        let slug = get_json(
            ctx,
            &format!("{restapi}/slugs/{display_id}.json"),
            &[],
            "dctp slug JSON",
        )?;
        let object_id = u64_at(&slug, &["object_id"])
            .ok_or_else(|| Error::NoMedia(format!("dctp slug {display_id} has no `object_id`")))?;

        let media = get_json(
            ctx,
            &format!("{restapi}/media/{object_id}.json"),
            &[],
            "dctp media JSON",
        )?;
        parse_media(&media, &display_id, url)
    }
}

/// Film slug from the URL shapes upstream accepts:
/// `dctp.tv/filme/{slug}` and the hash route `dctp.tv/#/filme/{slug}`.
pub fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "dctp.tv") {
        return None;
    }
    let segments = path_segments(&parsed);
    let slug = match segments.as_slice() {
        [filme, slug, ..] if filme.as_str() == "filme" => slug.clone(),
        _ => {
            let fragment = parsed.fragment()?;
            let fragment: Vec<&str> = fragment
                .split(['/', '?', '#'])
                .filter(|segment| !segment.is_empty())
                .collect();
            match fragment.as_slice() {
                [filme, slug, ..] if *filme == "filme" => (*slug).to_string(),
                _ => return None,
            }
        }
    };
    (!slug.is_empty()).then_some(slug)
}

/// Map the media JSON onto `Info`.
pub fn parse_media(media: &Value, display_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let uuid = text_at(media, &["uuid"])
        .ok_or_else(|| Error::NoMedia(format!("dctp media for {display_id} has no `uuid`")))?;
    let title = text_at(media, &["title"]).unwrap_or_else(|| display_id.to_string());
    let is_wide = media
        .get("is_wide")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut formats = Vec::new();
    let suffixes: &[&str] = if is_wide {
        &["0500_16x9", "720p"]
    } else {
        &["0500_4x3"]
    };
    for suffix in suffixes {
        let name = format!("{uuid}_dctp_{suffix}.m4v");
        formats.push(manifest_format(
            format!("hls-{suffix}"),
            format!("https://cdn-segments.dctp.tv/{name}/playlist.m3u8"),
            "m3u8_native",
            "mp4",
        ));
        formats.push(Format {
            format_id: format!("s3-{suffix}"),
            url: format!("https://completed-media.s3.amazonaws.com/{name}"),
            ext: "m4v".into(),
            protocol: "https".into(),
            ..Default::default()
        });
        formats.push(Format {
            format_id: format!("http-{suffix}"),
            url: format!("https://cdn-media.dctp.tv/{name}"),
            ext: "m4v".into(),
            protocol: "https".into(),
            ..Default::default()
        });
    }

    let thumbnail = at(media, &["images"])
        .and_then(Value::as_array)
        .and_then(|images| {
            images
                .iter()
                .find_map(|image| text_at(image, &["url"]).filter(|url| url.starts_with("http")))
        });
    let duration = f64_at(media, &["duration_in_ms"]).map(|millis| millis / 1000.0);
    let description = text_at(media, &["description"])
        .filter(|text| !text.is_empty())
        .or_else(|| text_at(media, &["teaser"]).filter(|text| !text.is_empty()));

    let mut info = Info::new("dctp", webpage_url);
    info.id = uuid;
    info.title = title;
    info.description = description;
    info.duration = duration;
    info.thumbnail = thumbnail.and_then(|url| absolute(webpage_url, &url));
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MEDIA: &str = r#"{
      "airdate": "17/08/2022",
      "description": "",
      "duration_in_ms": 71240,
      "id": 10511,
      "images": [
        {"id": 33379, "width": 408, "height": 306, "url": "http://eivms.dctp.tv/wp-content/uploads/2011/04/9_1324_1539605935.jpg"}
      ],
      "is_wide": false,
      "slug": "videoinstallation-fuer-eine-kaufhausfassade",
      "subtitle": "Mit Comics aus der Kriegspropaganda",
      "teaser": "Kurzfilm",
      "title": "Videoinstallation fuer eine Kaufhausfassade",
      "uuid": "95eaa4f33dad413aa17b4ee613cccc6c"
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "http://www.dctp.tv/filme/videoinstallation-fuer-eine-kaufhausfassade/",
            "http://www.dctp.tv/filme/sind-youtuber-die-besseren-lehrer/",
            "https://dctp.tv/#/filme/videoinstallation-fuer-eine-kaufhausfassade",
            "https://dctp.tv/filme/videoinstallation-fuer-eine-kaufhausfassade?x=1",
        ] {
            assert!(DctpTvExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://dctp.tv/",
            "https://dctp.tv/filme/",
            "https://example.com/filme/videoinstallation",
            "https://dctp.tv/#/about",
        ] {
            assert!(!DctpTvExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_media_and_formats() {
        let media: Value = serde_json::from_str(MEDIA).unwrap();
        let info = parse_media(
            &media,
            "videoinstallation-fuer-eine-kaufhausfassade",
            "http://www.dctp.tv/filme/videoinstallation-fuer-eine-kaufhausfassade/",
        )
        .expect("info");
        assert_eq!(info.id, "95eaa4f33dad413aa17b4ee613cccc6c");
        assert_eq!(info.title, "Videoinstallation fuer eine Kaufhausfassade");
        assert_eq!(info.duration, Some(71.24));
        assert_eq!(info.description.as_deref(), Some("Kurzfilm"));
        assert_eq!(info.formats.len(), 3);

        let hls = &info.formats[0];
        assert_eq!(hls.format_id, "hls-0500_4x3");
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        assert_eq!(
            hls.url,
            "https://cdn-segments.dctp.tv/95eaa4f33dad413aa17b4ee613cccc6c_dctp_0500_4x3.m4v/playlist.m3u8"
        );
        assert_eq!(
            info.formats[1].url,
            "https://completed-media.s3.amazonaws.com/95eaa4f33dad413aa17b4ee613cccc6c_dctp_0500_4x3.m4v"
        );
        assert_eq!(info.formats[1].ext, "m4v");
        assert_eq!(info.formats[2].format_id, "http-0500_4x3");
    }

    #[test]
    fn wide_media_adds_720p_mirrors() {
        let mut media: Value = serde_json::from_str(MEDIA).unwrap();
        media["is_wide"] = Value::Bool(true);
        let info = parse_media(&media, "x", "https://dctp.tv/filme/x").expect("info");
        assert_eq!(info.formats.len(), 6);
        assert!(info.formats.iter().any(|f| f.format_id == "hls-720p"));
        assert!(info
            .formats
            .iter()
            .any(|f| f.url.contains("_dctp_0500_16x9.m4v")));
    }

    #[test]
    fn missing_uuid_is_an_error() {
        let media: Value = serde_json::from_str(r#"{"title": "x"}"#).unwrap();
        let err = parse_media(&media, "x", "https://dctp.tv/filme/x").unwrap_err();
        assert!(err.to_string().contains("has no `uuid`"));
    }
}
