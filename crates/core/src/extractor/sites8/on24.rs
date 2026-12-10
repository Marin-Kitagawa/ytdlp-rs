//! ON24 event consoles.
//!
//! Ported from `yt_dlp/extractor/on24.py` (`On24IE._real_extract`): the event
//! descriptor comes from `EventConsoleCachedServlet` and media URLs are joined
//! against `https://event.on24.com/media/news/corporatevideo/events/`.
//!
//! Only the `fhvideo1` (MP4) and `audio` (WAV) codes are mapped, matching
//! upstream. Other entries in `mediaUrlInfo` are slides, documents, polls and
//! lobby music, not the event recording.

use serde_json::Value;

use crate::extractor::sites::{host_is, path_segments, text_at};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::fetch_json;

const API_URL: &str = "https://event.on24.com/apic/utilApp/EventConsoleCachedServlet";
const MEDIA_BASE: &str = "https://event.on24.com/media/news/corporatevideo/events/";

pub struct On24Extractor;

impl Extractor for On24Extractor {
    fn key(&self) -> &'static str {
        "on24"
    }

    fn suitable(&self, url: &str) -> bool {
        event_ref(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (event_id, event_key) = event_ref(url)
            .ok_or_else(|| Error::NoMedia(format!("not an ON24 event URL: {url}")))?;
        let api_url = format!(
            "{API_URL}?eventId={event_id}&displayProfile=player&key={event_key}&contentType=A"
        );
        let data = fetch_json(ctx, &api_url, "ON24 event console")?;
        parse_event(&data, &event_id, &event_key)
    }
}

/// Extract the `eventid`/`key` pair from any of the URL shapes upstream lists:
///
/// - `/wcc/r/{eventid}/{key}`
/// - `/eventRegistration/console/EventConsoleApollo.jsp?...&eventid=..&key=..`
/// - `/eventRegistration/console/apollox/mainEvent?...&eventid=..&key=..`
/// - `/eventRegistration/EventLobbyServlet/?...&eventid=..&key=..`
pub fn event_ref(input: &str) -> Option<(String, String)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !host_is(&parsed, "event.on24.com") {
        return None;
    }
    let segments = path_segments(&parsed);
    if segments.len() == 4
        && segments[0].eq_ignore_ascii_case("wcc")
        && segments[1].eq_ignore_ascii_case("r")
        && is_event_id(&segments[2])
        && is_event_key(&segments[3])
    {
        return Some((segments[2].clone(), segments[3].clone()));
    }

    let path = parsed.path();
    let console = path.starts_with("/eventRegistration/console")
        || path.starts_with("/eventRegistration/EventLobbyServlet");
    if !console {
        return None;
    }

    let mut event_id = None;
    let mut event_key = None;
    for (name, value) in parsed.query_pairs() {
        match name.as_ref() {
            "eventid" if is_event_id(&value) => event_id = Some(value.into_owned()),
            "key" if is_event_key(&value) => event_key = Some(value.into_owned()),
            _ => {}
        }
    }
    Some((event_id?, event_key?))
}

fn is_event_id(value: &str) -> bool {
    value.len() == 7 && value.chars().all(|ch| ch.is_ascii_digit())
}

fn is_event_key(value: &str) -> bool {
    value.len() == 32 && value.chars().all(|ch| ch.is_ascii_hexdigit())
}

/// Map the console JSON onto `Info`.
pub fn parse_event(data: &Value, fallback_id: &str, event_key: &str) -> Result<Info, Error> {
    let event_id = text_at(data, &["presentationLogInfo", "eventid"])
        .unwrap_or_else(|| fallback_id.to_string());
    let canonical = format!("https://event.on24.com/wcc/r/{event_id}/{event_key}");

    let mut info = Info::new("on24", &canonical);
    info.id = event_id;
    info.title = text_at(data, &["description"])
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| format!("ON24 event {fallback_id}"));

    let language = text_at(data, &["localelanguagecode"]);
    let mut formats = Vec::new();
    for media in data
        .get("mediaUrlInfo")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(raw_url) = text_at(media, &["url"]).filter(|url| !url.trim().is_empty()) else {
            continue;
        };
        // `urljoin` accepts both relative paths and absolute CDN URLs.
        let Some(url) = url::Url::parse(MEDIA_BASE)
            .ok()
            .and_then(|base| base.join(raw_url.trim()).ok())
            .map(|url| url.to_string())
        else {
            continue;
        };
        match text_at(media, &["code"]).as_deref() {
            Some("fhvideo1") => formats.push(Format {
                format_id: "video".into(),
                url,
                ext: "mp4".into(),
                protocol: "https".into(),
                vcodec: Some("avc1.640020".into()),
                acodec: Some("mp4a.40.2".into()),
                language: language.clone(),
                ..Default::default()
            }),
            Some("audio") => formats.push(Format {
                format_id: "audio".into(),
                url,
                ext: "wav".into(),
                protocol: "https".into(),
                vcodec: Some("none".into()),
                acodec: Some("wav".into()),
                language: language.clone(),
                ..Default::default()
            }),
            _ => {}
        }
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "ON24 event {fallback_id} exposes no fhvideo1/audio recording"
        )));
    }
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

