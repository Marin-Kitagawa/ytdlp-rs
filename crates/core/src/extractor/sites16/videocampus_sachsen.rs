//! ViMP video portals, including Video Campus Sachsen.
//!
//! Ported from `yt_dlp/extractor/videocampus_sachsen.py`
//! (`VideocampusSachsenIE._real_extract`). One extractor serves the long list of
//! ViMP instances in `_INSTANCES`; all of them expose the same URL shapes:
//!
//! - `/m/{tmp_id}` short links, whose media id is embedded in the page,
//! - `/video/{display_id}/{media_id}` and `/category/video/...`,
//! - `/media/embed?key={media_id}`.
//!
//! Media is an HLS manifest plus the `/getMedium/{id}.mp4` mirror. Upstream
//! downloads the manifest and only falls back to the mirror on 404/500; this
//! port probes the manifest once and keeps the mirror unconditionally, so a
//! stale instance still yields a working direct format.
//!
//! The paged album/category/channel/tag playlists are not ported because the
//! model has no playlist entries.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{absolute, path_segments, strip_html};
use crate::extractor::sites16::{
    decode_entities, ext_from_url, get_text, manifest_format, meta_content,
};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

/// Every ViMP instance upstream recognises (host plus optional path prefix).
const INSTANCES: &[&str] = &[
    "bergauf.tv",
    "campus.demo.vimp.com",
    "corporate.demo.vimp.com",
    "dancehalldatabase.com",
    "drehzahl.tv",
    "educhannel.hs-gesundheit.de",
    "emedia.ls.haw-hamburg.de",
    "globale-evolution.net",
    "hohu.tv",
    "htvideos.hightechhigh.org",
    "k210039.vimp.mivitec.net",
    "media.cmslegal.com",
    "media.fh-swf.de",
    "media.hs-furtwangen.de",
    "media.hwr-berlin.de",
    "mediathek.dkfz.de",
    "mediathek.htw-berlin.de",
    "mediathek.polizei-bw.de",
    "medien.hs-merseburg.de",
    "mitmedia.manukau.ac.nz",
    "mportal.europa-uni.de",
    "pacific.demo.vimp.com",
    "slctv.com",
    "streaming.prairiesouth.ca",
    "tube.isbonline.cn",
    "univideo.uni-kassel.de",
    "ursula2.genetics.emory.edu",
    "ursulablicklevideoarchiv.com",
    "v.agrarumweltpaedagogik.at",
    "video.eplay-tv.de",
    "video.fh-dortmund.de",
    "video.hs-nb.de",
    "video.hs-offenburg.de",
    "video.hs-pforzheim.de",
    "video.hspv.nrw.de",
    "video.irtshdf.fr",
    "video.pareygo.de",
    "video.tu-dortmund.de",
    "video.tu-freiberg.de",
    "videocampus.sachsen.de",
    "videoportal.uni-freiburg.de",
    "videoportal.vm.uni-freiburg.de",
    "videos.duoc.cl",
    "videos.uni-paderborn.de",
    "vimp-bemus.udk-berlin.de",
    "vimp.aekwl.de",
    "vimp.hs-mittweida.de",
    "vimp.landesfilmdienste.de",
    "vimp.oth-regensburg.de",
    "vimp.ph-heidelberg.de",
    "vimp.sma-events.com",
    "vimp.weka-fachmedien.de",
    "vimpdesk.com",
    "webtv.univ-montp3.fr",
    "www.b-tu.de/media",
    "www.bergauf.tv",
    "www.bigcitytv.de",
    "www.cad-videos.de",
    "www.drehzahl.tv",
    "www.hohu.tv",
    "www.hsbi.de/medienportal",
    "www.logistic.tv",
    "www.orvovideo.com",
    "www.printtube.co.uk",
    "www.rwe.tv",
    "www.salzi.tv",
    "www.signtube.co.uk",
    "www.twb-power.com",
    "www.wenglor-media.com",
    "www2.univ-sba.dz",
];

