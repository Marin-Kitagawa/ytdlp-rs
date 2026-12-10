//! PalcoMP3 songs.
//!
//! Ported from `yt_dlp/extractor/palcomp3.py` (`PalcoMP3IE._real_extract`).
//! The catalogue is served by a GraphQL endpoint. The public web host
//! (`www.palcomp3.com.br/graphql/`) answers Akamai `403` for non-browser
//! clients, but the dedicated API host `api.palcomp3.com.br/graphql/` answers
//! the same query and is used here.
//!
//! Artist pages and `#clipe` pages are playlist/YouTube extractors upstream and
//! are not ported.

use serde_json::Value;

use crate::extractor::sites::{at, f64_at, host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_json, manifest_format};

pub struct PalcoMp3Extractor;

impl Extractor for PalcoMp3Extractor {
    fn key(&self) -> &'static str {
        "palcomp3"
    }

    fn suitable(&self, url: &str) -> bool {
        song_parts(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (artist, music) = song_parts(url)
            .ok_or_else(|| Error::NoMedia(format!("not a PalcoMP3 song URL: {url}")))?;
        let endpoint = graphql_url(&artist, &music);
        let payload = get_json(
            ctx,
            &endpoint,
            &[("Accept", "application/json")],
            "PalcoMP3 GraphQL",
        )?;
        parse_song(&payload, url)
    }
}

/// `/artist/song` (exactly two path segments); `#clipe` pages are excluded.
pub fn song_parts(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "palcomp3.com") && !host_is(&parsed, "palcomp3.com.br") {
        return None;
    }
    if parsed.fragment() == Some("clipe") {
        return None;
    }
    let segments = path_segments(&parsed);
    match segments.as_slice() {
        [artist, music]
            if !artist.is_empty() && !music.is_empty() && artist.as_str() != "graphql" =>
        {
            Some((artist.clone(), music.clone()))
        }
        _ => None,
    }
}

fn graphql_url(artist: &str, music: &str) -> String {
    let query = format!(
        r#"{{artist(slug: "{artist}") {{music(slug: "{music}") {{duration hls mp3File musicID plays title}}}}}}"#
    );
    let encoded = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("query", &query)
        .finish();
    format!("https://api.palcomp3.com.br/graphql/?{encoded}")
}

/// Map the GraphQL `data.artist.music` object onto `Info`.
pub fn parse_song(payload: &Value, webpage_url: &str) -> Result<Info, Error> {
    let music = at(payload, &["data", "artist", "music"])
        .filter(|value| value.is_object())
        .ok_or_else(|| Error::NoMedia("PalcoMP3 returned no song for this slug".to_string()))?;

    let music_id = text_at(music, &["musicID"])
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::NoMedia("PalcoMP3 song has no `musicID`".to_string()))?;

    let mut formats = Vec::new();
    if let Some(hls) = text_at(music, &["hls"]).filter(|url| url.starts_with("http")) {
        let mut format = manifest_format("hls", hls, "m3u8_native", "mp4");
        // PalcoMP3's HLS rendition is audio-only.
        format.vcodec = Some("none".into());
        formats.push(format);
    }
    if let Some(mp3) = text_at(music, &["mp3File"]).filter(|url| url.starts_with("http")) {
        formats.push(Format {
            format_id: "mp3".into(),
            url: mp3,
            ext: "mp3".into(),
            protocol: "https".into(),
            vcodec: Some("none".into()),
            acodec: Some("mp3".into()),
            ..Default::default()
        });
    }
    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "PalcoMP3 song {music_id} has no playable stream"
        )));
    }
    let ext = if formats
        .iter()
        .any(|format| format.protocol != "m3u8_native")
    {
        "mp3"
    } else {
        "mp4"
    };

    let mut info = Info::new("palcomp3", webpage_url);
    info.id = music_id;
    info.title = text_at(music, &["title"])
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "PalcoMP3 song".to_string());
    info.duration = f64_at(music, &["duration"]);
    info.ext = Some(ext.to_string());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAYLOAD: &str = r#"{
      "data": {"artist": {"music": {
        "duration": 210,
        "hls": "https://385381g.ha.azioncdn.net/c/a/1/f/maiara-cuida-bem-dela/index.m3u8",
        "mp3File": "https://palcocdn.akamaized.net/c/a/1/f/maiara-cuida-bem-dela.mp3",
        "musicID": 3162927,
        "plays": 3580315,
        "title": "Nossas Composicoes - CUIDA BEM DELA"
      }}}
    }"#;

    #[test]
    fn url_matching() {
        for url in [
            "https://www.palcomp3.com/maiaraemaraisaoficial/nossas-composicoes-cuida-bem-dela/",
            "https://palcomp3.com.br/condedoforro/eu-nao-tenho-que-fazer",
            "https://www.palcomp3.com.br/artist/song/?x=1",
        ] {
            assert!(PalcoMp3Extractor.suitable(url), "{url}");
        }
        for url in [
            "https://www.palcomp3.com.br/condedoforro/",
            "https://www.palcomp3.com/artist/song/#clipe",
            "https://www.palcomp3.com.br/graphql/",
            "https://example.com/artist/song",
        ] {
            assert!(!PalcoMp3Extractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn parses_song_with_hls_and_mp3() {
        let payload: Value = serde_json::from_str(PAYLOAD).unwrap();
        let info = parse_song(
            &payload,
            "https://www.palcomp3.com/maiaraemaraisaoficial/nossas-composicoes-cuida-bem-dela/",
        )
        .expect("info");
        assert_eq!(info.id, "3162927");
        assert_eq!(info.title, "Nossas Composicoes - CUIDA BEM DELA");
        assert_eq!(info.duration, Some(210.0));
        assert_eq!(info.ext.as_deref(), Some("mp3"));
        assert_eq!(info.formats.len(), 2);
        assert_eq!(info.formats[0].protocol, "m3u8_native");
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[0].vcodec.as_deref(), Some("none"));
        assert_eq!(info.formats[1].acodec.as_deref(), Some("mp3"));
        assert_eq!(info.formats[1].vcodec.as_deref(), Some("none"));
    }

    #[test]
    fn hls_only_is_mp4() {
        let payload = serde_json::json!({
          "data": {"artist": {"music": {"musicID": 1, "title": "x", "hls": "https://cdn/x.m3u8"}}}
        });
        let info = parse_song(&payload, "https://www.palcomp3.com/a/b").unwrap();
        assert_eq!(info.ext.as_deref(), Some("mp4"));
        assert_eq!(info.formats.len(), 1);
    }

    #[test]
    fn null_music_is_an_error() {
        let payload = serde_json::json!({"data": {"artist": null}});
        let err = parse_song(&payload, "https://www.palcomp3.com/a/b").unwrap_err();
        assert!(err.to_string().contains("no song"));
    }

    #[test]
    fn graphql_query_is_encoded() {
        let url = graphql_url("condedoforro", "eu-nao-tenho-que-fazer");
        assert!(url.starts_with("https://api.palcomp3.com.br/graphql/?query="));
        assert!(url.contains("%7Bartist"));
    }
}
