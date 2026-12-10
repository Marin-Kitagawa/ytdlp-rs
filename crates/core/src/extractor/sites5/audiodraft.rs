//! Audiodraft contest entries.
//!
//! Ported from `yt_dlp/extractor/audiodraft.py` (`AudiodraftCustomIE` and
//! `AudiodraftGenericIE`): a contest entry page calls `playAudio('...')` with a
//! `player_entry_{n}` id, and the generic contest URL carries the same numeric
//! id in its `#entries&eid={n}` fragment. Both resolve through
//! `scripts/general/player/getPlayerInfoNew.php`, which returns a fresh signed
//! S3 mp3 URL.

use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::Value;

use crate::extractor::sites::{host_is, path_segments, text_at};
use crate::extractor::sites3::media_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::audio_codec;

const PLAYER_API: &str = "https://www.audiodraft.com/scripts/general/player/getPlayerInfoNew.php";

static PLAY_AUDIO_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"playAudio\('(player_entry_\d+)'\);").expect("playAudio regex"));

static EID_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[#&])eid=(\d+)").expect("Audiodraft eid regex"));

/// What an Audiodraft URL points at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// A per-contest page that must be scraped for its `player_entry` id.
    EntryPage(String),
    /// A `player_entry_{n}` id taken directly from the URL fragment.
    PlayerId(String),
}

pub struct AudiodraftExtractor;

impl Extractor for AudiodraftExtractor {
    fn key(&self) -> &'static str {
        "audiodraft"
    }

    fn suitable(&self, url: &str) -> bool {
        target(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let target =
            target(url).ok_or_else(|| Error::NoMedia(format!("not an Audiodraft URL: {url}")))?;

        let (player_entry_id, webpage_url) = match target {
            Target::PlayerId(id) => (format!("player_entry_{id}"), url.to_string()),
            Target::EntryPage(id) => {
                let page = crate::extractor::sites::request_text(
                    ctx,
                    url.trim(),
                    &[],
                    "Audiodraft entry",
                )?;
                let player_entry_id = PLAY_AUDIO_RE
                    .captures(&page)
                    .and_then(|captures| captures.get(1))
                    .map(|value| value.as_str().to_string())
                    .ok_or_else(|| {
                        Error::NoMedia(format!(
                            "Audiodraft entry {id} has no playAudio() player id"
                        ))
                    })?;
                (player_entry_id, url.to_string())
            }
        };

        let data = post_player_info(ctx, &player_entry_id)?;
        parse_player(&data, &webpage_url)
    }
}

/// Match both upstream URL shapes.
fn target(input: &str) -> Option<Target> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !crate::extractor::sites::host_ends_with(&parsed, "audiodraft.com") {
        return None;
    }
    // `https://{sub}.audiodraft.com/entry/{id}`
    let segments = path_segments(&parsed);
    if segments.len() == 2 && segments[0] == "entry" {
        let id = &segments[1];
        if !id.is_empty() && id.chars().all(|ch| ch.is_ascii_digit()) {
            return Some(Target::EntryPage(id.clone()));
        }
        return None;
    }

    // `https://www.audiodraft.com/contests/{slug}#entries&eid={id}`
    if host_is(&parsed, "audiodraft.com")
        && parsed.path().starts_with("/contests/")
        && parsed.path().len() > "/contests/".len()
    {
        let fragment = parsed.fragment().unwrap_or_default();
        if let Some(captures) = EID_RE.captures(fragment) {
            if let Some(value) = captures.get(1) {
                return Some(Target::PlayerId(value.as_str().to_string()));
            }
        }
    }
    None
}

fn post_player_info(ctx: &Ctx, player_entry_id: &str) -> Result<Value, Error> {
    let response = ctx
        .agent
        .post(PLAYER_API)
        .set(
            "Content-Type",
            "application/x-www-form-urlencoded; charset=UTF-8",
        )
        .set("X-Requested-With", "XMLHttpRequest")
        .set("Accept", "application/json")
        .send_string(&format!("id={player_entry_id}"))
        .map_err(|err| {
            Error::NoMedia(format!(
                "Audiodraft player request for {player_entry_id} failed: {err}"
            ))
        })?;
    let text = response
        .into_string()
        .map_err(|err| Error::NoMedia(format!("Audiodraft returned no body: {err}")))?;
    serde_json::from_str(&text)
        .map_err(|err| Error::NoMedia(format!("Audiodraft returned unexpected JSON: {err}")))
}

