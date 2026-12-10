//! Streaming download + optional ffmpeg stream merge.
//!
//! yt-dlp-compatible defaults: downloads resume from a `.part` file, retry
//! transient failures, and can be rate-limited. `--no-continue` and `--no-part`
//! map directly onto [`DownloadOptions`].

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use crate::http;
use crate::manifest::{self, ByteRange, HlsPlaylist, MediaKind, Segment};
use crate::model::{Format, Info};
use crate::selector::Selection;
use crate::Error;

pub const DEFAULT_TEMPLATE: &str = "%(title)s [%(id)s].%(ext)s";

#[derive(Debug, Clone)]
pub struct DownloadOptions {
    /// Resume a `.part` file when it exists (yt-dlp default).
    pub resume: bool,
    /// Download into `<file>.part`, then rename (yt-dlp default).
    pub part: bool,
    /// Retries for transient request failures (yt-dlp default 10).
    pub retries: u32,
    /// Bytes per second cap, `None` for unlimited.
    pub limit_rate: Option<u64>,
    /// Cooperative cancellation, set by the queue when a job is stopped.
    pub cancel: Option<Arc<AtomicBool>>,
    /// Parallel fragment downloads for HLS/DASH manifests (yt-dlp default 1).
    pub concurrent_fragments: usize,
    /// Retries per manifest fragment, on top of connection-level retries
    /// (yt-dlp default 10).
    pub fragment_retries: u32,
}

impl Default for DownloadOptions {
    fn default() -> Self {
        Self {
            resume: true,
            part: true,
            retries: 10,
            limit_rate: None,
            cancel: None,
            concurrent_fragments: 1,
            fragment_retries: 10,
        }
    }
}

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

/// `video.mp4` -> `video.mp4.part`, matching yt-dlp's naming.
fn part_path(path: &Path) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(".part");
    PathBuf::from(value)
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

fn is_retryable(error: &ureq::Error) -> bool {
    match error {
        ureq::Error::Transport(_) => true,
        ureq::Error::Status(code, _) => *code >= 500 || *code == 429,
    }
}

fn with_retries<T>(
    retries: u32,
    mut attempt: impl FnMut() -> Result<T, ureq::Error>,
) -> Result<T, ureq::Error> {
    let mut used = 0u32;
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => {
                if used >= retries || !is_retryable(&error) {
                    return Err(error);
                }
                let wait_ms = 250u64.saturating_mul(1u64 << used.min(4)).min(5_000);
                std::thread::sleep(Duration::from_millis(wait_ms));
                used += 1;
            }
        }
    }
}

/// Sleep so that `run_bytes` does not exceed `rate` bytes per second.
fn pace(started: Instant, run_bytes: u64, rate: Option<u64>) {
    let Some(rate) = rate.filter(|rate| *rate > 0) else {
        return;
    };
    let expected = run_bytes as f64 / rate as f64;
    let elapsed = started.elapsed().as_secs_f64();
    if expected > elapsed {
        let wait = (expected - elapsed).min(1.0);
        std::thread::sleep(Duration::from_secs_f64(wait));
    }
}

fn total_from_content_range(value: Option<&str>) -> Option<u64> {
    value?.rsplit_once('/')?.1.trim().parse::<u64>().ok()
}

const RANGE_CHUNK: u64 = 8 * 1024 * 1024;
const RANGE_CHUNK_MIN: u64 = 128 * 1024;

fn create_parent(path: &Path) -> Result<(), Error> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

/// Download one format to `path`, honouring [`DownloadOptions`].
///
/// With `options.part`, bytes go to `<path>.part` and the file is renamed only
/// after a complete transfer, so an interrupted run leaves a resumable part.
pub fn download_to(
    format: &Format,
    path: &Path,
    options: &DownloadOptions,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    if format.url.is_empty() {
        return Err(Error::NoMedia(format!(
            "format {} has no direct URL",
            format.format_id
        )));
    }
    if is_canceled(options) {
        return Err(Error::Canceled);
    }

    if is_manifest_format(format) {
        return download_manifest(format, path, options, on_progress);
    }

    let write_path = if options.part {
        part_path(path)
    } else {
        path.to_path_buf()
    };
    create_parent(&write_path)?;

    let resume_from = if options.resume && options.part {
        fs::metadata(&write_path)
            .map(|meta| meta.len())
            .unwrap_or(0)
    } else {
        0
    };

    let agent = http::agent();
    let total = if format.url.contains("rqh=1") {
        download_ranged(
            &agent,
            &format.url,
            &write_path,
            resume_from,
            options,
            on_progress,
        )?
    } else {
        match download_plain(
            &agent,
            &format.url,
            &write_path,
            resume_from,
            options,
            on_progress,
        ) {
            Ok(written) => written,
            Err(Error::Http(ureq::Error::Status(403, _))) => {
                // A CDN that refuses a plain GET but serves ranges.
                download_ranged(
                    &agent,
                    &format.url,
                    &write_path,
                    resume_from,
                    options,
                    on_progress,
                )?
            }
            Err(error) => return Err(error),
        }
    };

    if options.part {
        if path.exists() {
            fs::remove_file(path)?;
        }
        fs::rename(&write_path, path)?;
    }
    Ok(total)
}

