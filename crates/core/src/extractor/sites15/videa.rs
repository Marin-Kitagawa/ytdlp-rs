//! Videa.hu and Videakid.hu.
//!
//! Ported from `yt_dlp/extractor/videa.py` (`VideaIE._real_extract`). The
//! player endpoint protects its XML with a static-key nonce shuffle: `_xt` on
//! the player page is split in half, permuted through `_STATIC_SECRET`, and the
//! first 16 characters become the `_t` request token. Responses may be plain
//! XML or base64 + RC4 keyed with the second half of the token, a random seed
//! and the `x-videa-xs` response header. All of that is deterministic and is
//! reproduced here; no JavaScript runs.
//!
//! Formats come from `<video_sources>`; the per-source `hash_value_*` is added
//! as `md5` together with `expires`, exactly as upstream does.

use std::time::{SystemTime, UNIX_EPOCH};

use once_cell::sync::Lazy;
use regex::Regex;

use crate::extractor::sites::{host_is, html_unescape, path_segments};
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{get_text, query_param};

const STATIC_SECRET: &str = "xHb0ZvME5q8CBcoQi6AngerDu3FGO9fkUlwPmLVY_RTzj2hJIS4NasXWKy1td7p";

static NONCE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r#"_xt\s*=\s*"([^"]+)""#).expect("videa nonce regex"));
static VIDEO_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<video(?:\s[^>]*)?>(.*?)</video>").expect("videa video regex"));
static TITLE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<title>(.*?)</title>").expect("videa title regex"));
static POSTER_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<poster_src>(.*?)</poster_src>").expect("videa poster regex"));
static DURATION_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?s)<duration>(.*?)</duration>").expect("videa duration regex"));
static SOURCES_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)<video_sources[^>]*>(.*?)</video_sources>").expect("videa sources regex")
});
static SOURCE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)<video_source([^>]*)>(.*?)</video_source>").expect("videa source regex")
});
static HASHES_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?s)<hash_values[^>]*>(.*?)</hash_values>").expect("videa hash regex")
});
static IFRAME_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r#"(?is)<iframe[^>]+src=["'](/player\?[^"']+)["']"#).expect("videa iframe regex")
});

pub struct VideaExtractor;

impl Extractor for VideaExtractor {
    fn key(&self) -> &'static str {
        "videa"
    }

    fn suitable(&self, url: &str) -> bool {
        video_id(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let video_id =
            video_id(url).ok_or_else(|| Error::NoMedia(format!("not a Videa URL: {url}")))?;

        // Player-only URLs (including videakid.hu/player/v/...) are fetched in
        // the canonical videa.hu query form; the bare URL form 404s.
        let player_url = if is_player_url(url) {
            format!("https://videa.hu/player?v={video_id}")
        } else {
            let page = get_text(ctx, url, &[], "Videa video page")?;
            player_url(&page, &video_id)
        };

        let player_page = get_text(ctx, &player_url, &[], "Videa player page")?;
        let nonce = NONCE_RE
            .captures(&player_page)
            .and_then(|captures| captures.get(1))
            .map(|value| value.as_str().to_string())
            .ok_or_else(|| {
                Error::NoMedia(format!("Videa player for {video_id} has no `_xt` nonce"))
            })?;
        let token = transform_nonce(&nonce)?;

        let seed = random_seed();
        let mut xml_url = url::Url::parse("https://videa.hu/player/xml")
            .map_err(|err| Error::NoMedia(format!("bad Videa XML endpoint: {err}")))?;
        xml_url
            .query_pairs_mut()
            .append_pair("v", &video_id)
            .append_pair("_s", &seed)
            .append_pair("_t", &token[..16]);

        let response = ctx
            .agent
            .get(xml_url.as_str())
            .call()
            .map_err(|err| Error::NoMedia(format!("Videa XML request failed: {err}")))?;
        let xs = response.header("x-videa-xs").map(str::to_string);
        let body = response
            .into_string()
            .map_err(|err| Error::NoMedia(format!("Videa XML body could not be read: {err}")))?;

        let xml = if body.starts_with("<?xml") {
            body
        } else {
            let xs = xs.ok_or_else(|| {
                Error::NoMedia("Videa XML response has no `x-videa-xs`".to_string())
            })?;
            let key = format!("{}{}{}", &token[16..], seed, xs);
            let cipher = base64_decode(&body)
                .ok_or_else(|| Error::NoMedia("Videa XML body is not valid base64".to_string()))?;
            String::from_utf8(rc4(&cipher, key.as_bytes()))
                .map_err(|err| Error::NoMedia(format!("Videa XML is not UTF-8: {err}")))?
        };
        parse_xml(&xml, &video_id, url)
    }
}

