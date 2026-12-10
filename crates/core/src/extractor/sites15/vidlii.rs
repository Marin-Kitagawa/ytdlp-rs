//! VidLii.
//!
//! Ported from `yt_dlp/extractor/vidlii.py` (`VidLiiIE._real_extract`). The
//! watch page is plain HTML: `videoInfo` carries one or more progressive `src`
//! paths, and title, description, uploader, thumbnail and duration sit in
//! ordinary markup. Upstream probes each source with a `HEAD` request; the
//! player only publishes real `src` paths, so this port filters the
//! placeholders (`null`, `videoInfo.src`) and lists what remains.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::direct::guess_ext;
use crate::extractor::sites::{host_is, html_unescape, path_segments, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, meta_content};

static SOURCE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?s)src\s*:\s*["']([^"']+)["']"#).expect("VidLii source regex"));
static H1_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<h1>([^<]+)</h1>").expect("VidLii h1 regex"));
static TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)<title>\s*(.*?)\s*(?:-\s*VidLii)?\s*</title>").expect("VidLii title regex")
});
static DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<div[^>]+id=["']des_text["'][^>]*>(.*?)</div>"#)
        .expect("VidLii description regex")
});
static UPLOADER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<div[^>]+class=["'][^"']*wt_person[^>]*>\s*<a[^>]+href=["']/user/[^"']*["'][^>]*>([^<]+)"#)
        .expect("VidLii uploader regex")
});
static IMG_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"(?s)img\s*:\s*["']([^"']+)["']"#).expect("VidLii image regex"));
static HEIGHT_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)(\d+)\.mp4").expect("VidLii height regex"));
static DURATION_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)duration\s*:\s*(\d+)").expect("VidLii duration regex"));

pub struct VidLiiExtractor;

impl Extractor for VidLiiExtractor {
    fn key(&self) -> &'static str {
        "vidlii"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let video_id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a VidLii URL: {url}")))?;
        let watch_url = format!("https://www.vidlii.com/watch?v={video_id}");
        let page = get_text(ctx, &watch_url, &[], "VidLii watch page")?;
        parse_page(&page, &video_id, url)
    }
}

/// 11-character id from `vidlii.com/watch?v=` or `/embed?v=`.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "vidlii.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    let page = segments.first()?;
    if page != "watch" && page != "embed" {
        return None;
    }
    let id = super::query_param(input, "v")?;
    (id.len() == 11
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
    .then_some(id)
}

