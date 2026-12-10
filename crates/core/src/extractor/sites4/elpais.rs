//! El País video articles.
//!
//! Ported from `yt_dlp/extractor/elpais.py` (`ElPaisIE`). Upstream read the
//! `url_cache` / `URLMediaFile` JavaScript variables; the current pages expose
//! a schema.org `VideoObject` (nested under `video`) with a direct mp4
//! `contentUrl`, plus duration, thumbnail and description. Articles whose video
//! has been retired have no `VideoObject` and are reported as having no media.

use crate::extractor::sites::{host_ends_with, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{first_url, media_ext, parse_iso_duration};

pub struct ElPaisExtractor;

/// El País answers 403 to the engine's `ytdlp-rs` user-agent suffix; a plain
/// browser UA is required even though the page itself is public.
const PAGE_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 \
                       (KHTML, like Gecko) Chrome/124.0 Safari/537.36";

impl Extractor for ElPaisExtractor {
    fn key(&self) -> &'static str {
        "elpais"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let id = video_id(url)
            .ok_or_else(|| Error::NoMedia(format!("not an El País article URL: {url}")))?;
        let page = crate::extractor::sites::request_text(
            ctx,
            url,
            &[
                ("User-Agent", PAGE_UA),
                ("Accept", "text/html,application/xhtml+xml"),
                ("Accept-Language", "es-ES,es;q=0.9,en;q=0.8"),
            ],
            "El País page",
        )?;
        parse_page(&page, &id, url)
    }
}

/// Article id: the last path segment without its `.html` suffix.
fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_ends_with(&parsed, "elpais.com") {
        return None;
    }
    let file = parsed.path().rsplit('/').next()?;
    let id = file.strip_suffix(".html")?;
    (!id.is_empty()).then(|| id.to_string())
}

/// Map an El País article page onto `Info`.
pub fn parse_page(html: &str, id: &str, webpage_url: &str) -> Result<Info, Error> {
    let object = super::video_object(html).ok_or_else(|| {
        Error::NoMedia(format!(
            "El País page {id} has no video (the video may have been retired)"
        ))
    })?;
    let media_url = text_at(&object, &["contentUrl"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| Error::NoMedia(format!("El País page {id} has no contentUrl")))?;
    let manifest = media_url.contains(".m3u8");
    let ext = if manifest {
        "mp4".to_string()
    } else {
        media_ext(&media_url, "mp4")
    };
    let format = Format {
        format_id: if manifest { "hls".into() } else { ext.clone() },
        url: media_url,
        ext: ext.clone(),
        protocol: if manifest {
            "m3u8_native".into()
        } else {
            "https".into()
        },
        format_note: text_at(&object, &["videoQuality"]),
        ..Default::default()
    };

    let mut info = Info::new("elpais", webpage_url);
    info.id = id.to_string();
    info.title = text_at(&object, &["name"]).unwrap_or_else(|| format!("El País {id}"));
    info.description = text_at(&object, &["description"]);
    info.duration = text_at(&object, &["duration"]).and_then(|raw| parse_iso_duration(&raw));
    info.thumbnail = object.get("thumbnailUrl").and_then(first_url);
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE: &str = r#"
      <html><head>
      <script type="application/ld+json">{"@context":"https://schema.org","@type":"NewsArticle","publisher":{"@type":"Organization","name":"EL PAÍS"},"video":{"@type":"VideoObject","name":"Rescatan a nueve bisontes europeos en un pantano en Polonia","description":"Un grupo de voluntarios y servicios de emergencias rescatan a nueve bisontes europeos.","encodingFormat":"video/mpeg","duration":"P00DT00H00M46S","thumbnailUrl":["https://imagenes.elpais.com/resizer/v2/thumb.jpg?width=1960","https://imagenes.elpais.com/resizer/v2/thumb.jpg?width=980"],"contentUrl":"https://vdmedia.elpais.com/mcv/elpais/multimedia/20261209/1247523_082257_video_1800.mp4","videoQuality":"HD"}}</script>
      </head></html>"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://elpais.com/videos/2026-12-09/asi-ha-sido-el-rescate-de-nueve-bisontes.html",
            "http://blogs.elpais.com/la-voz-de-inaki/2014/02/tiempo-nuevo-recetas-viejas.html",
            "http://elcomidista.elpais.com/elcomidista/2016/02/24/articulo/1456340311_668921.html#?id_externo_nwl=newsletter",
        ] {
            assert!(ElPaisExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://elpais.com/",
            "https://elpais.com/videos/",
            "https://elpais.com/elpais/2017/01/26/ciencia/1485456786_417876.html/",
            "https://example.com/a.html",
        ] {
            assert!(!ElPaisExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_video_article() {
        let info = parse_page(
            PAGE,
            "asi-ha-sido-el-rescate-de-nueve-bisontes",
            "https://elpais.com/videos/2026-12-09/asi-ha-sido-el-rescate-de-nueve-bisontes.html",
        )
        .expect("info");
        assert_eq!(info.id, "asi-ha-sido-el-rescate-de-nueve-bisontes");
        assert_eq!(
            info.title,
            "Rescatan a nueve bisontes europeos en un pantano en Polonia"
        );
        assert_eq!(info.duration, Some(46.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://imagenes.elpais.com/resizer/v2/thumb.jpg?width=1960")
        );
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.ext, "mp4");
        assert_eq!(format.format_note.as_deref(), Some("HD"));
        assert!(format.has_video());
        assert_eq!(
            format.url,
            "https://vdmedia.elpais.com/mcv/elpais/multimedia/20261209/1247523_082257_video_1800.mp4"
        );
    }

    #[test]
    fn article_without_video_is_an_error() {
        let page = r#"<script type="application/ld+json">{"@type":"NewsArticle","headline":"Text only"}</script>"#;
        let err = parse_page(page, "text-only", "https://elpais.com/x/text-only.html").unwrap_err();
        assert!(err.to_string().contains("has no video"));
    }
}
