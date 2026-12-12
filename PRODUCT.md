# PRODUCT.md

**ytdlp-rs** — a Rust port of yt-dlp.

## What it is

A media extraction and download engine, in Rust, with four surfaces:

1. `ytdlp-core` - the engine: media model, yt-dlp-compatible format selector, extractor registry, downloader.
2. `ytdlp` CLI - scriptable, `-J` / `-F` / `-f` / `-o` compatible with the yt-dlp flags users already know.
3. Desktop app (GPUI Kit) and Android app (Kotlin + Compose over the same core via JNI).
4. Browser relay (Brave/Chromium and Firefox) - sends the active tab to the desktop queue over a loopback bridge, with quality presets and format pinning.

## Who it is for

People who already reach for `yt-dlp`: developers, archivists, and power users who want a
native, fast, dependency-free binary — and a GUI that does not hide the format selector.

## Truth constraints

- This is a **vertical slice of a port**, not a complete one. yt-dlp upstream is 941
  extractor modules / ~223k lines. The architecture here is built so extractors are added
  one module at a time behind one trait. Do not claim full coverage in product copy.
- Extraction is best-effort and site-dependent. The UI must surface failures verbatim.
- No DRM circumvention, no access-control bypass. Same posture as yt-dlp.
- Licensing: yt-dlp is Unlicense; this port keeps ported logic attributable.

## Differentiation

The format selector is exposed, not hidden behind "Download". `-f` syntax is parsed and
validated locally, so users see exactly which streams will be merged before bytes move.

The desktop app is a **transfer console**, not a one-shot downloader: parallel slots with a
user-set limit, per-job rate and ETA, aggregate throughput history, stop/retry that resumes
from `.part`, and an event log. Adding a link opens a format sheet; nothing is silently
auto-picked.

## Assumptions (inferred from the brief, not interviewed)

- Single-user local desktop app; no accounts, no cloud sync.
- Output defaults to the user's Downloads folder, one file per selection.
- Network access may be blocked; the app must fail clearly rather than appear to hang.
