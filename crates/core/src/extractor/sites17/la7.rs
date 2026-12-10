//! LA7 Play (la7play.it).
//!
//! Ported from `yt_dlp/extractor/la7.py` (`LA7IE._real_extract`). The site is a
//! Next.js application backed by a GraphQL gateway whose endpoint ids are
//! hardcoded in the bundle. A request is a compact JSON payload encoded as
//! URL-safe base64 in the last path segment:
//!
//! 1. `cf87a75d078158e9` resolves a page path to an entity type;
//! 2. one entity endpoint (`9e6877beb0b950cb` for clips, `a9448166e3cd0b3d`
//!    for full episodes, `150c651a74b13c6d` for single events) returns the
//!    `uploadVideo` details.
//!
//! The media host builds HLS and DASH manifests from the Cloudflare Stream
//! path; both are emitted as manifest formats. Live-stream entities are DRM
//! protected and reported as unsupported. Older videos also have direct MP4
//! mirrors, but their URLs are only produced from the HLS variant list, which
//! this port does not enumerate.

use serde_json::{json, Value};

use crate::extractor::sites::{f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{base64_url, get_json, manifest_format};

const PAGE: &str = "https://www.la7play.it";
const MEDIA_HOST: &str = "https://awsvodpkg.iltrovatore.it";
const TYPE_ENDPOINT: &str = "cf87a75d078158e9";
const VIDEO_ENDPOINT: &str = "9e6877beb0b950cb";
const REPLICA_ENDPOINT: &str = "a9448166e3cd0b3d";
const EVENT_ENDPOINT: &str = "150c651a74b13c6d";

pub struct La7Extractor;

impl Extractor for La7Extractor {
    fn key(&self) -> &'static str {
        "la7"
    }

    fn suitable(&self, url: &str) -> bool {
        target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (id, path) =
            target(url).ok_or_else(|| Error::NoMedia(format!("not a LA7 Play URL: {url}")))?;

        let route = call_api(
            ctx,
            &id,
            TYPE_ENDPOINT,
            &json!({ "path": path }),
            "LA7 entity type",
        )?;
        let entity = route
            .get("entity")
            .ok_or_else(|| Error::NoMedia(format!("LA7 page {id} has no entity")))?;
        let type_name = text_at(entity, &["__typename"]).unwrap_or_default();
        let endpoint = match type_name.as_str() {
            "NodeVideo" => VIDEO_ENDPOINT,
            "NodeReplica" => REPLICA_ENDPOINT,
            "NodeEventoSingolo" => EVENT_ENDPOINT,
            "NodeLiveStreaming" => {
                return Err(Error::Extractor(format!(
                    "LA7 live stream {id} is DRM protected"
                )))
            }
            other => {
                return Err(Error::Extractor(format!(
                    "LA7 page {id} has unsupported entity type `{other}`"
                )))
            }
        };

        let entity_path = text_at(entity, &["path"]).unwrap_or(path);
        let data = call_api(
            ctx,
            &id,
            endpoint,
            &json!({ "path": entity_path }),
            "LA7 video data",
        )?;
        let entity = data
            .get("entity")
            .ok_or_else(|| Error::NoMedia(format!("LA7 page {id} has no video entity")))?;
        parse_entity(entity, &id, url)
    }
}

/// Page id and path from `la7play.it/{...}/{id}`.
pub fn target(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "la7play.it") {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = segments.last()?.clone();
    let path = parsed.path();
    (path.len() > 1).then(|| (id, path.to_string()))
}

fn call_api(
    ctx: &Ctx,
    video_id: &str,
    endpoint: &str,
    payload: &Value,
    what: &str,
) -> Result<Value, Error> {
    let encoded = base64_url(payload.to_string().as_bytes());
    let body = get_json(
        ctx,
        &format!("{PAGE}/api/gql/{endpoint}/{encoded}"),
        &[("Accept", "application/json")],
        what,
    )?;
    body.get("data")
        .and_then(|data| data.get("route"))
        .cloned()
        .ok_or_else(|| Error::NoMedia(format!("{what}: no `data.route` for LA7 page {video_id}")))
}