/// Map the player API response onto `Info`.
pub fn parse_player(data: &Value, webpage_url: &str) -> Result<Info, Error> {
    let id = text_at(data, &["entry_id"])
        .ok_or_else(|| Error::NoMedia("Audiodraft player response has no entry_id".to_string()))?;
    let media_url = text_at(data, &["path"])
        .filter(|url| url.starts_with("http"))
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "Audiodraft entry {id} has no audio path (it may have been removed)"
            ))
        })?;
    let ext = media_ext(&media_url, "mp3");

    let format = Format {
        format_id: ext.clone(),
        url: media_url,
        ext: ext.clone(),
        protocol: "https".into(),
        vcodec: Some("none".into()),
        acodec: Some(audio_codec(&ext)),
        ..Default::default()
    };

    let mut info = Info::new("audiodraft", webpage_url);
    info.id = id;
    info.title = text_at(data, &["entry_title"]).unwrap_or_else(|| "Audiodraft entry".into());
    info.uploader = text_at(data, &["designer_name"]);
    info.ext = Some(ext);
    info.formats = vec![format];
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYER: &str = r#"{
      "path": "https://s3-eu-west-1.amazonaws.com/audiodraft-public/c/0/123/ec/13512_bcfhjruz.mp3?AWSAccessKeyId=AKIAI7S6WU7ILQRPV2FA&Expires=1796896247&Signature=glNv6HR%2FUArI8wGzwCKWRnUTS2g%3D",
      "entry_id": 9485,
      "designer_name": "unclemaki",
      "designer_id": "13512",
      "entry_number": "5874",
      "entry_title": "Hula Hula Calls",
      "entry_rating": "5",
      "entry_likes": "10",
      "entry_url": "http://nokiatune.audiodraft.com/entry/5874"
    }"#;

    #[test]
    fn url_matching() {
        assert_eq!(
            target("http://nokiatune.audiodraft.com/entry/5874"),
            Some(Target::EntryPage("5874".to_string()))
        );
        assert_eq!(
            target("https://www.audiodraft.com/contests/570-Score-A-Video-Surprise-Us#entries&eid=30138"),
            Some(Target::PlayerId("30138".to_string()))
        );
        assert!(AudiodraftExtractor.suitable("http://vikinggrace.audiodraft.com/entry/501"));
        assert!(!AudiodraftExtractor.suitable("https://www.audiodraft.com/entry/5874x"));
        assert!(!AudiodraftExtractor.suitable("https://www.audiodraft.com/contests/570#entries"));
        assert!(!AudiodraftExtractor.suitable("https://example.com/entry/5874"));
    }

    #[test]
    fn finds_player_id_in_page() {
        let page = "<script>playAudio('player_entry_9485');</script>";
        assert_eq!(
            PLAY_AUDIO_RE
                .captures(page)
                .and_then(|captures| captures.get(1))
                .map(|value| value.as_str()),
            Some("player_entry_9485")
        );
    }

    #[test]
    fn parses_player_response() {
        let data: Value = serde_json::from_str(PLAYER).unwrap();
        let info = parse_player(&data, "http://nokiatune.audiodraft.com/entry/5874").expect("info");
        assert_eq!(info.id, "9485");
        assert_eq!(info.title, "Hula Hula Calls");
        assert_eq!(info.uploader.as_deref(), Some("unclemaki"));
        assert_eq!(info.formats.len(), 1);
        let format = &info.formats[0];
        assert_eq!(format.ext, "mp3");
        assert_eq!(format.url, "https://s3-eu-west-1.amazonaws.com/audiodraft-public/c/0/123/ec/13512_bcfhjruz.mp3?AWSAccessKeyId=AKIAI7S6WU7ILQRPV2FA&Expires=1796896247&Signature=glNv6HR%2FUArI8wGzwCKWRnUTS2g%3D");
        assert!(format.is_audio_only());
    }

    #[test]
    fn missing_path_is_an_error() {
        let data: Value = serde_json::from_str(r#"{"entry_id": 1}"#).unwrap();
        let err =
            parse_player(&data, "https://www.audiodraft.com/contests/x#entries&eid=1").unwrap_err();
        assert!(err.to_string().contains("no audio path"));
    }
}