fn download_plain(
    agent: &ureq::Agent,
    url: &str,
    write_path: &Path,
    resume_from: u64,
    options: &DownloadOptions,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    let response = with_retries(options.retries, || {
        let request = agent.get(url);
        if resume_from > 0 {
            request
                .set("Range", &format!("bytes={resume_from}-"))
                .call()
        } else {
            request.call()
        }
    });

    let response = match response {
        Ok(response) => response,
        Err(ureq::Error::Status(416, _)) => return Ok(resume_from),
        Err(error) => return Err(error.into()),
    };

    let partial = response.status() == 206;
    let mut start = resume_from;
    if start > 0 && !partial {
        // The server ignored the Range header; start over.
        start = 0;
    }

    let total = if partial {
        total_from_content_range(response.header("content-range")).or_else(|| {
            response
                .header("content-length")
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(|length| length + start)
        })
    } else {
        response
            .header("content-length")
            .and_then(|value| value.trim().parse::<u64>().ok())
    };

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .open(write_path)?;
    if start == 0 {
        file.set_len(0)?;
    }
    file.seek(SeekFrom::Start(start))?;

    let written = stream_body(
        &mut file,
        response.into_reader(),
        start,
        total,
        options,
        on_progress,
    )?;
    Ok(written)
}

fn is_canceled(options: &DownloadOptions) -> bool {
    options
        .cancel
        .as_ref()
        .map(|flag| flag.load(Ordering::Relaxed))
        .unwrap_or(false)
}

fn stream_body(
    file: &mut File,
    mut reader: impl Read,
    start: u64,
    total: Option<u64>,
    options: &DownloadOptions,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    let mut buffer = vec![0u8; 128 * 1024];
    let mut position = start;
    let run_started = Instant::now();
    let mut run_bytes: u64 = 0;
    if start > 0 {
        // Show the resumed position immediately instead of starting at 0.
        on_progress(start, total);
    }
    loop {
        if is_canceled(options) {
            return Err(Error::Canceled);
        }
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])?;
        position += read as u64;
        run_bytes += read as u64;
        on_progress(position, total);
        pace(run_started, run_bytes, options.limit_rate);
    }
    file.flush()?;
    Ok(position)
}

/// Sequential ranged download, for servers that refuse a plain GET.
/// Starts at 8 MiB per request and drops to 128 KiB if the server caps the
/// range (the ANDROID fallback client caps it aggressively).
fn download_ranged(
    agent: &ureq::Agent,
    url: &str,
    write_path: &Path,
    resume_from: u64,
    options: &DownloadOptions,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .open(write_path)?;
    let mut position = resume_from;
    let mut total: Option<u64> = None;
    let mut chunk = RANGE_CHUNK;
    let mut buffer = vec![0u8; 128 * 1024];
    let run_started = Instant::now();
    let mut run_bytes: u64 = 0;

    loop {
        if is_canceled(options) {
            return Err(Error::Canceled);
        }
        let end = position.saturating_add(chunk - 1);
        let response = with_retries(options.retries, || {
            agent
                .get(url)
                .set("Range", &format!("bytes={position}-{end}"))
                .call()
        });

        let response = match response {
            Ok(response) => response,
            Err(ureq::Error::Status(403, _)) if chunk > RANGE_CHUNK_MIN => {
                chunk = RANGE_CHUNK_MIN;
                continue;
            }
            Err(ureq::Error::Status(416, _)) => break,
            Err(error) => return Err(error.into()),
        };

        let partial = response.status() == 206;
        if !partial && position > 0 {
            // Range ignored; restart from zero.
            file.set_len(0)?;
            position = 0;
            run_bytes = 0;
        }

        if total.is_none() {
            total = total_from_content_range(response.header("content-range"));
        }

        file.seek(SeekFrom::Start(position))?;
        let mut reader = response.into_reader();
        let mut written: u64 = 0;
        loop {
            if is_canceled(options) {
                return Err(Error::Canceled);
            }
            let read = reader.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            file.write_all(&buffer[..read])?;
            written += read as u64;
            run_bytes += read as u64;
            on_progress(position + written, total);
            pace(run_started, run_bytes, options.limit_rate);
        }

        if written == 0 {
            break;
        }
        position += written;
        if !partial || written < chunk {
            break;
        }
    }

    file.flush()?;
    Ok(position)
}