/// Map an entity document onto `Info`.
pub fn parse_entity(entity: &Value, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let video_path = text_at(entity, &["uploadVideo", "cf_remote_url"])
        .map(|url| url.replace(".mp4", ""))
        .filter(|url| !url.is_empty())
        .ok_or_else(|| Error::NoMedia(format!("LA7 video {video_id} has no `cf_remote_url`")))?;

    let hls = format!("{MEDIA_HOST}/local/hls/,{video_path},.mp4.urlset/master.m3u8");
    let dash = format!("{MEDIA_HOST}/local/dash/,{video_path},.mp4.urlset/manifest.mpd");

    let mut info = Info::new("la7", webpage_url);
    info.id = video_id.to_string();
    info.title = text_at(entity, &["title"]).unwrap_or_else(|| video_id.to_string());
    info.description = text_at(entity, &["body", "plainValue"]).filter(|text| !text.is_empty());
    info.duration = f64_at(entity, &["uploadVideo", "cf_duration"]);
    info.thumbnail =
        text_at(entity, &["uploadVideo", "cf_thumbnail_url"]).filter(|url| url.starts_with("http"));
    info.ext = Some("mp4".into());
    info.formats = vec![
        manifest_format("hls", hls, "m3u8_native", "mp4"),
        manifest_format("dash", dash, "http_dash_segments", "mp4"),
    ];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ENTITY: &str = r#"{
      "id": "248677",
      "title": "Belli dentro belli fuori - Puntata del  9/3/2024",
      "path": "/bellidentrobellifuori/rivedila7/belli-dentro-belli-fuori-puntata-del-932024-09-03-2024-530432",
      "created": {"timestamp": 1709981573},
      "changed": {"timestamp": 1710144374},
      "body": {"plainValue": "La puntata del 9 marzo."},
      "uploadVideo": {
        "cf_remote_url": "//content/entry/data/0/608/0_wsbps6kq_0_edzqb9id_1.mp4,/content/entry/data/0/608/0_wsbps6kq_0_bvd3ckkf_1.mp4",
        "cf_duration": "1796",
        "stagione": null,
        "episodio": null,
        "cf_thumbnail_url": "https://images.la7play.it/video/111/0_po1fdrop/scena-854x480.webp",
        "cf_old_entry_id": "0_wsbps6kq",
        "subtitles": []
      }
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.la7play.it/bellidentrobellifuori/rivedila7/belli-dentro-belli-fuori-puntata-del-932024-09-03-2024-530432",
            "https://la7play.it/mercanti-dellanima-lai-e-il-nostro-futuro/episodi/st-1-episodio-2-395896",
            "https://www.la7play.it/dream-bike-20-09-2026-393369?x=1",
        ] {
            assert!(La7Extractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.la7play.it/",
            "https://www.la7play.it",
            "https://example.com/in-onda/video/x-1",
        ] {
            assert!(!La7Extractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_entity_and_manifests() {
        let entity: Value = serde_json::from_str(ENTITY).unwrap();
        let info = parse_entity(
            &entity,
            "belli-dentro-belli-fuori-puntata-del-932024-09-03-2024-530432",
            "https://www.la7play.it/bellidentrobellifuori/rivedila7/belli-dentro-belli-fuori-puntata-del-932024-09-03-2024-530432",
        )
        .expect("info");

        assert_eq!(
            info.id,
            "belli-dentro-belli-fuori-puntata-del-932024-09-03-2024-530432"
        );
        assert_eq!(
            info.title,
            "Belli dentro belli fuori - Puntata del  9/3/2024"
        );
        assert_eq!(info.duration, Some(1796.0));
        assert_eq!(info.description.as_deref(), Some("La puntata del 9 marzo."));
        assert_eq!(info.formats.len(), 2);

        let hls = &info.formats[0];
        assert_eq!(hls.format_id, "hls");
        assert_eq!(hls.protocol, "m3u8_native");
        assert_eq!(hls.ext, "mp4");
        assert!(hls
            .url
            .starts_with("https://awsvodpkg.iltrovatore.it/local/hls/,"));
        assert!(hls.url.ends_with(",.mp4.urlset/master.m3u8"));

        let dash = &info.formats[1];
        assert_eq!(dash.protocol, "http_dash_segments");
        assert!(dash.url.ends_with(",.mp4.urlset/manifest.mpd"));
    }

    #[test]
    fn missing_remote_url_is_an_error() {
        let entity: Value = serde_json::from_str(r#"{"title": "x"}"#).unwrap();
        let err = parse_entity(&entity, "x", "https://www.la7play.it/x").unwrap_err();
        assert!(err.to_string().contains("cf_remote_url"));
    }

    #[test]
    fn api_payload_encoding_is_stable() {
        let payload = json!({"path": "/x"});
        assert_eq!(
            base64_url(payload.to_string().as_bytes()),
            "eyJwYXRoIjoiL3gifQ"
        );
    }
}
