//! Star TV (startv.com.tr) episode archive.
//!
//! Ported from `yt_dlp/extractor/startv.py` (`StarTVIE`). The site has since
//! been rewritten on Next.js and no longer embeds `videoUrl`. The player is
//! still the DYG player: it resolves the episode's `referenceId` through
//! `https://dygvideo.dygdigital.com/api/video_info` with the fixed publisher
//! id `1` and the player's public secret, and that response carries
//! `flavors.hls` (plus `flavors.hds`, which the engine cannot download).
//!
//! `referenceId` is read from the React Server Component payload in the page.
//! The API key is a constant in the public player bundle, not a per-request
//! signature.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, path_segments, strip_html, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{manifest_format, media_ext, meta_content};

const PUBLISHER_ID: &str = "1";
const PLAYER_SECRET: &str = "NtvApiSecret2014*";

static REFERENCE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""referenceId"\s*:\s*"(\d+)""#).expect("reference regex"));
static SLUG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""slug"\s*:\s*"([^"]+)""#).expect("slug regex"));

pub struct StarTvExtractor;

impl Extractor for StarTvExtractor {
    fn key(&self) -> &'static str {
        "startv"
    }

    fn suitable(&self, url: &str) -> bool {
        display_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let display_id = display_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Star TV episode URL: {url}")))?;
        let webpage = crate::extractor::sites::request_text(
            ctx,
            url,
            &[("Accept", "text/html")],
            "Star TV page",
        )?;
        let reference = parse_reference(&webpage, &display_id).ok_or_else(|| {
            Error::NoMedia(format!(
                "Star TV page {url} has no DYG reference for `{display_id}`"
            ))
        })?;

        let api_url = format!(
            "https://dygvideo.dygdigital.com/api/video_info?akamai=true&PublisherId={PUBLISHER_ID}&ReferenceId=StarTv_{reference}&SecretKey={PLAYER_SECRET}"
        );
        let data = crate::extractor::sites::fetch_json(ctx, &api_url, "Star TV video info API")?;
        parse_video_info(&data, &webpage, &display_id, url)
    }
}

/// `https://www.startv.com.tr/dizi/{slug}/bolumler/{id}` and the two archive
/// shapes from the upstream `_VALID_URL`.
fn display_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "startv.com.tr") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [kind, _, section, id]
            if (kind == "dizi" || kind == "program")
                && (section == "bolumler" || section == "fragmanlar" || section == "ekstralar") =>
        {
            Some(id.clone())
        }
        [video, archive, kind, _, id]
            if video == "video" && archive == "arsiv" && (kind == "dizi" || kind == "program") =>
        {
            Some(id.clone())
        }
        _ => None,
    }
}

/// Pair the escaped RSC `referenceId` with the object whose `slug` is the
/// requested display id. Falls back to a lone reference on pages that do not
/// repeat the slug.
pub fn parse_reference(webpage: &str, display_id: &str) -> Option<String> {
    let unescaped = webpage.replace("\\\"", "\"");
    let references: Vec<(usize, String)> = REFERENCE_RE
        .captures_iter(&unescaped)
        .filter_map(|captures| {
            let mat = captures.get(1)?;
            Some((mat.start(), mat.as_str().to_string()))
        })
        .collect();
    if references.is_empty() {
        return None;
    }
    let slugs: Vec<(usize, String)> = SLUG_RE
        .captures_iter(&unescaped)
        .filter_map(|captures| {
            let mat = captures.get(1)?;
            Some((mat.start(), mat.as_str().to_string()))
        })
        .collect();

    for (position, reference) in &references {
        if let Some((_, slug)) = slugs.iter().find(|(slug_pos, _)| slug_pos > position) {
            if slug == display_id {
                return Some(reference.clone());
            }
        }
    }
    if slugs.is_empty() && references.len() == 1 {
        return Some(references[0].1.clone());
    }
    None
}

