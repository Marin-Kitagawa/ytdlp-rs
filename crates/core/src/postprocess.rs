//! yt-dlp-style post-processing: audio extraction, container remux/recode,
//! thumbnail and metadata embedding.
//!
//! The module is deliberately standalone: it depends only on `std` and
//! `thiserror`, takes plain paths, and never touches the extractor, the
//! downloader, or the model. That keeps it trivially testable and lets the CLI,
//! desktop app, and FFI layer share one implementation.
//!
//! # Deterministic output naming
//!
//! Every operation works next to the source file and derives its result from
//! the source stem (`<stem>` is the file name without its last extension, e.g.
//! `clip` for `clip.webm`):
//!
//! | step | output |
//! |---|---|
//! | `extract_audio` | `<stem>.<audio ext>` (mp3, m4a, flac, opus, wav) |
//! | `extract_audio` with `best`, `keep_video` | `<stem>.audio.<source ext>` |
//! | `extract_audio` with `best`, no `keep_video` | `<stem>.<source ext>` (in place) |
//! | `remux_video` | `<stem>.<container>` |
//! | `recode_video` | `<stem>.<container>` |
//! | `embed_thumbnail` / `embed_metadata` | the current video file, edited in place |
//!
//! Intermediate files are written to `<stem>.pp.<ext>` and renamed into place
//! only after ffmpeg succeeds, so a failed run never truncates an existing
//! output. The downloaded source is removed unless `keep_video` is set; when a
//! remux/recode happens, `keep_video` preserves both the original download and
//! the converted video.
//!
//! `extract_audio` cannot be combined with `remux_video`/`recode_video`, and
//! `remux_video` cannot be combined with `recode_video`; [`run`] rejects both
//! combinations with a clear error instead of guessing an order.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;

use thiserror::Error;

/// Everything [`run`] may do to one downloaded file.
///
/// The default is a no-op. `audio_format` and the container fields are ignored
/// unless the matching `extract_audio`/`remux_video`/`recode_video` flag is set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PostProcessOptions {
    /// Extract the audio stream into its own file (`ffmpeg -vn`).
    pub extract_audio: bool,
    /// Target audio format: `mp3`, `m4a`/`aac`, `flac`, `opus`, `wav`, or
    /// `best` (stream copy). `None` behaves like `best`.
    pub audio_format: Option<String>,
    /// Remux the video into `mp4`, `mkv`, or `webm` with `-c copy`.
    pub remux_video: Option<String>,
    /// Re-encode the video into `mp4`, `mkv`, or `webm`.
    pub recode_video: Option<String>,
    /// Attach the supplied image as an `attached_pic` stream (mp4/mkv only).
    pub embed_thumbnail: bool,
    /// Write title/artist/comment tags from [`MediaMetadata`].
    pub embed_metadata: bool,
    /// Keep the downloaded video after audio extraction (yt-dlp's `-k`).
    pub keep_video: bool,
}

/// Minimal metadata carrier; `artist` is the uploader and `comment` the page
/// URL, matching yt-dlp's `--embed-metadata` defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MediaMetadata {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub comment: Option<String>,
}

impl MediaMetadata {
    pub fn new(title: impl Into<String>) -> Self {
        Self {
            title: Some(title.into()),
            ..Self::default()
        }
    }

    pub fn with_artist(mut self, artist: impl Into<String>) -> Self {
        self.artist = Some(artist.into());
        self
    }

    pub fn with_comment(mut self, comment: impl Into<String>) -> Self {
        self.comment = Some(comment.into());
        self
    }

    /// Build from the fields a typical info dict exposes.
    pub fn from_info_fields(title: &str, uploader: Option<&str>, webpage_url: &str) -> Self {
        Self {
            title: Some(title.to_string()),
            artist: uploader.map(str::to_string),
            comment: Some(webpage_url.to_string()),
        }
    }
}

/// What one [`run`] produced. `primary` is the file a front end should report:
/// the audio file when audio was extracted, otherwise the resulting video.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostProcessResult {
    pub primary: PathBuf,
    pub video: Option<PathBuf>,
    pub audio: Option<PathBuf>,
    /// Human-readable, deterministic log of the steps that ran.
    pub steps: Vec<String>,
}

#[derive(Debug, Error)]
pub enum PostProcessError {
    #[error("ffmpeg was not found on PATH; install ffmpeg to use post-processing")]
    FfmpegMissing,
    #[error("ffmpeg failed ({status}): {stderr}")]
    Ffmpeg { status: String, stderr: String },
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("unsupported audio format `{0}` (expected mp3, m4a, aac, flac, opus, wav, or best)")]
    UnsupportedAudioFormat(String),
    #[error("unsupported container `{0}` (expected mp4, mkv, or webm)")]
    UnsupportedContainer(String),
    #[error(
        "cannot remux {from} -> {to}: `{to}` is unlikely to accept the codecs a {from} file holds; re-encode instead (recode_video)"
    )]
    IncompatibleRemux { from: String, to: String },
    #[error("cannot attach a thumbnail to `{0}` (only mp4 and mkv support attached pictures)")]
    UnsupportedThumbnailContainer(String),
    #[error("{0}")]
    Invalid(String),
}