// ---------------------------------------------------------------------------
// Manifest (HLS / DASH) downloads
// ---------------------------------------------------------------------------

/// True when a format should go through the manifest assembler.
///
/// This mirrors yt-dlp's protocol names and also accepts a plain `https`
/// format whose URL points at `.m3u8`/`.mpd`, so extractors that omit
/// `protocol` still stream correctly.
pub fn is_manifest_format(format: &Format) -> bool {
    let protocol = format.protocol.to_ascii_lowercase();
    if protocol == "m3u8_native" || protocol == "m3u8" || protocol == "http_dash_segments" {
        return true;
    }
    url_path_ends_with(&format.url, ".m3u8") || url_path_ends_with(&format.url, ".mpd")
}

fn url_path(url: &str) -> &str {
    let without_fragment = url.split('#').next().unwrap_or(url);
    without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment)
}

fn url_path_ends_with(url: &str, suffix: &str) -> bool {
    url_path(url).to_ascii_lowercase().ends_with(suffix)
}

/// One fragment to fetch and append, in playback order.
#[derive(Debug, Clone)]
struct Frag {
    url: String,
    range: Option<ByteRange>,
    /// Known payload size (from a declared byte range), used for resume.
    size: Option<u64>,
}

impl Frag {
    fn from_segment(segment: Segment) -> Self {
        let size = segment.byte_range.as_ref().and_then(|range| range.length);
        Self {
            url: segment.url,
            range: segment.byte_range,
            size,
        }
    }
}

fn fragments_total(frags: &[Frag]) -> Option<u64> {
    let mut total = 0u64;
    for frag in frags {
        total = total.checked_add(frag.size?)?;
    }
    Some(total)
}

/// Where an existing `.part` file can be resumed from.
///
/// Only fragments with a declared size can be skipped, which covers DASH
/// `SegmentList`/`SegmentBase` and HLS byte-range playlists. For sizing-less
/// HLS media playlists the first fragment cannot be mapped to a byte offset,
/// so assembly restarts from zero (the `.part` is truncated, never corrupted).
fn resume_plan(frags: &[Frag], resume_from: u64) -> (u64, usize) {
    if resume_from == 0 {
        return (0, 0);
    }
    let mut base = 0u64;
    for (index, frag) in frags.iter().enumerate() {
        let Some(size) = frag.size else {
            return (base, index);
        };
        if base + size <= resume_from {
            base += size;
        } else {
            return (base, index);
        }
    }
    (base, frags.len())
}

fn fetch_manifest_text(agent: &ureq::Agent, url: &str, retries: u32) -> Result<String, Error> {
    let response = with_retries(retries, || agent.get(url).call())?;
    let mut text = String::new();
    response.into_reader().read_to_string(&mut text)?;
    Ok(text)
}

fn choose_hls_variant<'a>(
    variants: &'a [manifest::Variant],
    format: &Format,
) -> Option<&'a manifest::Variant> {
    if let Some(height) = format.height {
        if let Some(variant) =
            manifest::select_variant(variants, |variant| variant.height == Some(height))
        {
            return Some(variant);
        }
    }
    manifest::best_variant(variants)
}

fn choose_dash_representation<'a>(
    manifest: &'a manifest::DashManifest,
    format: &Format,
) -> Option<&'a manifest::DashRepresentation> {
    if let Some(found) =
        manifest.find_representation(|representation| representation.id == format.format_id)
    {
        return Some(found);
    }
    let kind = if format.vcodec.as_deref() == Some("none") {
        MediaKind::Audio
    } else {
        MediaKind::Video
    };
    if let Some(height) = format.height {
        if let Some(found) =
            manifest.best_matching(kind, |representation| representation.height == Some(height))
        {
            return Some(found);
        }
    }
    manifest
        .best(kind)
        .or_else(|| manifest.best(MediaKind::Audio))
        .or_else(|| manifest.best(MediaKind::Video))
}