/// Map the DYG `api/video_info` document onto `Info`.
pub fn parse_video_info(
    data: &Value,
    webpage: &str,
    display_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let video = at(data, &["data"])
        .filter(|value| value.is_object())
        .ok_or_else(|| Error::NoMedia("Star TV video info API returned no `data`".to_string()))?;

    let hls = text_at(video, &["flavors", "hls"])
        .or_else(|| text_at(video, &["hls_link"]))
        .map(|url| super::normalize_media_url(&url))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Star TV episode {display_id} exposes no playable HLS stream"
            ))
        })?;

    let format = if hls.contains(".m3u8") {
        manifest_format("hls", &hls, "m3u8_native", None, None)
    } else {
        Format {
            format_id: "http".into(),
            ext: media_ext(&hls, "mp4"),
            url: hls,
            protocol: "https".into(),
            ..Default::default()
        }
    };

    let title = text_at(video, &["title"])
        .filter(|title| !title.trim().is_empty())
        .or_else(|| meta_content(webpage, "og:title"))
        .unwrap_or_else(|| display_id.to_string());
    let description = text_at(video, &["long_description"])
        .filter(|text| !text.trim().is_empty())
        .or_else(|| text_at(video, &["description"]))
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());
    let thumbnail = meta_content(webpage, "og:image")
        .or_else(|| text_at(video, &["image"]))
        .filter(|url| url.starts_with("http"))
        .map(|url| super::normalize_media_url(&url));

    let id = text_at(video, &["id"]).unwrap_or_else(|| display_id.to_string());
    let mut info = Info::new("startv", webpage_url);
    info.id = id;
    info.title = title;
    info.description = description;
    info.uploader = text_at(video, &["channel_name"]).filter(|text| !text.trim().is_empty());
    info.duration = f64_at(video, &["duration"]);
    info.thumbnail = thumbnail;
    info.ext = Some(format.ext.clone());
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RSC: &str = r#"<script>self.__next_f.push([1,"217:{\"referenceId\":\"80422\",\"title\":\"3. B\u00f6l\u00fcm\",\"slug\":\"3-bolum\",\"filename\":\"/Dizi/cocuk/cocuk3_knh.mp4\"}"])</script>"#;
    const PAGE: &str = r#"<html><head>
      <meta property="og:title" content="Çocuk 3. Bölüm | Star TV" />
      <meta property="og:image" content="https://media.startv.com.tr/star-tv/images/3-bolum.jpg" />
      </head><body></body></html>"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://www.startv.com.tr/dizi/cocuk/bolumler/3-bolum",
            "https://www.startv.com.tr/video/arsiv/dizi/avlu/44-bolum",
            "https://www.startv.com.tr/dizi/cocuk/fragmanlar/5-bolum-fragmani",
            "https://www.startv.com.tr/dizi/cocuk/ekstralar/5-bolumun-nefes-kesen-final-sahnesi",
            "https://www.startv.com.tr/program/burcu-ile-haftasonu/bolumler/1-bolum",
            "https://www.startv.com.tr/video/arsiv/program/buyukrisk/buyuk-risk-334-bolum",
        ] {
            assert!(StarTvExtractor.suitable(url), "{url}");
        }
        assert!(!StarTvExtractor.suitable("https://www.startv.com.tr/dizi/cocuk"));
        assert!(!StarTvExtractor.suitable("https://www.startv.com.tr/dizi/cocuk/bolumler"));
        assert!(!StarTvExtractor.suitable("https://example.com/dizi/cocuk/bolumler/3-bolum"));
    }

    #[test]
    fn reads_reference_from_rsc_payload() {
        assert_eq!(parse_reference(RSC, "3-bolum").as_deref(), Some("80422"));
        assert_eq!(parse_reference(RSC, "4-bolum"), None);
        assert_eq!(parse_reference("<html></html>", "3-bolum"), None);
    }

    #[test]
    fn parses_video_info() {
        let data: Value = serde_json::from_str(
            r#"{"data":{
                "id": 904972,
                "title": "3. Bölüm",
                "description": "<p>Asiye yeni bir plan yapıyor.</p>",
                "long_description": null,
                "duration": 7757,
                "channel_name": "Star TV",
                "flavors": {
                    "hls": "https://startv-p2.mncdn.com/delivery/Dizi/cocuk/cocuk3_knh/playlist.m3u8?st=x&e=1",
                    "hds": "https://example.test/x.f4m"
                }
            }}"#,
        )
        .unwrap();
        let info = parse_video_info(
            &data,
            PAGE,
            "3-bolum",
            "https://www.startv.com.tr/dizi/cocuk/bolumler/3-bolum",
        )
        .expect("info");
        assert_eq!(info.id, "904972");
        assert_eq!(info.title, "3. Bölüm");
        assert_eq!(info.duration, Some(7757.0));
        assert_eq!(info.uploader.as_deref(), Some("Star TV"));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://media.startv.com.tr/star-tv/images/3-bolum.jpg")
        );
    }

    #[test]
    fn missing_flavors_is_an_error() {
        let data: Value = serde_json::from_str(r#"{"data":{"id":1,"title":"x"}}"#).unwrap();
        let err = parse_video_info(&data, PAGE, "x", "https://www.startv.com.tr/").unwrap_err();
        assert!(err.to_string().contains("no playable HLS"));
    }
}