/// Audio codecs this module can produce. `Copy` is yt-dlp's `best`: keep the
/// source codec and therefore the source container extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AudioCodec {
    Mp3,
    Aac,
    Flac,
    Opus,
    PcmS16le,
    Copy,
}

impl AudioCodec {
    pub fn ffmpeg_args(self) -> &'static [&'static str] {
        match self {
            Self::Mp3 => &["-c:a", "libmp3lame", "-b:a", "192k"],
            Self::Aac => &["-c:a", "aac", "-b:a", "192k"],
            Self::Flac => &["-c:a", "flac"],
            Self::Opus => &["-c:a", "libopus", "-b:a", "128k"],
            Self::PcmS16le => &["-c:a", "pcm_s16le"],
            Self::Copy => &["-c:a", "copy"],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Mp3 => "mp3 (libmp3lame)",
            Self::Aac => "m4a (aac)",
            Self::Flac => "flac (flac)",
            Self::Opus => "opus (libopus)",
            Self::PcmS16le => "wav (pcm_s16le)",
            Self::Copy => "copy",
        }
    }
}

/// Video encoding used by [`PostProcessOptions::recode_video`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VideoEncoding {
    H264Aac,
    Vp9Opus,
}

impl VideoEncoding {
    pub fn ffmpeg_args(self) -> &'static [&'static str] {
        match self {
            Self::H264Aac => &[
                "-c:v", "libx264", "-preset", "medium", "-crf", "23", "-pix_fmt", "yuv420p",
                "-c:a", "aac", "-b:a", "192k",
            ],
            Self::Vp9Opus => &[
                "-c:v",
                "libvpx-vp9",
                "-crf",
                "32",
                "-b:v",
                "0",
                "-c:a",
                "libopus",
                "-b:a",
                "128k",
            ],
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::H264Aac => "h264/aac",
            Self::Vp9Opus => "vp9/opus",
        }
    }
}

fn normalized(value: &str) -> String {
    value.trim().to_ascii_lowercase()
}

fn extension_of(path: &Path) -> Option<String> {
    path.extension()
        .and_then(OsStr::to_str)
        .map(|ext| ext.to_ascii_lowercase())
        .filter(|ext| !ext.is_empty())
}

fn same_path(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a == b
            || a.to_string_lossy()
                .eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Map an `audio_format` value to the codec ffmpeg should use.
pub fn audio_codec(format: Option<&str>) -> Result<AudioCodec, PostProcessError> {
    let format = format.map(normalized);
    match format.as_deref().unwrap_or("best") {
        "mp3" => Ok(AudioCodec::Mp3),
        "m4a" | "aac" => Ok(AudioCodec::Aac),
        "flac" => Ok(AudioCodec::Flac),
        "opus" => Ok(AudioCodec::Opus),
        "wav" => Ok(AudioCodec::PcmS16le),
        "best" => Ok(AudioCodec::Copy),
        other => Err(PostProcessError::UnsupportedAudioFormat(other.to_string())),
    }
}

/// Container extension for the extracted audio. `best` keeps the source
/// extension because the audio stream is copied, not encoded.
pub fn audio_extension(format: Option<&str>, source: &Path) -> Result<String, PostProcessError> {
    Ok(match audio_codec(format)? {
        AudioCodec::Mp3 => "mp3".into(),
        AudioCodec::Aac => "m4a".into(),
        AudioCodec::Flac => "flac".into(),
        AudioCodec::Opus => "opus".into(),
        AudioCodec::PcmS16le => "wav".into(),
        AudioCodec::Copy => extension_of(source).unwrap_or_else(|| "m4a".into()),
    })
}

/// `mp4`, `mkv`, or `webm`, case-insensitively. `matroska` is accepted as an
/// alias for `mkv`.
pub fn normalize_container(container: &str) -> Result<&'static str, PostProcessError> {
    match normalized(container).as_str() {
        "mp4" => Ok("mp4"),
        "mkv" | "matroska" => Ok("mkv"),
        "webm" => Ok("webm"),
        other => Err(PostProcessError::UnsupportedContainer(other.to_string())),
    }
}

