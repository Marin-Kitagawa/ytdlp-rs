# Transfer Console browser relay

Send the page you are watching to the ytdlp-rs desktop queue, with a quality
you choose, without leaving the browser.

The add-on is a popup only: no background worker, no remote service, no account.
It reads the active tab, asks the desktop bridge for formats, and posts the
chosen selector. The job then runs in the same queue, history and downloader as
the desktop console.

## Requirements

- `ytdlp-desktop` 0.4.0 or newer, running on the same machine.
- Brave or Chrome (Manifest V3), or Firefox 115+ (Manifest V3).
- The desktop app listens on `127.0.0.1:8765` while it runs. The **BRIDGE** LED
  in the console header shows whether it bound.

## Install — Brave or Chrome

1. Open `brave://extensions` (or `chrome://extensions`).
2. Turn on **Developer mode**.
3. Choose **Load unpacked** and select this repository's `extensions/chromium`.
4. Pin the extension if you want the toolbar icon visible.

## Install — Firefox

1. Open `about:debugging#/runtime/this-firefox`.
2. Choose **Load Temporary Add-on…**.
3. Select `extensions/firefox/manifest.json`.

Temporary add-ons disappear when Firefox restarts. A permanent install needs
the package signed by addons.mozilla.org, or an unsigned build in Developer
Edition with `xpinstall.signatures.required` set to `false`.

## Use

1. Start `ytdlp-desktop.exe`.
2. Open a video or audio page.
3. Click the toolbar icon. The popup probes the page.
4. Choose **BEST**, **1080**, **720**, **AUDIO**, or pin a row. Video-only rows
   are labeled and pin as `<id>+ba`, so the download keeps sound; muxed and
   audio-only rows pin as-is. The selector field stays editable for any `-f`
   syntax the engine accepts.
5. Click **DOWNLOAD**. The job appears in the console immediately, with the
   same progress, retry, stop and persisted history.

If the console is not running, the popup shows **Console offline** with the
command to start and a retry button.

## The bridge

| Route | Method | Purpose |
| --- | --- | --- |
| `/health` | GET | liveness, active jobs, parallel limit |
| `/probe` | POST | extract a URL, return title, metadata and formats |
| `/enqueue` | POST | resolve a selector and add the job to the queue |

`/probe` and `/enqueue` take JSON:

```json
{ "url": "https://example.test/video", "selector": "bv*[height<=1080]+ba/b" }
```

`selector` is optional on enqueue and defaults to `bv*+ba/b`.

Security is deliberately narrow:

- The server binds `127.0.0.1` only; it is not reachable from the LAN.
- Requests with an `Origin` must come from `chrome-extension://` or
  `moz-extension://`. A web page origin is rejected with 403.
- POST requires the `X-Ytdlp-Bridge` header, which forces a CORS preflight.
- Requests without an `Origin` are accepted for local diagnostics such as
  `curl`; browsers always send one for cross-origin requests.

Any extension installed in the browser can call a loopback bridge, so this
protects against web pages, not against a hostile extension. The bridge only
adds downloads to the user's queue; it does not read files or execute commands.

The port is fixed at `8765` for the extension. `YTDLP_RS_BRIDGE_PORT` can
override it for testing, but the popup would then need a matching build.

## Troubleshooting

**Console offline.** Start `ytdlp-desktop.exe`. If the app is running, another
process may hold port 8765; close the other instance and retry. The console's
event log reports a bind failure.

**Firefox cannot reach the bridge.** Firefox may ask for host permission for
`127.0.0.1` on install; grant it in the add-on's permissions. Temporary
add-ons usually receive it automatically.

**A page returns no formats.** The extractor failed; the popup shows the error
verbatim. Some pages need cookies, sign-in, DRM or JavaScript and are outside
this engine's scope.

**The extension disappears after a Firefox restart.** That is expected for a
temporary add-on; install a signed build for persistence.

## Development

`extensions/src/` is the shared source. The two target folders contain their own
`manifest.json` plus copies of the popup and icons. After editing the source:

```powershell
pwsh -File scripts/build-extensions.ps1
```

Then reload the unpacked extension (Brave: the reload arrow on the card;
Firefox: **Reload** in `about:debugging`).

Opening `extensions/chromium/popup.html` directly shows the demo data, which is
useful for visual work without a running bridge. `?demo=offline`,
`?demo=error`, `?demo=sent` and `?demo=loading` render the other states.