/// Id from the URL shapes upstream accepts:
/// `/videok/.../slug-{id}`, `/player?v={id}`, `/player/v/{id}` and
/// `/videojs_player?...v={id}` on videa.hu / videakid.hu.
pub fn video_id(input: &str) -> Option<String> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !(host_is(&parsed, "videa.hu") || host_is(&parsed, "videakid.hu")) {
        return None;
    }
    let segments = path_segments(&parsed);
    let first = segments.first()?.as_str();
    if first == "videok" {
        let last = segments.last()?;
        let (_, id) = last.rsplit_once('-')?;
        return (!id.is_empty()).then_some(id.to_string());
    }
    if first == "player" || first == "videojs_player" {
        if segments.get(1).map(String::as_str) == Some("v") {
            return segments.get(2).cloned();
        }
        return query_param(input, "v");
    }
    None
}

fn is_player_url(input: &str) -> bool {
    let Ok(parsed) = url::Url::parse(input.trim()) else {
        return false;
    };
    matches!(
        path_segments(&parsed).first().map(String::as_str),
        Some("player") | Some("videojs_player")
    )
}

/// Find the canonical player URL in the video page. Upstream reads the iframe;
/// current pages also publish `og:video:url`, which is preferred here, and the
/// player URL is derivable from the id as a last resort.
fn player_url(page: &str, video_id: &str) -> String {
    if let Some(captures) = IFRAME_RE.captures(page) {
        if let Some(src) = captures.get(1) {
            return absolute_player_url(src.as_str());
        }
    }
    if let Some(url) = super::meta_content(page, "og:video:url")
        .filter(|url| url.contains("/player?"))
        .or_else(|| {
            super::meta_content(page, "og:video:secure_url").filter(|url| url.contains("/player?"))
        })
    {
        return absolute_player_url(&url);
    }
    format!("https://videa.hu/player?v={video_id}")
}

fn absolute_player_url(url: &str) -> String {
    let url = url.trim();
    if let Some(rest) = url.strip_prefix("//") {
        format!("https://{rest}")
    } else if url.starts_with('/') {
        format!("https://videa.hu{url}")
    } else {
        url.to_string()
    }
}

/// Reverse the `_xt` shuffle: for each of the first 32 characters, look up its
/// position in the static secret and take a (Python-style negative-indexed)
/// character from the second half.
pub fn transform_nonce(nonce: &str) -> Result<String, Error> {
    let chars: Vec<char> = nonce.chars().collect();
    if chars.len() < 64 {
        return Err(Error::NoMedia(format!(
            "Videa nonce is too short ({} characters)",
            chars.len()
        )));
    }
    let left = &chars[..32];
    let right = &chars[32..];
    let secret: Vec<char> = STATIC_SECRET.chars().collect();
    if right.len() != 32 {
        return Err(Error::NoMedia(
            "Videa nonce second half is not 32 characters".to_string(),
        ));
    }
    let mut output = String::with_capacity(32);
    for (index, ch) in left.iter().enumerate() {
        let position = secret
            .iter()
            .position(|candidate| candidate == ch)
            .ok_or_else(|| {
                Error::NoMedia(format!("Videa nonce character `{ch}` is not in the secret"))
            })?;
        let mut offset = index as i64 - (position as i64 - 31);
        offset = ((offset % 32) + 32) % 32;
        output.push(right[offset as usize]);
    }
    Ok(output)
}