/// Deterministic audio output path. When `best` would make the audio file
/// collide with the kept video (same stem and extension), an `.audio` infix is
/// inserted so the video is never overwritten.
pub fn audio_target_path(
    source: &Path,
    format: Option<&str>,
    keep_video: bool,
) -> Result<PathBuf, PostProcessError> {
    let extension = audio_extension(format, source)?;
    let candidate = source.with_extension(&extension);
    if keep_video && same_path(&candidate, source) {
        let mut name = source
            .file_stem()
            .unwrap_or_else(|| OsStr::new("media"))
            .to_os_string();
        name.push(".audio.");
        name.push(&extension);
        return Ok(source.with_file_name(name));
    }
    Ok(candidate)
}

/// Deterministic remux/recode output path: `<stem>.<container>`.
pub fn video_target_path(source: &Path, container: &str) -> Result<PathBuf, PostProcessError> {
    Ok(source.with_extension(normalize_container(container)?))
}

/// Extension-level remux compatibility check. Without probing the source we
/// cannot know its codecs, so this refuses the pairs that are practically
/// always impossible and lets ffmpeg report anything subtler.
pub fn check_remux_pair(source: &Path, container: &str) -> Result<&'static str, PostProcessError> {
    let target = normalize_container(container)?;
    let from = extension_of(source).unwrap_or_default();
    let allowed = match target {
        // Matroska carries essentially every codec.
        "mkv" => true,
        // WebM sources are VP8/VP9 + Vorbis/Opus, which classic MP4 does not take.
        "mp4" => !matches!(from.as_str(), "webm" | "ogv" | "ogg" | "opus"),
        // WebM only carries VP8/VP9/AV1 + Vorbis/Opus.
        "webm" => !matches!(
            from.as_str(),
            "mp4"
                | "m4v"
                | "m4a"
                | "aac"
                | "mov"
                | "avi"
                | "flv"
                | "ts"
                | "wmv"
                | "mpg"
                | "mpeg"
                | "m2ts"
        ),
        _ => unreachable!("normalize_container only returns known containers"),
    };
    if !allowed {
        return Err(PostProcessError::IncompatibleRemux {
            from: if from.is_empty() {
                "unknown".to_string()
            } else {
                from
            },
            to: target.to_string(),
        });
    }
    Ok(target)
}

/// Codec pair used when re-encoding into `container`.
pub fn recode_encoding(container: &str) -> Result<VideoEncoding, PostProcessError> {
    match normalize_container(container)? {
        "mp4" | "mkv" => Ok(VideoEncoding::H264Aac),
        "webm" => Ok(VideoEncoding::Vp9Opus),
        _ => unreachable!("normalize_container only returns known containers"),
    }
}

/// Containers that accept an `attached_pic` thumbnail in this module.
pub fn container_supports_thumbnail(container: &str) -> bool {
    matches!(normalized(container).as_str(), "mp4" | "mkv")
}

/// Validate option combinations and values without touching the filesystem or
/// spawning ffmpeg. Called automatically by [`run`].
pub fn validate(options: &PostProcessOptions) -> Result<(), PostProcessError> {
    if options.remux_video.is_some() && options.recode_video.is_some() {
        return Err(PostProcessError::Invalid(
            "remux_video and recode_video are mutually exclusive".to_string(),
        ));
    }
    if options.extract_audio && (options.remux_video.is_some() || options.recode_video.is_some()) {
        return Err(PostProcessError::Invalid(
            "extract_audio cannot be combined with remux_video or recode_video; \
             apply one or the other"
                .to_string(),
        ));
    }
    if let Some(format) = options.audio_format.as_deref() {
        audio_codec(Some(format))?;
    }
    if let Some(container) = options.remux_video.as_deref() {
        normalize_container(container)?;
    }
    if let Some(container) = options.recode_video.as_deref() {
        normalize_container(container)?;
    }
    Ok(())
}

/// True when `ffmpeg` can be spawned. Front ends can call this to avoid
/// offering post-processing on machines without ffmpeg.
pub fn ffmpeg_available() -> bool {
    binary_available("ffmpeg")
}

/// True when `ffprobe` can be spawned (used by tests and callers that want to
/// verify a stream).
pub fn ffprobe_available() -> bool {
    binary_available("ffprobe")
}

