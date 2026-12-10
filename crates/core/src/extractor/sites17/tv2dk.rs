//! TV 2 Denmark's regional news sites.
//!
//! Ported from `yt_dlp/extractor/tv2dk.py` (`TV2DKIE._real_extract`). Article
//! pages render the video player with an Alpine.js `x-data` attribute whose
//! object carries a JW Platform media id (`jwpMediaId` or `videoId`). Upstream
//! turns each id into a JW Platform URL; this port resolves the single video on
//! the page through [`JwPlatformExtractor`].
//!
//! Live probe: `tv2lorry.dk` redirects to `tv2kosmopol.dk`, and the regional
//! sites ship either `video_player`, `simple_player` or `mediaPlayer` blocks.
//! `tvmidtvest.dk` extracted end to end; several sibling hosts answer `406` to
//! requests from outside Denmark (an edge/WAF rule, not a parser failure).
//!
//! Articles with more than one player are playlists upstream; the engine's
//! `Info` model is single-video, so they report a clear error.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::path_segments;
use crate::extractor::sites2::jwplatform::JwPlatformExtractor;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::get_text;

const SITES: [&str; 8] = [
    "tvsyd.dk",
    "tv2ostjylland.dk",
    "tvmidtvest.dk",
    "tv2fyn.dk",
    "tv2east.dk",
    "tv2lorry.dk",
    "tv2nord.dk",
    "tv2kosmopol.dk",
];

static PLAYER_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?s)x-data="(?:video_player|simple_player|mediaPlayer)\((\{.*?\})\)\s*""#)
        .expect("TV2 player x-data regex")
});

static MEDIA_ID_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?:jwpMediaId|videoId)\s*:\s*['"]([A-Za-z0-9]{8})['"]"#)
        .expect("TV2 media id regex")
});

pub struct Tv2DkExtractor;

impl Extractor for Tv2DkExtractor {
    fn key(&self) -> &'static str {
        "tv2dk"
    }

    fn suitable(&self, url: &str) -> bool {
        article_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = article_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not a TV 2 regional URL: {url}")))?;
        let html = get_text(ctx, url, &[], "TV 2 article page")?;
        let media_ids = player_ids(&html);
        match media_ids.as_slice() {
            [] => Err(Error::NoMedia(format!(
                "TV 2 article {id} has no JW Platform player"
            ))),
            [media_id] => {
                let mut info = JwPlatformExtractor.extract(
                    ctx,
                    &format!("https://cdn.jwplayer.com/v2/media/{media_id}"),
                )?;
                info.webpage_url = url.to_string();
                info.extractor_key = "tv2dk".into();
                info.extractor = "TV 2 Denmark regional (ytdlp-rs)".into();
                Ok(info)
            }
            ids => Err(Error::NoMedia(format!(
                "TV 2 article {id} has {} videos; multi-video playlists are not supported",
                ids.len()
            ))),
        }
    }
}

/// Article slug: last non-empty path segment.
pub fn article_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if !SITES.contains(&host) {
        return None;
    }
    let segments = path_segments(&parsed);
    let id = segments.last()?.clone();
    (!id.is_empty()).then_some(id)
}

/// JW Platform media ids found in `x-data` player blocks, in document order.
pub fn player_ids(html: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for block in PLAYER_RE.captures_iter(html) {
        let Some(object) = block.get(1) else {
            continue;
        };
        for id in MEDIA_ID_RE.captures_iter(object.as_str()) {
            if let Some(id) = id.get(1) {
                let id = id.as_str().to_string();
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }
    ids
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"<html><body>
      <article>
        <div x-data="video_player({
          uid: 'id_6b1a7ebf70b67',
          jwpMediaId: 'oD9cyq0m',
          mp4: false,
          isExternal: true,
        })"></div>
      </article>
    </body></html>"#;

    const MULTI_PAGE: &str = r#"<html><body>
      <div x-data="video_player({jwpMediaId: 'oD9cyq0m'})"></div>
      <div x-data="simple_player({videoId: 'sPp5z21q'})"></div>
    </body></html>"#;

    const MEDIA_PLAYER_PAGE: &str = r#"<html><body>
      <div x-data="mediaPlayer({
        uid: 'id_6b1a80ec902f0',
        jwpMediaId: 'JPvu9abH',
        title: '19:30 - 27. okt. 2019',
        hasClips: true,
      })"></div>
    </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.tv2lorry.dk/gadekamp/gadekamp-6-hoejhuse-i-koebenhavn",
            "https://www.tvsyd.dk/nyheder/28-10-2019/1930/1930-28-okt-2019?autoplay=1#player",
            "https://tv2ostjylland.dk/aarhus/dom-kan-fa-alvorlige-konsekvenser",
            "https://www.tv2kosmopol.dk/metropolen/chaufforer-beordres-til-at-kore-videre",
        ] {
            assert!(Tv2DkExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.tv2lorry.dk/",
            "https://www.tv2lorry.dk",
            "https://www.dr.dk/nyheder/x",
            "https://example.com/gadekamp/x",
        ] {
            assert!(!Tv2DkExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn finds_player_id() {
        assert_eq!(player_ids(PAGE), vec!["oD9cyq0m"]);
        assert_eq!(player_ids(MULTI_PAGE), vec!["oD9cyq0m", "sPp5z21q"]);
        assert_eq!(player_ids(MEDIA_PLAYER_PAGE), vec!["JPvu9abH"]);
        assert!(player_ids("<html></html>").is_empty());
        assert_eq!(
            article_id("https://www.tv2lorry.dk/gadekamp/x#player").as_deref(),
            Some("x")
        );
    }
}
