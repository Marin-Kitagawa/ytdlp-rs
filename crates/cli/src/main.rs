//! `ytdlp` — the CLI surface. Flags mirror the ones users already type.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;
use ytdlp_core::download::{self, DEFAULT_TEMPLATE};
use ytdlp_core::model::human_bytes;
use ytdlp_core::playlist::{extract_playlist_with, is_playlist_url, read_batch_file};
use ytdlp_core::postprocess::{self, MediaMetadata, PostProcessOptions};
use ytdlp_core::queue::{DownloadQueue, JobState};
use ytdlp_core::{
    extractor::extract_with, resolve, resolve_sorted, Ctx, Info, SelectError, Selection,
    DEFAULT_SELECTOR,
};

#[derive(Parser, Debug)]
#[command(
    name = "ytdlp",
    version,
    about = "Rust port of yt-dlp (vertical slice): extract, list formats, download",
    after_help = "Examples:\n  ytdlp -F https://site/page\n  ytdlp -f 'bv*[height<=1080]+ba/b' https://site/page\n  ytdlp -o \"D:/Media/%(title)s.%(ext)s\" -f best https://site/page"
)]
struct Cli {
    /// Page or direct media URL
    url: Option<String>,

    /// Format selector (yt-dlp syntax)
    #[arg(short = 'f', long, default_value = DEFAULT_SELECTOR)]
    format: String,

    /// Sort formats before selection (-S syntax, e.g. "res:1080,ext:mp4")
    #[arg(short = 'S', long = "format-sort", allow_hyphen_values = true)]
    format_sort: Option<String>,

    /// List available formats and exit
    #[arg(short = 'F', long = "list-formats")]
    list_formats: bool,

    /// Print the info dict as JSON and exit
    #[arg(short = 'J', long = "dump-json")]
    dump_json: bool,

    /// Output path or template ("dir/" or "dir/%(title)s.%(ext)s")
    #[arg(short = 'o', long = "output")]
    output: Option<PathBuf>,

    /// Resume partially downloaded files (default)
    #[arg(short = 'c', long = "continue", conflicts_with = "no_continue")]
    continue_flag: bool,

    /// Use `.part` files (default)
    #[arg(long = "part", conflicts_with = "no_part")]
    part_flag: bool,

    /// Do not resume a partial `.part` download (resume is the default)
    #[arg(long = "no-continue")]
    no_continue: bool,

    /// Write directly to the output file instead of `<file>.part`
    #[arg(long = "no-part")]
    no_part: bool,

    /// Retries for transient HTTP failures
    #[arg(short = 'R', long, default_value_t = 10)]
    retries: u32,

    /// Parallel downloads for batch/playlist URLs
    #[arg(short = 'j', long = "jobs", default_value_t = 1)]
    jobs: usize,

    /// Rate limit, e.g. 500K or 4M
    #[arg(short = 'r', long = "limit-rate", value_parser = parse_rate)]
    limit_rate: Option<u64>,

    /// Concurrent fragment downloads for HLS/DASH
    #[arg(short = 'N', long = "concurrent-fragments", default_value_t = 1)]
    concurrent_fragments: usize,

    /// Retries per manifest fragment
    #[arg(long = "fragment-retries", default_value_t = 10)]
    fragment_retries: u32,

    /// Resolve and print what would happen, without downloading
    #[arg(long)]
    simulate: bool,

    /// Verbose extractor logging to stderr
    #[arg(short = 'v', long)]
    verbose: bool,

    /// List registered extractors and exit
    #[arg(long = "print-extractors")]
    print_extractors: bool,

    /// Proxy URL (http:// or socks5://)
    #[arg(long)]
    proxy: Option<String>,

    /// Override the User-Agent header
    #[arg(long = "user-agent")]
    user_agent: Option<String>,

    /// Referer header
    #[arg(long)]
    referer: Option<String>,

    /// Netscape-format cookies.txt
    #[arg(long)]
    cookies: Option<PathBuf>,

