//! archive.org.
//!
//! Ported from `yt_dlp/extractor/archiveorg.py` (`ArchiveOrgIE._real_extract`).
//! Upstream also reads the embeddable player to learn playlist entries and
//! subtitle tracks; here the metadata API (`https://archive.org/metadata/{id}`)
//! is the only request. Files whose names look like media become formats, and a
//! `/details/{id}/{file}` URL selects that one file.

use serde_json::Value;

use crate::extractor::direct::is_audio_ext;
use crate::extractor::{Ctx, Extractor};
use crate::model::{Format, Info};
use crate::Error;

use super::{fetch_json, percent_encode_path, strip_html, text_at, u32_at, u64_at};

const KNOWN_EXTENSIONS: [&str; 22] = [
    "mp4", "m4v", "webm", "mkv", "mov", "ogv", "ogg", "avi", "mpg", "mpeg", "ts", "flv", "3gp",
    "mp3", "m4a", "aac", "opus", "oga", "wav", "flac", "shn", "m4b",
];

pub struct ArchiveOrgExtractor;

impl Extractor for ArchiveOrgExtractor {
    fn key(&self) -> &'static str {
        "archive.org"
    }

    fn suitable(&self, url: &str) -> bool {
        identifier_and_entry(url).is_some()
    }

    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        let (identifier, entry) = identifier_and_entry(url).ok_or_else(|| {
            Error::NoMedia(format!("not an archive.org details/embed URL: {url}"))
        })?;
        let metadata = fetch_json(
            ctx,
            &format!("https://archive.org/metadata/{identifier}"),
            "archive.org metadata API",
        )?;
        parse_metadata(&metadata, &identifier, entry.as_deref(), url)
    }
}

/// `(identifier, optional file)` from `/details/{id}[/{file}]` or `/embed/{id}`.
pub fn identifier_and_entry(input: &str) -> Option<(String, Option<String>)> {
    let parsed = url::Url::parse(input.trim()).ok()?;
    if !super::host_is(&parsed, "archive.org") {
        return None;
    }
    let segments = super::path_segments(&parsed);
    let first = segments.first()?.as_str();
    if first != "details" && first != "embed" {
        return None;
    }
    let identifier = percent_decode(segments.get(1)?);
    if identifier.is_empty() {
        return None;
    }
    let entry = segments
        .get(2..)
        .filter(|rest| !rest.is_empty())
        .map(|rest| rest.join("/"))
        .map(|entry| percent_decode(&entry));
    Some((identifier, entry))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            b'%' if index + 2 < bytes.len() => {
                let hex = &input[index + 1..index + 3];
                if let Ok(value) = u8::from_str_radix(hex, 16) {
                    out.push(value);
                    index += 3;
                } else {
                    out.push(bytes[index]);
                    index += 1;
                }
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn extension_of(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    if stem.is_empty() {
        return None;
    }
    let ext = ext.to_ascii_lowercase();
    KNOWN_EXTENSIONS.contains(&ext.as_str()).then_some(ext)
}

fn description_of(value: Option<&Value>) -> Option<String> {
    let value = value?;
    let text = match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(" "),
        _ => return None,
    };
    let cleaned = strip_html(&text);
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Map an archive.org metadata document onto `Info`.
pub fn parse_metadata(
    metadata: &Value,
    identifier: &str,
    entry: Option<&str>,
    webpage_url: &str,
) -> Result<Info, Error> {
    let meta = metadata
        .get("metadata")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            Error::NoMedia(format!(
                "archive.org item `{identifier}` has no `metadata` object (is it dark or missing?)"
            ))
        })?;
    let effective_identifier = meta
        .get("identifier")
        .and_then(Value::as_str)
        .unwrap_or(identifier);
    let files = metadata
        .get("files")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    let matches_entry = |name: &str, original: Option<&str>| match entry {
        Some(wanted) => name == wanted || original == Some(wanted),
        None => true,
    };

    let mut formats = Vec::new();
    let mut selected_title: Option<String> = None;
    let mut selected_duration: Option<f64> = None;
    let mut thumbnail = None;

    for file in &files {
        let name = file.get("name").and_then(Value::as_str).unwrap_or("");
        if name.is_empty() {
            continue;
        }
        let original = file.get("original").and_then(Value::as_str);
        let format_name = file.get("format").and_then(Value::as_str).unwrap_or("");
        let url = format!(
            "https://archive.org/download/{effective_identifier}/{}",
            percent_encode_path(name)
        );

        if format_name == "Thumbnail" {
            if thumbnail.is_none() && matches_entry(name, original) {
                thumbnail = Some(url);
            }
            continue;
        }

        if !matches_entry(name, original) {
            continue;
        }
        let Some(ext) = extension_of(name) else {
            continue;
        };
        if file
            .get("private")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            continue;
        }

        let audio_only = is_audio_ext(&ext);
        formats.push(Format {
            format_id: name.to_string(),
            url,
            ext: ext.clone(),
            protocol: "https".into(),
            vcodec: audio_only.then(|| "none".to_string()),
            acodec: audio_only.then(|| ext.clone()),
            width: u32_at(file, &["width"]),
            height: u32_at(file, &["height"]),
            filesize: u64_at(file, &["size"]),
            format_note: (!format_name.is_empty()).then(|| format_name.to_string()),
            ..Default::default()
        });

        if selected_title.is_none() {
            selected_title = text_at(file, &["title"]).or_else(|| {
                let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
                Some(stem.to_string())
            });
        }
        if selected_duration.is_none() {
            selected_duration = file
                .get("length")
                .and_then(Value::as_str)
                .and_then(super::parse_duration)
                .or_else(|| super::f64_at(file, &["length"]));
        }
    }

    if formats.is_empty() {
        let what = entry
            .map(|entry| format!("file `{entry}`"))
            .unwrap_or_else(|| "any playable file".to_string());
        return Err(Error::NoMedia(format!(
            "archive.org item `{identifier}` has no downloadable media for {what}"
        )));
    }

    formats.sort_by(|a, b| {
        let key = |format: &Format| {
            (
                if format.has_video() { 0u8 } else { 1u8 },
                std::cmp::Reverse(format.height.unwrap_or(0)),
                std::cmp::Reverse((format.tbr.unwrap_or(0.0) * 100.0) as i64),
            )
        };
        key(a).cmp(&key(b))
    });

    let creator = meta.get("creator").and_then(|value| match value {
        Value::String(text) => Some(text.clone()),
        Value::Array(items) => items
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .first()
            .map(|text| (*text).to_string()),
        _ => None,
    });

    let mut info = Info::new("archive.org", webpage_url);
    info.id = match entry {
        Some(entry) => format!("{effective_identifier}/{entry}"),
        None => effective_identifier.to_string(),
    };
    info.title = selected_title
        .filter(|_| entry.is_some())
        .or_else(|| text_at(metadata, &["metadata", "title"]))
        .unwrap_or_else(|| effective_identifier.to_string());
    info.description = description_of(metadata.get("metadata").and_then(|m| m.get("description")));
    info.uploader = text_at(metadata, &["metadata", "uploader"])
        .or_else(|| text_at(metadata, &["metadata", "adder"]))
        .or(creator);
    info.duration = selected_duration;
    info.thumbnail = thumbnail;
    info.ext = formats.first().map(|format| format.ext.clone());
    info.formats = formats;
    Ok(info)
}

