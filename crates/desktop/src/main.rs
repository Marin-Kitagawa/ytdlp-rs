//! GPUI Kit desktop surface: a download manager.
//!
//! One queue, a bounded number of parallel jobs, per-job resume through the
//! core's `.part` handling. Adding a link opens a modal: fetch formats, pin one
//! (or type a selector), then enqueue.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::component::button::{Button, ButtonVariants};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::progress::Progress;
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::*;
use gpui_kit::prelude::{FluentBuilder as _, StatefulInteractiveElement as _};
use gpui_kit::*;

use ytdlp_core::download::{DownloadOptions, DEFAULT_TEMPLATE};
use ytdlp_core::model::human_bytes;
use ytdlp_core::queue::{DownloadQueue, JobSnapshot, JobState};
use ytdlp_core::{resolve, Format, Info, Selection, DEFAULT_SELECTOR};

const BG: u32 = 0x0B1220;
const SURFACE: u32 = 0x0F1728;
const RAISED: u32 = 0x1B2336;
const BORDER: u32 = 0x2A3548;
const FG: u32 = 0xE8EEF7;
const MUTED: u32 = 0x94A3B8;
const ACCENT: u32 = 0x22C55E;
const DANGER: u32 = 0xEF4444;

const UI_FONT: &str = "Segoe UI Variable Text";
const MONO_FONT: &str = "FiraCode Nerd Font";

struct App {
    url: Entity<InputState>,
    selector: Entity<InputState>,
    info: Option<Info>,
    formats: Vec<Format>,
    pinned: Option<usize>,
    selection: Option<Selection>,
    error: Option<String>,
    busy: bool,
    modal_open: bool,
    ticker: bool,
    queue: Arc<DownloadQueue>,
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

fn codecs_label(format: &Format) -> String {
    format.codecs_label()
}

impl App {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx
            .new(|cx| InputState::new(window, cx).placeholder("Paste a video, audio, or page URL"));
        let selector = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_SELECTOR));

        let subs = vec![cx.subscribe_in(&selector, window, {
            move |this: &mut Self, _, event: &InputEvent, _window, cx| {
                if matches!(event, InputEvent::Change) {
                    // Typing a selector overrides a pinned row.
                    this.pinned = None;
                    this.recompute(cx);
                    cx.notify();
                }
            }
        })];

        let initial_url = std::env::var("YTDLP_RS_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        let mut app = Self {
            url,
            selector,
            info: None,
            formats: Vec::new(),
            pinned: None,
            selection: None,
            error: None,
            busy: false,
            modal_open: false,
            ticker: false,
            queue: Arc::new(DownloadQueue::new(2)),
            output_dir: downloads_dir(),
            _subs: subs,
        };

        if let Some(value) = initial_url {
            app.modal_open = true;
            app.url = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste a video, audio, or page URL")
                    .default_value(value.clone())
            });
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
        let selector = match self.pinned.and_then(|index| self.formats.get(index)) {
            Some(format) => format.format_id.clone(),
            None => self.selector_text(cx),
        };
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

    fn open_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.modal_open = true;
        self.info = None;
        self.formats.clear();
        self.pinned = None;
        self.selection = None;
        self.error = None;
        self.busy = false;
        self.url = cx
            .new(|cx| InputState::new(window, cx).placeholder("Paste a video, audio, or page URL"));
        let handle = self.url.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    fn close_modal(&mut self, cx: &mut Context<Self>) {
        self.modal_open = false;
        self.busy = false;
        cx.notify();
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

    fn enqueue(&mut self, cx: &mut Context<Self>) {
        let (Some(info), Some(selection)) = (self.info.clone(), self.selection.clone()) else {
            self.error = Some("Pick a format first.".to_string());
            cx.notify();
            return;
        };
        self.queue.enqueue(
            info,
            selection,
            self.output_dir.clone(),
            DEFAULT_TEMPLATE.to_string(),
            DownloadOptions::default(),
        );
        self.modal_open = false;
        self.info = None;
        self.formats.clear();
        self.pinned = None;
        self.selection = None;
        self.error = None;
        self.start_ticker(cx);
        cx.notify();
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticker {
            return;
        }
        self.ticker = true;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(200))
                .await;
            let Some(this) = this.upgrade() else { break };
            let keep_going = this.update(cx, |this, cx| {
                cx.notify();
                let active = this.queue.has_active();
                if !active {
                    this.ticker = false;
                }
                active
            });
            if !keep_going {
                break;
            }
        })
        .detach();
    }

    fn adjust_parallel(&mut self, delta: i64, cx: &mut Context<Self>) {
        let current = self.queue.max_parallel() as i64;
        let next = (current + delta).clamp(1, 8) as usize;
        self.queue.set_max_parallel(next);
        cx.notify();
    }

    fn clear_finished(&mut self, cx: &mut Context<Self>) {
        self.queue.clear_finished();
        cx.notify();
    }
}

