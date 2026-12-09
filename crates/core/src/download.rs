//! Streaming download + optional ffmpeg stream merge.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::http;
use crate::model::{Format, Info};
use crate::selector::Selection;
use crate::Error;

pub const DEFAULT_TEMPLATE: &str = "%(title)s [%(id)s].%(ext)s";

fn sanitize_component(input: &str) -> String {
    let cleaned: String = input
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '\\' | '|' | '?' | '*' | '/' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    cleaned.trim().to_string()
}

fn sanitize(input: &str) -> String {
    let mut out = input.to_string();
    // Windows rejects trailing dots/spaces on a path segment.
    while out.ends_with(' ') || out.ends_with('.') {
        out.pop();
    }
    if out.trim().is_empty() {
        "download".to_string()
    } else {
        out
    }
}

pub fn render_template(template: &str, info: &Info, format: Option<&Format>) -> String {
    let ext = format
        .map(|f| f.ext.clone())
        .or_else(|| info.ext.clone())
        .unwrap_or_else(|| "mp4".into());
    let title = sanitize_component(&info.title);
    let uploader = sanitize_component(info.uploader.as_deref().unwrap_or_default());
    let duration = info.duration.map(|d| format!("{d:.0}")).unwrap_or_default();
    let mut out = template.to_string();
    out = out.replace("%(title)s", &title);
    out = out.replace("%(id)s", &info.id);
    out = out.replace("%(uploader)s", &uploader);
    out = out.replace("%(duration)s", &duration);
    out = out.replace("%(webpage_url)s", &info.webpage_url);
    out = out.replace(
        "%(format_id)s",
        format.map(|f| f.format_id.as_str()).unwrap_or(""),
    );
    out = out.replace("%(ext)s", &ext);
    sanitize(&out)
}

/// Download one format to an explicit path. Returns bytes written.
pub fn download_to(
    format: &Format,
    path: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    if format.url.is_empty() {
        return Err(Error::NoMedia(format!(
            "format {} has no direct URL",
            format.format_id
        )));
    }
    let agent = http::agent();
    // YouTube marks media URLs `rqh=1`: they require a Range request, and a
    // plain GET may stall instead of returning a clean 403.
    if format.url.contains("rqh=1") {
        return download_ranged(&agent, &format.url, path, on_progress);
    }
    let response = match agent.get(&format.url).call() {
        Ok(response) => response,
        Err(ureq::Error::Status(403, _)) => {
            // Other CDNs can still insist on ranges without advertising it.
            return download_ranged(&agent, &format.url, path, on_progress);
        }
        Err(err) => return Err(err.into()),
    };
    let total = response
        .header("content-length")
        .and_then(|v| v.trim().parse::<u64>().ok());

    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = File::create(path)?;
    let mut reader = response.into_reader();
    let mut buffer = vec![0u8; 128 * 1024];
    let mut downloaded: u64 = 0;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        downloaded += read as u64;
        on_progress(downloaded, total);
    }
    file.flush()?;
    Ok(downloaded)
}

/// Container chosen for a merged selection. `mkv` carries anything.
pub fn merge_ext(selection: &Selection) -> String {
    let video = selection
        .video
        .as_ref()
        .map(|f| f.ext.to_ascii_lowercase())
        .unwrap_or_else(|| "mp4".into());
    let audio = selection
        .audio
        .as_ref()
        .map(|f| f.ext.to_ascii_lowercase())
        .unwrap_or_else(|| "m4a".into());
    match (video.as_str(), audio.as_str()) {
        ("mp4", "m4a" | "aac" | "mp4") => "mp4".into(),
        ("webm", "webm" | "opus" | "ogg") => "webm".into(),
        _ => "mkv".into(),
    }
}

/// Best-effort total from `Content-Range: bytes 0-8388607/33947643`.
fn total_from_content_range(value: Option<&str>) -> Option<u64> {
    value?.rsplit_once('/')?.1.trim().parse::<u64>().ok()
}

const RANGE_CHUNK: u64 = 8 * 1024 * 1024;
const RANGE_CHUNK_MIN: u64 = 128 * 1024;

