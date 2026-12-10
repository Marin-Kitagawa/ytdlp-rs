//! Mojevideo.sk.
//!
//! Ported from `yt_dlp/extractor/mojevideo.py` (`MojevideoIE._real_extract`).
//! The watch page declares `vId`, `vEx` (expiry) and `vHash` (one signed hash
//! per rendition) in an inline script; each rendition is a progressive MP4 on
//! `cache01.mojevideo.sk` whose query carries the hash and expiry.
//!
//! The signed URLs are tied to the requesting client, so the extractor must
//! read the page and the media from the same host - which it does.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, meta_content, page_title};

static VID_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\bvId\s*=\s*(\d+)").expect("vId regex"));
static VEX_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"\bvEx\s*=\s*["'](\d+)"#).expect("vEx regex"));
static VHASH_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)\bvHash\s*=\s*(\[[^\]]*\])").expect("vHash regex"));
static HASH_ITEM_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"["']([^"']+)["']"#).expect("vHash item regex"));

/// Renditions, in the order `vHash` lists them.
const QUALITIES: [(&str, u32, &str); 5] = [
    ("", 1, "normálna kvalita"),
    ("_lq", 0, "nízka kvalita"),
    ("_hd", 2, "HD-720p"),
    ("_fhd", 3, "FULL HD-1080p"),
    ("_2k", 4, "2K-1440p"),
];

pub struct MojevideoExtractor;

impl Extractor for MojevideoExtractor {
    fn key(&self) -> &'static str {
        "mojevideo"
    }

    fn suitable(&self, url: &str) -> bool {
        ids(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (video_id, display_id) =
            ids(url).ok_or_else(|| Error::NoMedia(format!("not a mojevideo.sk URL: {url}")))?;
        let page = get_text(ctx, url, &[], "mojevideo.sk page")?;
        parse_page(&page, &video_id, &display_id, url)
    }
}

/// `(video id, display id)` from `mojevideo.sk/video/{id}/{display}.html`.
pub fn ids(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "mojevideo.sk") {
        return None;
    }
    let segments = path_segments(&parsed);
    let [section, video_id, file, ..] = segments.as_slice() else {
        return None;
    };
    if section != "video" || video_id.is_empty() {
        return None;
    }
    let display_id = file.strip_suffix(".html")?;
    (!display_id.is_empty()).then(|| (video_id.clone(), display_id.to_string()))
}

/// Map a watch page onto `Info`.
pub fn parse_page(
    html: &str,
    video_id: &str,
    display_id: &str,
    webpage_url: &str,
) -> Result<Info, Error> {
    let expires = VEX_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "mojevideo.sk page {video_id} has no `vEx` expiry value"
            ))
        })?;

    let numeric_id = VID_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().parse::<u64>().ok())
        .or_else(|| u64::from_str_radix(video_id, 16).ok())
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "mojevideo.sk page {video_id} has no `vId` and the id is not hexadecimal"
            ))
        })?;

    let hashes = VHASH_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|array| {
            HASH_ITEM_RE
                .captures_iter(array.as_str())
                .filter_map(|capture| capture.get(1).map(|value| value.as_str().to_string()))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    let mut formats = Vec::new();
    for (hash, (suffix, quality, note)) in hashes.iter().zip(QUALITIES.iter()) {
        formats.push(Format {
            format_id: format!("mp4-{quality}"),
            url: format!(
                "https://cache01.mojevideo.sk/securevideos69/{numeric_id}{suffix}.mp4?md5={hash}&expires={expires}"
            ),
            ext: "mp4".into(),
            protocol: "https".into(),
            format_note: Some(note.to_string()),
            ..Default::default()
        });
    }
    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "mojevideo.sk page {video_id} has no `vHash` renditions"
        )));
    }

    let title = meta_content(html, "og:title")
        .or_else(|| {
            page_title(html).map(|title| {
                title
                    .strip_suffix(" - Mojevideo")
                    .unwrap_or(&title)
                    .to_string()
            })
        })
        .unwrap_or_else(|| display_id.to_string());

    let mut info = Info::new("mojevideo", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = meta_content(html, "og:description").filter(|text| !text.is_empty());
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
      <meta property="og:title" content="Chlapci dobetónovali sme, máme hotovo!"/>
      <meta property="og:description" content="Celodenná práca bola za pár sekúnd fuč. Betón stiekol k susedovi, kam aj zrútil celý plot, ktorý polámal aj tuje...."/>
      <meta property="og:image" content="https://fs5.mojevideo.sk/imgfb/250236.jpg"/>
    </head><body>
      <video playsinline="" autoplay="" src="https://cache01.mojevideo.sk/securevideos69/250236.mp4?md5=zVswa9iCrAXyJ6L0xx31Fg&amp;expires=1796912700"></video>
      <script>var vHash=['zVswa9iCrAXyJ6L0xx31Fg','0cbCKU41eyp7_YgxQ5naoA'],gRoDt=0,vDur=21,vEx='1796912700',vDq=0,vVq=1,vId=250236;</script>
    </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.mojevideo.sk/video/3d17c/chlapci_dobetonovali_sme_mame_hotovo.html",
            "https://mojevideo.sk/video/14677/den_blbec.html",
            "https://www.mojevideo.sk/video/2feb2/band_maid_onset_(instrumental)_live_zepp_tokyo_(full_hd).html",
        ] {
            assert!(MojevideoExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.mojevideo.sk/video/3d17c/",
            "https://www.mojevideo.sk/video/3d17c/x.htm",
            "https://www.mojevideo.sk/",
            "https://example.com/video/3d17c/x.html",
        ] {
            assert!(!MojevideoExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_hashes_into_formats() {
        let info = parse_page(
            PAGE,
            "3d17c",
            "chlapci_dobetonovali_sme_mame_hotovo",
            "https://www.mojevideo.sk/video/3d17c/chlapci_dobetonovali_sme_mame_hotovo.html",
        )
        .expect("info");
        assert_eq!(info.id, "3d17c");
        assert_eq!(
            info.webpage_url,
            "https://www.mojevideo.sk/video/3d17c/chlapci_dobetonovali_sme_mame_hotovo.html"
        );
        assert_eq!(info.title, "Chlapci dobetónovali sme, máme hotovo!");
        assert_eq!(
            info.description.as_deref(),
            Some("Celodenná práca bola za pár sekúnd fuč. Betón stiekol k susedovi, kam aj zrútil celý plot, ktorý polámal aj tuje....")
        );
        assert_eq!(info.formats.len(), 2);

        let normal = &info.formats[0];
        assert_eq!(normal.format_id, "mp4-1");
        assert_eq!(normal.format_note.as_deref(), Some("normálna kvalita"));
        assert_eq!(
            normal.url,
            "https://cache01.mojevideo.sk/securevideos69/250236.mp4?md5=zVswa9iCrAXyJ6L0xx31Fg&expires=1796912700"
        );

        let low = &info.formats[1];
        assert_eq!(low.format_id, "mp4-0");
        assert_eq!(low.format_note.as_deref(), Some("nízka kvalita"));
        assert!(low.url.contains("250236_lq.mp4?md5=0cbCKU41eyp7_YgxQ5naoA"));
    }

    #[test]
    fn missing_expiry_is_an_error() {
        let err = parse_page(
            "<html></html>",
            "3d17c",
            "x",
            "https://www.mojevideo.sk/video/3d17c/x.html",
        )
        .unwrap_err();
        assert!(err.to_string().contains("vEx"));
    }
}
