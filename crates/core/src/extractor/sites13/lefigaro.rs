//! Le Figaro video (video.lefigaro.fr).
//!
//! Ported from `yt_dlp/extractor/lefigaro.py` (`LeFigaroVideoEmbedIE`). The
//! page carries a base64url `source-token` attribute on its `<flive-player>`
//! element; decoded, it is JSON naming the player provider and the media id:
//!
//! ```text
//! <flive-player source-token="eyJmaWdhcm9JZCI6...">
//! {"provider": "jwplayer", "videoId": "LeAgybyc", "duration": 860, ...}
//! ```
//!
//! Upstream read the same id from the Next.js `playerData` blob and delegated
//! to `jwplatform`, which is exactly what this port does after decoding the
//! token. The embed URL shape (`/embed/...`) redirects to the current page
//! shape (`/figaro/{section}/{slug}-{YYYYMMDD}`); both are accepted, and the
//! token parser works for either.
//!
//! `LeFigaroVideoSectionIE` (paged GraphQL playlist of a section) is not ported.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::text_at;
use crate::extractor::sites2::base64_decode;
use crate::extractor::sites2::jwplatform::JwPlatformExtractor;
use crate::extractor::{Ctx, Extractor};
use crate::model::Info;
use crate::Error;

use super::get_text;

static SOURCE_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)\bsource-token\s*=\s*(?:"([^"]+)"|'([^']+)')"#).expect("source-token regex")
});
static DATED_SLUG_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"-\d{8}$").expect("dated slug regex"));

pub struct LeFigaroVideoExtractor;

impl Extractor for LeFigaroVideoExtractor {
    fn key(&self) -> &'static str {
        "lefigaro"
    }

    fn suitable(&self, url: &str) -> bool {
        video_page(url)
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        if !video_page(url) {
            return Err(Error::NoMedia(format!("not a Le Figaro video URL: {url}")));
        }
        let page = get_text(ctx, url, &[], "Le Figaro video page")?;
        let token = source_token(&page).ok_or_else(|| {
            Error::NoMedia("Le Figaro page has no `source-token` player attribute".to_string())
        })?;
        let data = token_data(&token).ok_or_else(|| {
            Error::NoMedia("Le Figaro `source-token` is not base64url JSON".to_string())
        })?;
        let provider = text_at(&data, &["provider"]).unwrap_or_default();
        if provider != "jwplayer" {
            return Err(Error::NoMedia(format!(
                "Le Figaro player provider `{provider}` is not supported"
            )));
        }
        let video_id = text_at(&data, &["videoId"])
            .filter(|id| !id.is_empty())
            .ok_or_else(|| Error::NoMedia("Le Figaro token has no `videoId`".to_string()))?;

        let mut info = JwPlatformExtractor.extract(
            ctx,
            &format!("https://cdn.jwplayer.com/v2/media/{video_id}"),
        )?;
        info.id = video_id;
        info.webpage_url = url.to_string();
        info.extractor_key = "lefigaro".into();
        info.extractor = "Le Figaro (ytdlp-rs)".into();
        Ok(info)
    }
}

/// `/embed/{...}/{id}` and the current `/figaro/.../{slug}-{YYYYMMDD}` shape.
pub fn video_page(input: &str) -> bool {
    let Ok(parsed) = url::Url::parse(input.trim()) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    if host != "video.lefigaro.fr" {
        return false;
    }
    let segments: Vec<&str> = parsed
        .path_segments()
        .map(|segments| segments.filter(|segment| !segment.is_empty()).collect())
        .unwrap_or_default();
    match segments.as_slice() {
        ["embed", _, _, ..] => true,
        ["figaro", _, ..] => segments
            .last()
            .map(|slug| DATED_SLUG_RE.is_match(slug))
            .unwrap_or(false),
        _ => false,
    }
}

/// The undecoded `source-token` attribute value.
pub fn source_token(html: &str) -> Option<String> {
    let capture = SOURCE_TOKEN_RE.captures(html)?;
    capture
        .get(1)
        .or_else(|| capture.get(2))
        .map(|token| token.as_str().to_string())
}

