# Parity with yt-dlp

This is a measured comparison, not a claim of equivalence.

**Upstream snapshot:** yt-dlp `2026.12.06` (`65bef5dc8`), **941 extractor modules**, **222,876 lines** of Python.
**This port:** 138 extractors, ~47,098 lines of Rust.

A literal feature-for-feature port of 941 extractors is not a session-sized task, and nothing here pretends otherwise. Parity is defined narrowly and honestly:

> **Parity target:** a single-video extraction and download pipeline that behaves like yt-dlp for the extractors it ships — same selector semantics, same resume/part/retry/rate behaviour, same merge path — with clearly listed gaps.

Everything below is scored against that target.

## Summary

| Area | Status | Notes |
| --- | --- | --- |
| Format selector | **Partial** | Core grammar, filters, merges, fallbacks, and `-S` sorting (res/fps/ext/codec/size/br/asr/id/proto/lang). Missing multistream flags. |
| Site coverage | **Partial** | 138 of 941 extractors: youtube, direct, generic + 135 site ports. |
| YouTube | **Partial** | JS-free via visionOS/ANDROID clients; no nsig, PO tokens, HLS variants, live. |
| Resumable downloads | **Same** | `.part` by default, `Range` resume, `-c`/`--no-continue`. |
| Retries | **Same** | `-R/--retries`, exponential backoff, transient errors only. |
| Rate limit | **Same** | `-r/--limit-rate` with `K`/`M`/`G` suffixes. |
| `.part` / direct writes | **Same** | `--part` (default) / `--no-part`. |
| Merge | **Same** | `ffmpeg -c copy`, container chosen from codecs. |
| Concurrent fragments | **Same** | `-N` for HLS/DASH, ordered assembly, per-fragment retries. |
| Parallel job queue | **Added** | `-j/--jobs` and the desktop console share a bounded worker pool; stop/retry/remove, resume from `.part`. History rows keep the page URL, so a job can be copied or redownloaded into a fresh job after its browser tab is gone. Video-only format rows pin as `<id>+ba`, and a bare video id is repaired before enqueue, so the GUI and bridge never download a silent stream by accident. Finished silent files can be repaired in place by downloading only the missing audio; per-row and bulk actions keep the video. Upstream has no multi-job queue. |
| Browser relay | **Added** | Brave/Chromium and Firefox popups over a loopback bridge; quality presets, format pinning, the same queue and history. Upstream has no browser extension. |
| HLS / DASH | **Partial** | VOD HLS + DASH, byte ranges, init maps, concurrent fragments. No AES-128, DRM, live, or low-latency HLS. |
| Cookies / auth / proxy | **Partial** | Netscape `cookies.txt`, proxy, User-Agent and Referer. No browser cookie extraction, netrc, or credentials. |
| Post-processing | **Partial** | `-x`, remux, recode, embed thumbnail/metadata. No subtitles, chapters, SponsorBlock. |
| Playlists / channels | **Partial** | Flat YouTube playlists, `-a` batch, `--playlist-end`. No channel/`--playlist-items`. |

## Download pipeline

| Capability | yt-dlp | ytdlp-rs | Status |
| --- | --- | --- | --- |
| Resume partial file | default | default | same |
| `-c, --continue` | accepted | accepted | same |
| `--no-continue` | restart | restart from zero | same |
| `--part` | default | default | same |
| `--no-part` | write to target | write to target | same |
| Part naming | `<file>.part` | `<file>.part` | same |
| `-R, --retries` | default 10 | default 10 | same |
| Retry scope | request + fragment | request | partial |
| `-r, --limit-rate` | yes | yes | same |
| `--throttled-rate` | abort/retry slow | not implemented | missing |
| `--http-chunk-size` | configurable | fixed 8 MiB / 128 KiB | partial |
| `-N, --concurrent-fragments` | yes | yes (HLS/DASH) | same |
| Overwrite policy | `--no-overwrites`, `--force-overwrites` | always overwrite | missing |
| `--download-sections` | yes | no | missing |
| Live from start | yes | no | missing |

### What "resume" means here

- Bytes are written to `<output>.part`; the target file appears only after a complete transfer.
- On rerun, the part's length becomes the `Range: bytes=<len>-` offset. A `206` appends; a `200` restarts from zero.
- If the server answers `416`, the part is already complete and is renamed.
- A merged download keeps its per-stream files on merge failure, so a rerun reuses and resumes them.
- Progress starts at the resumed offset rather than at zero.

## Verification

Run on Windows against `https://www.youtube.com/watch?v=4TqZZrLD6jI`, itag `394` (70.0 MiB):

| Check | Result |
| --- | --- |
| Interrupted at ~24 MiB, rerun | resumed at **34.1% / 23.9 MiB**, completed at **73,403,376 bytes** |
| `--no-continue` with a part present | restarted at **0.4%**, completed at 73,403,376 bytes |
| `--no-part` | wrote the target file directly; **0** `.part` files |
| Local HTTP server test | asserts a real `Range: bytes=50000-` request and byte-identical output |

`cargo test --workspace`: 669 tests (662 core, 4 desktop, 3 CLI).

## CLI surface

Implemented: `-f`, `-S`, `-F`, `-J`, `-o`, `--simulate`, `-v`, `--print-extractors`, `-c`, `--no-continue`, `--part`, `--no-part`, `-R`, `-r`, `--proxy`, `--user-agent`, `--referer`, `--cookies`, `-a`, `--flat-playlist`, `--playlist-end`, `-x`, `--audio-format`, `--remux-video`, `--recode-video`, `--embed-thumbnail`, `--embed-metadata`, `-k`, `-N`, `--fragment-retries`, `-j/--jobs`.

Not implemented (upstream accepts them): `--throttled-rate`, `--http-chunk-size`, `--no-overwrites`, `--force-overwrites`, `--download-sections`, `--live-from-start`, `--cookies-from-browser`, `--netrc`, `--exec`, `--print`, `--archive-file`, `--playlist-items`, config files, multiple positional URLs (use `-a`).

## Parity harness

``
`python scripts/parity.py URL [URL ...]
``

Runs both tools on the same URLs and compares title, duration, format counts, direct-format coverage, and optional selector results. Hard failures are: extraction failure, title mismatch, duration off by more than 2 s, or our side exposing no formats where upstream did. Format-count and selector differences are reported but not failed, because upstream includes HLS/DRM/DRC variants this port may deliberately drop.

## Roadmap to raise parity

1. **Extractor breadth.** 138 of 941. Port simple `og:video` / JSON-LD sites in batches; each is ~50 lines behind the `Extractor` trait. This remains the dominant gap and cannot be closed by engine work.
2. **HLS/DASH.** Enumerate variants and download segments, then feed the merge path.
3. **Concurrent fragments** with a bounded worker pool, so `-N` becomes meaningful.
4. **Overwrite policy** (`--no-overwrites`, `--force-overwrites`) and `--download-sections`.
5. **Auth/network knobs**: cookies, proxy, UA/referer, netrc.
6. **Post-processing**: extract audio, remux/recode, embed subtitles/thumbnail/metadata.
7. **Playlists and metadata printing** (`--print`, `--flat-playlist`).

Each item is independently shippable behind the existing seams; none requires rewriting the core.
