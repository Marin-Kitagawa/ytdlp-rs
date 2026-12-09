#!/usr/bin/env python3
"""Compare ytdlp-rs with upstream yt-dlp on real URLs.

Hard checks (exit 1 on failure): both extract, titles match, durations are
within 2 seconds, and each side exposes at least one format.

Informational: format counts, direct-format coverage, and selector results.
Selector ids can legitimately differ because upstream exposes HLS/DRM
variants that this port deliberately drops.

Usage:
    python scripts/parity.py URL [URL ...]
    python scripts/parity.py --ours target/release/ytdlp.exe --urls urls.txt
"""

from __future__ import annotations

import argparse
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_UPSTREAM = Path.home() / "Projects" / "yt-dlp"
DEFAULT_OURS = ROOT / "target" / "debug" / "ytdlp.exe"


def run(command: list[str], cwd: Path | None = None, timeout: int = 240) -> subprocess.CompletedProcess:
    return subprocess.run(
        command,
        cwd=str(cwd) if cwd else None,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
    )


def upstream_json(url: str, src: Path) -> dict:
    proc = run([sys.executable, "-m", "yt_dlp", "--no-warnings", "-J", url], cwd=src)
    if proc.returncode != 0:
        raise RuntimeError(proc.stderr.strip().splitlines()[-1] if proc.stderr else "yt-dlp failed")
    return json.loads(proc.stdout)


def ours_json(url: str, exe: Path) -> dict:
    proc = run([str(exe), "-J", url])
    if proc.returncode != 0:
        raise RuntimeError(proc.stderr.strip().splitlines()[-1] if proc.stderr else "ytdlp-rs failed")
    return json.loads(proc.stdout)


def ours_selected(url: str, exe: Path, selector: str) -> str | None:
    proc = run([str(exe), "--simulate", "-f", selector, url])
    if proc.returncode != 0:
        return None
    match = re.search(r"selected:\s*(.+)", proc.stdout)
    if not match:
        return None
    line = match.group(1).strip()
    # "137 (1920x1080 · …) + 251 (opus …)" -> "137+251"
    ids = re.findall(r"(?:^|\+)\s*([^\s(+]+)\s*\(", line)
    if ids:
        return "+".join(ids)
    return line.split()[0]


def upstream_selected(url: str, src: Path, selector: str) -> str | None:
    proc = run(
        [
            sys.executable,
            "-m",
            "yt_dlp",
            "--no-warnings",
            "--simulate",
            "-f",
            selector,
            "--print",
            "%(format_id)s",
            url,
        ],
        cwd=src,
    )
    if proc.returncode != 0:
        return None
    lines = [line for line in proc.stdout.splitlines() if line.strip()]
    return lines[-1] if lines else None


def direct_formats(info: dict) -> dict[str, str]:
    out = {}
    for fmt in info.get("formats") or []:
        if fmt.get("url") and fmt.get("protocol") in (None, "https", "http"):
            out[str(fmt.get("format_id"))] = f"{fmt.get('height') or '-'}:{fmt.get('ext') or '-'}"
    return out


def compare(url: str, upstream: Path, ours: Path, check_selectors: bool) -> dict:
    result = {"url": url, "hard_failures": []}
    try:
        up = upstream_json(url, upstream)
    except Exception as error:  # noqa: BLE001 - surface the tool error verbatim
        result["hard_failures"].append(f"upstream: {error}")
        return result
    try:
        mine = ours_json(url, ours)
    except Exception as error:  # noqa: BLE001
        result["hard_failures"].append(f"ours: {error}")
        return result

    up_title = (up.get("title") or "").strip()
    my_title = (mine.get("title") or "").strip()
    if up_title != my_title:
        result["hard_failures"].append(f"title: {my_title[:50]!r} != {up_title[:50]!r}")

    up_duration = up.get("duration")
    my_duration = mine.get("duration")
    if up_duration is not None and my_duration is not None and abs(up_duration - my_duration) > 2:
        result["hard_failures"].append(f"duration: {my_duration} vs {up_duration}")

    up_formats = up.get("formats") or []
    my_formats = mine.get("formats") or []
    if not my_formats and up_formats:
        result["hard_failures"].append("ours exposed no formats where upstream did")
    if not up_formats and not my_formats:
        result["hard_failures"].append("both sides exposed no formats")
    if not up_formats and my_formats:
        result["ours_only"] = True

    result["title"] = my_title
    result["upstream_formats"] = len(up_formats)
    result["our_formats"] = len(my_formats)

    up_direct = direct_formats(up)
    my_direct = direct_formats(mine)
    result["missing_direct"] = sorted(set(up_direct) - set(my_direct))
    result["extra_direct"] = sorted(set(my_direct) - set(up_direct))

    if check_selectors and not result["hard_failures"]:
        selectors = ["bv*", "ba", "bv*+ba"]
        result["selectors"] = {}
        for selector in selectors:
            theirs = upstream_selected(url, upstream, selector)
            ours_id = ours_selected(url, ours, selector)
            result["selectors"][selector] = {
                "upstream": theirs,
                "ours": ours_id,
                "match": theirs == ours_id,
            }
    return result


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("urls", nargs="*")
    parser.add_argument("--urls", dest="url_file")
    parser.add_argument("--upstream", type=Path, default=DEFAULT_UPSTREAM)
    parser.add_argument("--ours", type=Path, default=DEFAULT_OURS)
    parser.add_argument("--check-selectors", action="store_true")
    args = parser.parse_args()

    urls = list(args.urls)
    if args.url_file:
        for line in Path(args.url_file).read_text(encoding="utf-8").splitlines():
            line = line.strip()
            if line and not line.startswith("#"):
                urls.append(line)
    if not urls:
        parser.error("provide at least one URL")

    failures = 0
    results = []
    for url in urls:
        print(f"\n=== {url}")
        result = compare(url, args.upstream, args.ours, args.check_selectors)
        results.append(result)
        print(f"  title            {result.get('title', '-')[:70]}")
        print(f"  formats          upstream {result.get('upstream_formats', '-')} / ours {result.get('our_formats', '-')}")
        if "missing_direct" in result:
            missing = result["missing_direct"]
            print(f"  direct missing   {len(missing)}" + (f" (e.g. {', '.join(missing[:8])})" if missing else ""))
        if result.get("extra_direct"):
            print(f"  direct extra     {', '.join(result['extra_direct'][:8])}")
        if result.get("ours_only"):
            print("  note             upstream exposed none; our generic fallback did")
        for selector, comparison in (result.get("selectors") or {}).items():
            marker = "ok" if comparison["match"] else "differs"
            print(
                f"  -f {selector:<8} upstream {comparison['upstream']} / ours {comparison['ours']}  [{marker}]"
            )
        for failure in result["hard_failures"]:
            print(f"  FAIL {failure}")
            failures += 1

    print("\n--- summary")
    print(f"{len(results)} URL(s), {failures} hard failure(s)")
    return 1 if failures else 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except KeyboardInterrupt:
        raise SystemExit(130)
