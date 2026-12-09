# DESIGN.md

Mode: **Operate** (a task surface — scan, pick a format, download). Precision over expression.
The design system comes from `ui-ux-pro-max` (medium variance, dense tool density) and is
rendered through GPUI Kit components, not a browser.

## Direction

A dark, instrument-panel utility: the density of a packet inspector, the calm of a native
macOS tool. One accent (signal green) used only for the live/actionable state. No gradients
on surfaces, no glow except the progress line.

## Tokens

| Token | Value | Use |
| --- | --- | --- |
| `bg` | `#0B1220` | window background (deeper than card for 1 layer of depth) |
| `surface` | `#131C2E` | panes, table body |
| `surface_raised` | `#1B2336` | cards, selected row |
| `border` | `#2A3548` | 1px hairlines |
| `fg` | `#E8EEF7` | primary text |
| `muted` | `#94A3B8` | labels, metadata |
| `accent` | `#22C55E` | primary action, progress, ready state |
| `warn` | `#F59E0B` | merge required, fallback used |
| `danger` | `#EF4444` | errors |

## Type

- UI: **IBM Plex Sans** — 13px base, 12px labels (uppercase 0.06em tracking), 20px title.
- Data: **FiraCode Nerd Font** — format IDs, codecs, byte counts, selector input. Tabular figures.
- Implementation note: IBM Plex Sans is not installed on this machine, so the UI falls back to Segoe UI Variable; FiraCode Nerd Font is installed and used for data.
- Monospace is a signal here: anything the user would type into `yt-dlp -f` is mono.

## Layout

Three zones, one screen, no navigation:

1. **Command bar** — URL field (mono) + Fetch button. The only thing above the fold on launch.
2. **Split body** — left: format table (dense, 32px rows, selectable); right: selection summary
   (what will merge, size estimate, output path).
3. **Status strip** — 28px, bottom. Progress, speed, errors. Never modal.

Empty state: a single line of real guidance plus a paste hint — no illustration.

## Rules

- No emoji as icons. Icons are drawn from the kit's icon set.
- Focus is always visible: 2px accent ring, never removed.
- Every disabled control explains why via adjacent text, not a tooltip alone.
- Motion: 120–180ms ease-out for state changes only; progress is linear, not animated fluff.
- Contrast: body text and every interactive label ≥ 4.5:1 on its own surface.

## Mobile (Android, Material 3)

Same tokens, adapted: 16px margins, 48px touch targets, bottom sheet for format selection,
sticky "Download" action. The URL field pins to the top with a paste affordance. Progress
lives in a notification, not a blocking sheet — background downloads must survive app exit.
