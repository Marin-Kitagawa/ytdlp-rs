//! Radio Kapitał episodes.
//!
//! Ported from `yt_dlp/extractor/radiokapital.py` (`RadioKapitalIE`): upstream
//! returns a `url_transparent` result that points at Mixcloud and overrides the
//! episode metadata. The public `wp-json/kapital/v1` API has since been replaced
//! by a Next.js page, but the page still embeds the same episode object in
//! `__NEXT_DATA__` (`mixcloud_url`, `title`, `content`). Media extraction is
//! delegated to the existing Mixcloud extractor, mirroring upstream's
//! transparent URL.
//!
//! Show pages (`/shows/{show}`) are playlists and are out of scope.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{at, host_is, path_segments, strip_html, text_at};
use crate::extractor::sites3::mixcloud::MixcloudExtractor;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::unescape_html;

static NEXT_DATA_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)<script[^>]*id=["']__NEXT_DATA__["'][^>]*>(.*?)</script>"#)
        .expect("Radio Kapitał __NEXT_DATA__ regex")
});

pub struct RadioKapitalExtractor;

impl Extractor for RadioKapitalExtractor {
    fn key(&self) -> &'static str {
        "radiokapital"
    }

    fn suitable(&self, url: &str) -> bool {
        episode_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (_show, episode_id) = episode_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not a Radio Kapitał episode URL: {url}")))?;
        let page =
            crate::extractor::sites::request_text(ctx, url.trim(), &[], "Radio Kapitał page")?;
        let episode = parse_page(&page, &episode_id)?;

        let mut info = MixcloudExtractor.extract(ctx, &episode.mixcloud_url)?;
        info.title = episode.title;
        if let Some(description) = episode.description {
            info.description = Some(description);
        }
        info.webpage_url = url.to_string();
        Ok(info)
    }
}

/// `https://(www.)radiokapital.pl/shows/{show}/{episode}`
fn episode_parts(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "radiokapital.pl") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() != 3 || segments[0] != "shows" {
        return None;
    }
    Some((segments[1].clone(), segments[2].clone()))
}

/// Episode metadata lifted out of the page's `__NEXT_DATA__` blob.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub mixcloud_url: String,
    pub title: String,
    pub description: Option<String>,
}

/// Parse the Next.js page state into the episode referenced by `episode_id`.
pub fn parse_page(html: &str, episode_id: &str) -> Result<Episode, Error> {
    let json = NEXT_DATA_RE
        .captures(html)
        .and_then(|captures| captures.get(1))
        .ok_or_else(|| {
            Error::NoMedia("Radio Kapitał page has no __NEXT_DATA__ block".to_string())
        })?;
    let data: Value = serde_json::from_str(json.as_str())
        .map_err(|err| Error::NoMedia(format!("Radio Kapitał page state is invalid: {err}")))?;

    let episode = at(
        &data,
        &["props", "pageProps", "initialState", "episode", "data"],
    )
    .filter(|episode| episode.is_object())
    .ok_or_else(|| {
        Error::NoMedia(format!(
            "Radio Kapitał page has no episode state for {episode_id}"
        ))
    })?;

    let mixcloud_url = text_at(episode, &["mixcloud_url"])
        .filter(|url| url.starts_with("https://www.mixcloud.com/"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Radio Kapitał episode {episode_id} has no Mixcloud URL"
            ))
        })?;

    let title = text_at(episode, &["title"])
        .map(|text| unescape_html(text.trim()))
        .filter(|text| !text.is_empty())
        .ok_or_else(|| {
            Error::NoMedia(format!("Radio Kapitał episode {episode_id} has no title"))
        })?;

    let description = text_at(episode, &["content"])
        .map(|text| strip_html(&text))
        .filter(|text| !text.is_empty());

    Ok(Episode {
        mixcloud_url,
        title,
        description,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r##"
      <html><body>
      <script id="__NEXT_DATA__" type="application/json">{"props":{"pageProps":{"initialState":{"episode":{"data":{"id":12987,"type":"episode","published":"20/05/2021","slug":"5-its-okay-to-be-immaterial","title":"#5: It\u0026#8217;s okay to be immaterial","content":"\u003cp\u003eFixture description\u003c/p\u003e","duration":"60","mixcloud_url":"https://www.mixcloud.com/radiokapital/radio-kapita%C5%82-tutaj-s%C4%85-smoki-5-its-okay-to-be-immaterial-2021-05-20/","show":{"title":"Tutaj sa smoki","slug":"tutaj-sa-smoki","id":10673}}}}}}}</script>
      </body></html>"##;

    #[test]
    fn url_matching() {
        assert!(RadioKapitalExtractor
            .suitable("https://radiokapital.pl/shows/tutaj-sa-smoki/5-its-okay-to-be-immaterial"));
        assert!(RadioKapitalExtractor.suitable("https://www.radiokapital.pl/shows/wesz/17-cos/"));
        assert!(!RadioKapitalExtractor.suitable("https://radiokapital.pl/shows/wesz"));
        assert!(!RadioKapitalExtractor.suitable("https://example.com/shows/a/b"));
    }

    #[test]
    fn splits_episode() {
        assert_eq!(
            episode_parts(
                "https://radiokapital.pl/shows/tutaj-sa-smoki/5-its-okay-to-be-immaterial"
            ),
            Some((
                "tutaj-sa-smoki".to_string(),
                "5-its-okay-to-be-immaterial".to_string()
            ))
        );
    }

    #[test]
    fn parses_episode_state() {
        let episode = parse_page(PAGE, "5-its-okay-to-be-immaterial").expect("episode");
        assert_eq!(episode.title, "#5: It’s okay to be immaterial");
        assert_eq!(episode.description.as_deref(), Some("Fixture description"));
        assert_eq!(
            episode.mixcloud_url,
            "https://www.mixcloud.com/radiokapital/radio-kapita%C5%82-tutaj-s%C4%85-smoki-5-its-okay-to-be-immaterial-2021-05-20/"
        );
    }

    #[test]
    fn missing_state_is_an_error() {
        let err = parse_page("<html></html>", "x").unwrap_err();
        assert!(err.to_string().contains("__NEXT_DATA__"));
    }
}