    /// List playlist entries without resolving each video
    #[arg(long = "flat-playlist")]
    flat_playlist: bool,

    /// Read URLs from a file, one per line (# comments ignored)
    #[arg(short = 'a', long = "batch-file")]
    batch_file: Option<PathBuf>,

    /// Stop after N playlist entries
    #[arg(long = "playlist-end")]
    playlist_end: Option<usize>,

    /// Extract audio into a separate file
    #[arg(short = 'x', long = "extract-audio")]
    extract_audio: bool,

    /// Audio format for -x: mp3, m4a, flac, opus, wav, best
    #[arg(long = "audio-format")]
    audio_format: Option<String>,

    /// Remux into another container using stream copy
    #[arg(long = "remux-video")]
    remux_video: Option<String>,

    /// Re-encode into another container
    #[arg(long = "recode-video")]
    recode_video: Option<String>,

    /// Embed the video thumbnail
    #[arg(long = "embed-thumbnail")]
    embed_thumbnail: bool,

    /// Embed title/artist/comment metadata
    #[arg(long = "embed-metadata")]
    embed_metadata: bool,

    /// Keep the source video after postprocessing
    #[arg(short = 'k', long = "keep-video")]
    keep_video: bool,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<(), Box<dyn std::error::Error>> {
    if cli.print_extractors {
        for key in ytdlp_core::extractor::registry_keys() {
            println!("{key}");
        }
        return Ok(());
    }

    let net = ytdlp_core::auth::NetOptions {
        user_agent: cli.user_agent.clone(),
        referer: cli.referer.clone(),
        proxy: cli.proxy.clone(),
        cookie_file: cli.cookies.clone(),
        cookies: Vec::new(),
    };
    let ctx = if cli.verbose {
        Ctx::verbose_with_net(net)
    } else {
        Ctx::with_net(net)
    };
    let mut urls: Vec<String> = Vec::new();
    if let Some(url) = &cli.url {
        urls.push(url.clone());
    }
    if let Some(batch) = &cli.batch_file {
        urls.extend(read_batch_file(batch)?);
    }
    if urls.is_empty() {
        return Err("a URL or -a/--batch-file is required (see --help)".into());
    }

    if cli.jobs > 1 && !cli.flat_playlist && !cli.dump_json && !cli.list_formats && !cli.simulate {
        return run_queue(&cli, &ctx, &urls);
    }

    let total = urls.len();
    let mut failures = 0usize;
    for (index, url) in urls.iter().enumerate() {
        if total > 1 {
            eprintln!("[{}/{}] {url}", index + 1, total);
        }
        if let Err(error) = process_url(&cli, &ctx, url) {
            eprintln!("error: {error}");
            failures += 1;
        }
    }
    if failures > 0 {
        return Err(format!("{failures} of {total} URL(s) failed").into());
    }
    Ok(())
}

fn download_options(cli: &Cli) -> download::DownloadOptions {
    download::DownloadOptions {
        resume: cli.continue_flag || !cli.no_continue,
        part: cli.part_flag || !cli.no_part,
        retries: cli.retries,
        limit_rate: cli.limit_rate,
        concurrent_fragments: cli.concurrent_fragments,
        fragment_retries: cli.fragment_retries,
        cancel: None,
    }
}

fn run_queue(cli: &Cli, ctx: &Ctx, urls: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let (out_dir, template) = destination(cli.output.clone());
    let options = download_options(cli);
    let queue = DownloadQueue::new(cli.jobs);
    let mut prepared = 0usize;

    for url in urls {
        let targets: Vec<String> = if is_playlist_url(url) {
            match extract_playlist_with(ctx, url, cli.playlist_end) {
                Ok(playlist) => {
                    println!(
                        "{}  [{}]  {} entries",
                        playlist.title,
                        playlist.id,
                        playlist.entries.len()
                    );
                    playlist
                        .entries
                        .into_iter()
                        .map(|entry| entry.url)
                        .collect()
                }
                Err(error) => {
                    eprintln!("error: {error}");
                    continue;
                }
            }
        } else {
            vec![url.clone()]
        };

        for target in targets {
            match prepare_job(cli, ctx, &target) {
                Ok((info, selection)) => {
                    queue.enqueue(
                        info,
                        selection,
                        out_dir.clone(),
                        template.clone(),
                        options.clone(),
                    );
                    prepared += 1;
                }
                Err(error) => eprintln!("error: {error}"),
            }
        }
    }

    if prepared == 0 {
        return Err("no jobs were prepared".into());
    }
    eprintln!(
        "queued {prepared} job(s), {} at a time",
        queue.max_parallel()
    );

    loop {
        let snapshots = queue.snapshot();
        if !snapshots.iter().any(|job| job.state.is_active()) {
            let mut failed = 0usize;
            for job in &snapshots {
                match &job.state {
                    JobState::Done(path) => println!("saved: {}", path.display()),
                    JobState::Failed(error) => {
                        eprintln!("error: {} - {error}", job.title);
                        failed += 1;
                    }
                    _ => {}
                }
            }
            if failed > 0 {
                return Err(format!("{failed} job(s) failed").into());
            }
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    Ok(())
}

fn prepare_job(
    cli: &Cli,
    ctx: &Ctx,
    url: &str,
) -> Result<(Info, Selection), Box<dyn std::error::Error>> {
    let info = extract_with(ctx, url)?;
    let selection = match cli.format_sort.as_deref() {
        Some(sort) => resolve_sorted(&info, &cli.format, sort)?,
        None => resolve(&info, &cli.format)?,
    };
    println!("{}  [{}]  -> {}", info.title, info.id, selection.format_id);
    Ok((info, selection))
}

fn process_url(cli: &Cli, ctx: &Ctx, url: &str) -> Result<(), Box<dyn std::error::Error>> {
    if is_playlist_url(url) {
        let playlist = extract_playlist_with(ctx, url, cli.playlist_end)?;
        if cli.flat_playlist {
            if cli.dump_json {
                println!("{}", serde_json::to_string_pretty(&playlist)?);
            } else {
                println!(
                    "{}  [{}]  {} entries",
                    playlist.title,
                    playlist.id,
                    playlist.entries.len()
                );
                for (index, entry) in playlist.entries.iter().enumerate() {
                    let duration = entry
                        .duration
                        .map(|value| format!("{value:.0}s"))
                        .unwrap_or_else(|| "-".to_string());
                    println!(
                        "{:>3}  {:<12}  {:>7}  {}",
                        index + 1,
                        entry.id,
                        duration,
                        entry.title
                    );
                }
            }
            return Ok(());
        }
        if playlist.entries.is_empty() {
            return Err(format!(
                "playlist `{}` has no entries (private, empty, or unsupported shape)",
                playlist.id
            )
            .into());
        }
        println!(
            "{}  [{}]  {} entries",
            playlist.title,
            playlist.id,
            playlist.entries.len()
        );
        for (index, entry) in playlist.entries.iter().enumerate() {
            eprintln!("[{}/{}] {}", index + 1, playlist.entries.len(), entry.title);
            process_single(cli, ctx, &entry.url)?;
        }
        return Ok(());
    }
    process_single(cli, ctx, url)
}

fn process_single(cli: &Cli, ctx: &Ctx, url: &str) -> Result<(), Box<dyn std::error::Error>> {
    let info = extract_with(ctx, url)?;

    if cli.dump_json {
        println!("{}", info.to_json()?);
        return Ok(());
    }

    if cli.list_formats {
        print_formats(&info);
        return Ok(());
    }

    let selection = match cli.format_sort.as_deref() {
        Some(sort) => resolve_sorted(&info, &cli.format, sort)?,
        None => resolve(&info, &cli.format)?,
    };
    println!(
        "{}  [{}]\n  selected: {}",
        info.title,
        info.id,
        selection.summary()
    );
    if let Some(total) = selection.total_bytes() {
        println!("  total:    ~{}", human_bytes(total));
    }

    if cli.simulate {
        return Ok(());
    }

    let (out_dir, template) = destination(cli.output.clone());
    let options = download::DownloadOptions {
        resume: cli.continue_flag || !cli.no_continue,
        part: cli.part_flag || !cli.no_part,
        retries: cli.retries,
        limit_rate: cli.limit_rate,
        concurrent_fragments: cli.concurrent_fragments,
        fragment_retries: cli.fragment_retries,
        cancel: None,
    };
    let mut last_report = 0u64;
    let path = download::download_selection(
        &selection,
        &info,
        &out_dir,
        &template,
        &options,
        &mut |label, done, total| {
            // Progress restarts at 0 for each file in a merge, so the delta
            // must not subtract the previous file's count.
            if done < last_report {
                last_report = 0;
            }
            if should_report(last_report, done, total) {
                last_report = done;
                report_progress(label, done, total);
            }
        },
    )?;
    eprintln!();
    println!("saved: {}", path.display());

    let wants_post = cli.extract_audio
        || cli.audio_format.is_some()
        || cli.remux_video.is_some()
        || cli.recode_video.is_some()
        || cli.embed_thumbnail
        || cli.embed_metadata;
    if wants_post {
        let thumbnail = if cli.embed_thumbnail {
            info.thumbnail
                .as_deref()
                .map(|url| {
                    let thumb = out_dir.join(format!("{}.thumb.jpg", info.id));
                    fetch_thumbnail(url, &thumb).map(|_| thumb)
                })
                .transpose()?
        } else {
            None
        };
        let metadata = cli.embed_metadata.then(|| {
            MediaMetadata::from_info_fields(
                &info.title,
                info.uploader.as_deref(),
                &info.webpage_url,
            )
        });
        let options = PostProcessOptions {
            extract_audio: cli.extract_audio,
            audio_format: cli.audio_format.clone(),
            remux_video: cli.remux_video.clone(),
            recode_video: cli.recode_video.clone(),
            embed_thumbnail: cli.embed_thumbnail,
            embed_metadata: cli.embed_metadata,
            keep_video: cli.keep_video,
        };
        let result = postprocess::run(&path, thumbnail.as_deref(), metadata.as_ref(), &options)?;
        println!("postprocessed: {}", result.primary.display());
        if let Some(thumb) = thumbnail {
            let _ = std::fs::remove_file(thumb);
        }
    }
    Ok(())
}

fn fetch_thumbnail(url: &str, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let response = ytdlp_core::http::agent().get(url).call()?;
    let mut reader = response.into_reader();
    let mut file = std::fs::File::create(path)?;
    std::io::copy(&mut reader, &mut file)?;
    Ok(())
}

/// Parse `500K`, `4.2M`, `1G`, or a raw byte count.
fn parse_rate(value: &str) -> Result<u64, String> {
    let text = value.trim();
    let (number, multiplier) = match text.chars().last().map(|c| c.to_ascii_lowercase()) {
        Some('k') => (&text[..text.len() - 1], 1_000f64),
        Some('m') => (&text[..text.len() - 1], 1_000_000f64),
        Some('g') => (&text[..text.len() - 1], 1_000_000_000f64),
        _ => (text, 1f64),
    };
    number
        .parse::<f64>()
        .ok()
        .filter(|rate| *rate > 0.0)
        .map(|rate| (rate * multiplier) as u64)
        .ok_or_else(|| format!("invalid rate `{value}` (try 500K or 4M)"))
}

/// Throttle progress output. `saturating_sub` matters: a merge restarts the
/// byte count for the second file, and a raw subtraction panics there.
fn should_report(last_report: u64, done: u64, total: Option<u64>) -> bool {
    done.saturating_sub(last_report) >= 256 * 1024 || total == Some(done)
}

fn report_progress(label: &str, done: u64, total: Option<u64>) {
    let name = Path::new(label)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(label);
    match total {
        Some(total) if total > 0 => {
            let pct = (done as f64 / total as f64 * 100.0).min(100.0);
            let width = 24usize;
            let filled = ((pct / 100.0) * width as f64).round() as usize;
            eprint!(
                "\r  [{}] {:>5.1}%  {}/{}  {}",
                "#".repeat(filled) + &".".repeat(width - filled),
                pct,
                human_bytes(done),
                human_bytes(total),
                name
            );
        }
        _ => eprint!("\r  {}  {}", human_bytes(done), name),
    }
    let _ = std::io::stderr().flush();
}

fn destination(output: Option<PathBuf>) -> (PathBuf, String) {
    match output {
        None => (PathBuf::from("."), DEFAULT_TEMPLATE.to_string()),
        Some(path) => {
            let raw = path.to_string_lossy().to_string();
            let looks_like_dir = raw.ends_with('/') || raw.ends_with('\\') || path.is_dir();
            if looks_like_dir {
                (path, DEFAULT_TEMPLATE.to_string())
            } else {
                let dir = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| DEFAULT_TEMPLATE.to_string());
                (dir, name)
            }
        }
    }
}

fn print_formats(info: &Info) {
    println!("{}  [{}]", info.title, info.id);
    if let Some(uploader) = &info.uploader {
        println!("  by {uploader}");
    }
    if let Some(duration) = info.duration_label() {
        println!("  duration {duration}");
    }
    println!();
    println!(
        "{:<6} {:<7} {:<14} {:<18} {:>10}  {}",
        "ID", "EXT", "RESOLUTION", "PROTOCOL", "SIZE", "CODECS"
    );
    println!("{}", "-".repeat(78));
    for format in &info.formats {
        let size = format
            .bytes()
            .map(human_bytes)
            .unwrap_or_else(|| "~".to_string());
        let codecs = match (&format.vcodec, &format.acodec) {
            (Some(v), Some(a)) => format!("{v}/{a}"),
            (Some(v), None) => v.clone(),
            (None, Some(a)) => format!("?/{a}"),
            (None, None) => "?".into(),
        };
        println!(
            "{:<6} {:<7} {:<14} {:<18} {:>10}  {}",
            format.format_id,
            format.ext,
            format.resolution().unwrap_or_else(|| "-".into()),
            format.protocol,
            size,
            codecs
        );
    }
    println!();
    println!("hint: -f 'bv*+ba/b' merges best video + best audio, falling back to a single file");
}

#[allow(dead_code)]
fn explain_no_match(err: SelectError) -> String {
    match err {
        SelectError::NoMatch(sel) => format!(
            "no format matched `{sel}`. Run with -F to see available format ids and heights."
        ),
        other => other.to_string(),
    }
}

#[allow(dead_code)]
fn _assert_selection_used(_: &Selection) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_throttle_survives_a_restarted_file() {
        // Second file of a merge: done restarts at 0 while last_report is the
        // first file's size. This used to panic with a subtraction overflow.
        assert!(!should_report(73_403_376, 0, Some(61_979_811)));
        assert!(should_report(0, 300 * 1024, None));
    }

    #[test]
    fn progress_reports_on_threshold_and_completion() {
        assert!(!should_report(1024 * 1024, 1024 * 1024 + 1000, None));
        assert!(should_report(1024 * 1024, 1024 * 1024 + 300 * 1024, None));
        assert!(should_report(
            1024 * 1024,
            1024 * 1024 + 1000,
            Some(1024 * 1024 + 1000)
        ));
    }

    #[test]
    fn rate_suffixes() {
        assert_eq!(parse_rate("500K"), Ok(500_000));
        assert_eq!(parse_rate("4.2M"), Ok(4_200_000));
        assert_eq!(parse_rate("1G"), Ok(1_000_000_000));
        assert_eq!(parse_rate("2048"), Ok(2048));
        assert!(parse_rate("nope").is_err());
        assert!(parse_rate("0").is_err());
    }
}
