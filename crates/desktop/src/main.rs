//! GPUI Kit desktop surface for ytdlp-rs.
//!
//! Design: see DESIGN.md — Operate mode, dark instrument panel, one signal
//! green accent. All extraction and downloads run off the UI thread; the view
//! is a projection of state, never a place where work happens.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::*;
use gpui_kit::prelude::{FluentBuilder as _, StatefulInteractiveElement as _};
use gpui_kit::*;

use ytdlp_core::model::human_bytes;
use ytdlp_core::{download, resolve, Format, Info, Selection, DEFAULT_SELECTOR};

const BG: u32 = 0x0B1220;
const SURFACE: u32 = 0x0F1728;
const RAISED: u32 = 0x1B2336;
const BORDER: u32 = 0x2A3548;
const FG: u32 = 0xE8EEF7;
const MUTED: u32 = 0x94A3B8;
const ACCENT: u32 = 0x22C55E;
const WARN: u32 = 0xF59E0B;
const DANGER: u32 = 0xEF4444;

const UI_FONT: &str = "Segoe UI Variable Text";
const MONO_FONT: &str = "FiraCode Nerd Font";

#[derive(Default)]
struct ProgressState {
    label: String,
    done: u64,
    total: Option<u64>,
    finished: bool,
    saved: Option<String>,
    error: Option<String>,
}

impl ProgressState {
    fn percent(&self) -> f32 {
        match self.total {
            Some(total) if total > 0 => (self.done as f32 / total as f32 * 100.0).min(100.0),
            _ => 0.0,
        }
    }
}

struct App {
    url: Entity<InputState>,
    selector: Entity<InputState>,
    info: Option<Info>,
    formats: Vec<Format>,
    pinned: Option<usize>,
    selection: Option<Selection>,
    error: Option<String>,
    busy: bool,
    progress: Arc<Mutex<ProgressState>>,
    output_dir: PathBuf,
    _subs: Vec<Subscription>,
}