/// Map a watch page onto `Info`.
pub fn parse_page(html: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let mut formats: Vec<Format> = Vec::new();
    for capture in SOURCE_RE.captures_iter(html) {
        let raw = html_unescape(capture.get(1).unwrap().as_str());
        let raw = raw.trim();
        if raw.is_empty() || raw == "null" || !(raw.starts_with('/') || raw.starts_with("http")) {
            continue;
        }
        let url = if let Some(rest) = raw.strip_prefix("//") {
            format!("https://{rest}")
        } else if raw.starts_with('/') {
            format!("https://www.vidlii.com{raw}")
        } else {
            raw.to_string()
        };
        if formats.iter().any(|format| format.url == url) {
            continue;
        }
        let height = HEIGHT_RE
            .captures(&url)
            .and_then(|captures| captures.get(1))
            .and_then(|value| value.as_str().parse::<u32>().ok())
            .unwrap_or(360);
        formats.push(Format {
            format_id: format!("{height}p"),
            url,
            ext: guess_ext(raw),
            protocol: "https".into(),
            height: Some(height),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "VidLii video {video_id} has no playable source"
        )));
    }

    formats.sort_by_key(|format| std::cmp::Reverse(format.height));
    formats.dedup_by(|a, b| a.format_id == b.format_id);

    let title = H1_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()).trim().to_string())
        .filter(|title| !title.is_empty())
        .or_else(|| {
            TITLE_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|value| strip_html(value.as_str()))
                .filter(|title| !title.is_empty())
        })
        .ok_or_else(|| Error::NoMedia(format!("VidLii page for {video_id} has no title")))?;

    let description = meta_content(html, "description")
        .filter(|text| !text.is_empty())
        .or_else(|| meta_content(html, "twitter:description").filter(|text| !text.is_empty()))
        .or_else(|| {
            DESCRIPTION_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|value| strip_html(value.as_str()))
                .filter(|text| !text.is_empty())
        });

    let thumbnail = meta_content(html, "twitter:image")
        .filter(|url| url.starts_with("http"))
        .or_else(|| {
            IMG_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .map(|value| html_unescape(value.as_str()))
                .filter(|value| value.starts_with('/') || value.starts_with("http"))
                .map(|value| {
                    if value.starts_with('/') {
                        format!("https://www.vidlii.com{value}")
                    } else {
                        value
                    }
                })
        });

    let uploader = UPLOADER_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()).trim().to_string())
        .filter(|name| !name.is_empty());

    let duration = meta_content(html, "video:duration")
        .and_then(|value| value.trim().parse::<f64>().ok())
        .or_else(|| {
            DURATION_RE
                .captures(html)
                .and_then(|captures| captures.get(1))
                .and_then(|value| value.as_str().parse::<f64>().ok())
        });

    let mut info = Info::new("vidlii", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = uploader;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><head>
      <meta property="video:duration" content="212">
      <meta property="twitter:image" content="https://www.vidlii.com/usfi/thmp/tJluaH4BJ3v.jpg" />
      <meta property="datePublished" content="2017-11-07">
      <title>Vidlii is against me - VidLii</title>
    </head><body>
      <div class="w_title"><h1>Vidlii is against me</h1></div>
      <script>
        var viValues = {
        src: "/usfi/v/tJluaH4BJ3v.C635OrYmdoSaispDcEi9q1LXCPpam_rhEZpdXuBI-ANAy_br8915ylU14TPjuI_ifMLHhh4ul2ZOielJ.mp4",
        };
        src: videoInfo.src,
        hdsrc: "null",
      </script>
      <div id="vtbl_desc">
        <div class="wt_des">
          <div class="wt_person"><a href="/user/APPle5auc31995">APPle5auc31995</a></div>
          <div id="des_text">I have HAD it. Vidlii does not like me.</div>
        </div>
      </div>
      <div class="w_views"><strong>722</strong> views</div>
      <span id="cmt_num">18</span>
      <script>rating: 2.18,</script>
    </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.vidlii.com/watch?v=tJluaH4BJ3v",
            "https://vidlii.com/watch?v=zTAtaAgOLKt",
            "https://www.vidlii.com/embed?v=tJluaH4BJ3v&a=0",
        ] {
            assert!(VidLiiExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.vidlii.com/",
            "https://www.vidlii.com/watch?v=short",
            "https://www.vidlii.com/user/APPle5auc31995",
            "https://example.com/watch?v=tJluaH4BJ3v",
        ] {
            assert!(!VidLiiExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_watch_page() {
        let info = parse_page(
            PAGE,
            "tJluaH4BJ3v",
            "https://www.vidlii.com/watch?v=tJluaH4BJ3v",
        )
        .expect("info");
        assert_eq!(info.id, "tJluaH4BJ3v");
        assert_eq!(info.title, "Vidlii is against me");
        assert_eq!(
            info.description.as_deref(),
            Some("I have HAD it. Vidlii does not like me.")
        );
        assert_eq!(info.uploader.as_deref(), Some("APPle5auc31995"));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://www.vidlii.com/usfi/thmp/tJluaH4BJ3v.jpg")
        );
        assert_eq!(info.duration, Some(212.0));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].format_id, "360p");
        assert_eq!(info.formats[0].ext, "mp4");
        assert!(info.formats[0]
            .url
            .starts_with("https://www.vidlii.com/usfi/v/tJluaH4BJ3v."));
    }

    #[test]
    fn source_placeholder_is_ignored() {
        let page = r#"<h1>x</h1><script>src: videoInfo.src, hdsrc: "null"</script>"#;
        let err = parse_page(
            page,
            "tJluaH4BJ3v",
            "https://www.vidlii.com/watch?v=tJluaH4BJ3v",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no playable source"));
    }

    #[test]
    fn title_falls_back_to_the_page_title() {
        let page = r#"<title>Some clip - VidLii</title><script>src: "/usfi/v/x.mp4"</script>"#;
        let info = parse_page(page, "x", "https://www.vidlii.com/watch?v=x").expect("info");
        assert_eq!(info.title, "Some clip");
    }
}