/// Eight alphanumeric characters. Upstream uses `random.choices`; the value is
/// only a cache-buster that participates in the RC4 key, so a time-seeded
/// generator is enough.
fn random_seed() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos() as u64)
        .unwrap_or(0);
    let mut state = nanos ^ (std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    (0..8)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ALPHABET[(state % ALPHABET.len() as u64) as usize] as char
        })
        .collect()
}

fn rc4(cipher: &[u8], key: &[u8]) -> Vec<u8> {
    let mut state: [u8; 256] = [0; 256];
    for (index, slot) in state.iter_mut().enumerate() {
        *slot = index as u8;
    }
    let mut j = 0u8;
    for i in 0..256 {
        j = j.wrapping_add(state[i]).wrapping_add(key[i % key.len()]);
        state.swap(i, j as usize);
    }
    let (mut i, mut j) = (0u8, 0u8);
    let mut output = Vec::with_capacity(cipher.len());
    for byte in cipher {
        i = i.wrapping_add(1);
        j = j.wrapping_add(state[i as usize]);
        state.swap(i as usize, j as usize);
        let k = state[(state[i as usize].wrapping_add(state[j as usize])) as usize];
        output.push(byte ^ k);
    }
    output
}

fn base64_decode(input: &str) -> Option<Vec<u8>> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let mut output = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() || byte == b'=' {
            continue;
        }
        let value = value(byte)?;
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            output.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(output)
}

/// Parse the decrypted player XML into an info dict.
pub fn parse_xml(xml: &str, video_id: &str, webpage_url: &str) -> Result<Info, Error> {
    let video = VIDEO_RE
        .captures(xml)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str())
        .ok_or_else(|| Error::NoMedia(format!("Videa XML for {video_id} has no `<video>`")))?;

    let title = TITLE_RE
        .captures(video)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()).trim().to_string())
        .filter(|title| !title.is_empty())
        .ok_or_else(|| Error::NoMedia(format!("Videa XML for {video_id} has no title")))?;

    let sources = SOURCES_RE
        .captures(xml)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str())
        .ok_or_else(|| Error::NoMedia(format!("Videa XML for {video_id} has no sources")))?;
    let hashes = HASHES_RE
        .captures(xml)
        .and_then(|captures| captures.get(1))
        .map(|value| value.as_str())
        .unwrap_or("");

    let mut formats = Vec::new();
    for captures in SOURCE_RE.captures_iter(sources) {
        let attributes = captures.get(1).map(|value| value.as_str()).unwrap_or("");
        let raw_url = captures
            .get(2)
            .map(|value| html_unescape(value.as_str()).trim().to_string())
            .unwrap_or_default();
        let Some(name) = xml_attribute(attributes, "name") else {
            continue;
        };
        if raw_url.is_empty() {
            continue;
        }
        let url = if let Some(rest) = raw_url.strip_prefix("//") {
            format!("https://{rest}")
        } else {
            raw_url
        };
        let exp = xml_attribute(attributes, "exp");
        let hash = xml_element(hashes, &format!("hash_value_{name}"));
        let url = match (hash, exp) {
            (Some(hash), Some(exp)) => update_query(&url, &[("md5", &hash), ("expires", &exp)]),
            _ => url,
        };
        let mimetype = xml_attribute(attributes, "mimetype").unwrap_or_default();
        let (vcodec, acodec) = match xml_attribute(attributes, "codecs") {
            Some(codecs) => parse_codecs(&codecs),
            None => (None, None),
        };
        formats.push(Format {
            format_id: name,
            url,
            ext: mimetype_ext(&mimetype),
            protocol: "https".into(),
            vcodec,
            acodec,
            width: xml_attribute(attributes, "width").and_then(|value| value.parse().ok()),
            height: xml_attribute(attributes, "height").and_then(|value| value.parse().ok()),
            ..Default::default()
        });
    }

    if formats.is_empty() {
        return Err(Error::NoMedia(format!(
            "Videa XML for {video_id} lists no video sources"
        )));
    }

    let thumbnail = POSTER_RE
        .captures(video)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()).trim().to_string())
        .filter(|url| !url.is_empty())
        .map(|url| {
            if let Some(rest) = url.strip_prefix("//") {
                format!("https://{rest}")
            } else {
                url
            }
        });
    let duration = DURATION_RE
        .captures(video)
        .and_then(|captures| captures.get(1))
        .and_then(|value| value.as_str().trim().parse::<f64>().ok());

    let mut info = Info::new("videa", webpage_url);
    info.id = video_id.to_string();
    info.title = title;
    info.duration = duration;
    info.thumbnail = thumbnail;
    info.ext = Some("mp4".into());
    info.formats = formats;
    Ok(info)
}