static PIWIK_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<video-js[^>]*data-piwik-title="([^"<]+)""#).expect("piwik title regex")
});
static POSTER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""poster"\s*:\s*"((?:[^"\\]|\\.)*)""#).expect("poster regex"));
static MEDIAKEY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"\bdata-mediakey=["']([0-9a-f]{32})["']"#).expect("mediakey regex"));

/// One matched ViMP video URL.
#[derive(Debug, PartialEq)]
pub struct VideoRef {
    /// Host plus path prefix, used to locate the embed key in page markup.
    pub host: String,
    /// Scheme, host and path prefix, used to build media URLs.
    pub base: String,
    pub video_id: Option<String>,
    pub display_id: Option<String>,
    pub tmp_id: Option<String>,
    pub embed_id: Option<String>,
}

pub struct VimpExtractor;

impl Extractor for VimpExtractor {
    fn key(&self) -> &'static str {
        "vimp"
    }

    fn suitable(&self, url: &str) -> bool {
        video_ref(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let reference =
            video_ref(url).ok_or_else(|| Error::NoMedia(format!("not a ViMP video URL: {url}")))?;

        // Upstream fetches the page with `fatal=False`: short links need it for
        // the embed key, while direct links work without it.
        let page_result = get_text(ctx, url, &[], "ViMP page");
        let page_ok = page_result.is_ok();
        let page = parse_page(&page_result.unwrap_or_default(), url);

        let id = reference
            .video_id
            .clone()
            .or_else(|| reference.embed_id.clone())
            .or_else(|| embed_key_of(&page.raw, &reference.host))
            .or_else(|| media_key(&page.raw))
            .ok_or_else(|| Error::NoMedia(format!("ViMP page for {url} has no media id")))?;

        let hls_url = format!(
            "{}/media/hlsMedium/key/{id}/format/auto/ext/mp4/learning/0/path/m3u8",
            reference.base
        );
        let hls_ok = ctx
            .request(&hls_url)
            .get()
            .ok()
            .and_then(|response| response.into_string().ok())
            .map(|body| body.trim_start().starts_with("#EXTM3U"))
            .unwrap_or(false);

        // A host that answered neither the page nor its manifest gives no
        // evidence that the constructed media URL is alive.
        if !page_ok && !hls_ok {
            return Err(Error::NoMedia(format!(
                "ViMP host for {url} answered neither the page nor its HLS manifest"
            )));
        }

        // Short links render a player-only page: the generic site meta tags are
        // not the video's, so the player title wins and no description is
        // available without JavaScript. Embedded pages expose only the player
        // title as well.
        let page = if reference.display_id.is_none() {
            Page {
                title: page.piwik_title.clone().or(page.title),
                description: None,
                thumbnail: if reference.tmp_id.is_some() {
                    page.thumbnail
                } else {
                    None
                },
                piwik_title: page.piwik_title,
                raw: page.raw,
            }
        } else {
            page
        };

        build_info(&page, &reference, &id, url, hls_ok)
    }
}

/// Parse one ViMP video URL into its identifying parts.
pub fn video_ref(input: &str) -> Option<VideoRef> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?.to_ascii_lowercase();

    let mut matched: Option<(&'static str, &'static str)> = None;
    for &instance in INSTANCES {
        let (expected_host, expected_prefix): (&'static str, &'static str) =
            match instance.split_once('/') {
                Some((host, prefix)) => (host, prefix.trim_matches('/')),
                None => (instance, ""),
            };
        if strip_www(&host) == strip_www(expected_host) {
            matched = Some((expected_host, expected_prefix));
            break;
        }
    }
    let (instance_host, prefix) = matched?;

    let prefix_segments: Vec<&str> = if prefix.is_empty() {
        Vec::new()
    } else {
        prefix.split('/').filter(|part| !part.is_empty()).collect()
    };
    let segments = path_segments(&parsed);
    if segments.len() < prefix_segments.len() {
        return None;
    }
    if !prefix_segments
        .iter()
        .zip(&segments)
        .all(|(expected, actual)| expected == actual)
    {
        return None;
    }
    let rest = &segments[prefix_segments.len()..];

    let host_prefix = if prefix.is_empty() {
        instance_host.to_string()
    } else {
        format!("{instance_host}/{prefix}")
    };
    let authority = match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host,
    };
    let base = if prefix.is_empty() {
        format!("https://{authority}")
    } else {
        format!("https://{authority}/{prefix}")
    };

    let mut reference = VideoRef {
        host: host_prefix,
        base,
        video_id: None,
        display_id: None,
        tmp_id: None,
        embed_id: None,
    };

    match rest {
        [short, id, ..] if short == "m" && is_hex(id) => {
            reference.tmp_id = Some(id.clone());
        }
        [folder, video, display, id, ..]
            if folder == "category" && video == "video" && is_hex32(id) =>
        {
            reference.display_id = Some(display.clone());
            reference.video_id = Some(id.clone());
        }
        [video, display, id, ..] if video == "video" && is_hex32(id) => {
            reference.display_id = Some(display.clone());
            reference.video_id = Some(id.clone());
        }
        [media, embed, ..] if media == "media" && embed.starts_with("embed") => {
            if let Some(key) = query_param(&parsed, "key").filter(|key| is_hex32(key)) {
                reference.embed_id = Some(key);
            } else {
                return None;
            }
        }
        _ => return None,
    }

    Some(reference)
}

