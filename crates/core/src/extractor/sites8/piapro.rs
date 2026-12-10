//! piapro.jp audio content.
//!
//! Ported from `yt_dlp/extractor/piapro.py` (`PiaproIE._real_extract`). The
//! page is plain server-rendered HTML; the audio URL is the first `"url"` in
//! the embedded player JSON and the category check rejects non-audio posts.
//!
//! The upload timestamp, view count and tag list have no home in the local
//! `Info` model (it has no timestamp/counts), so they are not mapped.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, parse_duration, path_segments, strip_html};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{meta_image, parse_size, request_text};

static CATEGORY_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"categoryId=(\d+)").expect("piapro category regex"));

static TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<h1[^>]*class="[^"]*contents_title[^"]*"[^>]*>(.*?)</h1>"#)
        .expect("piapro title regex")
});

static DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<div[^>]*class="[^"]*contents_description[^"]*"[^>]*>(.*?)</div>"#)
        .expect("piapro description regex")
});

static CREATOR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<div[^>]*class="[^"]*contents_creator"[^>]*>(.*?)</div>"#)
        .expect("piapro creator regex")
});

static CREATOR_NAME_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)class="[^"]*contents_creator_txt[^"]*"[^>]*>(.*?)</p>"#)
        .expect("piapro creator name regex")
});

static DURATION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)長さ[：:]\s*([0-9\s,:/]+)\s*</p>").expect("piapro duration regex")
});

static SIZE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)サイズ[：:]\s*([0-9.,]+\s*[KMGT]?B)").expect("piapro size regex")
});

static AUDIO_URL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#""url"\s*:\s*"([^"]+)""#).expect("piapro audio url regex"));

/// Categories that upstream treats as audio content.
const AUDIO_CATEGORIES: [&str; 7] = ["1", "2", "21", "22", "23", "24", "25"];

pub struct PiaproExtractor;

impl Extractor for PiaproExtractor {
    fn key(&self) -> &'static str {
        "piapro"
    }

    fn suitable(&self, url: &str) -> bool {
        content_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id =
            content_id(url).ok_or_else(|| Error::NoMedia(format!("not a piapro URL: {url}")))?;
        let page = request_text(ctx, url, "piapro page")?;
        parse_page(&page, &id, url)
    }
}

/// `piapro.jp/t/{id}` and `piapro.jp/content/{id}`.
pub fn content_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "piapro.jp") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 2 {
        return None;
    }
    let kind = segments[0].as_str();
    if kind != "t" && kind != "content" {
        return None;
    }
    let id = &segments[1];
    (!id.is_empty()
        && id
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '_'))
    .then_some(id.clone())
}