fn binary_available(name: &str) -> bool {
    Command::new(name)
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// Post-process `source`. `thumbnail` is only read when
/// [`PostProcessOptions::embed_thumbnail`] is set, and `metadata` only when
/// [`PostProcessOptions::embed_metadata`] is set.
pub fn run(
    source: &Path,
    thumbnail: Option<&Path>,
    metadata: Option<&MediaMetadata>,
    options: &PostProcessOptions,
) -> Result<PostProcessResult, PostProcessError> {
    validate(options)?;
    if !source.is_file() {
        return Err(PostProcessError::Invalid(format!(
            "source file not found: {}",
            source.display()
        )));
    }

    let mut steps = Vec::new();
    let mut current = source.to_path_buf();

    if let Some(container) = options.remux_video.as_deref() {
        current = remux(&current, container, options.keep_video, &mut steps)?;
    } else if let Some(container) = options.recode_video.as_deref() {
        current = recode(&current, container, options.keep_video, &mut steps)?;
    }

    // The video only survives audio extraction when the user keeps it.
    let video_survives = !options.extract_audio || options.keep_video;

    if options.embed_thumbnail {
        if video_survives {
            current = attach_thumbnail(&current, thumbnail, &mut steps)?;
        } else {
            steps.push("thumbnail: skipped (no video is kept after audio extraction)".to_string());
        }
    }

    if options.embed_metadata && video_survives {
        match metadata {
            Some(metadata) => current = tag(&current, metadata, &mut steps)?,
            None => steps.push("metadata: skipped (no metadata supplied)".to_string()),
        }
    }

    if options.extract_audio {
        let audio = extract_audio(&current, metadata, options, &mut steps)?;
        let video = if options.keep_video {
            Some(current.clone())
        } else {
            None
        };
        return Ok(PostProcessResult {
            primary: audio.clone(),
            video,
            audio: Some(audio),
            steps,
        });
    }

    Ok(PostProcessResult {
        primary: current.clone(),
        video: Some(current),
        audio: None,
        steps,
    })
}

fn base_args() -> Vec<OsString> {
    vec![
        "-hide_banner".into(),
        "-loglevel".into(),
        "error".into(),
        "-y".into(),
    ]
}

fn push(args: &mut Vec<OsString>, value: impl AsRef<OsStr>) {
    args.push(value.as_ref().to_os_string());
}

fn push_map(args: &mut Vec<OsString>, value: &str) {
    push(args, "-map");
    push(args, value);
}

fn metadata_args(args: &mut Vec<OsString>, metadata: &MediaMetadata) {
    for (key, value) in [
        ("title", metadata.title.as_deref()),
        ("artist", metadata.artist.as_deref()),
        ("comment", metadata.comment.as_deref()),
    ] {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            push(args, "-metadata");
            push(args, format!("{key}={value}"));
        }
    }
}

fn describe_metadata(metadata: &MediaMetadata) -> String {
    let mut present = Vec::new();
    if metadata
        .title
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        present.push("title");
    }
    if metadata
        .artist
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        present.push("artist");
    }
    if metadata
        .comment
        .as_deref()
        .is_some_and(|value| !value.is_empty())
    {
        present.push("comment");
    }
    present.join(", ")
}

fn temp_path(target: &Path) -> PathBuf {
    let mut name = target
        .file_stem()
        .unwrap_or_else(|| OsStr::new("media"))
        .to_os_string();
    name.push(".pp");
    if let Some(extension) = target.extension() {
        name.push(".");
        name.push(extension);
    }
    target.with_file_name(name)
}