#[cfg(test)]
mod tests {
    use super::*;

    const METADATA: &str = r#"{
      "metadata": {
        "identifier": "Cops1922",
        "title": "Buster Keaton's \"Cops\" (1922)",
        "description": "A <b>fixture</b> description",
        "uploader": "fixture@archive.org",
        "creator": ["Fixture Studio"]
      },
      "files": [
        {"name": "Cops-v2.mp4", "format": "h.264", "size": "12345678", "length": "1091.96", "width": "640", "height": "480", "source": "original"},
        {"name": "Cops-v2.ogv", "format": "Ogg Video", "size": "999", "length": "1091.96", "width": "320", "height": "240"},
        {"name": "Cops-v2.mp3", "format": "VBR MP3", "size": "555", "length": "5:00"},
        {"name": "Cops-v2.mp4.jpg", "format": "Thumbnail", "size": "321"},
        {"name": "notes.txt", "format": "Text", "size": "12"}
      ]
    }"#;

    #[test]
    fn urls() {
        assert_eq!(
            identifier_and_entry("https://archive.org/details/Cops1922"),
            Some(("Cops1922".into(), None))
        );
        assert_eq!(
            identifier_and_entry("https://archive.org/details/Election_Ads/Commercial-JFK.mpg"),
            Some(("Election_Ads".into(), Some("Commercial-JFK.mpg".into())))
        );
        assert_eq!(
            identifier_and_entry("https://archive.org/embed/Cops1922"),
            Some(("Cops1922".into(), None))
        );
        assert_eq!(
            identifier_and_entry("https://example.com/details/Cops1922"),
            None
        );
    }

    #[test]
    fn metadata_parses_files() {
        let metadata: Value = serde_json::from_str(METADATA).unwrap();
        let info = parse_metadata(
            &metadata,
            "Cops1922",
            None,
            "https://archive.org/details/Cops1922",
        )
        .expect("info");
        assert_eq!(info.title, "Buster Keaton's \"Cops\" (1922)");
        assert_eq!(info.uploader.as_deref(), Some("fixture@archive.org"));
        assert_eq!(info.description.as_deref(), Some("A fixture description"));
        assert_eq!(info.duration, Some(1091.96));
        assert_eq!(
            info.thumbnail.as_deref(),
            Some("https://archive.org/download/Cops1922/Cops-v2.mp4.jpg")
        );
        assert_eq!(info.formats.len(), 3);
        assert_eq!(info.formats[0].ext, "mp4");
        assert_eq!(info.formats[0].height, Some(480));
        assert_eq!(info.formats[0].filesize, Some(12_345_678));
        let audio = info.formats.iter().find(|f| f.ext == "mp3").unwrap();
        assert!(audio.is_audio_only());
        assert_eq!(audio.acodec.as_deref(), Some("mp3"));
    }

    #[test]
    fn entry_filters_to_one_file() {
        let metadata: Value = serde_json::from_str(METADATA).unwrap();
        let info = parse_metadata(
            &metadata,
            "Cops1922",
            Some("Cops-v2.mp3"),
            "https://archive.org/details/Cops1922/Cops-v2.mp3",
        )
        .expect("info");
        assert_eq!(info.id, "Cops1922/Cops-v2.mp3");
        assert_eq!(info.formats.len(), 1);
        assert!(info.formats[0].is_audio_only());
    }
}
