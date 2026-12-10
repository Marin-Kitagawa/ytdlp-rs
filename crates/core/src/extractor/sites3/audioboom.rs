//! AudioBoom podcast posts.
//!
//! Ported from `yt_dlp/extractor/audioboom.py` (`AudioBoomIE._real_extract`):
//! a post page embeds its player state in the `data-react-props` attribute of
//! the `V5DetailPagePlayer` component. That JSON carries the mp3 URL and the
//! episode metadata; `og:audio` is the fallback when the component is absent.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{
    f64_at, host_ends_with, html_unescape, path_segments, strip_html, text_at,
};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::media_ext;

static PLAYER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r#"(?s)data-react-class=["']V5DetailPagePlayer["'][^>]*data-react-props=(?:"(?P<double>[^"]*)"|'(?P<single>[^']*)')"#,
    )
    .expect("AudioBoom player regex")
});

static OG_AUDIO_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:audio["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:audio regex")
});

static OG_TITLE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:title["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:title regex")
});

static OG_DESCRIPTION_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:description["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:description regex")
});

static OG_ARTIST_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<meta[^>]+property=["']og:audio:artist["'][^>]+content=["']([^"']+)["']"#)
        .expect("og:audio:artist regex")
});

pub struct AudioboomExtractor;

impl Extractor for AudioboomExtractor {
    fn key(&self) -> &'static str {
        "audioboom"
    }

    fn suitable(&self, url: &str) -> bool {
        post_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = post_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not an AudioBoom post URL: {url}")))?;
        let page = crate::extractor::sites::request_text(
            ctx,
            &format!("https://audioboom.com/posts/{id}"),
            &[],
            "AudioBoom post page",
        )?;
        parse_page(&page, &id, url)
    }
}

fn post_parts(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "audioboom.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() < 2 || !matches!(segments[0].as_str(), "boos" | "posts") {
        return None;
    }
    let digits: String = segments[1]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then_some(digits)
}

fn first_capture(regex: &Regex, text: &str) -> Option<String> {
    regex
        .captures(text)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()))
}

/// Map a post page onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let clip = PLAYER_RE
        .captures(html)
        .and_then(|captures| captures.name("double").or_else(|| captures.name("single")))
        .and_then(|value| serde_json::from_str::<Value>(&html_unescape(value.as_str())).ok())
        .and_then(|player| {
            player
                .get("clips")
                .and_then(Value::as_array)
                .and_then(|clips| clips.first())
                .cloned()
        });

    let media_url = clip
        .as_ref()
        .and_then(|clip| text_at(clip, &["clipURLPriorToLoading"]))
        .or_else(|| first_capture(&OG_AUDIO_RE, html))
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "AudioBoom post {id} has no audio URL (it may have been removed)"
            ))
        })?;
    let ext = media_ext(&media_url, "mp3");

    let title = clip
        .as_ref()
        .and_then(|clip| text_at(clip, &["title"]))
        .or_else(|| first_capture(&OG_TITLE_RE, html))
        .unwrap_or_else(|| format!("AudioBoom {id}"));

    let description = clip
        .as_ref()
        .and_then(|clip| text_at(clip, &["description"]))
        .or_else(|| {
            clip.as_ref()
                .and_then(|clip| text_at(clip, &["formattedDescription"]))
                .map(|text| strip_html(&text))
        })
        .or_else(|| first_capture(&OG_DESCRIPTION_RE, html))
        .filter(|text| !text.is_empty());

    let uploader = clip
        .as_ref()
        .and_then(|clip| text_at(clip, &["author"]))
        .or_else(|| first_capture(&OG_ARTIST_RE, html));

    let duration = clip.as_ref().and_then(|clip| f64_at(clip, &["duration"]));

    let format = Format {
        format_id: ext.clone(),
        url: media_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(ext.clone()),
        ..Default::default()
    };

    let mut info = Info::new("audioboom", webpage_url);
    info.id = id.to_string();
    info.title = title;
    info.description = description;
    info.uploader = uploader;
    info.duration = duration;
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
      <meta property="og:title" content="Asim Chaudhry">
      <meta property="og:description" content="Fixture description">
      <meta property="og:audio" content="https://audioboom.com/posts/7398103.mp3">
      <meta property="og:audio:artist" content="Sue Perkins: An hour or so with...">
      </head><body>
      <ab-react data-react-class="V5DetailPagePlayer" data-react-props="{&quot;clips&quot;:[{&quot;author&quot;:&quot;Sue Perkins: An hour or so with...&quot;,&quot;clipId&quot;:7398103,&quot;clipURLPriorToLoading&quot;:&quot;https://dts.podtrac.com/redirect.mp3/audioboom.com/posts/7398103.mp3?modified=1\u0026sid=2&quot;,&quot;duration&quot;:4000.99,&quot;title&quot;:&quot;Asim Chaudhry&quot;,&quot;formattedDescription&quot;:&quot;&lt;div&gt;Fixture description&lt;/div&gt;&quot;}]}"></ab-react>
      </body></html>"#;

    #[test]
    fn url_matching() {
        assert!(AudioboomExtractor.suitable("https://audioboom.com/posts/7398103-asim-chaudhry"));
        assert!(AudioboomExtractor.suitable("https://www.audioboom.com/boos/4279833-3-09-2016"));
        assert!(AudioboomExtractor.suitable("https://audioboom.com/posts/8128496.mp3"));
        assert!(!AudioboomExtractor.suitable("https://audioboom.com/channel/perkins"));
        assert!(!AudioboomExtractor.suitable("https://example.com/posts/8128496"));
    }

    #[test]
    fn parses_post() {
        let info = parse_page(
            PAGE,
            "7398103",
            "https://audioboom.com/posts/7398103-asim-chaudhry",
        )
        .expect("info");
        assert_eq!(info.id, "7398103");
        assert_eq!(info.title, "Asim Chaudhry");
        assert_eq!(
            info.uploader.as_deref(),
            Some("Sue Perkins: An hour or so with...")
        );
        assert_eq!(info.duration, Some(4000.99));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert!(format.is_audio_only());
        assert_eq!(format.ext, "mp3");
        assert_eq!(
            format.url,
            "https://dts.podtrac.com/redirect.mp3/audioboom.com/posts/7398103.mp3?modified=1&sid=2"
        );
    }

    #[test]
    fn og_audio_fallback() {
        let page = r#"<meta property="og:audio" content="https://audioboom.com/posts/1.mp3"><meta property="og:title" content="Fallback">"#;
        let info = parse_page(page, "1", "https://audioboom.com/posts/1").expect("info");
        assert_eq!(info.title, "Fallback");
        assert_eq!(info.formats[0].ext, "mp3");
    }
}