fn run_ffmpeg(args: &[OsString]) -> Result<(), PostProcessError> {
    let output = Command::new("ffmpeg")
        .args(args)
        .output()
        .map_err(|error| {
            if error.kind() == ErrorKind::NotFound {
                PostProcessError::FfmpegMissing
            } else {
                PostProcessError::Io(error)
            }
        })?;
    if !output.status.success() {
        return Err(PostProcessError::Ffmpeg {
            status: output.status.to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    Ok(())
}

/// Atomically move `temp` into `target`, then drop `input` unless it was kept
/// or is the same file as `target`.
fn commit(
    temp: &Path,
    target: &Path,
    input: &Path,
    keep_input: bool,
) -> Result<(), PostProcessError> {
    if target.exists() {
        fs::remove_file(target)?;
    }
    fs::rename(temp, target)?;
    if !keep_input && !same_path(input, target) && input.exists() {
        fs::remove_file(input)?;
    }
    Ok(())
}

fn remux(
    input: &Path,
    container: &str,
    keep_input: bool,
    steps: &mut Vec<String>,
) -> Result<PathBuf, PostProcessError> {
    let target_container = check_remux_pair(input, container)?;
    let target = video_target_path(input, target_container)?;
    let temp = temp_path(&target);

    let mut args = base_args();
    push(&mut args, "-i");
    push(&mut args, input);
    // Subtitles/data are not copied into every container; mkv can hold them.
    push_map(&mut args, "0:v?");
    push_map(&mut args, "0:a?");
    if target_container == "mkv" {
        push_map(&mut args, "0:s?");
    }
    push(&mut args, "-c");
    push(&mut args, "copy");
    if target_container == "mp4" {
        push(&mut args, "-movflags");
        push(&mut args, "+faststart");
    }
    push(&mut args, &temp);

    run_ffmpeg(&args)?;
    commit(&temp, &target, input, keep_input)?;
    steps.push(format!(
        "remux: {} -> {}",
        input.display(),
        target.display()
    ));
    Ok(target)
}

fn recode(
    input: &Path,
    container: &str,
    keep_input: bool,
    steps: &mut Vec<String>,
) -> Result<PathBuf, PostProcessError> {
    let target_container = normalize_container(container)?;
    let encoding = recode_encoding(target_container)?;
    let target = video_target_path(input, target_container)?;
    let temp = temp_path(&target);

    let mut args = base_args();
    push(&mut args, "-i");
    push(&mut args, input);
    push_map(&mut args, "0:v:0?");
    push_map(&mut args, "0:a:0?");
    for arg in encoding.ffmpeg_args() {
        push(&mut args, *arg);
    }
    if target_container == "mp4" {
        push(&mut args, "-movflags");
        push(&mut args, "+faststart");
    }
    push(&mut args, &temp);

    run_ffmpeg(&args)?;
    commit(&temp, &target, input, keep_input)?;
    steps.push(format!(
        "recode: {} -> {} ({})",
        input.display(),
        target.display(),
        encoding.label()
    ));
    Ok(target)
}

fn attach_thumbnail(
    input: &Path,
    thumbnail: Option<&Path>,
    steps: &mut Vec<String>,
) -> Result<PathBuf, PostProcessError> {
    let container = extension_of(input).unwrap_or_default();
    if !container_supports_thumbnail(&container) {
        return Err(PostProcessError::UnsupportedThumbnailContainer(
            if container.is_empty() {
                "unknown".to_string()
            } else {
                container
            },
        ));
    }
    let thumbnail = thumbnail.ok_or_else(|| {
        PostProcessError::Invalid(
            "embed_thumbnail was requested but no thumbnail file was supplied".to_string(),
        )
    })?;
    if !thumbnail.is_file() {
        return Err(PostProcessError::Invalid(format!(
            "thumbnail file not found: {}",
            thumbnail.display()
        )));
    }

    let temp = temp_path(input);
    let mut args = base_args();
    push(&mut args, "-i");
    push(&mut args, input);
    push(&mut args, "-i");
    push(&mut args, thumbnail);
    push_map(&mut args, "0:v");
    push_map(&mut args, "0:a?");
    push_map(&mut args, "1");
    push(&mut args, "-c");
    push(&mut args, "copy");
    push(&mut args, "-disposition:v:1");
    push(&mut args, "attached_pic");
    if container == "mp4" {
        push(&mut args, "-movflags");
        push(&mut args, "+faststart");
    }
    push(&mut args, &temp);

    run_ffmpeg(&args)?;
    commit(&temp, input, input, true)?;
    steps.push(format!(
        "thumbnail: {} -> {}",
        thumbnail.display(),
        input.display()
    ));
    Ok(input.to_path_buf())
}

fn tag(
    input: &Path,
    metadata: &MediaMetadata,
    steps: &mut Vec<String>,
) -> Result<PathBuf, PostProcessError> {
    let temp = temp_path(input);
    let mut args = base_args();
    push(&mut args, "-i");
    push(&mut args, input);
    push_map(&mut args, "0");
    push(&mut args, "-c");
    push(&mut args, "copy");
    metadata_args(&mut args, metadata);
    push(&mut args, &temp);

    run_ffmpeg(&args)?;
    commit(&temp, input, input, true)?;
    steps.push(format!(
        "metadata: {} -> {}",
        describe_metadata(metadata),
        input.display()
    ));
    Ok(input.to_path_buf())
}

fn extract_audio(
    input: &Path,
    metadata: Option<&MediaMetadata>,
    options: &PostProcessOptions,
    steps: &mut Vec<String>,
) -> Result<PathBuf, PostProcessError> {
    let format = options.audio_format.as_deref();
    let codec = audio_codec(format)?;
    let target = audio_target_path(input, format, options.keep_video)?;
    let temp = temp_path(&target);

    let mut args = base_args();
    push(&mut args, "-i");
    push(&mut args, input);
    push(&mut args, "-vn");
    for arg in codec.ffmpeg_args() {
        push(&mut args, *arg);
    }
    if options.embed_metadata {
        if let Some(metadata) = metadata {
            metadata_args(&mut args, metadata);
        }
    }
    push(&mut args, &temp);

    run_ffmpeg(&args)?;
    commit(&temp, &target, input, options.keep_video)?;
    steps.push(format!(
        "audio: {} -> {} ({})",
        input.display(),
        target.display(),
        codec.label()
    ));
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> PostProcessOptions {
        PostProcessOptions::default()
    }

    #[test]
    fn defaults_do_nothing() {
        let opts = options();
        assert!(!opts.extract_audio);
        assert!(opts.audio_format.is_none());
        assert!(opts.remux_video.is_none());
        assert!(opts.recode_video.is_none());
        assert!(!opts.embed_thumbnail);
        assert!(!opts.embed_metadata);
        assert!(!opts.keep_video);
        assert!(validate(&opts).is_ok());
    }

    #[test]
    fn audio_codec_mapping() {
        assert_eq!(audio_codec(None).unwrap(), AudioCodec::Copy);
        assert_eq!(audio_codec(Some("best")).unwrap(), AudioCodec::Copy);
        assert_eq!(audio_codec(Some(" MP3 ")).unwrap(), AudioCodec::Mp3);
        assert_eq!(audio_codec(Some("m4a")).unwrap(), AudioCodec::Aac);
        assert_eq!(audio_codec(Some("AAC")).unwrap(), AudioCodec::Aac);
        assert_eq!(audio_codec(Some("flac")).unwrap(), AudioCodec::Flac);
        assert_eq!(audio_codec(Some("opus")).unwrap(), AudioCodec::Opus);
        assert_eq!(audio_codec(Some("wav")).unwrap(), AudioCodec::PcmS16le);
        assert!(matches!(
            audio_codec(Some("mp2")),
            Err(PostProcessError::UnsupportedAudioFormat(_))
        ));
    }

    #[test]
    fn audio_extensions() {
        let source = Path::new("C:/media/clip.webm");
        assert_eq!(audio_extension(Some("mp3"), source).unwrap(), "mp3");
        assert_eq!(audio_extension(Some("m4a"), source).unwrap(), "m4a");
        assert_eq!(audio_extension(Some("aac"), source).unwrap(), "m4a");
        assert_eq!(audio_extension(Some("flac"), source).unwrap(), "flac");
        assert_eq!(audio_extension(Some("opus"), source).unwrap(), "opus");
        assert_eq!(audio_extension(Some("wav"), source).unwrap(), "wav");
        assert_eq!(audio_extension(Some("best"), source).unwrap(), "webm");
        assert_eq!(
            audio_extension(Some("best"), Path::new("C:/media/noext")).unwrap(),
            "m4a"
        );
    }

    #[test]
    fn audio_naming() {
        let source = Path::new("C:/media/clip.webm");
        assert_eq!(
            audio_target_path(source, Some("mp3"), true).unwrap(),
            PathBuf::from("C:/media/clip.mp3")
        );
        assert_eq!(
            audio_target_path(source, Some("mp3"), false).unwrap(),
            PathBuf::from("C:/media/clip.mp3")
        );
        // `best` would overwrite the video, so an `.audio` infix is used.
        assert_eq!(
            audio_target_path(source, Some("best"), true).unwrap(),
            PathBuf::from("C:/media/clip.audio.webm")
        );
        // Without keep_video the source is replaced in place and keeps its name.
        assert_eq!(
            audio_target_path(source, Some("best"), false).unwrap(),
            PathBuf::from("C:/media/clip.webm")
        );
        // Same-extension re-encode while keeping the video also collides.
        assert_eq!(
            audio_target_path(Path::new("drop/clip.mp3"), Some("mp3"), true).unwrap(),
            PathBuf::from("drop/clip.audio.mp3")
        );
    }

    #[test]
    fn video_naming_and_nested_stems() {
        assert_eq!(
            video_target_path(Path::new("C:/media/clip.webm"), "mkv").unwrap(),
            PathBuf::from("C:/media/clip.mkv")
        );
        assert_eq!(
            video_target_path(Path::new("C:/media/clip.final.mp4"), "MP4").unwrap(),
            PathBuf::from("C:/media/clip.final.mp4")
        );
        assert!(matches!(
            video_target_path(Path::new("clip.mp4"), "avi"),
            Err(PostProcessError::UnsupportedContainer(_))
        ));
    }

    #[test]
    fn container_normalization() {
        assert_eq!(normalize_container("MP4").unwrap(), "mp4");
        assert_eq!(normalize_container(" mkv ").unwrap(), "mkv");
        assert_eq!(normalize_container("matroska").unwrap(), "mkv");
        assert_eq!(normalize_container("WebM").unwrap(), "webm");
        assert!(normalize_container("avi").is_err());
    }

    #[test]
    fn remux_pair_guard() {
        let ok = |path: &str, container: &str| check_remux_pair(Path::new(path), container);
        assert_eq!(ok("a/clip.webm", "mkv").unwrap(), "mkv");
        assert_eq!(ok("a/clip.mp4", "mkv").unwrap(), "mkv");
        assert_eq!(ok("a/clip.mkv", "mp4").unwrap(), "mp4");
        assert_eq!(ok("a/clip.mkv", "webm").unwrap(), "webm");
        assert_eq!(ok("a/clip.webm", "webm").unwrap(), "webm");
        assert_eq!(ok("a/clip.unknown", "mp4").unwrap(), "mp4");
        assert!(matches!(
            ok("a/clip.webm", "mp4"),
            Err(PostProcessError::IncompatibleRemux { .. })
        ));
        assert!(matches!(
            ok("a/clip.mp4", "webm"),
            Err(PostProcessError::IncompatibleRemux { .. })
        ));
        assert!(matches!(
            ok("a/clip.m4a", "webm"),
            Err(PostProcessError::IncompatibleRemux { .. })
        ));
    }

    #[test]
    fn recode_codec_pairs() {
        assert_eq!(recode_encoding("mp4").unwrap(), VideoEncoding::H264Aac);
        assert_eq!(recode_encoding("MKV").unwrap(), VideoEncoding::H264Aac);
        assert_eq!(recode_encoding("webm").unwrap(), VideoEncoding::Vp9Opus);
        assert!(recode_encoding("avi").is_err());
    }

    #[test]
    fn thumbnail_containers() {
        assert!(container_supports_thumbnail("mp4"));
        assert!(container_supports_thumbnail("MKV"));
        assert!(!container_supports_thumbnail("webm"));
        assert!(!container_supports_thumbnail("m4a"));
    }

    #[test]
    fn conflicting_options_are_rejected() {
        let mut opts = options();
        opts.extract_audio = true;
        opts.remux_video = Some("mkv".into());
        assert!(matches!(validate(&opts), Err(PostProcessError::Invalid(_))));

        let opts = PostProcessOptions {
            remux_video: Some("mp4".into()),
            recode_video: Some("webm".into()),
            ..PostProcessOptions::default()
        };
        assert!(matches!(validate(&opts), Err(PostProcessError::Invalid(_))));

        let opts = PostProcessOptions {
            extract_audio: true,
            audio_format: Some("mp2".into()),
            ..PostProcessOptions::default()
        };
        assert!(matches!(
            validate(&opts),
            Err(PostProcessError::UnsupportedAudioFormat(_))
        ));
    }

    #[test]
    fn metadata_argument_order_and_skips() {
        let metadata =
            MediaMetadata::from_info_fields("A title", Some("An artist"), "https://example.test/v");
        let mut args = Vec::new();
        metadata_args(&mut args, &metadata);
        let rendered: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert_eq!(
            rendered,
            vec![
                "-metadata",
                "title=A title",
                "-metadata",
                "artist=An artist",
                "-metadata",
                "comment=https://example.test/v"
            ]
        );

        let sparse = MediaMetadata {
            title: None,
            artist: Some(String::new()),
            comment: Some("url".into()),
        };
        let mut args = Vec::new();
        metadata_args(&mut args, &sparse);
        let rendered: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert_eq!(rendered, vec!["-metadata", "comment=url"]);
    }

    #[test]
    fn temp_names_are_deterministic_and_keep_the_extension() {
        assert_eq!(
            temp_path(Path::new("C:/media/clip.mkv")),
            PathBuf::from("C:/media/clip.pp.mkv")
        );
        assert_eq!(
            temp_path(Path::new("C:/media/clip.final.opus")),
            PathBuf::from("C:/media/clip.final.pp.opus")
        );
    }

    #[test]
    fn no_op_run_returns_the_source() {
        let dir = scratch("noop");
        let source = dir.join("clip.mp4");
        fs::write(&source, b"not really a video").expect("write source");

        let result = run(&source, None, None, &options()).expect("no-op run");
        assert_eq!(result.primary, source);
        assert_eq!(result.video.as_deref(), Some(source.as_path()));
        assert!(result.audio.is_none());
        assert!(result.steps.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    // ------------------------------------------------------------------
    // Integration tests: real ffmpeg runs. They skip on machines without it.
    // ------------------------------------------------------------------

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("ytdlp-rs-post-{}-{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create scratch dir");
        dir
    }

    fn generate_test_video(path: &Path) {
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "testsrc=size=320x240:rate=25"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=44100"])
            .args(["-t", "1"])
            .args([
                "-c:v",
                "mpeg4",
                "-pix_fmt",
                "yuv420p",
                "-c:a",
                "aac",
                "-shortest",
            ])
            .arg(path)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "ffmpeg failed to generate a test video");
    }

    fn generate_test_thumbnail(path: &Path) {
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "color=c=red:s=64x64"])
            .args(["-frames:v", "1"])
            .arg(path)
            .status()
            .expect("run ffmpeg");
        assert!(status.success(), "ffmpeg failed to generate a thumbnail");
    }

    fn ffprobe_output(path: &Path, args: &[&str]) -> String {
        let output = Command::new("ffprobe")
            .args(["-v", "error"])
            .args(args)
            .arg(path)
            .output()
            .expect("run ffprobe");
        assert!(
            output.status.success(),
            "ffprobe failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn audio_codec_of(path: &Path) -> String {
        ffprobe_output(
            path,
            &[
                "-select_streams",
                "a:0",
                "-show_entries",
                "stream=codec_name",
                "-of",
                "default=nw=1:nk=1",
            ],
        )
    }

    fn video_codec_of(path: &Path) -> String {
        ffprobe_output(
            path,
            &[
                "-select_streams",
                "v:0",
                "-show_entries",
                "stream=codec_name",
                "-of",
                "default=nw=1:nk=1",
            ],
        )
    }

    #[test]
    fn extracts_audio_from_a_generated_video() {
        if !ffmpeg_available() || !ffprobe_available() {
            eprintln!("skipping: ffmpeg/ffprobe not available");
            return;
        }
        let dir = scratch("extract-audio");
        let source = dir.join("clip.mp4");
        generate_test_video(&source);

        let options = PostProcessOptions {
            extract_audio: true,
            audio_format: Some("mp3".to_string()),
            ..PostProcessOptions::default()
        };
        let result = run(&source, None, None, &options).expect("extract audio");

        let audio = dir.join("clip.mp3");
        assert_eq!(result.primary, audio);
        assert_eq!(result.audio.as_deref(), Some(audio.as_path()));
        assert!(result.video.is_none(), "keep_video is false by default");
        assert!(audio.is_file(), "the extracted file must exist");
        assert!(!source.exists(), "the source is removed by default");
        assert_eq!(audio_codec_of(&audio), "mp3");
        assert!(
            ffprobe_output(
                &audio,
                &[
                    "-select_streams",
                    "v",
                    "-show_entries",
                    "stream=index",
                    "-of",
                    "csv=p=0",
                ],
            )
            .is_empty(),
            "the extracted file must not carry a video stream"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remuxes_to_mkv_and_embeds_metadata_while_keeping_the_source() {
        if !ffmpeg_available() || !ffprobe_available() {
            eprintln!("skipping: ffmpeg/ffprobe not available");
            return;
        }
        let dir = scratch("remux");
        let source = dir.join("clip.mp4");
        generate_test_video(&source);

        let options = PostProcessOptions {
            remux_video: Some("mkv".to_string()),
            embed_metadata: true,
            keep_video: true,
            ..PostProcessOptions::default()
        };
        let metadata =
            MediaMetadata::from_info_fields("Hello", Some("Tester"), "https://example.test/v");
        let result = run(&source, None, Some(&metadata), &options).expect("remux");

        let video = dir.join("clip.mkv");
        assert_eq!(result.primary, video);
        assert_eq!(result.video.as_deref(), Some(video.as_path()));
        assert!(video.is_file());
        assert!(source.is_file(), "keep_video preserves the original");
        assert!(result.steps.iter().any(|step| step.starts_with("remux:")));
        assert!(result
            .steps
            .iter()
            .any(|step| step.starts_with("metadata:")));

        let title = ffprobe_output(
            &video,
            &[
                "-show_entries",
                "format_tags=title",
                "-of",
                "default=nw=1:nk=1",
            ],
        );
        assert_eq!(title, "Hello");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn recodes_to_webm_with_vp9_and_opus() {
        if !ffmpeg_available() || !ffprobe_available() {
            eprintln!("skipping: ffmpeg/ffprobe not available");
            return;
        }
        let dir = scratch("recode-webm");
        let source = dir.join("clip.mp4");
        generate_test_video(&source);

        let options = PostProcessOptions {
            recode_video: Some("webm".to_string()),
            ..PostProcessOptions::default()
        };
        let result = run(&source, None, None, &options).expect("recode to webm");

        let video = dir.join("clip.webm");
        assert_eq!(result.primary, video);
        assert!(video.is_file());
        assert!(!source.exists(), "the source is removed by default");
        assert!(result.steps.iter().any(|step| step.contains("vp9/opus")));
        assert_eq!(video_codec_of(&video), "vp9");
        assert_eq!(audio_codec_of(&video), "opus");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn attaches_a_thumbnail_as_an_extra_video_stream() {
        if !ffmpeg_available() || !ffprobe_available() {
            eprintln!("skipping: ffmpeg/ffprobe not available");
            return;
        }
        let dir = scratch("thumbnail");
        let source = dir.join("clip.mp4");
        let thumbnail = dir.join("thumb.png");
        generate_test_video(&source);
        generate_test_thumbnail(&thumbnail);

        let options = PostProcessOptions {
            embed_thumbnail: true,
            ..PostProcessOptions::default()
        };
        let result = run(&source, Some(&thumbnail), None, &options).expect("attach thumbnail");
        assert_eq!(result.primary, source);

        let streams = ffprobe_output(
            &source,
            &[
                "-select_streams",
                "v",
                "-show_entries",
                "stream=index",
                "-of",
                "csv=p=0",
            ],
        );
        assert_eq!(
            streams.lines().count(),
            2,
            "expected the video stream plus the attached picture"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_source_fails_clearly() {
        let dir = scratch("missing");
        let missing = dir.join("nope.mp4");
        let error = run(&missing, None, None, &options()).expect_err("must fail");
        assert!(matches!(error, PostProcessError::Invalid(_)));
        let _ = fs::remove_dir_all(&dir);
    }
}
