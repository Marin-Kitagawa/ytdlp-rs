# Parity with yt-dlp

This is a measured comparison, not a claim of equivalence.

**Upstream snapshot:** yt-dlp `2026.12.06` (`65bef5dc8`), **941 extractor modules**, **222,876 lines** of Python.
**This port:** 3 extractors, ~4,600 lines of Rust.

A literal feature-for-feature port of 941 extractors is not a session-sized task, and nothing here pretends otherwise. Parity is defined narrowly and honestly:

> **Parity target:** a single-video extraction and download pipeline that behaves like yt-dlp for the extractors it ships — same selector semantics, same resume/part/retry/rate behaviour, same merge path — with clearly listed gaps.

Everything below is scored against that target.

## Summary

| Area | Status | Notes |
| --- | --- | --- |
| Format selector | **Partial** | Core grammar, filters, merges, fallbacks. Missing `-S` sorting and multistream flags. |
| Site coverage | **Missing** | 3 of 941 extractors. |
| YouTube | **Partial** | JS-free via visionOS/ANDROID clients; no nsig, PO tokens, HLS variants, live. |
| Resumable downloads | **Same** | `.part` by default, `Range` resume, `-c`/`--no-continue`. |
| Retries | **Same** | `-R/--retries`, exponential backoff, transient errors only. |
| Rate limit | **Same** | `-r/--limit-rate` with `K`/`M`/`G` suffixes. |
| `.part` / direct writes | **Same** | `--part` (default) / `--no-part`. |
| Merge | **Same** | `ffmpeg -c copy`, container chosen from codecs. |
| Concurrent fragments | **Missing** | Single connection per file. |
| HLS / DASH | **Missing** | Manifests are dropped, not enumerated. |
| Cookies / auth / proxy | **Missing** | No `--cookies`, `--netrc`, `--proxy`, `--user-agent`. |
| Post-processing | **Missing** | No remux, recode, extract-audio, embed, metadata. |
| Playlists / channels | **Missing** | Single URL only. |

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
| `-N, --concurrent-fragments` | yes | no | missing |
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

`cargo test --workspace`: 35 tests (32 core, 3 CLI).

## CLI surface

Implemented: `-f`, `-F`, `-J`, `-o`, `--simulate`, `-v`, `--print-extractors`, `-c`, `--no-continue`, `--part`, `--no-part`, `-R`, `-r`.

Not implemented (upstream accepts them): `-S`, `-N`, `--throttled-rate`, `--http-chunk-size`, `--no-overwrites`, `--force-overwrites`, `--download-sections`, `--live-from-start`, `-x`, `-k`, `--remux-video`, `--recode-video`, `--embed-*`, `--cookies`, `--netrc`, `--proxy`, `--user-agent`, `--referer`, `-a`, `--exec`, `--print`, `--archive-file`, config files.

## Roadmap to raise parity

1. **Extractor breadth.** Port simple `og:video` / JSON-LD sites in batches; each is ~50 lines behind the `Extractor` trait. This is the dominant gap and cannot be closed by engine work.
2. **HLS/DASH.** Enumerate variants and download segments, then feed the merge path.
3. **Concurrent fragments** with a bounded worker pool, so `-N` becomes meaningful.
4. **Overwrite policy** (`--no-overwrites`, `--force-overwrites`) and `--download-sections`.
5. **Auth/network knobs**: cookies, proxy, UA/referer, netrc.
6. **Post-processing**: extract audio, remux/recode, embed subtitles/thumbnail/metadata.
7. **Playlists and metadata printing** (`--print`, `--flat-playlist`).

Each item is independently shippable behind the existing seams; none requires rewriting the core.