/// Fetch the manifest and expand it into an ordered fragment list.
fn resolve_manifest(
    agent: &ureq::Agent,
    format: &Format,
    options: &DownloadOptions,
) -> Result<Vec<Segment>, Error> {
    let protocol = format.protocol.to_ascii_lowercase();
    let text = fetch_manifest_text(agent, &format.url, options.retries)?;
    let dash = protocol == "http_dash_segments"
        || (protocol != "m3u8_native"
            && protocol != "m3u8"
            && (text.contains("<MPD") || url_path_ends_with(&format.url, ".mpd")));

    if dash {
        let mpd = manifest::parse_mpd(&text, &format.url)?;
        let representation = choose_dash_representation(&mpd, format).ok_or_else(|| {
            Error::NoMedia(format!("no usable DASH representation at {}", format.url))
        })?;
        if representation.segments.is_empty() {
            return Err(Error::NoMedia(format!(
                "DASH representation {} has no segments",
                representation.id
            )));
        }
        return Ok(manifest::fragments(
            representation.init.clone(),
            representation.segments.clone(),
        ));
    }

    match manifest::parse_hls(&text, &format.url)? {
        HlsPlaylist::Media(media) => Ok(media.segments),
        HlsPlaylist::Master(variants) => {
            let variant = choose_hls_variant(&variants, format).ok_or_else(|| {
                Error::NoMedia(format!("no usable HLS variant at {}", format.url))
            })?;
            let media_text = fetch_manifest_text(agent, &variant.uri, options.retries)?;
            match manifest::parse_hls(&media_text, &variant.uri)? {
                HlsPlaylist::Media(media) => Ok(media.segments),
                HlsPlaylist::Master(_) => Err(Error::Manifest(
                    "HLS variant playlist is a nested master playlist".into(),
                )),
            }
        }
    }
}

fn fragment_range_end(range: &ByteRange) -> Option<u64> {
    range
        .length
        .map(|length| range.offset + length.saturating_sub(1))
}

fn retryable_fragment_error(error: &Error) -> bool {
    match error {
        Error::Http(error) => is_retryable(error),
        Error::Io(_) => true,
        _ => false,
    }
}

/// Fetch one fragment, retrying transient failures and slicing the body when a
/// server ignores a declared `Range`.
fn fetch_fragment(agent: &ureq::Agent, frag: &Frag, retries: u32) -> Result<Vec<u8>, Error> {
    let mut used = 0u32;
    loop {
        let attempt = (|| -> Result<Vec<u8>, Error> {
            let mut request = agent.get(&frag.url);
            if let Some(range) = &frag.range {
                let value = match fragment_range_end(range) {
                    Some(end) => format!("bytes={}-{end}", range.offset),
                    None => format!("bytes={}-", range.offset),
                };
                request = request.set("Range", &value);
            }
            let response = request.call()?;
            let status = response.status();
            let mut buffer = Vec::new();
            response.into_reader().read_to_end(&mut buffer)?;
            if let Some(range) = &frag.range {
                if status != 206 {
                    let start = range.offset as usize;
                    if start >= buffer.len() {
                        return Err(Error::Manifest(format!(
                            "byte range {} is outside the response for {}",
                            range.offset, frag.url
                        )));
                    }
                    let end = range
                        .length
                        .map(|length| start + length as usize)
                        .unwrap_or(buffer.len())
                        .min(buffer.len());
                    buffer = buffer[start..end].to_vec();
                }
            }
            Ok(buffer)
        })();

        match attempt {
            Ok(bytes) => return Ok(bytes),
            Err(error) => {
                if used >= retries || !retryable_fragment_error(&error) {
                    return Err(error);
                }
                let wait_ms = 250u64.saturating_mul(1u64 << used.min(4)).min(5_000);
                std::thread::sleep(Duration::from_millis(wait_ms));
                used += 1;
            }
        }
    }
}

