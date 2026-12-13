# ytdlp-rs

**A Rust port of [yt-dlp](https://github.com/yt-dlp/yt-dlp)** — one extraction engine, three shells: a CLI, a GPUI Kit desktop console, and an Android app.

[![Linux](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/linux.yml/badge.svg)](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/linux.yml)
[![Windows](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/windows.yml/badge.svg)](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/windows.yml)
[![macOS](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/macos.yml/badge.svg)](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/macos.yml)
[![Android](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/android.yml/badge.svg)](https://github.com/Marin-Kitagawa/ytdlp-rs/actions/workflows/android.yml)
[![License: Unlicense](https://img.shields.io/badge/license-Unlicense-22C55E)](LICENSE)

> **Scope, stated up front.** Upstream yt-dlp is 941 extractor modules and roughly 223k lines of Python. This repository is a production-grade *vertical slice*: the engine, the `-f` selector semantics, the download path, the parallel queue, and all three surfaces are real. Site coverage is not. The measured gap matrix is in [docs/PARITY.md](docs/PARITY.md).

<img src="docs/diagrams/architecture.svg" alt="Architecture: the CLI, GPUI Kit desktop console and Android Compose app all call one pure-Rust core, which combines an extractor registry, a bounded job queue and a ranged downloader." width="100%">

## Why this shape

GPUI Kit is a desktop framework: its documentation targets macOS, Windows and Linux. It has no Android or iOS backend, so a mobile app cannot be built with it.

The response is not to duplicate the engine. It is one pure-Rust core with three consumers:

- **CLI** links the core directly.
- **Desktop** links the core directly and renders with GPUI Kit.
- **Android** loads the same core as `libytdlp_rs.so` over JNI and renders with Kotlin + Compose.

The mobile app therefore gets identical extraction, selection, transfer and resume behaviour without reimplementing any of it.

The browser extension is a fourth surface, but not a fourth shell: it is a relay over the desktop's loopback bridge, so it uses the same queue, history and downloader.

## What works

| Piece | State |
| --- | --- |
| `ytdlp-core` — model, `-f`/`-S` selectors, extractor registry, HLS/DASH, downloader, merge | done, 651 unit tests |
| Site extractors — 138 total: `youtube`, `direct`, `generic` + 135 site ports | fixture-tested; 57 of the newest 58 probed live |
| Download pipeline — `.part` resume, retries, rate limit, concurrent fragments, merge | verified end-to-end |
| Parallel job queue — bounded worker pool, stop/retry/remove, per-job resume | verified with unit and live tests |
| Queue history — SQLite-backed state and progress across restarts | verified with a kill/relaunch test |
| Browser extension — Brave/Chromium + Firefox, quality presets, format pinning, loopback bridge | popup and bridge verified end-to-end |
| YouTube — InnerTube via visionOS + `visitorData`, ANDROID fallback, playlist browse | verified end-to-end |
| HLS / DASH — parse, assemble, ordered concurrent fragments | verified live (585 MB, 4 workers) |
| Post-processing — extract audio, remux, recode, embed thumbnail/metadata | verified end-to-end |
| Network — Netscape cookies, proxy, User-Agent, Referer | implemented with offline tests |
| `ytdlp` CLI — extraction, selection, playlists, batch, `-j`, download, postprocess | verified on live URLs, 3 CLI tests |
| `ytdlp-desktop` — Transfer Console | built, run, live parallel downloads verified |
| `ytdlp-ffi` — JNI surface | builds for arm64-v8a and x86_64 |
| Android app — Kotlin + Compose | APK builds and packages both ABIs |
| CI / releases — Linux, Windows, macOS, Android and extension workflows | build on every push; assets published on `v*` tags |

Release binaries (Windows, x86_64): `ytdlp.exe` 7.5 MB, `ytdlp-desktop.exe` 31.8 MB.

## Site coverage

One hundred and thirty-eight extractors ship: `youtube`, `direct`, `generic`, and 135 site ports in nineteen registry modules:

- `sites`: vimeo, dailymotion, streamable, imgur, archive.org, peertube, bandcamp, rumble, bitchute, newgrounds, reddit, coub
- `sites2`: loom, wistia, vidyard, brightcove, jwplatform, kaltura, sproutvideo, videopress
- `sites3`: mixcloud, acast, audioboom, audius, clyp, hearthis.at, freesound, acfun, odnoklassniki
- `sites4`: dw, trtworld, democracynow, elpais, altcensored, buzzfeed
- `sites5`: libsyn, podchaser, rinsefm, streetvoice, radiokapital, audiodraft
- `sites6`: mux, cloudflarestream, dumpert, crowdbunker, theweatherchannel, vbox7, embedly
- `sites7`: sr:mediathek, tv2play.hu, startv, expressen, cnbc, mediaworksnz
- `sites8`: flickr, udn, piapro, dailywire, gopro, on24
- `sites9`: sapo, dropbox, gbnews, onenewsnz, germanupa, pinkbike
- `sites10`: apa, boxcast, webcaster, webcaster-feed, holodex
- `sites11`: dctp, nrl, uliza, ulizaportal, cbssports:embed, cbssports
- `sites12`: tvw, tvw:tvchannels, bpb, phoenix, ruv:spila, yle_areena, s4c
- `sites13`: abcnews:video, dvtv, foxnews, foxnews:video, foxnews:article, lefigaro, n1:asset, n1:article
- `sites14`: omnyfm, art19, iheartradio, sverigesradio, theguardian:podcast, mixlr, mixlr:recording, substack, palcomp3
- `sites15`: bunnycdn, glomex, glomex:embed, 3qsdn, videa, streamcz, vidlii
- `sites16`: ccc, egghead:lesson, nfb, vimp, webofstories, wikimedia
- `sites17`: ertflix, kika, la7, rte, rte:radio, rtvcplay, tv2dk, tv5unis:video, tv5unis
- `sites18`: amara, dlf, hse, hse:product, philharmoniedeparis, skeb
- `sites19`: 1tv:live, litv, mojevideo, ntvru, tvc, vtv

All 135 site ports are fixture-tested. Of the 58 added in the third wave, 57 were probed live; the rest are fixture-only where the site blocks this network. Upstream has 941, so 803 remain.

| Wave | Extractors | Added |
| --- | --- | --- |
| Initial | 32 | 29 site ports |
| Wave 2 (2026-12) | 80 | 48 |
| Wave 3 (2026-12) | 138 | 58 |

That is 14.7% of upstream's 941 modules. Coverage is measured, not implied: every batch entry above corresponds to a registered key and fixture tests.

`ytdlp --print-extractors` lists them in registry order.

## Quick start

### Download a release

Grab the bundle for your platform from [Releases](https://github.com/Marin-Kitagawa/ytdlp-rs/releases):

| Platform | Asset |
| --- | --- |
| Linux x86_64 | `ytdlp-v*-linux-x86_64.tar.gz` — `ytdlp` |
| Windows x86_64 | `ytdlp-v*-windows-x86_64.zip` — `ytdlp.exe`, `ytdlp-desktop.exe` |
| macOS arm64 | `ytdlp-v*-macos-arm64.tar.gz` — `ytdlp`, `ytdlp-desktop` |
| Android | `ytdlp-v*-android-debug.apk` — debug-signed, installable for testing |
| Brave / Chrome | `ytdlp-v*-chromium-extension.zip` — unpack in `brave://extensions` |
| Firefox | `ytdlp-v*-firefox-extension.zip` — temporary add-on in `about:debugging` |

### Run it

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

# extract audio, batches, playlists, parallel jobs
ytdlp -x --audio-format mp3 "<URL>"
ytdlp -a urls.txt
ytdlp -j 4 -a urls.txt
ytdlp --flat-playlist --playlist-end 10 "<playlist URL>"

# JSON info dict, same shape as yt-dlp's -J
ytdlp -J "<URL>"

# desktop console, optionally pre-loaded
ytdlp-desktop
ytdlp-desktop "<URL>" "<URL>"
$env:YTDLP_RS_URL="<URL>"; ytdlp-desktop
```

`ytdlp-desktop` needs `ffmpeg` on `PATH` only when the selection is a merge; single-file downloads work without it.

## How it works

### One transfer

<img src="docs/diagrams/transfer-pipeline.svg" alt="Pipeline diagram: URL to extractor registry to format selector to transfer plan, then the part writer streams bytes or fragments, finalize merges or renames, and the output file appears." width="100%">

The top row resolves metadata; the bottom row moves bytes right to left.

- The **extractor registry** picks the first `Extractor` whose `suitable()` matches and returns an `Info` with formats.
- The **selector** parses `-f` and decides which streams are needed, including whether the result requires a merge.
- The **part writer** sends ranged requests or fetches manifest fragments. Bytes always land in `<output>.part` first.
- **Finalize** runs `ffmpeg -c copy` when two streams were selected, then renames the part file into place. A single stream is only renamed.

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

Three implementations ship in the core: `youtube`, `generic` (OpenGraph, `<video>`/`<source>`, JSON-LD, media-URL scan), and `direct` (a URL that already points at a file or manifest). Every other site is one module behind the same trait. Adding a site is one module and one line in the registry.

### The queue

<img src="docs/diagrams/queue-lifecycle.svg" alt="State machine: a queued job starts when a worker slot frees, then completes, fails or is stopped; retry re-queues a failed or stopped job and resumes from its .part file." width="100%">

The desktop console and the CLI's `-j/--jobs` share one queue:

- **Bounded workers.** At most `max_parallel` threads exist, regardless of playlist length. Workers claim queued jobs and exit when the queue drains; raising the limit immediately starts waiters.
- **Queued → Running** when a slot frees.
- **Running → Done** after finalize, **→ Failed** on an error, **→ Stopped** on cancel. Stop is cooperative: the engine checks between chunks and keeps the `.part` file.
- **Retry** re-queues a failed or stopped job; it resumes from the existing bytes rather than starting over.
- **Remove** is only offered for inactive jobs, so a running transfer cannot lose its row.

### Resume protocol

- Bytes go to `<file>.part`; the target file appears only after a complete transfer.
- A rerun sends `Range: bytes=<part-size>-`. A `206` appends, a `200` restarts from zero, and a `416` means the part was already complete.
- `-c/--continue` is the default; `--no-continue` restarts, `--no-part` writes directly to the target.
- `-R/--retries N` (default 10) retries transport errors, `5xx` and `429` with exponential backoff.
- `-r/--limit-rate` accepts `500K`, `4.2M`, `1G`.
- Merge via `ffmpeg -c copy` into `mp4`, `webm` or `mkv`; per-stream files survive a failed merge so a rerun reuses and resumes them.
- Output templates: `%(title)s`, `%(id)s`, `%(uploader)s`, `%(duration)s`, `%(format_id)s`, `%(ext)s`, `%(webpage_url)s`, sanitised per platform.

### HLS, DASH and concurrency

Manifest formats are detected by protocol or by an `.m3u8`/`.mpd` path:

- HLS master/media playlists (`EXTINF`, `EXT-X-MAP`, `EXT-X-BYTERANGE`) and DASH `SegmentTemplate`/`SegmentList`/`SegmentBase` with `BaseURL` inheritance are parsed locally.
- Fragments are fetched by `-N` workers, retried per fragment (`--fragment-retries`), and written strictly in playlist order into `<file>.part`.
- AES-128 HLS, DRM, live/dynamic MPD and low-latency HLS fail with explicit errors instead of producing a corrupt file.

### YouTube

<img src="docs/diagrams/youtube-flow.svg" alt="Sequence: the client reads visitorData from the watch page, posts it to the InnerTube player endpoint as the visionOS client, receives direct format URLs, then downloads media from googlevideo with ranged requests." width="100%">

YouTube is the hard case, and it is solved without a JavaScript runtime.

1. GET the watch page and read `visitorData`.
2. POST the InnerTube `player` endpoint as the **visionOS** client (the client upstream uses for JS-free playback), falling back to **ANDROID** if visionOS refuses.
3. Parse `streamingData`: map itags, MIME codecs, `abr`/`vbr`, sizes; drop duplicates, `signatureCipher` entries (nsig), and manifests (`.m3u8`/`.mpd`, which the downloader cannot enumerate).

Media URLs from YouTube carry `rqh=1`: a plain GET stalls or 403s, and some clients cap the range size. The downloader sends sequential ranged requests — 8 MiB per request, dropping to 128 KiB when a server refuses — so merged downloads work without a full-file GET.

This is the most fragile part of the port. If YouTube retires those clients, extraction fails with a clear error instead of returning dead URLs. No cookies, no PO-token provider, no JavaScript.

### Post-processing

`-x/--audio-format`, `--remux-video`, `--recode-video`, `--embed-thumbnail`, `--embed-metadata` and `-k/--keep-video` run through ffmpeg after download. Thumbnails come from extractor metadata and are attached with stream copy. Subtitles, chapters and SponsorBlock are not implemented.

### Playlists and batch input

`--flat-playlist` lists entries without resolving videos, `--playlist-end N` limits the list, and `-a/--batch-file` reads one URL per line (`#` comments). A playlist without `--flat-playlist` downloads each entry through the normal extract/select/download path.

`-j/--jobs N` downloads a batch or playlist through the same queue as the desktop app, N at a time.

### Network

`--cookies <cookies.txt>` (Netscape format), `--proxy`, `--user-agent` and `--referer` apply to extraction requests. Browser cookie extraction, netrc and per-site credentials are not implemented.

### Desktop: the Transfer Console

The desktop app is a queue manager, drawn as a dark instrument panel with one signal-green accent. Load a link into a sheet that lists every format, pin one (or type a selector), and enqueue. The console shows:

- throughput with a live 30-sample history, per-job rate, ETA and a 24-segment meter;
- physical slots for the current parallel limit, plus a limit stepper (1–8);
- disk free, connection facts and an event log built from real state transitions;
- filters for all, active, done and errors;
- per-row **stop**, **retry**, **remove** and **reveal in Explorer**;
- per-row **copy source link** and **redownload**, so a job can be repeated after the browser tab is gone;
- hover tooltips on every queue control, filter and row action.

Format rows are labelled **VIDEO ONLY**, **MUXED** or **AUDIO ONLY**. Clicking a video-only row pins `<id>+ba` (for example `313+ba`), never the bare stream, so the selector shows the merge that will run. A hand-typed bare video id or `bestvideo` is upgraded the same way and marked **AUDIO AUTO-MUXED**; muxed and audio-only choices keep their exact id. The only way to get a silent file is to leave the video-only stream in place through an explicit selector the app cannot safely rewrite.

`ytdlp-desktop <url>...` queues URLs with the default selector. Every control is keyboard reachable and exposed through AccessKit. Release builds use the Windows GUI subsystem, so double-clicking the executable does not open a console or Windows Terminal; debug builds keep the console for logs. The implemented direction is 02 of the six explored in [docs/mockups](docs/mockups/index.html).

Queue history is stored in SQLite at `%APPDATA%\ytdlp-rs\history.db` (`$XDG_STATE_HOME` or `~/.local/state` elsewhere). A job that was queued or running when the app closed returns as a **stopped** row with its saved percentage and byte count; **retry** resumes from the `.part` file. Completed and failed jobs are restored too, and clear-done/remove update the database immediately. A corrupt payload is skipped rather than discarding the whole history.

Each row also keeps the page it was loaded from. **Copy source link** puts that URL on the clipboard, and **redownload** reopens the load sheet with the URL and the saved selector already filled in. Fetching again lets you keep the same format or pick a different one; nothing in the existing history is rewritten or deleted. If the saved choice was a video-only stream, the sheet starts at `<id>+ba` so a redownload that previously came out silent now includes audio. This needed no schema migration: the stored job payload already carried the page URL, so old rows gain both buttons on launch. A redownload is a new job, so the original row and its file stay in place.

<img src="docs/images/console-redownload.png" alt="Redownload from history: the load sheet is prefilled with the original watch URL, formats are refetched, and the selector shows 133+ba with a 133 + 140 merge summary." width="680">

Finished rows whose saved selection was video-only and still lack sound are marked **NO AUDIO** and gain a **♪ repair** action. **REPAIR AUDIO N** in the queue header repairs all of them. Repair re-extracts the page, downloads only best audio, remuxes it into the existing video with `ffmpeg -c copy`, and verifies the result with `ffprobe`; the video is not downloaded again. MP4 keeps AAC and WebM keeps Opus, with incompatible audio transcoded; the silent original is held as `<stem>.silent-backup.<ext>` only until the swap succeeds. Success is stored in history, so repaired rows lose the badge and the action after a restart. While a batch runs the header button becomes **STOP REPAIR** and stops after the current file.

<img src="docs/images/console-audio-repair.png" alt="Two finished video-only jobs marked NO AUDIO, each with a repair (music note) action, and a REPAIR AUDIO 2 button in the queue header." width="760">

The load sheet occludes the console: clicks on the backdrop cannot reach the queue behind it, and stop/retry/remove/copy/redownload/repair/clear-finished are disabled while it is open. The sheet's own controls still work.

The event log is append-only in its own SQLite file, `%APPDATA%\ytdlp-rs\events.db` (`$XDG_STATE_HOME` or `~/.local/state` elsewhere), separate from job history so log retention cannot touch the queue. Startup restores the latest 40 entries and the panel shows wall-clock times: `HH:MM:SS` for today, date + time for older sessions. The table keeps the newest 20,000 events and drops anything older than 180 days; `at` is indexed. SQLite is the right fit at this volume — already bundled, ACID, one indexed append per event — while a server database or an analytical engine would add an install and a process for a few rows a day. Any SQLite client can read it:

```sql
SELECT datetime(at / 1000, 'unixepoch', 'localtime') AS time, kind, text
FROM events
ORDER BY id DESC
LIMIT 50;
```

### Browser extension

<img src="docs/diagrams/extension-flow.svg" alt="Browser relay: the extension popup probes a loopback bridge, which resolves the chosen selector and enqueues into the same job queue the console displays." width="100%">

<img src="docs/images/extension-popup.png" alt="The extension popup: title, quality chips, format matrix, selector and Download button in the Transfer Console style." width="420">

The relay ships for **Brave/Chromium** (MV3) and **Firefox** (MV3). It reads the active tab, asks the desktop bridge for formats, and sends the chosen selector into the same queue. Quality chips map to best, 1080p, 720p and audio; clicking a **VIDEO ONLY** row pins that resolution with best audio (`+ba`), while **MUXED** and **AUDIO ONLY** rows pin as-is. The bridge repeats that repair on the receiving side, so a bare video id from an older unpacked popup still downloads with sound. The console updates live, and the job lands in the same SQLite history.

Brave or Chrome:

1. Open `brave://extensions` (or `chrome://extensions`) and enable **Developer mode**.
2. **Load unpacked** → select `extensions/chromium`.
3. Start `ytdlp-desktop.exe`; the **BRIDGE** LED lights at `127.0.0.1:8765`.

Firefox:

1. Open `about:debugging#/runtime/this-firefox`.
2. **Load Temporary Add-on** → select `extensions/firefox/manifest.json`.
3. Temporary add-ons disappear on restart; a permanent install needs AMO signing (or an unsigned Developer Edition).

The bridge is loopback-only and accepts only `chrome-extension://` and `moz-extension://` origins; POST requires `X-Ytdlp-Bridge`. If the app is closed, the popup shows **Console offline** with a retry. See [extensions/README.md](extensions/README.md) for install notes and troubleshooting.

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
  core/      media model, selector engine, extractors, HTTP, downloader, queue
  cli/       the `ytdlp` binary
  desktop/   GPUI Kit Transfer Console + browser bridge
  ffi/       cdylib exported as libytdlp_rs.so (JNI)
android/     Gradle project, Kotlin/Compose UI, JNI declarations
extensions/  shared popup source + Chromium and Firefox manifests
docs/
  diagrams/  editable HTML sources and exported SVG figures
  images/    extension popup capture
  mockups/   six explored UI directions
  PARITY.md  measured gap matrix against upstream
.github/
  workflows/ Linux, Windows, macOS, Android and extensions CI
scripts/     build-android.ps1, build-extensions.ps1
```

## Building

```powershell
cargo build --release          # target\release\ytdlp.exe + ytdlp-desktop.exe
cargo test --workspace         # 672 tests (662 core, 7 desktop, 3 CLI)
pwsh -File scripts/build-extensions.ps1
```

Android:

```powershell
sdkmanager "ndk;30.0.16248370" "platforms;android-37.2"
rustup target add aarch64-linux-android x86_64-linux-android
cargo install cargo-ndk
pwsh -File scripts/build-android.ps1 -Release
# or, manually:
cargo ndk -t arm64-v8a -t x86_64 -o android/app/src/main/jniLibs build --release -p ytdlp-ffi
cd android; ./gradlew assembleRelease
```

Output: `android/app/build/outputs/apk/release/app-release-unsigned.apk` (the CI release asset is the debug-signed APK, which installs without a keystore). The emulator on the build machine requires WHPX/AEHD (administrator + reboot), and no physical device was attached, so the APK has been built and inspected but not launched.

## Continuous integration and releases

Five workflows run on every push and pull request:

| Workflow | Builds | Release asset on `v*` |
| --- | --- | --- |
| `linux.yml` | fmt, core/CLI tests, release CLI | `ytdlp-v*-linux-x86_64.tar.gz` |
| `windows.yml` | core/CLI tests, release CLI + desktop | `ytdlp-v*-windows-x86_64.zip` |
| `macos.yml` | core/CLI tests, release CLI + desktop (arm64) | `ytdlp-v*-macos-arm64.tar.gz` |
| `android.yml` | Rust `.so` for two ABIs, debug APK | `ytdlp-v*-android-debug.apk` |
| `extensions.yml` | validates manifests, checks shared files, zips both add-ons | `ytdlp-v*-chromium-extension.zip`, `ytdlp-v*-firefox-extension.zip` |

On a tag such as `v0.4.5`, each workflow's release job downloads its packaged artifact and publishes it to the matching GitHub Release. A shared `concurrency` group serializes the uploads, so they add assets to one release instead of racing to create it.

Current release: [v0.4.5](https://github.com/Marin-Kitagawa/ytdlp-rs/releases/tag/v0.4.5) — 138 extractors, 672 tests, six release assets.

To cut a release:

```powershell
git tag v0.4.5
git push origin v0.4.5
gh release view v0.4.5
```

The Android asset is debug-signed on purpose: the repository does not ship a signing key, and an unsigned release APK would not install.

## Verification

- `cargo test --workspace` - **672 tests** (662 core, 7 desktop, 3 CLI), no warnings, `cargo fmt --check` clean.
- Third extractor wave: 8 parallel batches, **58 new ports**, 57 live probes; 27 upstream targets skipped for Cloudflare, retired services, signing or JS rather than faked.
- Persistence: a 6 MiB download killed at 832 KiB restored as a stopped row at 14%, with retry/remove, from `%APPDATA%\ytdlp-rs\history.db`.
- History source/redownload: a silent 133-only job was restored after a restart, **copy source link** put the original watch URL on the clipboard, and **redownload** opened the sheet prefilled with `133+ba`; enqueue produced 744,412 bytes with ffprobe reporting `h264` + `aac`. The original database was not migrated or cleared.
- Audio regression: the 17 saved jobs were all pinned to bare video ids (`313`, `137`, `248`, `299`, `271`, `315`, `401`) with `acodec: none` and no audio stream; a saved file ffprobed as `h264|video` only. Re-running those exact URLs with `+ba` produced `313+140`, `137+140` and `248+140` merges. The bridge now turns a bare `133` into `133+ba` and downloaded 744,412 bytes with `h264` + `aac`.
- Audio repair: a 433,081-byte `133`-only file and a 195,278-byte `160`-only file became 742,416 and 504,021 bytes; ffprobe reported `h264` + `aac` for both. Only the missing audio was downloaded each time. A second run returned **already has audio** without touching the file, and both rows stayed repaired after a restart.
- Tooltips: hovering the row copy action showed "Copy the page link this job was downloaded from" in the console style, and every queue control, filter and row action carries one.
- Event log: a bridge-start event and a completed job were read back from `events.db` by a separate SQLite connection; after relaunch the panel showed the previous session's entries with wall-clock times, followed by the new session's entries, newest first.
- Modal isolation: the same click removed a row with the sheet closed, left it intact with the sheet open, and the sheet's ENQUEUE still fired.
- Browser relay: `/health`, `/probe` and `/enqueue` over HTTP; a `chrome-extension://` preflight returned 204, a web origin returned 403, and the enqueued job appeared live in the console at 25%.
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
  - 23 formats extracted, title/uploader/duration correct (02:49:24);
  - single video-only format: 73,403,376 bytes;
  - split streams `394+139` merged: 136,141,195 bytes; ffprobe reports AV1 256×144 + AAC stereo, duration 10164 s.
- Queue: two 6 MiB jobs at two slots ran concurrently; stop kept a `.part`, retry resumed and completed; a 1→3 limit raise started both waiters.
- Desktop: live extraction rendered, and two parallel jobs produced the same bytes as the CLI.
- Android: APK assembled and inspected (manifest, ABIs, packaged libraries).

## What is not ported

- **941 extractors → 138.** No Twitch, SoundCloud, Instagram, TikTok, etc.
- **No JavaScript runtime.** YouTube works through the visionOS/ANDROID clients; nsig deciphering, PO tokens and `--extractor-args` are absent.
- **HLS/DASH is VOD-only.** No AES-128/SAMPLE-AES, DRM, live or low-latency HLS, and HLS audio groups are not muxed.
- No channels, `--playlist-items`, subtitles, chapters, SponsorBlock, browser cookies, netrc, `--exec` hooks or config files.
- No multiple positional URLs on the CLI; batch input uses `-a`.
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
- [docs/diagrams](docs/diagrams) - the five figures above, with editable HTML sources and exported SVGs.
- [docs/mockups](docs/mockups/index.html) — the six UI directions; 02 is implemented.

## License

[Unlicense](LICENSE). yt-dlp is published under the Unlicense; ported logic keeps attribution to the upstream project.
