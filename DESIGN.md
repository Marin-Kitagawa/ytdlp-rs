# DESIGN.md

Mode: **Operate** — a task surface for scanning, queueing and controlling transfers.
Direction **02 Transfer Console**: a dark instrument panel with phosphor-green readouts,
monospace data, and physical slot metaphors.

The six explored directions live in [docs/mockups](docs/mockups/index.html). 02 is the one
implemented in GPUI Kit.

## Direction

A transfer console, not a media library. The window reads like equipment: a session strip,
a status bar with LEDs, three fixed columns, and a command footer. Green is the only live
signal; amber marks a held or stopped job; red marks a failure. No gradients, no glow, no
rounded cards - every surface is a 1px rule on near-black.

The browser relay reuses these tokens at a 420px popup; it does not introduce a second visual language.

## Tokens

| Token | Value | Use |
| --- | --- | --- |
| `bg` | `#080B09` | window background |
| `panel` | `#0F1411` | top bar, job cards, chrome |
| `raise` | `#151C17` | slots, selected format row |
| `line` | `#243028` | hairline dividers |
| `line-2` | `#33443A` | active borders, controls |
| `ink` | `#E7F2E6` | primary text |
| `muted` | `#7C8F81` | labels, metadata |
| `ph` | `#B7F171` | live state, primary action, progress |
| `ph-dim` | `#5E7A4F` | throughput history |
| `amber` | `#FFB454` | stopped, held, warning |
| `red` | `#FF6B5E` | failures |
| `track` | `#1B241D` | meter and bar troughs |

## Type

- UI: **Segoe UI Variable Text** (falls back to the system sans) — 13px base, 12.5px job
  titles, 15px wordmark.
- Data: **Consolas** — rate, percent, ETA, byte counts, format IDs, event log, selector.
  Tabular figures, uppercase micro-labels at 9.5px.
- Monospace is a signal: anything the tool measures or the user would type is mono.

## Layout

One window, four bands, no navigation:

1. **Session strip** (30px) — mark, session id, PID, uptime, version.
2. **Top bar** (64px) — wordmark, NET/DISK/ERR LEDs, aggregate MB/s, `LOAD JOB`.
3. **Body** — three columns:
   - **Left (290px)**: throughput with 30-sample history, physical slots (one per worker),
     limit stepper, output/resume/retry facts.
   - **Middle (fluid)**: queue header with filters (ALL / ACTIVE / DONE / ERR / CLEAR DONE),
     then job rows: index, title + format detail, 24-segment meter, percent + ETA, rate,
     state, stop/retry/remove/reveal.
   - **Right (318px)**: disk usage, connection facts, event log, queue summary.
4. **Command footer** (30px) — `queue --limit N --resume on`, `CTRL+N new`, `ESC close`.

The **load sheet** is a centered 760px panel over a near-opaque scrim: URL + FETCH, media
meta, a format matrix (pin a row), a raw selector field, and ENQUEUE.

Empty state: `QUEUE EMPTY` plus one line of real guidance — no illustration.

## Rules

- No emoji as icons. Controls use drawn glyphs or plain text.
- Every destructive or stopping action is reversible: stop keeps `.part`, retry resumes,
  remove is only offered for inactive jobs.
- Focus is always visible; nothing is removed on hover.
- Motion: none beyond the 250ms data tick; bars and meters step, they do not tween.
- Contrast: body text and every interactive label ≥ 4.5:1 on its own surface.
- Numbers are honest: rate and ETA are computed from observed bytes, never faked.

## Mobile (Android, Material 3)

The Android app keeps its own Material 3 theme and is not yet restyled to this console.
It uses 16px margins, 48px touch targets, a bottom sheet for format selection, and a sticky
download action; progress should live in a notification once JNI progress is wired.