/// Download `frags[start_index..]` with `options.concurrent_fragments` workers
/// and append them to `file` strictly in playlist order.
fn download_fragments(
    agent: &ureq::Agent,
    frags: &[Frag],
    start_index: usize,
    keep: u64,
    file: &mut File,
    options: &DownloadOptions,
    total: Option<u64>,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    let workers = options
        .concurrent_fragments
        .max(1)
        .min(frags.len() - start_index);
    let shared = Arc::new(frags.to_vec());
    let cursor = Arc::new(AtomicUsize::new(start_index));
    let (sender, receiver) = mpsc::channel::<(usize, Result<Vec<u8>, Error>)>();
    let mut handles = Vec::with_capacity(workers);

    for _ in 0..workers {
        let agent = agent.clone();
        let shared = Arc::clone(&shared);
        let cursor = Arc::clone(&cursor);
        let sender = sender.clone();
        let retries = options.fragment_retries;
        handles.push(std::thread::spawn(move || loop {
            let index = cursor.fetch_add(1, Ordering::SeqCst);
            if index >= shared.len() {
                break;
            }
            let result = fetch_fragment(&agent, &shared[index], retries);
            if sender.send((index, result)).is_err() {
                break;
            }
        }));
    }
    drop(sender);

    let mut position = keep;
    let mut next = start_index;
    let mut pending: BTreeMap<usize, Vec<u8>> = BTreeMap::new();
    let run_started = Instant::now();
    let mut run_bytes = 0u64;

    while next < frags.len() {
        let (index, result) = receiver.recv().map_err(|_| {
            Error::Manifest("fragment workers stopped before finishing the manifest".into())
        })?;
        pending.insert(index, result?);
        while let Some(bytes) = pending.remove(&next) {
            file.write_all(&bytes)?;
            position += bytes.len() as u64;
            run_bytes += bytes.len() as u64;
            on_progress(position, total);
            next += 1;
            pace(run_started, run_bytes, options.limit_rate);
        }
    }

    for handle in handles {
        let _ = handle.join();
    }
    Ok(position)
}