/// Map one content page onto `Info`.
pub fn parse_page(page: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let category = CATEGORY_RE
        .captures(page)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
        .ok_or_else(|| Error::NoMedia(format!("piapro {id}: no categoryId on the page")))?;
    if !AUDIO_CATEGORIES.contains(&category.as_str()) {
        return Err(Error::NoMedia(format!(
            "piapro {id}: category {category} is not audio"
        )));
    }

    let title = TITLE_RE
        .captures(page)
        .and_then(|captures| captures.get(1))
        .map(|value| strip_html(value.as_str()))
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| id.to_string());

    let description = DESCRIPTION_RE
        .captures(page)
        .and_then(|captures| captures.get(1))
        .map(|value| strip_html(value.as_str()))
        .filter(|text| !text.is_empty());

    let creator = CREATOR_RE.captures(page);
    let uploader = creator
        .as_ref()
        .and_then(|captures| CREATOR_NAME_RE.captures(captures.get(1)?.as_str()))
        .and_then(|captures| captures.get(1))
        .map(|value| strip_html(value.as_str()))
        .filter(|text| !text.is_empty());

    let duration = DURATION_RE
        .captures(page)
        .and_then(|captures| captures.get(1))
        .and_then(|value| parse_duration(value.as_str()));

    let filesize_approx = SIZE_RE
        .captures(page)
        .and_then(|captures| captures.get(1))
        .and_then(|value| parse_size(value.as_str()));

    let audio_url = AUDIO_URL_RE
        .captures(page)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str().to_string())
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("piapro {id}: no audio URL on the page")))?;

    let mut info = Info::new("piapro", webpage_url);
    info.id = id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = uploader;
    info.duration = duration;
    info.thumbnail = meta_image(page);
    info.ext = Some("mp3".into());
    info.formats = vec![Format {
        format_id: "mp3".into(),
        url: audio_url,
        ext: "mp3".into(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some("mp3".into()),
        filesize_approx,
        ..Default::default()
    }];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r##"<!doctype html><html><head>
<meta name="twitter:image" content="https://cdn.piapro.jp/thumb_i/pi/pizmoc6g8tegs3mf_20091003201029_0250_0250.jpg">
</head><body>
<h1 class="contents_title">裏表ラバーズ</h1>
<div class="contents_creator">
<a href="/wowaka">
<p class="contents_creator_userimg userimg"><img src="//cdn.piapro.jp/icon_u/472/242472.jpg" alt="wowaka"></p>
<p class="contents_creator_txt">wowaka</p>
</a>
</div>
<div class="contents_description">
<p><a href="/jump/?url=http%3A%2F%2Fwww.nicovideo.jp%2Fwatch%2Fsm8082467" target="_blank">http://www.nicovideo.jp/watch/sm8082467</a></p>
</div>
<div class="contents_info">
<p class="contents_info_item">閲覧数:167,102</p>
<p class="contents_info_item">投稿日:2009/09/01 06:11:15</p>
<p class="contents_info_item">長さ:03:09</p>
<p class="contents_info_item">サイズ:5.8MB</p>
<p class="contents_info_item">カテゴリ:<a href="/music/?categoryId=23">音楽/歌もの</a></p>
</div>
<script>var player = {"url": "https://cdn.piapro.jp/mp3_a/dw/dwdg8p4rcwn11lvm_20090901061115_audition.mp3"};</script>
</body></html>"##;

    #[test]
    fn url_matrix() {
        assert!(PiaproExtractor.suitable("https://piapro.jp/t/NXYR"));
        assert!(PiaproExtractor.suitable("https://piapro.jp/content/hcw0z3a169wtemz6"));
        assert!(PiaproExtractor.suitable("https://piapro.jp/t/-SO-"));
        assert!(!PiaproExtractor.suitable("https://piapro.jp/t/"));
        assert!(!PiaproExtractor.suitable("https://piapro.jp/my_page/"));
        assert!(!PiaproExtractor.suitable("https://example.com/t/NXYR"));
    }

    #[test]
    fn parses_audio_page() {
        let info = parse_page(PAGE, "NXYR", "https://piapro.jp/t/NXYR").unwrap();
        assert_eq!(info.id, "NXYR");
        assert_eq!(info.title, "裏表ラバーズ");
        assert_eq!(info.uploader.as_deref(), Some("wowaka"));
        assert_eq!(
            info.description.as_deref(),
            Some("http://www.nicovideo.jp/watch/sm8082467")
        );
        assert_eq!(info.duration, Some(189.0));
        assert_eq!(info.formats.len(), 1);
        assert_eq!(info.formats[0].ext, "mp3");
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
        assert_eq!(info.formats[0].filesize_approx, Some(6_081_741));
        assert!(info
            .thumbnail
            .as_deref()
            .unwrap()
            .starts_with("https://cdn.piapro.jp/"));
    }

    #[test]
    fn rejects_non_audio_categories() {
        let page = PAGE.replace("categoryId=23", "categoryId=5");
        let err = parse_page(&page, "NXYR", "https://piapro.jp/t/NXYR").unwrap_err();
        assert!(err.to_string().contains("not audio"));
    }
}