fn xml_attribute(attributes: &str, name: &str) -> Option<String> {
    let pattern = format!(r#"(?s)\b{}\s*=\s*"([^"]*)""#, regex::escape(name));
    Regex::new(&pattern)
        .ok()?
        .captures(attributes)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()))
}

fn xml_element(fragment: &str, name: &str) -> Option<String> {
    let pattern = format!(
        r"(?s)<{}>(.*?)</{}>",
        regex::escape(name),
        regex::escape(name)
    );
    Regex::new(&pattern)
        .ok()?
        .captures(fragment)
        .and_then(|captures| captures.get(1))
        .map(|value| html_unescape(value.as_str()).trim().to_string())
        .filter(|value| !value.is_empty())
}

fn update_query(url: &str, params: &[(&str, &str)]) -> String {
    let Ok(mut parsed) = url::Url::parse(url) else {
        return url.to_string();
    };
    let existing: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(name, _)| !params.iter().any(|(key, _)| name == key))
        .map(|(name, value)| (name.into_owned(), value.into_owned()))
        .collect();
    {
        let mut pairs = parsed.query_pairs_mut();
        pairs.clear();
        pairs.extend_pairs(existing);
        for (key, value) in params {
            pairs.append_pair(key, value);
        }
    }
    parsed.to_string()
}

fn mimetype_ext(mimetype: &str) -> String {
    match mimetype {
        "video/mp4" => "mp4",
        "video/webm" => "webm",
        "video/x-flv" => "flv",
        "audio/mp4" => "m4a",
        _ => "mp4",
    }
    .to_string()
}