/// Sequential ranged download, for servers that refuse a plain GET.
/// Starts at 8 MiB per request and drops to 128 KiB if the server caps the
/// range (the ANDROID fallback client caps it aggressively).
fn download_ranged(
    agent: &ureq::Agent,
    url: &str,
    path: &Path,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let mut file = File::create(path)?;
    let mut start: u64 = 0;
    let mut total: Option<u64> = None;
    let mut chunk = RANGE_CHUNK;
    let mut buffer = vec![0u8; 128 * 1024];

    loop {
        let end = start.saturating_add(chunk - 1);
        let response = match agent
            .get(url)
            .set("Range", &format!("bytes={start}-{end}"))
            .call()
        {
            Ok(response) => response,
            Err(ureq::Error::Status(403, _)) if chunk > RANGE_CHUNK_MIN => {
                chunk = RANGE_CHUNK_MIN;
                continue;
            }
            Err(ureq::Error::Status(416, _)) => break,
            Err(err) => return Err(err.into()),
        };

        let partial = response.status() == 206;
        if total.is_none() {
            total = total_from_content_range(response.header("content-range"));
        }

        let mut reader = response.into_reader();
        let mut written: u64 = 0;
        loop {
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])?;
            written += read as u64;
        }
        if written == 0 {
            break;
        }
        start += written;
        on_progress(start, total);
        if !partial || written < chunk {
            break;
        }
    }

    file.flush()?;
    Ok(start)
}

fn merge_ffmpeg(inputs: &[PathBuf], output: &Path) -> Result<(), Error> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y");
    for input in inputs {
        cmd.arg("-i").arg(input);
    }
    cmd.arg("-c").arg("copy");
    if output
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("mp4"))
        .unwrap_or(false)
    {
        cmd.arg("-movflags").arg("+faststart");
    }
    cmd.arg(output);

    let result = cmd.output().map_err(|e| {
        Error::Merge(format!(
            "could not run ffmpeg ({e}); install ffmpeg or choose a single-format selector"
        ))
    })?;
    if !result.status.success() {
        return Err(Error::Merge(format!(
            "ffmpeg exited with {}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        )));
    }
    Ok(())
}

/// Download a resolved selection into `out_dir`, merging when needed.
///
/// `on_progress(label, downloaded_bytes, total_bytes)` is called frequently;
/// `total` is `None` when the server does not report a length.
pub fn download_selection<F>(
    selection: &Selection,
    info: &Info,
    out_dir: &Path,
    template: &str,
    on_progress: &mut F,
) -> Result<PathBuf, Error>
where
    F: FnMut(&str, u64, Option<u64>),
{
    let formats = selection.formats();
    if formats.is_empty() {
        return Err(Error::NoMedia(info.webpage_url.clone()));
    }
    fs::create_dir_all(out_dir)?;

    if formats.len() == 1 {
        let format = formats[0];
        let path = out_dir.join(render_template(template, info, Some(format)));
        let label = path.display().to_string();
        download_to(format, &path, &mut |done, total| {
            on_progress(&label, done, total);
        })?;
        return Ok(path);
    }

    let ext = merge_ext(selection);
    let merged = Format {
        ext: ext.clone(),
        format_id: selection.format_id.clone(),
        ..Default::default()
    };
    let final_name = render_template(template, info, Some(&merged));
    let final_path = out_dir.join(&final_name);
    let stem = final_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("media")
        .to_string();

    let mut temps: Vec<PathBuf> = Vec::new();
    for (index, format) in formats.iter().enumerate() {
        let temp = out_dir.join(format!(".{stem}.part{index}.{}", format.ext));
        download_to(format, &temp, &mut |done, total| {
            on_progress(&final_name, done, total);
        })?;
        temps.push(temp);
    }

    match merge_ffmpeg(&temps, &final_path) {
        Ok(()) => {
            for temp in &temps {
                let _ = fs::remove_file(temp);
            }
            Ok(final_path)
        }
        Err(err) => {
            for temp in &temps {
                let _ = fs::remove_file(temp);
            }
            Err(err)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info() -> Info {
        let mut info = Info::new("test", "https://example.test/v/1");
        info.title = "A/B: Test?".into();
        info.id = "abc".into();
        info.ext = Some("mp4".into());
        info
    }

    #[test]
    fn template_tokens_and_sanitization() {
        let out = render_template("%(title)s [%(id)s].%(ext)s", &info(), None);
        assert_eq!(out, "A_B_ Test_ [abc].mp4");
    }

    #[test]
    fn total_from_content_range_reads_the_denominator() {
        assert_eq!(
            total_from_content_range(Some("bytes 0-8388607/33947643")),
            Some(33_947_643)
        );
        assert_eq!(total_from_content_range(Some("bytes 0-1/*")), None);
        assert_eq!(total_from_content_range(None), None);
    }

    #[test]
    fn merge_container_selection() {
        let video = Format {
            ext: "webm".into(),
            vcodec: Some("vp9".into()),
            acodec: Some("none".into()),
            ..Default::default()
        };
        let audio = Format {
            ext: "opus".into(),
            vcodec: Some("none".into()),
            acodec: Some("opus".into()),
            ..Default::default()
        };
        let sel = Selection {
            video: Some(video),
            audio: Some(audio),
            requires_merge: true,
            ..Default::default()
        };
        assert_eq!(merge_ext(&sel), "webm");
    }
}