/// Fields the page exposes.
#[derive(Debug, Default)]
pub struct Page {
    pub title: Option<String>,
    pub description: Option<String>,
    pub thumbnail: Option<String>,
    pub piwik_title: Option<String>,
    /// Kept so the embed-key lookup can run after metadata selection.
    pub raw: String,
}

/// Extract metadata from a ViMP video page.
pub fn parse_page(html: &str, webpage_url: &str) -> Page {
    let title =
        meta_content(html, &["og:title", "twitter:title", "title"]).map(|title| strip_html(&title));
    let description = meta_content(
        html,
        &["og:description", "twitter:description", "description"],
    )
    .map(|text| strip_html(&text))
    .filter(|text| !text.is_empty());
    let thumbnail = poster_url(html)
        .and_then(|poster| absolute(webpage_url, &poster))
        .or_else(|| {
            meta_content(html, &["og:image", "twitter:image"])
                .and_then(|url| absolute(webpage_url, &url))
        });
    let piwik_title = PIWIK_TITLE_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| decode_entities(value.as_str()).trim().to_string())
        .filter(|title| !title.is_empty());

    Page {
        title,
        description,
        thumbnail,
        piwik_title,
        raw: html.to_string(),
    }
}

/// Media key from a page's `media/embed` iframe.
pub fn embed_key_of(html: &str, host: &str) -> Option<String> {
    let pattern = format!(
        r#"src=["']https?://{}/media/embed[^"']*(?:\?|&)key=([0-9a-f]+)"#,
        regex::escape(host)
    );
    let regex = Regex::new(&pattern).ok()?;
    regex
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
}

/// Media key from the page's `data-mediakey` player attribute, which current
/// short-link pages use instead of an embed iframe.
pub fn media_key(html: &str) -> Option<String> {
    MEDIAKEY_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
}