/// Download and assemble an HLS/DASH stream into `path`.
///
/// Fragments are fetched concurrently (init segment first, then media in
/// playlist order) and written sequentially into `<path>.part`, which is
/// renamed once the whole stream is on disk. Resume only skips fragments whose
/// size is declared by the manifest.
pub fn download_manifest(
    format: &Format,
    path: &Path,
    options: &DownloadOptions,
    on_progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<u64, Error> {
    if is_canceled(options) {
        return Err(Error::Canceled);
    }
    let agent = http::agent();
    let segments = resolve_manifest(&agent, format, options)?;
    let frags: Vec<Frag> = segments.into_iter().map(Frag::from_segment).collect();
    if frags.is_empty() {
        return Err(Error::NoMedia(format.url.clone()));
    }

    let write_path = if options.part {
        part_path(path)
    } else {
        path.to_path_buf()
    };
    create_parent(&write_path)?;

    let resume_from = if options.resume && options.part {
        fs::metadata(&write_path)
            .map(|meta| meta.len())
            .unwrap_or(0)
    } else {
        0
    };
    let total = fragments_total(&frags);
    let (keep, start_index) = match total {
        Some(total) if resume_from > total => (0, 0),
        _ => resume_plan(&frags, resume_from),
    };

    if start_index >= frags.len() {
        // Every fragment is already in the part file.
        if options.part {
            if path.exists() {
                fs::remove_file(path)?;
            }
            fs::rename(&write_path, path)?;
        }
        return Ok(keep);
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .open(&write_path)?;
    file.set_len(keep)?;
    file.seek(SeekFrom::Start(keep))?;
    if keep > 0 {
        on_progress(keep, total);
    }

    let position = download_fragments(
        &agent,
        &frags,
        start_index,
        keep,
        &mut file,
        options,
        total,
        on_progress,
    )?;
    file.flush()?;
    drop(file);

    if options.part {
        if path.exists() {
            fs::remove_file(path)?;
        }
        fs::rename(&write_path, path)?;
    }
    Ok(position)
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
    options: &DownloadOptions,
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
        download_to(format, &path, options, &mut |done, total| {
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
        download_to(format, &temp, options, &mut |done, total| {
            on_progress(&final_name, done, total);
        })?;
        temps.push(temp);
    }

    if is_canceled(options) {
        return Err(Error::Canceled);
    }
    match merge_ffmpeg(&temps, &final_path) {
        Ok(()) => {
            for temp in &temps {
                let _ = fs::remove_file(temp);
            }
            Ok(final_path)
        }
        // Keep the per-stream files so a rerun can reuse (and resume) them.
        Err(err) => Err(err),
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
    fn part_path_appends_matching_ytdlp() {
        assert_eq!(
            part_path(Path::new("a/b.mp4")),
            PathBuf::from("a/b.mp4.part")
        );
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

    /// A one-request HTTP server that honours `Range`, used to prove that a
    /// `.part` file causes a real resume request rather than a restart.
    #[test]
    fn resumes_from_part_with_range_request() {
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};
        use std::thread;

        let body: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8).collect();
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let served = Arc::clone(&seen);
        let payload = body.clone();

        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            let mut buffer = [0u8; 4096];
            let read = socket.read(&mut buffer).expect("read request");
            let request = String::from_utf8_lossy(&buffer[..read]).to_string();
            served.lock().expect("lock").push(request.clone());

            let start = request
                .lines()
                .find_map(|line| line.strip_prefix("Range: bytes="))
                .and_then(|value| value.split('-').next())
                .and_then(|value| value.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let start = (start as usize).min(payload.len());
            let rest = &payload[start..];
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nConnection: close\r\n\r\n",
                rest.len(),
                start,
                payload.len() - 1,
                payload.len()
            );
            socket.write_all(header.as_bytes()).expect("header");
            socket.write_all(rest).expect("body");
        });

        let dir = std::env::temp_dir().join(format!("ytdlp-rs-resume-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("temp dir");
        let final_path = dir.join("out.bin");
        let part = dir.join("out.bin.part");
        fs::write(&part, &body[..50_000]).expect("seed part");

        let format = Format {
            format_id: "0".into(),
            url: format!("http://{address}/file"),
            ..Default::default()
        };
        let mut progress = Vec::new();
        let downloaded = download_to(
            &format,
            &final_path,
            &DownloadOptions::default(),
            &mut |done, total| progress.push((done, total)),
        )
        .expect("download");

        assert_eq!(downloaded, body.len() as u64);
        assert_eq!(fs::read(&final_path).expect("final"), body);
        assert!(!part.exists(), "part file should be renamed away");
        assert_eq!(progress.first().map(|(done, _)| *done), Some(50_000));

        let requests = seen.lock().expect("lock");
        assert!(
            requests
                .iter()
                .any(|request| request.contains("Range: bytes=50000-")),
            "expected a resume request, got: {:?}",
            *requests
        );

        server.join().expect("server");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_routing_detects_protocols_and_extensions() {
        let mut format = Format {
            protocol: "m3u8_native".into(),
            ..Default::default()
        };
        assert!(is_manifest_format(&format));

        format.protocol = "http_dash_segments".into();
        assert!(is_manifest_format(&format));

        format.protocol = "https".into();
        format.url = "https://cdn.test/a/b.m3u8?token=1".into();
        assert!(is_manifest_format(&format));
        format.url = "https://cdn.test/a/b.mpd#frag".into();
        assert!(is_manifest_format(&format));
        format.url = "https://cdn.test/a/b.mp4".into();
        assert!(!is_manifest_format(&format));
        format.url = "https://cdn.test/a/b.mdpx".into();
        assert!(!is_manifest_format(&format));
    }

    #[test]
    fn resume_plan_skips_only_known_fragments() {
        let frags = vec![
            Frag {
                url: "a".into(),
                range: None,
                size: Some(10),
            },
            Frag {
                url: "b".into(),
                range: None,
                size: Some(20),
            },
            Frag {
                url: "c".into(),
                range: None,
                size: Some(30),
            },
        ];
        assert_eq!(resume_plan(&frags, 0), (0, 0));
        assert_eq!(resume_plan(&frags, 10), (10, 1));
        assert_eq!(resume_plan(&frags, 15), (10, 1));
        assert_eq!(resume_plan(&frags, 60), (60, 3));
        assert_eq!(fragments_total(&frags), Some(60));

        let unknown = vec![Frag {
            url: "x".into(),
            range: None,
            size: None,
        }];
        assert_eq!(resume_plan(&unknown, 5), (0, 0));
        assert_eq!(fragments_total(&unknown), None);
    }

    /// Serve a master playlist, a media playlist and three segments with
    /// staggered delays, then prove that concurrent fragment downloads are
    /// reassembled in playlist order.
    #[test]
    fn manifest_downloads_fragments_out_of_order_with_two_workers() {
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
        use std::sync::{Arc, Mutex};
        use std::thread;

        const MASTER: &str = "#EXTM3U
#EXT-X-STREAM-INF:BANDWIDTH=1000000,RESOLUTION=640x360
media.m3u8
";
        const MEDIA: &str = "#EXTM3U
#EXT-X-TARGETDURATION:2
#EXTINF:2.0,
seg0.ts
#EXTINF:2.0,
seg1.ts
#EXTINF:2.0,
seg2.ts
#EXT-X-ENDLIST
";

        let payloads: Vec<Vec<u8>> = vec![vec![b'A'; 1000], vec![b'B'; 1200], vec![b'C'; 900]];
        let delays = [120u64, 0, 60];

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("nonblocking");
        let address = listener.local_addr().expect("addr");
        let stop = Arc::new(AtomicBool::new(false));
        let connection_handles = Arc::new(Mutex::new(Vec::new()));
        let server_payloads = payloads.clone();

        let server = {
            let stop = Arc::clone(&stop);
            let connection_handles = Arc::clone(&connection_handles);
            thread::spawn(move || {
                while !stop.load(AtomicOrdering::SeqCst) {
                    match listener.accept() {
                        Ok((mut socket, _)) => {
                            let payloads = server_payloads.clone();
                            let handle = thread::spawn(move || {
                                let mut request = Vec::new();
                                let mut chunk = [0u8; 1024];
                                loop {
                                    let read = socket.read(&mut chunk).unwrap_or(0);
                                    if read == 0 {
                                        break;
                                    }
                                    request.extend_from_slice(&chunk[..read]);
                                    if request.windows(4).any(|window| window == b"\r\n\r\n") {
                                        break;
                                    }
                                }
                                let request = String::from_utf8_lossy(&request);
                                let path = request
                                    .lines()
                                    .next()
                                    .and_then(|line| line.split_whitespace().nth(1))
                                    .unwrap_or("/");
                                let (body, delay) = match path {
                                    "/master.m3u8" => (MASTER.as_bytes().to_vec(), 0),
                                    "/media.m3u8" => (MEDIA.as_bytes().to_vec(), 0),
                                    "/seg0.ts" => (payloads[0].clone(), delays[0]),
                                    "/seg1.ts" => (payloads[1].clone(), delays[1]),
                                    "/seg2.ts" => (payloads[2].clone(), delays[2]),
                                    _ => (Vec::new(), 0),
                                };
                                if delay > 0 {
                                    thread::sleep(Duration::from_millis(delay));
                                }
                                let status = if body.is_empty() {
                                    "404 Not Found"
                                } else {
                                    "200 OK"
                                };
                                let header = format!(
                                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                    body.len()
                                );
                                let _ = socket.write_all(header.as_bytes());
                                let _ = socket.write_all(&body);
                            });
                            connection_handles.lock().expect("lock").push(handle);
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                        }
                        Err(error) => panic!("accept failed: {error}"),
                    }
                }
            })
        };

        let dir = std::env::temp_dir().join(format!(
            "ytdlp-rs-manifest-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        let final_path = dir.join("out.ts");

        let format = Format {
            format_id: "hls".into(),
            url: format!("http://{address}/master.m3u8"),
            protocol: "m3u8_native".into(),
            ..Default::default()
        };
        let options = DownloadOptions {
            concurrent_fragments: 2,
            fragment_retries: 3,
            ..DownloadOptions::default()
        };
        let mut progress = Vec::new();
        let downloaded = download_to(&format, &final_path, &options, &mut |done, total| {
            progress.push((done, total));
        })
        .expect("manifest download");

        let expected: Vec<u8> = payloads.concat();
        assert_eq!(downloaded, expected.len() as u64);
        assert_eq!(
            fs::read(&final_path).expect("read output"),
            expected,
            "fragments must be written in playlist order"
        );
        assert!(
            !part_path(&final_path).exists(),
            "part file must be renamed"
        );
        assert!(
            progress.windows(2).all(|pair| pair[0].0 <= pair[1].0),
            "progress must be monotonic: {progress:?}"
        );
        assert_eq!(
            progress.last().map(|(done, _)| *done),
            Some(expected.len() as u64)
        );

        stop.store(true, AtomicOrdering::SeqCst);
        server.join().expect("server thread");
        for handle in connection_handles.lock().expect("lock").drain(..) {
            let _ = handle.join();
        }
        let _ = fs::remove_dir_all(&dir);
    }
}
