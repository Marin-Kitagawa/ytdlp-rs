//! MediaWorks NZ VOD assets (vodupload-api.mediaworks.nz).
//!
//! Ported from `yt_dlp/extractor/mediaworksnz.py`
//! (`MediaWorksNZVODIE._real_extract`). The asset endpoint returns a JSON
//! document with a CloudFront HLS `streamingUrl`, an optional audio-only
//! playlist (`palyoutPathAudio` / `playoutpathaudio`), metadata and a DRM flag.
//!
//! Only the asset-endpoint shape is handled; the rova.nz embed discovery is a
//! page-level concern upstream and is not part of this module.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::manifest_format;

pub struct MediaWorksNzExtractor;

impl Extractor for MediaWorksNzExtractor {
    fn key(&self) -> &'static str {
        "mediaworksnz"
    }

    fn suitable(&self, url: &str) -> bool {
        asset_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = asset_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a MediaWorks asset URL: {url}")))?;
        let data = crate::extractor::sites::fetch_json(ctx, url, "MediaWorks asset API")?;
        parse_asset(&data, &id, url)
    }
}

/// `https://vodupload-api.mediaworks.nz/library/asset/published/{id}`.
fn asset_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !crate::extractor::sites::host_is(&parsed, "vodupload-api.mediaworks.nz") {
        return None;
    }
    let segments: Vec<String> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .map(str::to_string)
        .collect();
    let [library, asset, published, id] = segments.as_slice() else {
        return None;
    };
    if library != "library" || asset != "asset" || published != "published" {
        return None;
    }
    if id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-') {
        return None;
    }
    Some(id.clone())
}

/// Map the asset document onto `Info`.
pub fn parse_asset(data: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let asset = at(data, &["asset"])
        .filter(|value| value.is_object())
        .ok_or_else(|| Error::NoMedia(format!("MediaWorks asset {video_id} has no `asset`")))?;

    if let Some(drm) = text_at(asset, &["drm"]) {
        if drm != "NonDRM" {
            return Err(Error::NoMedia(format!(
                "MediaWorks asset {video_id} is DRM protected ({drm})"
            )));
        }
    }

    let streaming_url = text_at(asset, &["streamingUrl"])
        .map(|url| super::normalize_media_url(&url))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!("MediaWorks asset {video_id} has no streaming URL"))
        })?;

    let mut formats = vec![manifest_format(
        "hls",
        &streaming_url,
        "m3u8_native",
        None,
        None,
    )];

    let audio_url = text_at(asset, &["palyoutPathAudio"])
        .or_else(|| text_at(asset, &["playoutpathaudio"]))
        .map(|url| super::normalize_media_url(&url))
        .filter(|url| url.starts_with("http") && *url != streaming_url);
    if let Some(audio_url) = audio_url {
        formats.push(manifest_format(
            "audio",
            &audio_url,
            "m3u8_native",
            Some("none"),
            Some("aac"),
        ));
    }

    let title = text_at(asset, &["title"])
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| video_id.to_string());
    let description = text_at(asset, &["description"]).filter(|text| !text.trim().is_empty());
    let thumbnail = asset
        .get("thumbnails")
        .and_then(Value::as_array)
        .and_then(|thumbnails| thumbnails.iter().find_map(Value::as_str))
        .filter(|url| url.starts_with("http"))
        .map(str::to_string);

    let id = text_at(asset, &["assetid"]).unwrap_or_else(|| video_id.to_string());
    let mut info = Info::new("mediaworksnz", webpage_url);
    info.id = id;
    info.title = title;
    info.description = description;
    info.uploader = text_at(asset, &["brand"]).filter(|brand| !brand.trim().is_empty());
    info.duration = f64_at(asset, &["duration"]);
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ASSET: &str = r#"{"success":true,"asset":{
      "assetid":"VID00359",
      "title":"GRG Jacinda Ardern safe drug testing 1920x1080",
      "type":"video",
      "description":"Kara, Lee and Tammy chime in on Jacinda Ardern wanting safe drug testing at festivals.",
      "duration":142.76,
      "dateadded":"2020-11-01T22:10:08.000Z",
      "brand":"George FM",
      "drm":"NonDRM",
      "georestricted":"NotRestricted",
      "thumbnails":["https://d1kb10e0o3b5x8.cloudfront.net/VID00359.0000000.jpg","https://d1kb10e0o3b5x8.cloudfront.net/VID00359.0000001.jpg"],
      "streamingUrl":"https://d2kt1sldfzidnv.cloudfront.net/playout/VID00359.m3u8",
      "playoutpathaudio":null,
      "palyoutPathAudio":null,
      "layout":"landscape"
    }}"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://vodupload-api.mediaworks.nz/library/asset/published/VID00359",
            "https://vodupload-api.mediaworks.nz/library/asset/published/VID02627?x=1",
        ] {
            assert!(MediaWorksNzExtractor.suitable(url), "{url}");
        }
        assert!(!MediaWorksNzExtractor
            .suitable("https://vodupload-api.mediaworks.nz/library/asset/published/"));
        assert!(!MediaWorksNzExtractor
            .suitable("https://vodupload-api.mediaworks.nz/library/asset/other/VID00359"));
        assert!(
            !MediaWorksNzExtractor.suitable("https://example.com/library/asset/published/VID00359")
        );
    }

    #[test]
    fn parses_asset() {
        let data: Value = serde_json::from_str(ASSET).unwrap();
        let info = parse_asset(
            &data,
            "VID00359",
            "https://vodupload-api.mediaworks.nz/library/asset/published/VID00359",
        )
        .expect("info");
        assert_eq!(info.id, "VID00359");
        assert_eq!(info.title, "GRG Jacinda Ardern safe drug testing 1920x1080");
        assert_eq!(info.uploader.as_deref(), Some("George FM"));
        assert_eq!(info.duration, Some(142.76));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://d1kb10e0o3b5x8.cloudfront.net/VID00359.0000000.jpg")
        );
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
    }

    #[test]
    fn adds_audio_only_manifest() {
        let data: Value = serde_json::from_str(
            r#"{"asset":{"assetid":"V1","title":"T","streamingUrl":"https://cdn.test/v.m3u8","palyoutPathAudio":"https://cdn.test/a.m3u8","drm":"NonDRM"}}"#,
        )
        .unwrap();
        let info = parse_asset(
            &data,
            "V1",
            "https://vodupload-api.mediaworks.nz/library/asset/published/V1",
        )
        .expect("info");
        assert_eq!(info.formats.len(), 2);
        let audio = info
            .formats
            .iter()
            .find(|format| format.format_id == "audio")
            .unwrap();
        assert_eq!(audio.vcodec.as_deref(), Some("none"));
        assert_eq!(audio.acodec.as_deref(), Some("aac"));
    }

    #[test]
    fn drm_is_an_error() {
        let data: Value = serde_json::from_str(
            r#"{"asset":{"assetid":"V1","drm":"Widevine","streamingUrl":"https://cdn.test/v.m3u8"}}"#,
        )
        .unwrap();
        let err = parse_asset(
            &data,
            "V1",
            "https://vodupload-api.mediaworks.nz/library/asset/published/V1",
        )
        .unwrap_err();
        assert!(err.to_string().contains("DRM protected"));
    }
}