fn downloads_dir() -> PathBuf {
    if let Ok(profile) = std::env::var("USERPROFILE") {
        let candidate = PathBuf::from(profile).join("Downloads");
        if candidate.is_dir() {
            return candidate;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

impl App {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        // `YTDLP_RS_URL=... ytdlp-desktop` lets the CLI / shell hand a URL
        // straight to the GUI and start extracting immediately.
        let initial_url = std::env::var("YTDLP_RS_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        let url = cx.new(|cx| {
            let state =
                InputState::new(window, cx).placeholder("Paste a video, audio, or page URL");
            match initial_url.clone() {
                Some(value) => state.default_value(value),
                None => state,
            }
        });
        let selector = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_SELECTOR));

        let subs = vec![cx.subscribe_in(&selector, window, {
            move |this: &mut Self, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    this.recompute(cx);
                    cx.notify();
                }
            }
        })];

        let mut app = Self {
            url,
            selector,
            info: None,
            formats: Vec::new(),
            pinned: None,
            selection: None,
            error: None,
            busy: false,
            progress: Arc::new(Mutex::new(ProgressState::default())),
            output_dir: downloads_dir(),
            _subs: subs,
        };

        if initial_url.is_some() {
            app.fetch(window, cx);
        }

        app
    }

    fn selector_text(&self, cx: &Context<Self>) -> String {
        let raw = self.selector.read(cx).value().trim().to_string();
        if raw.is_empty() {
            DEFAULT_SELECTOR.to_string()
        } else {
            raw
        }
    }

    fn recompute(&mut self, cx: &Context<Self>) {
        let Some(info) = &self.info else {
            return;
        };
        let selector = self.selector_text(cx);
        match resolve(info, &selector) {
            Ok(selection) => {
                self.selection = Some(selection);
                if self.error.is_some() {
                    self.error = None;
                }
            }
            Err(err) => {
                self.selection = None;
                self.error = Some(err.to_string());
            }
        }
    }

    fn fetch(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        let url = self.url.read(cx).value().trim().to_string();
        if url.is_empty() {
            self.error = Some("Paste a URL first.".to_string());
            cx.notify();
            return;
        }
        self.busy = true;
        self.error = None;
        self.info = None;
        self.formats.clear();
        self.pinned = None;
        self.selection = None;
        *self.progress.lock().expect("progress lock") = ProgressState::default();
        cx.notify();

        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { ytdlp_core::extract(&url) })
                .await;
            if let Some(this) = this.upgrade() {
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    match result {
                        Ok(info) => {
                            this.formats = info.formats.clone();
                            this.info = Some(info);
                            this.recompute(cx);
                        }
                        Err(err) => {
                            this.error = Some(err.to_string());
                            this.selection = None;
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn download(&mut self, cx: &mut Context<Self>) {
        let (Some(info), Some(selection)) = (self.info.clone(), self.selection.clone()) else {
            self.error = Some("Nothing selected to download.".to_string());
            cx.notify();
            return;
        };

        self.busy = true;
        self.error = None;
        *self.progress.lock().expect("progress lock") = ProgressState::default();
        cx.notify();

        let progress = self.progress.clone();
        let dir = self.output_dir.clone();
        let template = download::DEFAULT_TEMPLATE.to_string();

        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move {
                let result = download::download_selection(
                    &selection,
                    &info,
                    &dir,
                    &template,
                    &download::DownloadOptions::default(),
                    &mut |label, done, total| {
                        if let Ok(mut state) = progress.lock() {
                            state.label = label.to_string();
                            state.done = done;
                            state.total = total;
                        }
                    },
                );
                if let Ok(mut state) = progress.lock() {
                    state.finished = true;
                    match result {
                        Ok(path) => state.saved = Some(path.display().to_string()),
                        Err(err) => state.error = Some(err.to_string()),
                    }
                }
            })
            .await;

            if let Some(this) = this.upgrade() {
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    if let Ok(state) = this.progress.lock() {
                        if let Some(err) = &state.error {
                            this.error = Some(err.clone());
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();

        // Keep the progress bar moving while the blocking download runs.
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(140))
                .await;
            let Some(this) = this.upgrade() else { break };
            let keep_going = this.update(cx, |this, cx| {
                cx.notify();
                this.busy
            });
            if !keep_going {
                break;
            }
        })
        .detach();
    }

    fn status_text(&self) -> (&'static str, u32) {
        if self.error.is_some() {
            return ("error", DANGER);
        }
        let progress = self.progress.lock().ok();
        if self.busy {
            if progress.as_ref().map(|p| p.done > 0).unwrap_or(false) {
                return ("downloading", ACCENT);
            }
            return ("working", WARN);
        }
        if let Some(p) = progress.as_ref() {
            if p.saved.is_some() {
                return ("saved", ACCENT);
            }
        }
        if self.info.is_some() {
            ("ready", ACCENT)
        } else {
            ("idle", MUTED)
        }
    }
}

impl Render for App {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.info.as_ref().map(|info| self.title_strip(info));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .font_family(UI_FONT)
            .text_size(px(13.))
            .child(self.header())
            .child(self.command_bar(cx))
            .child(div().when_some(title, |this, strip| this.child(strip)))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.formats_panel(cx))
                    .child(self.side_panel(cx)),
            )
            .child(self.status_bar())
    }
}

impl App {
    fn title_strip(&self, info: &Info) -> impl IntoElement {
        let meta = format!(
            "{} · {} · {} formats",
            info.uploader
                .clone()
                .unwrap_or_else(|| info.extractor_key.clone()),
            info.duration_label().unwrap_or_else(|| "-".to_string()),
            info.formats.len()
        );
        div()
            .px_4()
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .bg(rgb(SURFACE))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .overflow_hidden()
                    .child(info.title.clone()),
            )
            .child(div().text_size(px(11.)).text_color(rgb(MUTED)).child(meta))
    }
}