impl Render for App {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let snapshots = self.queue.snapshot();
        let modal = if self.modal_open {
            Some(self.modal(cx))
        } else {
            None
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(rgb(BG))
            .text_color(rgb(FG))
            .font_family(UI_FONT)
            .text_size(px(13.))
            .child(self.header(&snapshots))
            .child(self.toolbar(cx))
            .child(self.queue_panel(&snapshots))
            .child(self.status_bar(&snapshots))
            .when_some(modal, |this, modal| this.child(modal))
    }
}

impl App {
    fn header(&self, snapshots: &[JobSnapshot]) -> impl IntoElement {
        let active = snapshots.iter().filter(|job| job.state.is_active()).count();
        let (label, color) = if active > 0 {
            (format!("{active} active"), ACCENT)
        } else if snapshots.is_empty() {
            ("idle".to_string(), MUTED)
        } else {
            ("queue idle".to_string(), MUTED)
        };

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
                            .child("download manager"),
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

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let parallel = self.queue.max_parallel();
        div()
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .gap_3()
            .bg(rgb(SURFACE))
            .border_b_1()
            .border_color(rgb(BORDER))
            .child(
                Button::new("add-download")
                    .label("Add download")
                    .success()
                    .bg(rgb(ACCENT))
                    .text_color(rgb(BG))
                    .on_click(cx.listener(|this, _, window, cx| this.open_modal(window, cx))),
            )
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child("PARALLEL"),
            )
            .child(
                Button::new("parallel-less")
                    .label("-")
                    .compact()
                    .on_click(cx.listener(|this, _, _, cx| this.adjust_parallel(-1, cx))),
            )
            .child(
                div()
                    .w(px(22.))
                    .flex()
                    .justify_center()
                    .font_family(MONO_FONT)
                    .text_size(px(13.))
                    .child(parallel.to_string()),
            )
            .child(
                Button::new("parallel-more")
                    .label("+")
                    .compact()
                    .on_click(cx.listener(|this, _, _, cx| this.adjust_parallel(1, cx))),
            )
            .child(
                Button::new("clear-finished")
                    .label("Clear finished")
                    .ghost()
                    .compact()
                    .on_click(cx.listener(|this, _, _, cx| this.clear_finished(cx))),
            )
    }

    fn queue_panel(&self, snapshots: &[JobSnapshot]) -> impl IntoElement {
        let mut list = div().flex().flex_col();
        if snapshots.is_empty() {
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
                            .child("No downloads yet."),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(rgb(MUTED))
                            .child("Add a link, choose a format, and it joins the queue. Interrupted jobs resume from their .part file."),
                    ),
            );
        } else {
            for job in snapshots {
                list = list.child(self.queue_row(job));
            }
        }

        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(30.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .bg(rgb(SURFACE))
                    .border_b_1()
                    .border_color(rgb(BORDER))
                    .text_size(px(11.))
                    .text_color(rgb(MUTED))
                    .child(div().flex_1().child("QUEUE"))
                    .child(div().w(px(220.)).child("PROGRESS"))
                    .child(div().w(px(70.)).child("STATE")),
            )
            .child(
                div()
                    .id("queue-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    fn queue_row(&self, job: &JobSnapshot) -> impl IntoElement {
        let (state_color, state_label) = match &job.state {
            JobState::Queued => (MUTED, "queued".to_string()),
            JobState::Running => (ACCENT, "downloading".to_string()),
            JobState::Done(_) => (ACCENT, "done".to_string()),
            JobState::Failed(_) => (DANGER, "failed".to_string()),
        };
        let percent = match &job.state {
            JobState::Done(_) => 100.0,
            _ => job.percent(),
        };
        let bytes = match job.total {
            Some(total) => format!("{} / {}", human_bytes(job.done), human_bytes(total)),
            None if job.done > 0 => human_bytes(job.done),
            None => String::new(),
        };
        let detail = match &job.state {
            JobState::Failed(error) => error.clone(),
            JobState::Done(path) => path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("saved")
                .to_string(),
            _ => bytes.clone(),
        };

        div()
            .id(("job", job.id as usize))
            .px_4()
            .py_3()
            .flex()
            .items_center()
            .gap_3()
            .border_b_1()
            .border_color(rgb(0x18213A))
            .child(div().size(px(7.)).rounded_full().bg(rgb(state_color)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(FG))
                            .overflow_hidden()
                            .child(job.title.clone()),
                    )
                    .child(
                        div()
                            .font_family(MONO_FONT)
                            .text_size(px(10.))
                            .text_color(rgb(if matches!(job.state, JobState::Failed(_)) {
                                DANGER
                            } else {
                                MUTED
                            }))
                            .overflow_hidden()
                            .child(format!("{} · {}", job.format_id, detail)),
                    ),
            )
            .child(
                div().w(px(220.)).child(
                    Progress::new(SharedString::from(format!("job-{}", job.id)))
                        .value(percent)
                        .color(rgb(state_color)),
                ),
            )
            .child(
                div()
                    .w(px(70.))
                    .flex()
                    .justify_end()
                    .text_size(px(11.))
                    .text_color(rgb(state_color))
                    .child(state_label),
            )
    }

    fn status_bar(&self, snapshots: &[JobSnapshot]) -> impl IntoElement {
        let active = snapshots.iter().filter(|job| job.state.is_active()).count();
        let done = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Done(_)))
            .count();
        div()
            .h(px(30.))
            .px_4()
            .flex()
            .items_center()
            .gap_3()
            .border_t_1()
            .border_color(rgb(BORDER))
            .bg(rgb(SURFACE))
            .text_size(px(11.))
            .text_color(rgb(MUTED))
            .child(
                div()
                    .flex_1()
                    .overflow_hidden()
                    .child(format!("Saves to {}", self.output_dir.display())),
            )
            .child(div().child(format!("{active} active · {done} done")))
    }

    fn modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let summary = self
            .selection
            .as_ref()
            .map(|selection| selection.summary())
            .unwrap_or_else(|| "No matching format".to_string());
        let can_add = self.selection.is_some() && !self.busy;

        let mut rows = div().flex().flex_col();
        if self.formats.is_empty() {
            rows = rows.child(
                div()
                    .p_4()
                    .text_size(px(12.))
                    .text_color(rgb(MUTED))
                    .child("Fetch a URL to list its formats."),
            );
        } else {
            for (index, format) in self.formats.iter().enumerate() {
                let pinned = self.pinned == Some(index);
                let mut row = div()
                    .id(("modal-format", index))
                    .h(px(34.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(rgb(0x18213A))
                    .cursor_pointer()
                    .hover(|style| style.bg(rgb(0x16203A)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pinned = Some(index);
                        this.recompute(cx);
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
                            .child(codecs_label(format)),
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
                rows = rows.child(row);
            }
        }

        div()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgba(0x000000C0))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(760.))
                    .max_h(px(580.))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(BORDER))
                    .rounded_lg()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child("Add download"),
                            )
                            .child(
                                Button::new("modal-close")
                                    .label("Close")
                                    .ghost()
                                    .compact()
                                    .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(div().flex_1().min_w_0().child(Input::new(&self.url)))
                            .child(
                                Button::new("modal-fetch")
                                    .label("Fetch")
                                    .success()
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(BG))
                                    .loading(self.busy)
                                    .on_click(
                                        cx.listener(|this, _, window, cx| this.fetch(window, cx)),
                                    ),
                            ),
                    )
                    .when_some(self.error.clone(), |this, error| {
                        this.child(
                            div()
                                .text_size(px(12.))
                                .text_color(rgb(DANGER))
                                .child(error),
                        )
                    })
                    .child(
                        div()
                            .id("modal-formats")
                            .flex_1()
                            .min_h_0()
                            .max_h(px(300.))
                            .overflow_y_scroll()
                            .border_1()
                            .border_color(rgb(BORDER))
                            .rounded_md()
                            .child(rows),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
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
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(summary),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_3()
                            .child(
                                Button::new("modal-cancel")
                                    .label("Cancel")
                                    .ghost()
                                    .on_click(cx.listener(|this, _, _, cx| this.close_modal(cx))),
                            )
                            .child(
                                Button::new("modal-add")
                                    .label("Add to queue")
                                    .success()
                                    .bg(rgb(ACCENT))
                                    .text_color(rgb(BG))
                                    .disabled(!can_add)
                                    .on_click(cx.listener(|this, _, _, cx| this.enqueue(cx))),
                            ),
                    ),
            )
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1080.), px(640.)), cx)),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| App::new(window, cx)))
                .expect("failed to open window");
        });
}
