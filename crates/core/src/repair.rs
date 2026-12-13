//! Repair a silent, video-only download by adding an audio track.
//!
//! Only the missing audio stream is downloaded; the existing video is remuxed
//! with `ffmpeg -c copy`, so a 10 GiB file costs one audio download and one
//! local rewrite instead of a full re-download. The original file is renamed
//! to `<stem>.silent-backup.<ext>` during the swap and removed only after the
//! repaired file is in place, so a failed remux never destroys the video.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::download::{download_selection, DownloadOptions};
use crate::model::Info;
use crate::selector::resolve;
use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RepairStatus {
    /// Audio was downloaded and muxed into the existing file.
    Repaired,
    /// The file already had an audio stream; nothing was changed.
    AlreadyHasAudio,
}

/// Container kept for the repaired file. Unknown containers become `mkv`,
/// which accepts any copied codec pair.
pub fn output_ext(video_ext: &str) -> &'static str {
    match video_ext.to_ascii_lowercase().as_str() {
        "mp4" => "mp4",
        "m4a" => "m4a",
        "mov" => "mov",
        "webm" => "webm",
        "mkv" => "mkv",
        _ => "mkv",
    }
}

/// Prefer an audio stream that can be copied into the video container.
pub fn audio_selector(container: &str) -> &'static str {
    match container.to_ascii_lowercase().as_str() {
        "webm" => "ba[ext=webm]/ba[acodec=opus]/ba",
        "mp4" | "m4a" | "mov" => "ba[ext=m4a]/ba[acodec=aac]/ba",
        _ => "ba",
    }
}

/// Audio codec for the mux. `copy` keeps the stream untouched; otherwise
/// transcode to the container's native audio codec.
pub fn audio_codec(container: &str, audio_ext: &str) -> &'static str {
    match container.to_ascii_lowercase().as_str() {
        "webm" => match audio_ext.to_ascii_lowercase().as_str() {
            "webm" | "opus" | "ogg" | "oga" | "vorbis" => "copy",
            _ => "libopus",
        },
        "mp4" | "m4a" | "mov" => match audio_ext.to_ascii_lowercase().as_str() {
            "m4a" | "aac" | "mp4" => "copy",
            _ => "aac",
        },
        _ => "copy",
    }
}

/// Download best audio for `info` and mux it into `path`.
///
/// Returns [`RepairStatus::AlreadyHasAudio`] without touching the file when
/// `ffprobe` reports an audio stream. `on_progress` receives the audio
/// download only; remuxing is a local ffmpeg pass.
pub fn repair_file<F>(
    info: &Info,
    path: &Path,
    options: &DownloadOptions,
    on_progress: &mut F,
) -> Result<RepairStatus, Error>
where
    F: FnMut(&str, u64, Option<u64>),
{
    if !path.is_file() {
        return Err(Error::Io(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("file not found: {}", path.display()),
        )));
    }
    if probe_has_audio(path)? {
        return Ok(RepairStatus::AlreadyHasAudio);
    }

    let video_ext = extension(path);
    let container = output_ext(&video_ext);
    let audio = resolve(info, audio_selector(container))?;
    if audio.audio.is_none() {
        return Err(Error::Merge(format!(
            "no audio format available for {}",
            info.webpage_url
        )));
    }

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let audio_template = ".ytdlp-repair-audio-%(id)s.%(ext)s";
    let audio_path =
        download_selection(&audio, info, parent, audio_template, options, on_progress)?;
    let audio_ext = extension(&audio_path);
    let codec = audio_codec(container, &audio_ext);

    let stem = path
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("media");
    let out_path = parent.join(format!(".{stem}.repair.{container}"));
    let _ = fs::remove_file(&out_path);

    let result = mux_audio(path, &audio_path, &out_path, container, codec);
    let verified = match &result {
        Ok(()) => probe_has_audio(&out_path),
        Err(_) => Ok(false),
    };
    let cleanup = || {
        let _ = fs::remove_file(&out_path);
        let _ = fs::remove_file(&audio_path);
    };

    match (result, verified) {
        (Ok(()), Ok(true)) => {
            if let Err(error) = replace_file(path, &out_path) {
                cleanup();
                return Err(error);
            }
            let _ = fs::remove_file(&audio_path);
            Ok(RepairStatus::Repaired)
        }
        (Ok(()), Ok(false)) => {
            cleanup();
            Err(Error::Merge(
                "ffmpeg produced a file with no audio stream".into(),
            ))
        }
        (Ok(()), Err(error)) => {
            cleanup();
            Err(error)
        }
        (Err(error), _) => {
            cleanup();
            Err(error)
        }
    }
}