/// Read the API response lazily for callers that already have the page.
#[cfg(test)]
pub(crate) fn parse_body(body: &str, event_id: &str, key: &str) -> Result<Info, Error> {
    let data: Value = serde_json::from_str(body)
        .map_err(|err| Error::NoMedia(format!("ON24: unexpected JSON: {err}")))?;
    parse_event(&data, event_id, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = r#"{
      "description": "Coding Skills for Network Engineers ",
      "localelanguagecode": "en",
      "registrantcount": 187,
      "presentationLogInfo": {"eventid": 4843671},
      "session": {"startdate": 1743180300000},
      "mediaUrlInfo": [
        {"url": "48/43/67/1/rt/1_fhvideo1_1743194492906.mp4", "code": "fhvideo1"},
        {"url": "https://cdn.example.test/talk.wav", "code": "audio"},
        {"url": "48/43/67/1/rt/1/slide/1.jpg", "code": "slide"},
        {"url": "", "code": "audio"}
      ]
    }"#;

    #[test]
    fn url_matrix() {
        assert!(On24Extractor
            .suitable("https://event.on24.com/wcc/r/2197467/5DF57BE53237F36A43B478DD36277A84"));
        assert!(On24Extractor.suitable(
            "https://event.on24.com/eventRegistration/console/EventConsoleApollo.jsp?uimode=nextgeneration&eventid=2197467&sessionid=1&key=5DF57BE53237F36A43B478DD36277A84"
        ));
        assert!(On24Extractor.suitable(
            "https://event.on24.com/eventRegistration/EventLobbyServlet?target=reg20.jsp&eventid=3543176&key=BC0F6B968B67C34B50D461D40FDB3E18&groupId=3143628"
        ));
        assert!(!On24Extractor.suitable(
            "https://event.on24.com/eventRegistration/console/EventConsoleApollo.jsp?eventid=123&key=5DF57BE53237F36A43B478DD36277A84"
        ));
        assert!(!On24Extractor
            .suitable("https://www.on24.com/wcc/r/2197467/5DF57BE53237F36A43B478DD36277A84"));
        assert!(!On24Extractor.suitable("https://event.on24.com/wcc/r/2197467/short"));
    }

    #[test]
    fn parses_media_codes() {
        let data: Value = serde_json::from_str(FIXTURE).unwrap();
        let info = parse_event(&data, "4843671", "4EAC9B5C564CC98FF29E619B06A2F743").unwrap();
        assert_eq!(info.id, "4843671");
        assert_eq!(info.title, "Coding Skills for Network Engineers");
        assert_eq!(info.formats.len(), 2);
        assert_eq!(
            info.webpage_url,
            "https://event.on24.com/wcc/r/4843671/4EAC9B5C564CC98FF29E619B06A2F743"
        );
        let video = info
            .formats
            .iter()
            .find(|format| format.format_id == "video")
            .unwrap();
        assert_eq!(
            video.url,
            "https://event.on24.com/media/news/corporatevideo/events/48/43/67/1/rt/1_fhvideo1_1743194492906.mp4"
        );
        assert_eq!(video.vcodec.as_deref(), Some("avc1.640020"));
        let audio = info
            .formats
            .iter()
            .find(|format| format.format_id == "audio")
            .unwrap();
        assert_eq!(audio.ext, "wav");
        assert_eq!(audio.vcodec.as_deref(), Some("none"));
    }

    #[test]
    fn body_wrapper_reports_bad_json() {
        assert!(parse_body("not json", "1", "x").is_err());
    }
}