fn parse_codecs(codecs: &str) -> (Option<String>, Option<String>) {
    let parts: Vec<&str> = codecs
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect();
    let audio_prefixes = [
        "mp4a", "opus", "vorbis", "ac-3", "ec-3", "flac", "mp3", "aac",
    ];
    let is_audio = |codec: &str| {
        audio_prefixes
            .iter()
            .any(|prefix| codec.to_ascii_lowercase().starts_with(prefix))
    };
    match parts.as_slice() {
        [video, audio] => {
            if is_audio(video) {
                (Some(audio.to_string()), Some(video.to_string()))
            } else {
                (Some(video.to_string()), Some(audio.to_string()))
            }
        }
        [only] => {
            if is_audio(only) {
                (Some("none".into()), Some(only.to_string()))
            } else {
                (Some(only.to_string()), None)
            }
        }
        _ => (None, None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0" encoding="UTF-8" ?>
<videa_video>
  <video autoplay="0" outside="1" start="0" is_hls="0">
    <vcode>8YfIAjxwWGwT8HVQ</vcode>
    <title>Az őrült kígyász 285 kígyót enged szabadon</title>
    <is_adult_content>0</is_adult_content>
    <duration>21</duration>
    <poster_src>//videa.hu/static/still/1.0.5.1007274.1204470.3</poster_src>
  </video>
    <video_sources cache_id="" exp="1796927349">
      <video_source name="360p" mimetype="video/mp4" codecs="avc1.4d401e, mp4a.40.2" width="640" height="360" exp="1796927349">//videa.hu/static/360p/5.1007274.1204470.1.0.1.1</video_source>
      <video_source name="720p" mimetype="video/webm" codecs="vp9, opus" width="1280" height="720" exp="1796927349">//videa.hu/static/w720p/5.1007274.1204470.1.0.1.1</video_source>
    </video_sources>
    <hash_values>
      <hash_value_360p>o9jMF9ZtJvuW-0c_FS8KEw</hash_value_360p>
      <hash_value_720p>jJuproCaTvcnMpp3BYYp4g</hash_value_720p>
    </hash_values>
  <related><video><title>other</title><duration>55</duration></video></related>
</videa_video>"#;

    #[test]
    fn url_matching() {
        for url in [
            "http://videa.hu/videok/allatok/az-orult-kigyasz-285-kigyot-kigyo-8YfIAjxwWGwT8HVQ",
            "http://videa.hu/videok/origo/jarmuvek/supercars-elozes-jAHDWfWSJH5XuFhH",
            "http://videa.hu/player?v=8YfIAjxwWGwT8HVQ",
            "http://videa.hu/player/v/8YfIAjxwWGwT8HVQ?autoplay=1",
            "https://videakid.hu/videok/origo/jarmuvek/supercars-elozes-jAHDWfWSJH5XuFhH",
            "https://videakid.hu/player?v=8YfIAjxwWGwT8HVQ",
        ] {
            assert!(VideaExtractor.suitable(url), "{url}");
        }
        for url in [
            "https://videa.hu/",
            "https://videa.hu/videok/allatok/nohyphen",
            "https://videa.hu/player",
            "https://example.com/videok/a-b",
        ] {
            assert!(!VideaExtractor.suitable(url), "{url}");
        }
    }

    #[test]
    fn nonce_transform_matches_the_known_vector() {
        let nonce = "QEkw99l9QDCgBekPnPwkujRl4sOUSTR7r6k0zskvtjoPufUxbND7EF24Uvcj43FX";
        assert_eq!(
            transform_nonce(nonce).unwrap(),
            "bvkrkvzjUNF2X4UP4fx7jtuFs03coDE6"
        );
        assert!(transform_nonce("short").is_err());
    }

    #[test]
    fn parses_sources_hashes_and_codecs() {
        let info = parse_xml(
            XML,
            "8YfIAjxwWGwT8HVQ",
            "https://videa.hu/videok/allatok/az-orult-kigyasz-285-kigyot-kigyo-8YfIAjxwWGwT8HVQ",
        )
        .expect("info");
        assert_eq!(info.id, "8YfIAjxwWGwT8HVQ");
        assert_eq!(info.title, "Az őrült kígyász 285 kígyót enged szabadon");
        assert_eq!(info.duration, Some(21.0));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://videa.hu/static/still/1.0.5.1007274.1204470.3")
        );
        assert_eq!(info.formats.len(), 2);

        let mp4 = &info.formats[0];
        assert_eq!(mp4.format_id, "360p");
        assert_eq!(mp4.ext, "mp4");
        assert_eq!(mp4.vcodec.as_deref(), Some("avc1.4d401e"));
        assert_eq!(mp4.acodec.as_deref(), Some("mp4a.40.2"));
        assert_eq!(mp4.width, Some(640));
        assert_eq!(mp4.height, Some(360));
        assert!(mp4.url.starts_with("https://videa.hu/static/360p/"));
        assert!(mp4.url.contains("md5=o9jMF9ZtJvuW-0c_FS8KEw"));
        assert!(mp4.url.contains("expires=1796927349"));

        let webm = &info.formats[1];
        assert_eq!(webm.ext, "webm");
        assert_eq!(webm.vcodec.as_deref(), Some("vp9"));
        assert_eq!(webm.acodec.as_deref(), Some("opus"));
    }

    #[test]
    fn base64_decoder_handles_padding_and_whitespace() {
        assert_eq!(base64_decode("aGVsbG8=").as_deref(), Some(&b"hello"[..]));
        assert_eq!(
            base64_decode("aGVs\r\nbG8=").as_deref(),
            Some(&b"hello"[..])
        );
        assert!(base64_decode("!!!").is_none());
    }

    #[test]
    fn xml_without_sources_is_an_error() {
        let err = parse_xml(
            "<videa_video><video><title>x</title></video></videa_video>",
            "x",
            "https://videa.hu/player?v=x",
        )
        .unwrap_err();
        assert!(err.to_string().contains("no sources"));
    }
}