impl App {
    fn header(&self) -> impl IntoElement {
        let (label, color) = self.status_text();
        div()
            .h(px(54.))
            .px_4()
            .flex()
            .items_center()
            .justify_between()
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(16.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("ytdlp"),
                    )
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(16.))
                            .text_color(rgb(ACCENT))
                            .child("rs"),
                    )
                    .child(
                        div()
                            .ml_3()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child("Rust extraction engine · vertical slice"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(6.)).rounded_full().bg(rgb(color)))
                    .child(div().text_size(px(12.)).text_color(rgb(MUTED)).child(label)),
            )
    }

    fn command_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(rgb(SURFACE))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(div().flex_1().min_w_0().child(Input::new(&self.url)))
            .child(
                Button::new("fetch")
                    .label("Fetch")
                    .success()
                    .bg(rgb(ACCENT))
                    .text_color(rgb(BG))
                    .loading(self.busy && self.formats.is_empty())
                    .on_click(cx.listener(|this, _, window, cx| this.fetch(window, cx))),
            )
    }

    fn formats_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut list = div().flex().flex_col();
        if self.formats.is_empty() {
            list = list.child(
                div()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(FG))
                            .child("Paste a URL and press Fetch."),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child("Format IDs, codecs and sizes appear here. The selector on the right is live — edit it to see what merges before any bytes move."),
                    ),
            );
        } else {
            for (index, format) in self.formats.iter().enumerate() {
                let pinned = self.pinned == Some(index);
                let mut row = div()
                    .id(("format", index))
                    .h(px(34.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgb(0x18213A))
                    .hover(|style| style.bg(rgb(0x16203A)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pinned = Some(index);
                        cx.notify();
                    }))
                    .child(
                        div()
                            .w(px(46.))
                            .font_family(MONO_FONT)
                            .text_size(px(12.))
                            .text_color(rgb(if pinned { ACCENT } else { FG }))
                            .child(format.format_id.clone()),
                    )
                    .child(
                        div()
                            .w(px(118.))
                            .text_size(px(12.))
                            .child(format.resolution().unwrap_or_else(|| "-".into())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .font_family(MONO_FONT)
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(format.codecs_label()),
                    )
                    .child(
                        div()
                            .w(px(82.))
                            .flex()
                            .justify_end()
                            .font_family(MONO_FONT)
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(
                                format
                                    .bytes()
                                    .map(human_bytes)
                                    .unwrap_or_else(|| "~".to_string()),
                            ),
                    )
                    .child(
                        div()
                            .w(px(34.))
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child(format.ext.clone()),
                    );
                if pinned {
                    row = row.bg(rgb(RAISED)).border_l_2().border_color(rgb(ACCENT));
                }
                list = list.child(row);
            }
        }

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(BORDER))
            .child(
                div()
                    .h(px(30.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .bg(rgb(SURFACE))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(div().w(px(46.)).child("ID"))
                    .child(div().w(px(118.)).child("QUALITY"))
                    .child(div().flex_1().child("CODECS"))
                    .child(div().w(px(82.)).child("SIZE"))
                    .child(div().w(px(34.)).child("EXT")),
            )
            .child(
                div()
                    .id("format-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    fn side_panel(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let summary = self
            .selection
            .as_ref()
            .map(|selection| selection.format_id.clone())
            .unwrap_or_else(|| "No matching format".to_string());
        let total = self
            .selection
            .as_ref()
            .and_then(|selection| selection.total_bytes())
            .map(human_bytes)
            .unwrap_or_else(|| "unknown".to_string());
        let container = self
            .selection
            .as_ref()
            .map(|selection| {
                if selection.requires_merge {
                    download::merge_ext(selection)
                } else {
                    selection.container_ext()
                }
            })
            .unwrap_or_else(|| "-".to_string());
        let can_download = self.selection.is_some() && !self.busy;
        let merge_note = self
            .selection
            .as_ref()
            .map(|selection| selection.requires_merge)
            .unwrap_or(false);
        let preview_name = match (&self.info, &self.selection) {
            (Some(info), Some(selection)) => {
                let synthetic = Format {
                    ext: download::merge_ext(selection),
                    ..Default::default()
                };
                let format = if selection.requires_merge {
                    Some(&synthetic)
                } else {
                    selection.video.as_ref().or(selection.audio.as_ref())
                };
                download::render_template(download::DEFAULT_TEMPLATE, info, format)
            }
            _ => "-".to_string(),
        };
        let preview_name = if preview_name.chars().count() > 46 {
            let tail: String = preview_name
                .chars()
                .skip(preview_name.chars().count() - 43)
                .collect();
            format!("…{tail}")
        } else {
            preview_name
        };

        div()
            .w(px(340.))
            .p_4()
            .flex()
            .flex_col()
            .gap_2()
            .bg(rgb(SURFACE))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child("SELECTION"),
            )
            .child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(px(12.))
                    .text_color(rgb(FG))
                    .child(summary),
            )
            .child(
                div()
                    .flex()
                    .gap_4()
                    .child(self.stat("CONTAINER", &container))
                    .child(self.stat("TOTAL", &total)),
            )
            .when(merge_note, |this| {
                this.child(
                    div()
                        .mt_1()
                        .px_2()
                        .py_1()
                        .rounded_md()
                        .bg(rgb(0x2A2410))
                        .text_size(px(11.))
                        .text_color(rgb(WARN))
                        .child("MERGE REQUIRED · ffmpeg joins the streams"),
                )
            })
            .child(div().h(px(1.)).bg(rgb(BORDER)).my_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child("FORMAT SELECTOR"),
            )
            .child(
                div()
                    .font_family(MONO_FONT)
                    .child(Input::new(&self.selector)),
            )
            .when_some(self.error.clone(), |this, error| {
                this.child(
                    div()
                        .text_size(px(12.))
                        .text_color(rgb(DANGER))
                        .child(error),
                )
            })
            .child(div().flex_1())
            .child(div().h(px(1.)).bg(rgb(BORDER)))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child("OUTPUT FILE"),
            )
            .child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(px(11.))
                    .text_color(rgb(FG))
                    .max_h(px(16.))
                    .overflow_hidden()
                    .child(preview_name),
            )
            .child(
                Button::new("download")
                    .label(if self.busy { "Working..." } else { "Download" })
                    .success()
                    .bg(rgb(ACCENT))
                    .text_color(rgb(BG))
                    .disabled(!can_download)
                    .on_click(cx.listener(|this, _, _window, cx| this.download(cx))),
            )
    }

    fn stat(&self, label: &'static str, value: &str) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(div().text_size(px(10.)).text_color(rgb(MUTED)).child(label))
            .child(
                div()
                    .font_family(MONO_FONT)
                    .text_size(px(12.))
                    .child(value.to_string()),
            )
    }

    fn status_bar(&self) -> impl IntoElement {
        let progress = self.progress.lock().ok();
        let (percent, detail) = match progress.as_ref() {
            Some(p) if p.saved.is_some() => {
                (100.0, p.saved.clone().unwrap_or_else(|| "saved".into()))
            }
            Some(p) if p.done > 0 => {
                let total = p.total.map(human_bytes).unwrap_or_else(|| "?".into());
                (
                    p.percent(),
                    format!("{} / {}  {}", human_bytes(p.done), total, p.label),
                )
            }
            _ => (
                0.0,
                self.error
                    .clone()
                    .unwrap_or_else(|| "Ready. Ctrl+V a URL, then Fetch.".to_string()),
            ),
        };
        let show_progress = self.busy || percent > 0.0;

        div()
            .h(px(30.))
            .px_4()
            .flex()
            .items_center()
            .gap_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SURFACE))
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(if self.error.is_some() { DANGER } else { MUTED }))
                    .child(detail),
            )
            .when(show_progress, |this| {
                this.child(div().flex_1()).child(
                    div().w(px(200.)).child(
                        Progress::new("status-progress")
                            .value(percent)
                            .color(rgb(ACCENT)),
                    ),
                )
            })
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1040.), px(620.)), cx)),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| App::new(window, cx)))
                .expect("failed to open window");
        });
}