/// Decode a `source-token` into the player JSON document.
pub fn token_data(token: &str) -> Option<Value> {
    let bytes = base64_decode(token)?;
    let text = String::from_utf8(bytes).ok()?;
    serde_json::from_str(&text).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "eyJmaWdhcm9JZCI6IjJkMTViMjNiLTljMTMtMTFlZC1iOTBiLTQyMDEwYTA1ZjAwZCIsInByb3ZpZGVyIjoiandwbGF5ZXIiLCJ0eXBlIjoidm9kIiwic2l0ZUlkIjoiaHlYMkczam0iLCJ2aWRlb0lkIjoiTGVBZ3lieWMiLCJkdXJhdGlvbiI6ODYwLCJ2aWRlb1VybCI6Imh0dHBzOlwvXC92aWRlby5sZWZpZ2Fyby5mclwvZmlnYXJvXC9pbnRlbGxpZ2VuY2UtYXJ0aWZpY2llbGxlLWZhdXQtaWwtc2VuLW1lZmllci0yMDIzMDEyNCIsInZpZGVvU3RpbGwiOiJodHRwczpcL1wvaS5mMWcuZnJcL21lZGlhXC9leHRcL29yaWdcL2FwaS12aWRlby1wdWJsaWMubGVmaWdhcm8uZnJcL2Fzc2V0c1wvYzlcL2NhXC9mY1wvYzljYWZjYjU5Y2NjNDJjYzUzMGQyMDY0NDk0NjkwMzAuanBlZyJ9";

    const PAGE: &str = r#"<html><body>
      <flive-player widget-type="vod" source-token="eyJmaWdhcm9JZCI6IjJkMTViMjNiLTljMTMtMTFlZC1iOTBiLTQyMDEwYTA1ZjAwZCIsInByb3ZpZGVyIjoiandwbGF5ZXIiLCJ0eXBlIjoidm9kIiwic2l0ZUlkIjoiaHlYMkczam0iLCJ2aWRlb0lkIjoiTGVBZ3lieWMiLCJkdXJhdGlvbiI6ODYwLCJ2aWRlb1VybCI6Imh0dHBzOlwvXC92aWRlby5sZWZpZ2Fyby5mclwvZmlnYXJvXC9pbnRlbGxpZ2VuY2UtYXJ0aWZpY2llbGxlLWZhdXQtaWwtc2VuLW1lZmllci0yMDIzMDEyNCIsInZpZGVvU3RpbGwiOiJodHRwczpcL1wvaS5mMWcuZnJcL21lZGlhXC9leHRyXC9vcmlnXC9hcGktdmlkZW8tcHVibGljLmxlZmlnYXJvLmZyXC9hc3NldHNcL2M5XC9jYVwvZmNcL2M5Y2FmY2I1OWNjYzQyY2M1MzBkMjA2NDQ5NDY5MDMwLmpwZWcifQ" full-width="true">
      </flive-player>
    </body></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://video.lefigaro.fr/embed/figaro/video/les-francais-ne-veulent-ils-plus-travailler-suivez-en-direct-le-club-le-figaro-idees/",
            "https://video.lefigaro.fr/figaro/intelligence-artificielle-faut-il-sen-mefier-20230124",
            "https://video.lefigaro.fr/figaro/politique/marine-le-pen-souhaite-une-grande-reforme-politique-de-l-ue-menee-par-la-france-l-italie-et-l-espagne-20261206",
        ] {
            assert!(LeFigaroVideoExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://video.lefigaro.fr/",
            "https://video.lefigaro.fr/figaro/factu/",
            "https://video.lefigaro.fr/figaro/le-club-le-figaro-idees/",
            "https://www.lefigaro.fr/figaro/intelligence-artificielle-20230124",
            "https://example.com/embed/figaro/video/x/",
        ] {
            assert!(!LeFigaroVideoExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn decodes_source_token() {
        let data = token_data(TOKEN).expect("token json");
        assert_eq!(text_at(&data, &["provider"]).as_deref(), Some("jwplayer"));
        assert_eq!(text_at(&data, &["videoId"]).as_deref(), Some("LeAgybyc"));
        assert_eq!(
            text_at(&data, &["figaroId"]).as_deref(),
            Some("2d15b23b-9c13-11ed-b90b-42010a05f00d")
        );
        assert_eq!(token_data("not base64!"), None);
    }

    #[test]
    fn extracts_token_attribute() {
        let token = source_token(PAGE).expect("source-token");
        assert!(token_data(&token).is_some());
        assert_eq!(
            source_token(r#"<flive-player source-token='abc'></flive-player>"#).as_deref(),
            Some("abc")
        );
        assert!(source_token("<html></html>").is_none());
    }
}