fn mux_audio(
    video: &Path,
    audio: &Path,
    output: &Path,
    container: &str,
    codec: &str,
) -> Result<(), Error> {
    let mut cmd = Command::new("ffmpeg");
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("error")
        .arg("-y")
        .arg("-i")
        .arg(video)
        .arg("-i")
        .arg(audio)
        .arg("-map")
        .arg("0:v:0")
        .arg("-map")
        .arg("1:a:0")
        .arg("-c:v")
        .arg("copy")
        .arg("-c:a")
        .arg(codec);
    if codec != "copy" {
        let bitrate = if codec == "libopus" { "160k" } else { "192k" };
        cmd.arg("-b:a").arg(bitrate);
    }
    cmd.arg("-map_metadata").arg("0").arg("-shortest");
    if matches!(container, "mp4" | "m4a" | "mov") {
        cmd.arg("-movflags").arg("+faststart");
    }
    cmd.arg(output);

    let result = cmd.output().map_err(|error| {
        Error::Merge(format!(
            "could not run ffmpeg ({error}); install ffmpeg to repair audio"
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

/// Swap the repaired file in, keeping the silent original as a backup until
/// the rename succeeds. The backup is removed afterwards.
fn replace_file(original: &Path, repaired: &Path) -> Result<(), Error> {
    let stem = original
        .file_stem()
        .and_then(|value| value.to_str())
        .unwrap_or("media");
    let ext = extension(original);
    let backup: PathBuf = original.with_file_name(format!("{stem}.silent-backup.{ext}"));
    let _ = fs::remove_file(&backup);
    fs::rename(original, &backup)?;
    match fs::rename(repaired, original) {
        Ok(()) => {
            let _ = fs::remove_file(&backup);
            Ok(())
        }
        Err(error) => {
            let _ = fs::rename(&backup, original);
            Err(error.into())
        }
    }
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|value| value.to_str())
        .map(|value| value.to_ascii_lowercase())
        .unwrap_or_default()
}

fn probe_has_audio(path: &Path) -> Result<bool, Error> {
    let output = Command::new("ffprobe")
        .arg("-v")
        .arg("error")
        .arg("-select_streams")
        .arg("a")
        .arg("-show_entries")
        .arg("stream=index")
        .arg("-of")
        .arg("csv=p=0")
        .arg(path)
        .output()
        .map_err(|error| {
            Error::Merge(format!(
                "could not run ffprobe ({error}); install ffmpeg to repair audio"
            ))
        })?;
    if !output.status.success() {
        return Err(Error::Merge(format!(
            "ffprobe exited with {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(!String::from_utf8_lossy(&output.stdout).trim().is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_known_containers_and_falls_back_to_mkv() {
        assert_eq!(output_ext("mp4"), "mp4");
        assert_eq!(output_ext("webm"), "webm");
        assert_eq!(output_ext("flv"), "mkv");
        assert_eq!(output_ext("MP4"), "mp4");
    }

    #[test]
    fn selects_audio_matching_the_container() {
        assert!(audio_selector("webm").starts_with("ba[ext=webm]"));
        assert!(audio_selector("MP4").starts_with("ba[ext=m4a]"));
        assert_eq!(audio_selector("mkv"), "ba");
    }

    #[test]
    fn copies_compatible_audio_and_transcodes_the_rest() {
        assert_eq!(audio_codec("webm", "webm"), "copy");
        assert_eq!(audio_codec("webm", "opus"), "copy");
        assert_eq!(audio_codec("webm", "m4a"), "libopus");
        assert_eq!(audio_codec("mp4", "m4a"), "copy");
        assert_eq!(audio_codec("mp4", "webm"), "aac");
        assert_eq!(audio_codec("mkv", "webm"), "copy");
    }
}
