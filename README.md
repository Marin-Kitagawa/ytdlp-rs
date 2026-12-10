# ytdlp-rs

**A Rust port of [yt-dlp](https://github.com/yt-dlp/yt-dlp)** — one extraction engine, three shells: a CLI, a GPUI Kit desktop app, and an Android app.

[![License: Unlicense](https://img.shields.io/badge/license-Unlicense-22C55E)](LICENSE)
[![Rust 1.100](https://img.shields.io/badge/rust-1.100-orange)](https://www.rust-lang.org)
[![Status: vertical slice](https://img.shields.io/badge/status-vertical%20slice-yellow)](#what-is-not-ported)

> **Scope, stated up front.** Upstream yt-dlp is 939 extractor modules and roughly 222k lines of Python. This repository is a production-grade *vertical slice*: the engine, the `-f` selector semantics, the download path, and all three surfaces are real. Site coverage is not. See [What is not ported](#what-is-not-ported).

<img src="docs/diagrams/architecture.svg" alt="Architecture: the CLI, GPUI Kit desktop app and Android app all call the same ytdlp-core engine, which uses an extractor registry for network extraction and a downloader for ranged HTTP and ffmpeg merging." width="100%">

## Why this shape

GPUI Kit is a desktop framework: its own documentation targets macOS, Windows and Linux. It has no Android or iOS backend, so a mobile app cannot be built with it.

The response is not to duplicate the engine. It is one pure-Rust core with three consumers:

- **CLI** links the core directly.
- **Desktop** links the core directly and renders with GPUI Kit.
- **Android** loads the same core as `libytdlp_rs.so` over JNI and renders with Kotlin + Compose.

The mobile app therefore gets identical extraction, selection and download behaviour without reimplementing any of it.

## What works

| Piece | State |
| --- | --- |
| `ytdlp-core` — model, `-f`/`-S` selectors, extractor registry, HLS/DASH, downloader, ffmpeg | done, 194 unit tests |
| Site extractors — 12 sites plus youtube/direct/generic | fixture-tested; Vimeo and YouTube verified live |
| Download pipeline — resume, `.part`, retries, rate limit, concurrent fragments | verified end-to-end |
| YouTube — InnerTube via visionOS + `visitorData`, ANDROID fallback, playlist browse | verified end-to-end |
| HLS / DASH — parse, assemble, ordered concurrent fragments | verified live (585 MB, 4 workers) |
| Post-processing — extract audio, remux, recode, embed thumbnail/metadata | verified end-to-end |
| Network — Netscape cookies, proxy, User-Agent, Referer | implemented with offline tests |
| `ytdlp` CLI — extraction, selection, playlists, batch, download, postprocess | verified on live URLs, 3 CLI tests |
| `ytdlp-desktop` — GPUI Kit app | built, run, GUI download verified through the accessibility tree |
| `ytdlp-ffi` — JNI surface | builds for arm64-v8a and x86_64 |
| Android app — Kotlin + Compose | APK builds and packages both ABIs |

Release binaries (Windows, x86_64): `ytdlp.exe` 5.8 MB, `ytdlp-desktop.exe` 28.0 MB.

## Site coverage

Thirty-two extractors ship: `youtube`, `direct`, `vimeo`, `dailymotion`, `streamable`, `imgur`, `archive.org`, `peertube`, `bandcamp`, `rumble`, `bitchute`, `newgrounds`, `reddit`, `coub`, `loom`, `wistia`, `vidyard`, `brightcove`, `jwplatform`, `kaltura`, `sproutvideo`, `videopress`, `mixcloud`, `acast`, `audioboom`, `audius`, `clyp`, `hearthis.at`, `freesound`, `acfun`, `odnoklassniki`, and the `generic` HTML/OpenGraph fallback. The 29 site ports are fixture-tested; YouTube, Vimeo and nine audio/community sites were also exercised live. Upstream has 941.

`ytdlp --print-extractors` lists them in registry order.

## Quick start

```powershell
# list formats
ytdlp -F "https://www.youtube.com/watch?v=4TqZZrLD6jI"

# resolve without downloading (see what would merge)
ytdlp --simulate -f "bv*[height<=720]+ba/b" "<URL>"

# download, merging video and audio when needed
ytdlp -o "D:/Media/" -f "bv*+ba/b" "<URL>"

# interrupted? run the same command again: it resumes from the .part file
# force a restart, or cap the transfer at 2 MB/s
ytdlp --no-continue -f 394 "<URL>"
ytdlp -r 2M -f 394 "<URL>"

# HLS/DASH with four fragment workers
ytdlp -N 4 "<URL-or-manifest>"

# extract audio, batches, playlists
ytdlp -x --audio-format mp3 "<URL>"
ytdlp -a urls.txt
ytdlp --flat-playlist --playlist-end 10 "<playlist URL>"

# JSON info dict, same shape as yt-dlp's -J
ytdlp -J "<URL>"

# desktop app, optionally pre-loaded
ytdlp-desktop
$env:YTDLP_RS_URL="<URL>"; ytdlp-desktop
```

`ytdlp-desktop` needs `ffmpeg` on `PATH` only when the selection is a merge; single-file downloads work without it.

## How it works

### Format selection

The selector is the part of yt-dlp worth getting exactly right, so it is a parser, not a string comparison.

| Syntax | Meaning |
| --- | --- |
| `best` / `b`, `worst` / `w` | best or worst combined stream |
| `bestvideo` / `bv`, `bestaudio` / `ba` | strictly video-only / audio-only |
| `bv*`, `ba*` | allow a combined stream as a fallback |
| `137+140` | explicit format ids, merged |
| `bv*[height<=1080]+ba/b` | filters, a merge, and an ordered fallback chain |
| `all`, `mergeall` | every matching format |

Filters support `=`, `!=`, `<`, `<=`, `>`, `>=`, `^=`, `$=` over `height`, `width`, `fps`, `tbr`, `vbr`, `abr`, `asr`, `filesize`, `ext`, `vcodec`, `acodec`, `protocol`, `format_id`, `lang`, `format_note`, with `K`/`M`/`G` suffixes (`filesize<100M`).

Two deliberate behaviours go beyond a naive implementation:

1. `bv*+ba/b` falls back to a single progressive file when a site exposes no split streams.
2. If the chosen video stream already carries audio, a requested separate audio track is dropped instead of being merged twice.

### Extraction

```rust
pub trait Extractor: Send + Sync {
    fn key(&self) -> &'static str;
    fn suitable(&self, url: &str) -> bool;
    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error>;
}
```

Three implementations ship: `youtube`, `generic` (OpenGraph, `<video>`/`<source>`, JSON-LD, media-URL scan), and `direct` (a URL that already points at a file or manifest). Adding a site is one module and one line in the registry.

### YouTube

YouTube is the hard case, and it is solved without a JavaScript runtime.

<img src="docs/diagrams/youtube-flow.svg" alt="Sequence: the client reads visitorData from the watch page, posts it to the InnerTube player endpoint as the visionOS client, receives direct format URLs, then downloads media from googlevideo with ranged requests." width="100%">

1. GET the watch page and read `visitorData`.
2. POST the InnerTube `player` endpoint as the **visionOS** client (the client upstream uses for JS-free playback), falling back to **ANDROID** if visionOS refuses.
3. Parse `streamingData`: map itags, MIME codecs, `abr`/`vbr`, sizes; drop duplicates, `signatureCipher` entries (nsig), and manifests (`.m3u8`/`.mpd`, which the downloader cannot enumerate).

Media URLs from YouTube carry `rqh=1`: a plain GET stalls or 403s, and some clients cap the range size. The downloader sends sequential ranged requests — 8 MiB per request, dropping to 128 KiB when a server refuses — so merged downloads work without a full-file GET.

This is the most fragile part of the port. If YouTube retires those clients, extraction fails with a clear error instead of returning dead URLs. No cookies, no PO-token provider, no JavaScript.

### Downloading

Downloads follow yt-dlp's resume model:

- Bytes go to `<file>.part`; the target file appears only after a complete transfer.
- Rerunning the same command resumes with `Range: bytes=<part-size>-`. A `206` appends, a `200` restarts from zero, and a `416` means the part was already complete.
- `-c/--continue` is the default; `--no-continue` restarts, `--no-part` writes directly to the target.
- `-R/--retries N` (default 10) retries transport errors, `5xx` and `429` with exponential backoff.
- `-r/--limit-rate` accepts `500K`, `4.2M`, `1G`.
- Merge via `ffmpeg -c copy` into `mp4`, `webm` or `mkv`; per-stream files survive a failed merge so a rerun reuses and resumes them.
- Output templates: `%(title)s`, `%(id)s`, `%(uploader)s`, `%(duration)s`, `%(format_id)s`, `%(ext)s`, `%(webpage_url)s`, sanitised per platform.

The full comparison against upstream — including what is still missing — is in [docs/PARITY.md](docs/PARITY.md).

### HLS, DASH and concurrency

Manifest formats are detected by protocol or by an `.m3u8`/`.mpd` path:

- HLS master/media playlists (`EXTINF`, `EXT-X-MAP`, `EXT-X-BYTERANGE`) and DASH `SegmentTemplate`/`SegmentList`/`SegmentBase` with `BaseURL` inheritance are parsed locally.
- Fragments are fetched by `-N` workers, retried per fragment (`--fragment-retries`), and written strictly in playlist order into `<file>.part`.
- AES-128 HLS, DRM, live/dynamic MPD and low-latency HLS fail with explicit errors instead of producing a corrupt file.

### Post-processing

`-x/--audio-format`, `--remux-video`, `--recode-video`, `--embed-thumbnail`, `--embed-metadata` and `-k/--keep-video` run through ffmpeg after download. Thumbnails come from extractor metadata and are attached with stream copy. Subtitles, chapters and SponsorBlock are not implemented.

### Playlists and batch input

`--flat-playlist` lists entries without resolving videos, `--playlist-end N` limits the list, and `-a/--batch-file` reads one URL per line (`#` comments). A playlist without `--flat-playlist` downloads each entry through the normal extract/select/download path.

`-j/--jobs N` downloads a batch or playlist through the same queue as the desktop app, N at a time. The queue is a bounded worker pool: it creates at most N threads no matter how many entries the playlist has, and a queued job starts as soon as a slot frees.

### Network

`--cookies <cookies.txt>` (Netscape format), `--proxy`, `--user-agent` and `--referer` apply to extraction requests. Browser cookie extraction, netrc and per-site credentials are not implemented.

### Desktop UI

The **Transfer Console**: a queue manager for parallel downloads, drawn as a dark instrument panel with one signal-green accent. Load a link into a sheet that lists every format, pin one (or type a selector), and enqueue. The queue keeps 1-8 jobs running at once and shows per-job rate, ETA, a 24-segment meter, aggregate throughput with live history, slot occupancy, disk free and an event log. Each row can be stopped (cooperative cancel at the next chunk boundary), retried (resumes from its `.part` file), removed, or revealed in Explorer. Filters split all, active, done and errors. `ytdlp-desktop <url>...` queues URLs with the default selector.

Prose uses the system sans (Segoe UI Variable on this machine); IDs, sizes and the selector use a monospace face. Every control is keyboard reachable and exposed through AccessKit — the GUI download was verified by invoking the button through the UIA tree, not by clicking pixels.

Tokens are in [DESIGN.md](DESIGN.md); product constraints are in [PRODUCT.md](PRODUCT.md). The six explored directions live in [docs/mockups](docs/mockups/index.html); 02 is the one implemented.

### Android

Kotlin + Compose (Material 3), edge-to-edge, 48 dp touch targets, `ACTION_SEND` for links shared from a browser.

| Tool | Version |
| --- | --- |
| AGP | 9.5.3 (built-in Kotlin; do **not** apply `org.jetbrains.kotlin.android`) |
| Gradle | 9.9.2 |
| Kotlin Compose plugin | 2.4.21 |
| Compose BOM | 2026.11.01 |
| NDK | 30.0.16248370 |
| compileSdk | 37 + `compileSdkMinor = 2` |
| minSdk / targetSdk | 26 / 37 |

JNI contract (`crates/ffi/src/android.rs`):

| Kotlin | Returns |
| --- | --- |
| `NativeEngine.probeJson(url)` | `{ title, id, extractor, formats[], selection{}, error }` |
| `NativeEngine.download(url, selector, destDir)` | `{ ok, path, error }` |

Progress across JNI is not wired yet: the Compose UI shows an indeterminate bar and the final path.

## Repository layout

```
crates/
  core/      media model, selector engine, extractors, HTTP, downloader
  cli/       the `ytdlp` binary
  desktop/   GPUI Kit application
  ffi/       cdylib exported as libytdlp_rs.so (JNI)
android/     Gradle project, Kotlin/Compose UI, JNI declarations
docs/
  diagrams/  editable SVG sources and self-contained HTML pages
scripts/     build-android.ps1
```

## Building

```powershell
cargo build --release          # target\release\ytdlp.exe + ytdlp-desktop.exe
cargo test --workspace
```

Android:

```powershell
sdkmanager "ndk;30.0.16248370" "platforms;android-37.2"
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
pwsh -File scripts/build-android.ps1 -Release
# or, manually:
cargo ndk -t arm64-v8a -t x86_64 -o android/app/src/main/jniLibs build --release -p ytdlp-ffi
cd android; ./gradlew assembleDebug
```

Output: `android/app/build/outputs/apk/debug/app-debug.apk` — 37,924,058 bytes, `dev.ytdlprs`, minSdk 26, targetSdk 37, with `lib/arm64-v8a/libytdlp_rs.so` (6,584,728 B) and `lib/x86_64/libytdlp_rs.so` (6,697,256 B).

The emulator on the build machine requires WHPX/AEHD (administrator + reboot), and no physical device was attached, so the APK has been built and inspected but not launched.

## Verification

- `cargo test --workspace` - **201 tests** (198 core, 3 CLI), no warnings, `cargo fmt --check` clean.
- CLI on live pages: extraction, format listing, selector fallback, and a 788,493-byte download.
- Resume, against the same YouTube itag `394` (70.0 MiB):
  - interrupted at ~24 MiB, rerun resumed at **34.1% / 23.9 MiB** and finished at 73,403,376 bytes;
  - `--no-continue` restarted at **0.4%** with a part present;
  - `--no-part` wrote the target directly with **0** `.part` files;
  - a local HTTP server test asserts the real `Range: bytes=50000-` request and a byte-identical result.
- HLS: the Apple bipbop master assembled **585,499,767 bytes** (1080p H.264) with `-N 4`.
- DASH: the Sony test vector assembled 119,409,685 bytes, SHA-256-identical to the source representation (the source itself is not ffprobe-readable).
- Playlist: three entries listed live from `Popular Music Videos`.
- Post-processing: MP4 to MP3, 241,665 bytes, ffprobe reports `mp3`.
- Sites: Vimeo returned four HLS/DASH formats live; its DRM streams are refused with explicit errors.
- YouTube, `watch?v=4TqZZrLD6jI`:
  - 23 formats extracted, title/uploader/duration correct (02:49:24).
  - single video-only format: 73,403,376 bytes.
  - split streams `394+139` merged: 136,141,195 bytes; ffprobe reports AV1 256×144 + AAC stereo, duration 10164 s.
- Desktop: live extraction rendered, and Download invoked via AccessKit/UIA produced the same bytes as the CLI.
- Android: APK assembled and inspected (manifest, ABIs, packaged libraries).

## What is not ported

- **941 extractors → 32.** No Twitch, SoundCloud, Instagram, TikTok, etc.
- **No JavaScript runtime.** YouTube works through the visionOS/ANDROID clients; nsig deciphering, PO tokens and `--extractor-args` are absent.
- **HLS/DASH is VOD-only.** No AES-128/SAMPLE-AES, DRM, live or low-latency HLS, and HLS audio groups are not muxed.
- No channels, `--playlist-items`, subtitles, chapters, SponsorBlock, browser cookies, netrc, `--exec` hooks or config files.
- Android has not been run on a device here.

The full capability matrix, with every known gap, is in [docs/PARITY.md](docs/PARITY.md).

## Adding an extractor

```rust
// crates/core/src/extractor/mysite.rs
pub struct MySite;

impl Extractor for MySite {
    fn key(&self) -> &'static str { "mysite" }
    fn suitable(&self, url: &str) -> bool { url.contains("mysite.example/v/") }
    fn extract(&self, ctx: &Ctx, url: &str) -> Result<Info, Error> {
        // return an Info whose Formats have accurate vcodec/acodec
        // ("none" for an absent stream; the selector depends on it)
        todo!()
    }
}
```

Register it in `crates/core/src/extractor/mod.rs`. A technically accurate `vcodec`/`acodec` matters more than the site's labels: the selector and the merge guard both read them.

## Design notes

- [PRODUCT.md](PRODUCT.md) — what this is for, what it refuses to claim.
- [DESIGN.md](DESIGN.md) — tokens, type, layout, motion rules.
- [docs/diagrams](docs/diagrams) — the two diagrams above, with editable SVG sources and self-contained HTML pages.

## License

[Unlicense](LICENSE). yt-dlp is published under the Unlicense; ported logic keeps attribution to the upstream project.
