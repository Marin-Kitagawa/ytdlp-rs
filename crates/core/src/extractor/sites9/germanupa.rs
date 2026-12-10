//! germanupa.de mediathek.
//!
//! Ported from `yt_dlp/extractor/germanupa.py` (`GermanupaIE._real_extract`):
//! the page embeds `<iframe data-src="https://germanupa.de/media/oembed?url=...">`
//! whose `url` parameter is the Vimeo video. Upstream hands that URL to
//! `VimeoIE` with a referrer, because the videos are embed-restricted.
//!
//! This port performs the same hand-off without changing the Vimeo module: it
//! fetches the Vimeo player page with the germanupa page as `Referer` and
//! reuses the public `playerConfig` parser. Audio-only articles fall back to
//! the generic extractor upstream; here the extractor returns an error so the
//! engine can try `GenericExtractor` next.
//!
//! Live probe: the iframe, the Vimeo id and the HLS renditions match upstream.

use crate::extractor::sites::request_text;
use crate::extractor::sites::vimeo::{parse_config, parse_config_from_html, video_id as vimeo_id};
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::{attribute, tags};

pub struct GermanupaExtractor;

impl Extractor for GermanupaExtractor {
    fn key(&self) -> &'static str {
        "germanupa"
    }

    fn suitable(&self, url: &str) -> bool {
        mediathek_slug(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let slug = mediathek_slug(url)
            .ok_or_else(|| Error::NoMedia(format!("not a germanupa mediathek URL: {url}")))?;
        let page = request_text(ctx, url, &[], "germanupa mediathek page")?;

        let Some(target) = oembed_target(&page) else {
            return Err(if has_login_wrapper(&page) {
                Error::NoMedia(format!(
                    "germanupa video {slug} is only available to members"
                ))
            } else {
                Error::NoMedia(format!("germanupa video {slug} has no embedded video"))
            });
        };
        let player = player_url(&target).ok_or_else(|| {
            Error::NoMedia(format!(
                "germanupa video {slug} embeds an unsupported provider: {target}"
            ))
        })?;
        let id = vimeo_id(&player)
            .ok_or_else(|| Error::NoMedia(format!("cannot read a Vimeo id from {player}")))?;

        let player_html = request_text(
            ctx,
            &player,
            &[("Referer", url)],
            "Vimeo player page (germanupa embed)",
        )?;
        let config = parse_config_from_html(&player_html).ok_or_else(|| {
            Error::NoMedia(format!(
                "Vimeo player page for germanupa video {slug} has no playerConfig"
            ))
        })?;

        let mut info = parse_config(&config, &id, url)?;
        info.webpage_url = url.to_string();
        info.extractor_key = "germanupa".into();
        info.extractor = "germanupa.de (ytdlp-rs)".into();
        Ok(info)
    }
}

/// `/mediathek/{slug}` on germanupa.de.
pub fn mediathek_slug(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "germanupa.de" {
        return None;
    }
    let segments: Vec<&str> = parsed
        .path_segments()?
        .filter(|segment| !segment.is_empty())
        .collect();
    match segments.as_slice() {
        ["mediathek", slug] => Some(super::percent_decode(slug)),
        _ => None,
    }
}

/// Decode the `url` parameter of the oEmbed iframe.
pub fn oembed_target(html: &str) -> Option<String> {
    for tag in tags(html) {
        if !tag.starts_with("<iframe") {
            continue;
        }
        let Some(source) = attribute(tag, "data-src") else {
            continue;
        };
        if !source.contains("germanupa.de/media/oembed") {
            continue;
        }
        let parsed = url::Url::parse(&source).ok()?;
        if let Some((_, url)) = parsed.query_pairs().find(|(key, _)| key == "url") {
            return Some(url.into_owned());
        }
    }
    None
}

/// Rewrite `vimeo.com/{id}` to the embed-only `player.vimeo.com/video/{id}`,
/// keeping the hash/share query upstream relies on.
pub fn player_url(target: &str) -> Option<String> {
    let target = target.trim();
    if let Some(rest) = target.strip_prefix("https://vimeo.com/") {
        let player = format!("https://player.vimeo.com/video/{rest}");
        return vimeo_id(&player).map(|_| player);
    }
    if target.starts_with("https://player.vimeo.com/video/") {
        return vimeo_id(target).map(|_| target.to_string());
    }
    None
}

pub fn has_login_wrapper(html: &str) -> bool {
    tags(html).iter().any(|tag| {
        attribute(tag, "class")
            .map(|class| class.split_whitespace().any(|name| name == "login-wrapper"))
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><body>
<iframe data-cookiefirst-category="functional" data-src="https://germanupa.de/media/oembed?url=https%3A//vimeo.com/909179246%3Fshare%3Dcopy&amp;max_width=0&amp;max_height=0&amp;hash=_rCL8cHP466XYn0OBWetpkBIUIScZU00XbD7i0ObPvU" frameborder="0"></iframe>
</body></html>"#;

    #[test]
    fn url_matrix() {
        for url in [
            "https://germanupa.de/mediathek/4-figma-beratung-deine-sprechstunde-fuer-figma-fragen",
            "http://germanupa.de/mediathek/ux-festival-2024-usability-tests-und-ai",
            "https://www.germanupa.de/mediathek/live-vom-ux-festival",
        ] {
            assert!(GermanupaExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://germanupa.de/",
            "https://germanupa.de/mediathek/",
            "https://germanupa.de/mediathek/a/b",
            "https://example.com/mediathek/x",
        ] {
            assert!(!GermanupaExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn extracts_the_oembed_target() {
        let target = oembed_target(PAGE).expect("target");
        assert_eq!(target, "https://vimeo.com/909179246?share=copy");
        assert_eq!(
            player_url(&target).as_deref(),
            Some("https://player.vimeo.com/video/909179246?share=copy")
        );
    }

    #[test]
    fn non_vimeo_providers_are_rejected() {
        assert_eq!(player_url("https://soundcloud.com/x/y"), None);
        assert_eq!(player_url("https://www.youtube.com/watch?v=x"), None);
    }

    #[test]
    fn login_wrapper_is_detected() {
        let html = r#"<div class="video login-wrapper"><p>Members only</p></div>"#;
        assert!(has_login_wrapper(html));
        assert!(!has_login_wrapper(PAGE));
    }

    #[test]
    fn missing_iframe_yields_none() {
        assert_eq!(oembed_target("<html><body>no video</body></html>"), None);
    }
}