/// Map a parsed page onto `Info`.
pub fn build_info(
    page: &Page,
    reference: &VideoRef,
    id: &str,
    webpage_url: &str,
    hls_ok: bool,
) -> Result<Info, Error> {
    let mut formats = Vec::new();
    if hls_ok {
        formats.push(manifest_format(
            "hls",
            format!(
                "{}/media/hlsMedium/key/{id}/format/auto/ext/mp4/learning/0/path/m3u8",
                reference.base
            ),
            "m3u8_native",
            "mp4",
        ));
    }
    let direct = format!("{}/getMedium/{id}.mp4", reference.base);
    formats.push(Format {
        format_id: "http".into(),
        ext: ext_from_url(&direct, "mp4"),
        url: direct,
        ..Default::default()
    });

    let mut info = Info::new("vimp", webpage_url);
    info.id = id.to_string();
    info.title = page
        .title
        .clone()
        .filter(|title| !title.trim().is_empty())
        .unwrap_or_else(|| id.to_string());
    info.description = page.description.clone();
    info.thumbnail = page.thumbnail.clone();
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

fn poster_url(html: &str) -> Option<String> {
    let raw = POSTER_RE.captures(html)?.get(1)?.as_str();
    serde_json::from_str::<String>(&format!("\"{raw}\""))
        .ok()
        .or_else(|| Some(raw.to_string()))
}

fn strip_www(host: &str) -> &str {
    host.strip_prefix("www.").unwrap_or(host)
}

fn is_hex(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_hex32(value: &str) -> bool {
    value.len() == 32 && is_hex(value)
}

fn query_param(parsed: &url::Url, key: &str) -> Option<String> {
    parsed
        .query_pairs()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.into_owned())
        .filter(|value| !value.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
      <meta name="title" content="Was ist selbstgesteuertes Lernen? - Medien - VCS" />
      <meta name="description" content="&lt;p&gt;Ein Erkl&amp;auml;rvideo zur Definition des selbstgesteuerten Lernens.&lt;/p&gt;" />
      <script>var options = {"language":"de","poster":"\/cache\/6f4a85096ba24cb398e6ce54446b57ae.jpg","sources":[{"src":"https:\/\/videocampus.sachsen.de\/media\/hlsMedium\/key\/fc99c527e4205b121cb7c74433469262\/format\/auto\/ext\/mp4\/learning\/0\/path\/m3u8"}]};</script>
      </head><body>
      <video-js data-piwik-title="Was ist selbstgesteuertes Lernen?" data-mediakey="fc99c527e4205b121cb7c74433469262"></video-js>
      <textarea><iframe src="https://videocampus.sachsen.de/media/embed?key=fc99c527e4205b121cb7c74433469262"></iframe></textarea>
      </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://videocampus.sachsen.de/m/e0d6c8ce6e394c188f1342f1ab7c50ed6fc4490b808699801def5cb2e46d76ca",
            "https://videocampus.sachsen.de/video/Was-ist-selbstgesteuertes-Lernen/fc99c527e4205b121cb7c74433469262",
            "https://videocampus.sachsen.de/category/video/Tutorial-zur-Nutzung-von-Adobe-Connect/09d4ed029002eb1bdda610f1103dd54c/100",
            "https://videocampus.sachsen.de/media/embed?key=fc99c527e4205b121cb7c74433469262",
            "https://vimp.weka-fachmedien.de/video/Preisverleihung-Produkte-des-Jahres-2022/c8816f1cc942c12b6cce57c835cffd7c",
            "https://www2.univ-sba.dz/video/Presentation-de-la-Faculte/0183356e41af7bfb83d7667b20d9b6a3",
            "https://www.hsbi.de/medienportal/video/Beispiel/fc99c527e4205b121cb7c74433469262",
        ] {
            assert!(VimpExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://videocampus.sachsen.de/",
            "https://videocampus.sachsen.de/media/embed?key=short",
            "https://videocampus.sachsen.de/video/Beispiel/nothex",
            "https://example.com/video/Beispiel/fc99c527e4205b121cb7c74433469262",
            "https://www.hsbi.de/album/view/aid/208",
        ] {
            assert!(!VimpExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_meta_poster_and_player_title() {
        let page = parse_page(
            PAGE,
            "https://videocampus.sachsen.de/video/Was-ist-selbstgesteuertes-Lernen/fc99c527e4205b121cb7c74433469262",
        );
        assert_eq!(
            page.title.as_deref(),
            Some("Was ist selbstgesteuertes Lernen? - Medien - VCS")
        );
        assert_eq!(
            page.description.as_deref(),
            Some("Ein Erklärvideo zur Definition des selbstgesteuerten Lernens.")
        );
        assert_eq!(
            page.thumbnail.as_deref(),
            Some("https://videocampus.sachsen.de/cache/6f4a85096ba24cb398e6ce54446b57ae.jpg")
        );
        assert_eq!(
            page.piwik_title.as_deref(),
            Some("Was ist selbstgesteuertes Lernen?")
        );
    }

    #[test]
    fn finds_embed_key_and_builds_formats() {
        let page = parse_page(PAGE, "https://videocampus.sachsen.de/m/abc");
        assert_eq!(
            embed_key_of(&page.raw, "videocampus.sachsen.de").as_deref(),
            Some("fc99c527e4205b121cb7c74433469262")
        );
        assert_eq!(
            media_key(&page.raw).as_deref(),
            Some("fc99c527e4205b121cb7c74433469262")
        );

        let reference = video_ref(
            "https://videocampus.sachsen.de/video/Was-ist-selbstgesteuertes-Lernen/fc99c527e4205b121cb7c74433469262",
        )
        .unwrap();
        let info = build_info(
            &page,
            &reference,
            "fc99c527e4205b121cb7c74433469262",
            "https://videocampus.sachsen.de/video/Was-ist-selbstgesteuertes-Lernen/fc99c527e4205b121cb7c74433469262",
            true,
        )
        .unwrap();
        assert_eq!(info.id, "fc99c527e4205b121cb7c74433469262");
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].format_id, "hls");
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(
            info.formats[1].url,
            "https://videocampus.sachsen.de/getMedium/fc99c527e4205b121cb7c74433469262.mp4"
        );

        let info = build_info(&page, &reference, "id", "https://x.test/", false).unwrap();
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "http");
    }

    #[test]
    fn short_link_needs_page_key() {
        let page = parse_page("<html></html>", "https://videocampus.sachsen.de/m/abc");
        assert!(embed_key_of(&page.raw, "videocampus.sachsen.de").is_none());
    }
}
