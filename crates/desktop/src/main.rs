#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

//! GPUI Kit desktop surface: the Transfer Console.
//!
//! A queue with a bounded number of parallel slots. Adding a link opens a
//! sheet: fetch formats, pin one (or type a selector), enqueue. Every job
//! resumes from its `.part` file, can be stopped, retried or removed, and the
//! console shows live per-job rate, aggregate throughput and an event log.

mod bridge;
mod events;
mod history;

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{Local, TimeZone, Utc};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::theme::{Theme, ThemeMode};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::prelude::StatefulInteractiveElement as _;
use gpui_kit::*;

use ytdlp_core::download::{DownloadOptions, DEFAULT_TEMPLATE};
use ytdlp_core::model::human_bytes;
use ytdlp_core::queue::{DownloadQueue, JobSnapshot, JobState};
use ytdlp_core::repair::RepairStatus;
use ytdlp_core::{ensure_audio, resolve, row_selector, Format, Info, Selection, DEFAULT_SELECTOR};

const BG: u32 = 0x080B09;
const PANEL: u32 = 0x0F1411;
const RAISE: u32 = 0x151C17;
const LINE: u32 = 0x243028;
const LINE2: u32 = 0x33443A;
const INK: u32 = 0xE7F2E6;
const MUTED: u32 = 0x7C8F81;
const PH: u32 = 0xB7F171;
const PH_DIM: u32 = 0x5E7A4F;
const AMBER: u32 = 0xFFB454;
const RED: u32 = 0xFF6B5E;
const TRACK: u32 = 0x1B241D;
const DARK_INK: u32 = 0x0B120C;

const SANS: &str = "Segoe UI Variable Text";
const MONO: &str = "Consolas";

const HISTORY: usize = 30;
const METER_SEGMENTS: usize = 24;

actions!(console, [NewJob, CloseSheet]);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Active,
    Done,
    Failed,
}

#[derive(Clone, Copy)]
enum EventKind {
    Info,
    Good,
    Warn,
    Error,
}

impl EventKind {
    fn as_str(self) -> &'static str {
        match self {
            EventKind::Info => "info",
            EventKind::Good => "good",
            EventKind::Warn => "warn",
            EventKind::Error => "error",
        }
    }

    fn from_label(label: &str) -> Self {
        match label {
            "good" => EventKind::Good,
            "warn" => EventKind::Warn,
            "error" => EventKind::Error,
            _ => EventKind::Info,
        }
    }
}

struct EventLine {
    /// Unix milliseconds, so restored entries keep a real clock time.
    at: i64,
    kind: EventKind,
    text: String,
}

impl EventLine {
    fn from_record(record: events::EventRecord) -> Self {
        Self {
            at: record.at,
            kind: EventKind::from_label(&record.kind),
            text: record.text,
        }
    }
}

struct App {
    url: Entity<InputState>,
    selector: Entity<InputState>,
    info: Option<Info>,
    formats: Vec<Format>,
    pinned: Option<usize>,
    audio_auto: bool,
    selection: Option<Selection>,
    error: Option<String>,
    busy: bool,
    modal_open: bool,
    ticker: bool,
    idle_ticks: u32,
    filter: Filter,
    queue: Arc<DownloadQueue>,
    output_dir: PathBuf,
    started: Instant,
    samples: HashMap<u64, (u64, Instant)>,
    speeds: HashMap<u64, f64>,
    seen: HashMap<u64, String>,
    history: VecDeque<f64>,
    store: Option<history::HistoryDb>,
    event_store: Option<events::EventDb>,
    last_persist: Instant,
    repairing: bool,
    repair_cancel: Arc<AtomicBool>,
    bridge_port: Option<u16>,
    bridge_wake: Arc<AtomicU64>,
    bridge_seen: u64,
    events: VecDeque<EventLine>,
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

fn rate_value(bytes_per_second: f64) -> String {
    let mb = (bytes_per_second / 1_000_000.0).max(0.0);
    if mb >= 1.0 {
        format!("{mb:.1}")
    } else {
        format!("{mb:.2}")
    }
}

fn rate_label(bytes_per_second: f64) -> String {
    if bytes_per_second >= 1_000_000.0 {
        format!("{:.1} MB/s", bytes_per_second / 1_000_000.0)
    } else if bytes_per_second >= 1_000.0 {
        format!("{:.0} KB/s", bytes_per_second / 1_000.0)
    } else if bytes_per_second > 0.0 {
        format!("{:.0} B/s", bytes_per_second)
    } else {
        "—".to_string()
    }
}

fn eta_label(remaining: u64, bytes_per_second: f64) -> Option<String> {
    if bytes_per_second < 1.0 {
        return None;
    }
    let secs = (remaining as f64 / bytes_per_second).round() as u64;
    Some(if secs >= 3600 {
        format!("{}h{:02}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m{:02}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    })
}

fn clock(secs: u64) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

/// Wall-clock label for a persisted event: `HH:MM:SS` today, date + time for
/// older entries (a previous session or an earlier day).
fn event_clock(at: i64) -> String {
    let Some(stamp) = Local.timestamp_millis_opt(at).single() else {
        return "--:--:--".to_string();
    };
    if stamp.date_naive() == Local::now().date_naive() {
        stamp.format("%H:%M:%S").to_string()
    } else {
        stamp.format("%m-%d %H:%M").to_string()
    }
}

fn short_error(error: &str) -> String {
    let flat = error.replace('\n', " ");
    if flat.chars().count() > 46 {
        format!("{}…", flat.chars().take(45).collect::<String>())
    } else {
        flat
    }
}

fn state_key(state: &JobState) -> String {
    match state {
        JobState::Queued => "queued".to_string(),
        JobState::Running => "running".to_string(),
        JobState::Done(path) => format!("done:{}", path.display()),
        JobState::Failed(error) => format!("failed:{error}"),
        JobState::Canceled => "canceled".to_string(),
    }
}

fn state_tone(state: &JobState) -> (u32, &'static str) {
    match state {
        JobState::Queued => (MUTED, "WAIT"),
        JobState::Running => (PH, "RUN"),
        JobState::Done(_) => (PH, "OK"),
        JobState::Failed(_) => (RED, "ERR"),
        JobState::Canceled => (AMBER, "STOP"),
    }
}

/// Console-styled tooltip: same dark panel, mono type and line colour as the
/// rest of the instrument panel instead of the component default.
fn console_tooltip(text: impl Into<SharedString>) -> Tooltip {
    let text: SharedString = text.into();
    Tooltip::new(text)
        .font_family(MONO)
        .text_size(px(10.5))
        .text_color(rgb(INK))
        .bg(rgb(RAISE))
        .border_color(rgb(LINE2))
        .rounded(px(3.))
}

/// Enter in the URL field fetches, matching the FETCH button.
fn on_url_event(
    this: &mut App,
    _: &Entity<InputState>,
    event: &InputEvent,
    window: &mut Window,
    cx: &mut Context<App>,
) {
    if matches!(event, InputEvent::PressEnter { .. }) && this.modal_open && !this.busy {
        this.fetch(window, cx);
    }
}

#[cfg(target_os = "windows")]
fn disk_space(path: &Path) -> Option<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            directory: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            total_free: *mut u64,
        ) -> i32;
    }

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut free_to_caller = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free_to_caller,
            &mut total,
            &mut total_free,
        )
    };
    (ok != 0).then_some((total_free, total))
}

#[cfg(not(target_os = "windows"))]
fn disk_space(_path: &Path) -> Option<(u64, u64)> {
    None
}

#[cfg(target_os = "windows")]
fn reveal(path: &Path) {
    let _ = std::process::Command::new("explorer")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

#[cfg(not(target_os = "windows"))]
fn reveal(_path: &Path) {}

impl App {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let url = cx
            .new(|cx| InputState::new(window, cx).placeholder("Paste a video, audio, or page URL"));
        let selector = cx.new(|cx| InputState::new(window, cx).placeholder(DEFAULT_SELECTOR));

        let subs = vec![
            cx.subscribe_in(&selector, window, {
                move |this: &mut Self, _, event: &InputEvent, _window, cx| {
                    if matches!(event, InputEvent::Change) {
                        // Typing a selector overrides a pinned row.
                        this.pinned = None;
                        this.recompute(cx);
                        cx.notify();
                    }
                }
            }),
            cx.subscribe_in(&url, window, on_url_event),
        ];

        let initial_url = std::env::var("YTDLP_RS_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        let queue = Arc::new(DownloadQueue::new(2));
        let output_dir = downloads_dir();
        let (bridge_port, bridge_wake, bridge_error) = match bridge::start(
            Arc::clone(&queue),
            output_dir.clone(),
            DEFAULT_TEMPLATE.to_string(),
        ) {
            Ok(handle) => (Some(handle.port), handle.wake, None),
            Err(err) => (None, Arc::new(AtomicU64::new(0)), Some(err)),
        };
        let mut store = None;
        let mut restored = 0usize;
        let history_path = history::history_db_path();
        match history::HistoryDb::open(&history_path) {
            Ok(db) => {
                match db.load() {
                    Ok(jobs) => {
                        restored = jobs.len();
                        for job in jobs {
                            queue.restore(job);
                        }
                    }
                    Err(err) => eprintln!(
                        "[ytdlp-rs] could not load history {}: {err}",
                        history_path.display()
                    ),
                }
                store = Some(db);
            }
            Err(err) => eprintln!(
                "[ytdlp-rs] could not open history {}: {err}",
                history_path.display()
            ),
        }

        let event_path = events::events_db_path();
        let mut event_store = None;
        let mut restored_events = VecDeque::new();
        match events::EventDb::open(&event_path) {
            Ok(db) => {
                match db.recent(40) {
                    Ok(records) => {
                        restored_events = records.into_iter().map(EventLine::from_record).collect();
                    }
                    Err(err) => eprintln!(
                        "[ytdlp-rs] could not read events {}: {err}",
                        event_path.display()
                    ),
                }
                event_store = Some(db);
            }
            Err(err) => eprintln!(
                "[ytdlp-rs] could not open events {}: {err}",
                event_path.display()
            ),
        }

        let mut app = Self {
            url,
            selector,
            info: None,
            formats: Vec::new(),
            pinned: None,
            audio_auto: false,
            selection: None,
            error: None,
            busy: false,
            modal_open: false,
            ticker: false,
            idle_ticks: 0,
            filter: Filter::All,
            queue,
            output_dir,
            started: Instant::now(),
            samples: HashMap::new(),
            speeds: HashMap::new(),
            seen: HashMap::new(),
            history: VecDeque::new(),
            store,
            event_store,
            last_persist: Instant::now(),
            repairing: false,
            repair_cancel: Arc::new(AtomicBool::new(false)),
            bridge_port,
            bridge_wake,
            bridge_seen: 0,
            events: restored_events,
            _subs: subs,
        };

        // Restored jobs are already persisted; mark them seen so the event
        // log does not replay every transition from the previous session.
        for snapshot in app.queue.snapshot() {
            app.seen.insert(snapshot.id, state_key(&snapshot.state));
        }
        if restored > 0 {
            app.push_event(
                EventKind::Info,
                format!("restored {restored} job(s) from history"),
            );
        }
        if let Some(port) = app.bridge_port {
            app.push_event(
                EventKind::Good,
                format!("browser bridge on 127.0.0.1:{port}"),
            );
        } else if let Some(err) = bridge_error {
            app.push_event(EventKind::Error, format!("bridge unavailable: {err}"));
        }
        app.start_bridge_poll(cx);

        if let Some(value) = initial_url {
            app.modal_open = true;
            let url = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Paste a video, audio, or page URL")
                    .default_value(value.clone())
            });
            app._subs.push(cx.subscribe_in(&url, window, on_url_event));
            app.url = url;
            app.fetch(window, cx);
        } else {
            // `ytdlp-desktop <url>...` queues each URL with the default selector.
            let urls: Vec<String> = std::env::args()
                .skip(1)
                .filter(|arg| !arg.starts_with('-'))
                .collect();
            if !urls.is_empty() {
                app.autoload(urls, cx);
            }
        }

        app
    }

    fn autoload(&mut self, urls: Vec<String>, cx: &mut Context<Self>) {
        for url in urls {
            cx.spawn(async move |this, cx| {
                let source = url.clone();
                let result = cx
                    .background_spawn(async move { ytdlp_core::extract(&source) })
                    .await;
                if let Some(this) = this.upgrade() {
                    let _ = this.update(cx, |this, cx| {
                        match result {
                            Ok(info) => match resolve(&info, DEFAULT_SELECTOR) {
                                Ok(selection) => {
                                    let title = info.title.clone();
                                    let id = this.queue.enqueue(
                                        info,
                                        selection,
                                        this.output_dir.clone(),
                                        DEFAULT_TEMPLATE.to_string(),
                                        DownloadOptions::default(),
                                    );
                                    this.seen.insert(id, "queued".to_string());
                                    this.push_event(
                                        EventKind::Good,
                                        format!("job {id:02} loaded · {title}"),
                                    );
                                    this.start_ticker(cx);
                                }
                                Err(error) => this.push_event(
                                    EventKind::Error,
                                    format!("{url} · {}", short_error(&error.to_string())),
                                ),
                            },
                            Err(error) => this.push_event(
                                EventKind::Error,
                                format!("{url} · {}", short_error(&error.to_string())),
                            ),
                        }
                        cx.notify();
                    });
                }
            })
            .detach();
        }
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
        let typed = self.selector_text(cx);
        let selector = ensure_audio(info, &typed);
        self.audio_auto = selector != typed;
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
        self.open_modal_with(None, None, window, cx);
    }

    /// Open the load sheet, optionally preloaded with a source page and a
    /// selector. The console uses this for redownload so the browser tab is
    /// no longer needed.
    fn open_modal_with(
        &mut self,
        source: Option<String>,
        selector: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.modal_open = true;
        self.info = None;
        self.formats.clear();
        self.pinned = None;
        self.audio_auto = false;
        self.selection = None;
        self.error = None;
        self.busy = false;
        let prefill = source.clone();
        self.url = cx.new(|cx| {
            let input =
                InputState::new(window, cx).placeholder("Paste a video, audio, or page URL");
            match prefill {
                Some(url) => input.default_value(url),
                None => input,
            }
        });
        if let Some(selector) = selector {
            self.selector
                .update(cx, |state, cx| state.set_value(selector, window, cx));
        }
        let sub = cx.subscribe_in(&self.url, window, on_url_event);
        self._subs.push(sub);
        let handle = self.url.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        if source.is_some() {
            self.fetch(window, cx);
        }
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
        let title = info.title.clone();
        let id = self.queue.enqueue(
            info,
            selection,
            self.output_dir.clone(),
            DEFAULT_TEMPLATE.to_string(),
            DownloadOptions::default(),
        );
        self.seen.insert(id, "queued".to_string());
        self.push_event(EventKind::Good, format!("job {id:02} loaded · {title}"));
        self.persist();
        self.modal_open = false;
        self.info = None;
        self.formats.clear();
        self.pinned = None;
        self.selection = None;
        self.error = None;
        self.start_ticker(cx);
        cx.notify();
    }

    fn push_event(&mut self, kind: EventKind, text: String) {
        let at = Utc::now().timestamp_millis();
        if let Some(store) = self.event_store.as_mut() {
            if let Err(err) = store.append(at, kind.as_str(), &text) {
                eprintln!("[ytdlp-rs] could not write event log: {err}");
            }
        }
        self.events.push_front(EventLine { at, kind, text });
        self.events.truncate(40);
    }

    /// Write the queue's state and progress to SQLite. Called on every queue
    /// mutation and at most once a second while downloads run.
    fn persist(&mut self) {
        if let Some(store) = self.store.as_mut() {
            let jobs = self.queue.saved();
            if let Err(err) = store.save(&jobs) {
                eprintln!("[ytdlp-rs] could not save history: {err}");
            }
        }
        self.last_persist = Instant::now();
    }

    fn tick(&mut self) {
        let snapshots = self.queue.snapshot();
        let now = Instant::now();
        let mut live: HashSet<u64> = HashSet::new();
        let mut aggregate = 0.0f64;

        for (index, job) in snapshots.iter().enumerate() {
            live.insert(job.id);
            let running = matches!(job.state, JobState::Running);
            let speed = if running {
                match self.samples.get(&job.id).copied() {
                    Some((bytes, at)) if now > at => {
                        let seconds = now.duration_since(at).as_secs_f64();
                        let delta = job.done.saturating_sub(bytes) as f64;
                        if seconds > 0.0 {
                            delta / seconds
                        } else {
                            0.0
                        }
                    }
                    _ => 0.0,
                }
            } else {
                0.0
            };
            self.samples.insert(job.id, (job.done, now));
            self.speeds.insert(job.id, speed);
            aggregate += speed;

            let key = state_key(&job.state);
            if self.seen.get(&job.id) != Some(&key) {
                self.seen.insert(job.id, key);
                let number = index + 1;
                match &job.state {
                    JobState::Queued => {
                        self.push_event(EventKind::Info, format!("job {number:02} queued"))
                    }
                    JobState::Running => self.push_event(
                        EventKind::Good,
                        format!("job {number:02} started · {}", job.title),
                    ),
                    JobState::Done(_) => {
                        self.push_event(EventKind::Good, format!("job {number:02} complete"))
                    }
                    JobState::Failed(error) => self.push_event(
                        EventKind::Error,
                        format!("job {number:02} {}", short_error(error)),
                    ),
                    JobState::Canceled => {
                        self.push_event(EventKind::Warn, format!("job {number:02} stopped"))
                    }
                }
            }
        }

        self.samples.retain(|id, _| live.contains(id));
        self.speeds.retain(|id, _| live.contains(id));
        self.seen.retain(|id, _| live.contains(id));

        self.history.push_back(aggregate);
        while self.history.len() > HISTORY {
            self.history.pop_front();
        }

        if self.last_persist.elapsed() >= Duration::from_secs(1) {
            self.persist();
        }
    }

    fn start_ticker(&mut self, cx: &mut Context<Self>) {
        if self.ticker {
            return;
        }
        self.ticker = true;
        self.idle_ticks = 0;
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(250))
                .await;
            let Some(this) = this.upgrade() else { break };
            let keep_going = this.update(cx, |this, cx| {
                this.tick();
                cx.notify();
                if this.queue.has_active() {
                    this.idle_ticks = 0;
                    true
                } else {
                    this.idle_ticks += 1;
                    if this.idle_ticks >= 6 {
                        this.ticker = false;
                        false
                    } else {
                        true
                    }
                }
            });
            if !keep_going {
                break;
            }
        })
        .detach();
    }

    /// Wake the console when the browser bridge enqueues a job. The bridge
    /// bumps a counter; this poll starts the normal 250 ms ticker only when
    /// something changed.
    fn start_bridge_poll(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(750))
                .await;
            let Some(this) = this.upgrade() else { break };
            let keep_going = this.update(cx, |this, cx| {
                let wake = this.bridge_wake.load(Ordering::Relaxed);
                if wake != this.bridge_seen {
                    this.bridge_seen = wake;
                    this.start_ticker(cx);
                    cx.notify();
                }
                true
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
        if self.modal_open {
            return;
        }
        self.queue.clear_finished();
        let live: HashSet<u64> = self
            .queue
            .snapshot()
            .into_iter()
            .map(|job| job.id)
            .collect();
        self.samples.retain(|id, _| live.contains(id));
        self.speeds.retain(|id, _| live.contains(id));
        self.seen.retain(|id, _| live.contains(id));
        self.persist();
        cx.notify();
    }

    fn stop_job(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.modal_open {
            return;
        }
        self.queue.cancel(id);
        self.persist();
        self.start_ticker(cx);
        cx.notify();
    }

    fn retry_job(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.modal_open {
            return;
        }
        if self.queue.retry(id) {
            self.seen.insert(id, "queued".to_string());
            self.push_event(EventKind::Info, format!("job {id:02} retried"));
            self.persist();
            self.start_ticker(cx);
        }
        cx.notify();
    }

    fn remove_job(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.modal_open {
            return;
        }
        if self.queue.remove(id) {
            self.samples.remove(&id);
            self.speeds.remove(&id);
            self.seen.remove(&id);
            self.persist();
        }
        cx.notify();
    }

    /// Copy the page a job was loaded from. The history row keeps this even
    /// after the browser tab and the finished file are gone.
    fn copy_link(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.modal_open {
            return;
        }
        let Some(job) = self.queue.saved_job(id) else {
            return;
        };
        let url = job.source_url().to_string();
        cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
        self.push_event(EventKind::Info, format!("source link copied · {url}"));
        cx.notify();
    }

    /// Re-open the load sheet with the saved source URL and format. The user
    /// can enqueue the same choice, or fetch again and pick another format.
    fn redownload_job(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if self.modal_open {
            return;
        }
        let Some(job) = self.queue.saved_job(id) else {
            return;
        };
        let url = job.source_url().to_string();
        let selector = job.redownload_selector();
        self.open_modal_with(Some(url), Some(selector), window, cx);
    }

    /// Add sound to one finished, video-only download without fetching the
    /// video again.
    fn repair_job(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.modal_open || self.repairing {
            return;
        }
        let Some(job) = self.queue.saved_job(id) else {
            return;
        };
        if !job.needs_audio_repair() {
            return;
        }
        let JobState::Done(path) = job.state.clone() else {
            return;
        };
        self.start_repair(vec![(id, job.source_url().to_string(), path)], cx);
    }

    /// Repair every finished video-only download that has not been repaired.
    fn repair_all(&mut self, cx: &mut Context<Self>) {
        if self.modal_open || self.repairing {
            return;
        }
        let mut jobs = Vec::new();
        for snapshot in self.queue.snapshot() {
            if !snapshot.silent || snapshot.repaired {
                continue;
            }
            let JobState::Done(path) = snapshot.state.clone() else {
                continue;
            };
            if !path.is_file() {
                continue;
            }
            if let Some(job) = self.queue.saved_job(snapshot.id) {
                jobs.push((snapshot.id, job.source_url().to_string(), path));
            }
        }
        if jobs.is_empty() {
            self.push_event(
                EventKind::Info,
                "no silent downloads need audio repair".to_string(),
            );
            cx.notify();
            return;
        }
        self.start_repair(jobs, cx);
    }

    fn cancel_repair(&mut self, cx: &mut Context<Self>) {
        if self.repairing {
            self.repair_cancel.store(true, Ordering::Relaxed);
            self.push_event(
                EventKind::Warn,
                "audio repair stopping after the current file".to_string(),
            );
            cx.notify();
        }
    }

    /// Run audio repair for `jobs` sequentially. Each file is extracted fresh
    /// so CDN URLs are current, then only the audio stream is downloaded and
    /// muxed into the existing video.
    fn start_repair(
        &mut self,
        jobs: Vec<(u64, String, std::path::PathBuf)>,
        cx: &mut Context<Self>,
    ) {
        if jobs.is_empty() {
            return;
        }
        self.repairing = true;
        self.repair_cancel = Arc::new(AtomicBool::new(false));
        let cancel = Arc::clone(&self.repair_cancel);
        let total = jobs.len();
        self.push_event(
            EventKind::Info,
            format!("audio repair started · {total} file(s)"),
        );
        cx.notify();
        cx.spawn(async move |this, cx| {
            let mut repaired = 0usize;
            let mut skipped = 0usize;
            let mut failed = 0usize;
            let mut stopped = false;
            for (index, (id, url, path)) in jobs.into_iter().enumerate() {
                if cancel.load(Ordering::Relaxed) {
                    stopped = true;
                    break;
                }
                let name = path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .unwrap_or("file")
                    .to_string();
                if let Some(entity) = this.upgrade() {
                    let _ = entity.update(cx, |this, cx| {
                        this.push_event(
                            EventKind::Info,
                            format!("audio repair {}/{} · {name}", index + 1, total),
                        );
                        cx.notify();
                    });
                }
                let task_cancel = Arc::clone(&cancel);
                let task_path = path.clone();
                let result = cx
                    .background_spawn(async move {
                        let info = ytdlp_core::extract(&url)?;
                        let mut options = DownloadOptions::default();
                        options.cancel = Some(task_cancel);
                        ytdlp_core::repair::repair_file(
                            &info,
                            &task_path,
                            &options,
                            &mut |_, _, _| {},
                        )
                    })
                    .await;
                let (tone, message, repaired_ok) = match result {
                    Ok(RepairStatus::Repaired) => {
                        repaired += 1;
                        (
                            EventKind::Good,
                            format!("audio repaired · {name}"),
                            true,
                        )
                    }
                    Ok(RepairStatus::AlreadyHasAudio) => {
                        skipped += 1;
                        (
                            EventKind::Info,
                            format!("already has audio · {name}"),
                            true,
                        )
                    }
                    Err(ytdlp_core::Error::Canceled) => {
                        stopped = true;
                        break;
                    }
                    Err(error) => {
                        failed += 1;
                        (
                            EventKind::Error,
                            format!("repair failed · {name} · {}", short_error(&error.to_string())),
                            false,
                        )
                    }
                };
                if let Some(entity) = this.upgrade() {
                    let _ = entity.update(cx, |this, cx| {
                        if repaired_ok {
                            this.queue.mark_repaired(id);
                        }
                        this.push_event(tone, message);
                        this.persist();
                        cx.notify();
                    });
                }
            }
            if let Some(entity) = this.upgrade() {
                let _ = entity.update(cx, |this, cx| {
                    this.repairing = false;
                    let tone = if stopped || failed > 0 {
                        EventKind::Warn
                    } else {
                        EventKind::Good
                    };
                    this.push_event(
                        tone,
                        format!(
                            "audio repair finished · {repaired} repaired · {skipped} had audio · {failed} failed"
                        ),
                    );
                    this.persist();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn set_filter(&mut self, filter: Filter, cx: &mut Context<Self>) {
        self.filter = filter;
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
            .text_color(rgb(INK))
            .font_family(SANS)
            .text_size(px(13.))
            .child(self.chrome())
            .child(self.top_bar(&snapshots, cx))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(self.left_col(&snapshots, cx))
                    .child(self.queue_col(&snapshots, cx))
                    .child(self.right_col(&snapshots)),
            )
            .child(self.footer())
            .when_some(modal, |this, modal| this.child(modal))
            .on_action(cx.listener(|this, _: &NewJob, window, cx| this.open_modal(window, cx)))
            .on_action(cx.listener(|this, _: &CloseSheet, _window, cx| {
                if this.modal_open {
                    this.close_modal(cx);
                }
            }))
    }
}

impl App {
    fn chrome(&self) -> impl IntoElement {
        let elapsed = clock(self.started.elapsed().as_secs());
        div()
            .h(px(30.))
            .px(px(14.))
            .flex()
            .items_center()
            .gap_3()
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(LINE))
            .font_family(MONO)
            .text_size(px(10.))
            .text_color(rgb(MUTED))
            .child(div().size(px(9.)).border_1().border_color(rgb(LINE2)))
            .child(div().text_color(rgb(INK)).child("YTDLP / TRANSFER CONSOLE"))
            .child(div().child("SESSION 0x2A"))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .justify_end()
                    .gap(px(18.))
                    .child(format!("PID {}", std::process::id()))
                    .child(format!("UP {elapsed}"))
                    .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
            )
    }

    fn top_bar(&self, snapshots: &[JobSnapshot], cx: &mut Context<Self>) -> impl IntoElement {
        let failed = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Failed(_)))
            .count();
        let aggregate: f64 = self.speeds.values().copied().sum();

        div()
            .h(px(64.))
            .px(px(22.))
            .flex()
            .items_center()
            .gap(px(18.))
            .bg(rgb(PANEL))
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .size(px(26.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .border_color(rgb(PH))
                    .font_family(MONO)
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(PH))
                    .child("Y"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .text_size(px(15.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("TRANSFER CONSOLE"),
                    )
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(9.5))
                            .text_color(rgb(MUTED))
                            .child("QUEUE · SLOTS · RATE"),
                    ),
            )
            .child(
                div()
                    .ml(px(14.))
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .child(self.led("NET", true, PH))
                    .child(self.led("DISK", disk_space(&self.output_dir).is_some(), PH))
                    .child(self.led("BRIDGE", self.bridge_port.is_some(), PH))
                    .child(self.led(
                        &format!("{failed} ERR"),
                        failed > 0,
                        if failed > 0 { AMBER } else { LINE2 },
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(18.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap_1()
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(26.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(PH))
                                    .child(rate_value(aggregate)),
                            )
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(9.))
                                    .text_color(rgb(MUTED))
                                    .child("MB/S DOWN"),
                            ),
                    )
                    .child(
                        div()
                            .id("load-job")
                            .px_3()
                            .py_2()
                            .bg(rgb(PH))
                            .text_color(rgb(DARK_INK))
                            .font_family(MONO)
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .hover(|style| style.bg(rgb(0xA5E45E)))
                            .tooltip(|window, cx| {
                                console_tooltip(
                                    "Open the load sheet to fetch formats and add a job",
                                )
                                .build(window, cx)
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.open_modal(window, cx)),
                            )
                            .child("LOAD JOB"),
                    ),
            )
    }

    fn led(&self, label: &str, on: bool, color: u32) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_2()
            .font_family(MONO)
            .text_size(px(9.5))
            .text_color(rgb(if on { color } else { MUTED }))
            .child(
                div()
                    .size(px(6.))
                    .rounded_full()
                    .bg(rgb(if on { color } else { LINE2 })),
            )
            .child(label.to_string())
    }

    fn left_col(&self, snapshots: &[JobSnapshot], cx: &mut Context<Self>) -> impl IntoElement {
        let running: Vec<&JobSnapshot> = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Running))
            .collect();
        let aggregate: f64 = self.speeds.values().copied().sum();
        let parallel = self.queue.max_parallel();
        let free = parallel.saturating_sub(running.len());

        let mut bars = div().h(px(46.)).flex().items_end().gap(px(3.)).mt(px(14.));
        let peak = self.history.iter().copied().fold(1.0f64, f64::max);
        for (index, value) in self.history.iter().enumerate() {
            let height = ((value / peak) * 46.0).max(2.0);
            let hot = index + 4 >= self.history.len();
            bars = bars.child(div().flex_1().h(px(height as f32)).bg(rgb(if hot {
                PH
            } else {
                PH_DIM
            })));
        }
        if self.history.is_empty() {
            bars = bars.child(div().flex_1().h(px(2.)).bg(rgb(TRACK)));
        }

        let mut slots = div().flex().flex_col().gap_2().mt_3();
        for index in 0..parallel {
            slots = match running.get(index) {
                Some(job) => slots.child(self.slot(index, job)),
                None => slots.child(self.free_slot(index)),
            };
        }

        let disk = disk_space(&self.output_dir);

        div()
            .w(px(290.))
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .px(px(18.))
                    .py_4()
                    .child(self.label("THROUGHPUT · LIVE"))
                    .child(
                        div()
                            .mt(px(6.))
                            .flex()
                            .items_baseline()
                            .gap_2()
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(46.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(PH))
                                    .child(rate_value(aggregate)),
                            )
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(10.))
                                    .text_color(rgb(MUTED))
                                    .child("MB/s"),
                            ),
                    )
                    .child(bars),
            )
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(
                div()
                    .px(px(18.))
                    .py_4()
                    .child(self.label("SLOTS"))
                    .child(slots)
                    .child(
                        div()
                            .mt_3()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(self.label("LIMIT"))
                            .child(self.square_button(
                                "limit-less",
                                "-",
                                "Lower the parallel download limit",
                                cx.listener(|this, _, _, cx| this.adjust_parallel(-1, cx)),
                            ))
                            .child(
                                div()
                                    .w(px(26.))
                                    .flex()
                                    .justify_center()
                                    .font_family(MONO)
                                    .text_size(px(18.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(parallel.to_string()),
                            )
                            .child(self.square_button(
                                "limit-more",
                                "+",
                                "Raise the parallel download limit",
                                cx.listener(|this, _, _, cx| this.adjust_parallel(1, cx)),
                            ))
                            .child(div().flex_1())
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(9.5))
                                    .text_color(rgb(MUTED))
                                    .child(format!("{free} FREE")),
                            ),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(
                div()
                    .flex_1()
                    .px(px(18.))
                    .py_4()
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .child(self.label("OUTPUT"))
                    .child(
                        self.sys_row(
                            "Directory",
                            &self
                                .output_dir
                                .file_name()
                                .map(|name| name.to_string_lossy().to_string())
                                .unwrap_or_else(|| self.output_dir.display().to_string()),
                        ),
                    )
                    .child(self.sys_row("Template", DEFAULT_TEMPLATE))
                    .child(self.sys_row("Resume", "ON"))
                    .child(self.sys_row("Retries", "10"))
                    .child(
                        self.sys_row(
                            "Disk free",
                            &disk
                                .map(|(free, _)| human_bytes(free))
                                .unwrap_or_else(|| "unavailable".to_string()),
                        ),
                    ),
            )
    }

    fn slot(&self, index: usize, job: &JobSnapshot) -> impl IntoElement {
        let percent = if matches!(job.state, JobState::Done(_)) {
            100.0
        } else {
            job.percent()
        };
        div()
            .px_3()
            .py(px(10.))
            .flex()
            .items_center()
            .gap(px(10.))
            .border_1()
            .border_color(rgb(LINE2))
            .bg(rgb(RAISE))
            .child(div().size(px(7.)).rounded_full().bg(rgb(PH)))
            .child(
                div()
                    .w(px(26.))
                    .font_family(MONO)
                    .text_size(px(9.))
                    .text_color(rgb(MUTED))
                    .child(format!("S{}", index + 1)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(job.title.clone()),
                    )
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(9.))
                            .text_color(rgb(MUTED))
                            .child(format!("{} · {}", job.format_id, human_bytes(job.done))),
                    ),
            )
            .child(
                div()
                    .font_family(MONO)
                    .text_size(px(10.))
                    .text_color(rgb(PH))
                    .child(format!("{percent:.0}%")),
            )
    }

    fn free_slot(&self, index: usize) -> impl IntoElement {
        div()
            .px_3()
            .py(px(10.))
            .flex()
            .items_center()
            .gap(px(10.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(RAISE))
            .child(div().size(px(7.)).rounded_full().bg(rgb(LINE2)))
            .child(
                div()
                    .w(px(26.))
                    .font_family(MONO)
                    .text_size(px(9.))
                    .text_color(rgb(MUTED))
                    .child(format!("S{}", index + 1)),
            )
            .child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child("Free"),
                    )
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(9.))
                            .text_color(rgb(MUTED))
                            .child("waiting"),
                    ),
            )
            .child(
                div()
                    .font_family(MONO)
                    .text_size(px(10.))
                    .text_color(rgb(MUTED))
                    .child("—"),
            )
    }

    fn queue_col(&self, snapshots: &[JobSnapshot], cx: &mut Context<Self>) -> impl IntoElement {
        let active = snapshots.iter().filter(|job| job.state.is_active()).count();
        let done = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Done(_)))
            .count();
        let errors = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Failed(_) | JobState::Canceled))
            .count();
        let repairable = snapshots
            .iter()
            .filter(|job| job.silent && !job.repaired && matches!(job.state, JobState::Done(_)))
            .count();
        let repair_label = if self.repairing {
            "STOP REPAIR".to_string()
        } else if repairable > 0 {
            format!("REPAIR AUDIO {repairable}")
        } else {
            "REPAIR AUDIO".to_string()
        };

        let mut list = div().flex().flex_col().gap(px(10.)).p_4();
        let mut shown = 0usize;
        for (index, job) in snapshots.iter().enumerate() {
            let visible = match self.filter {
                Filter::All => true,
                Filter::Active => job.state.is_active(),
                Filter::Done => matches!(job.state, JobState::Done(_)),
                Filter::Failed => {
                    matches!(job.state, JobState::Failed(_) | JobState::Canceled)
                }
            };
            if visible {
                shown += 1;
                list = list.child(self.job_row(index, job, cx));
            }
        }
        if shown == 0 {
            list = list.child(
                div()
                    .py(px(40.))
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(if snapshots.is_empty() {
                                "QUEUE EMPTY"
                            } else {
                                "NO JOBS IN THIS VIEW"
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(rgb(MUTED))
                            .child(if snapshots.is_empty() {
                                "Load a job to start a transfer. Interrupted jobs resume from .part files."
                            } else {
                                "Switch the filter or load another job."
                            }),
                    ),
            );
        }

        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .child(
                div()
                    .h(px(48.))
                    .px_5()
                    .flex()
                    .items_center()
                    .gap_4()
                    .border_b_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("QUEUE"),
                    )
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(10.))
                            .text_color(rgb(MUTED))
                            .child(format!("{} JOBS", snapshots.len())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(self.filter_chip(
                                "filter-all",
                                Filter::All,
                                "ALL",
                                0,
                                "Show every job in the queue",
                                cx,
                            ))
                            .child(self.filter_chip(
                                "filter-active",
                                Filter::Active,
                                "ACTIVE",
                                active,
                                "Show running and queued jobs",
                                cx,
                            ))
                            .child(self.filter_chip(
                                "filter-done",
                                Filter::Done,
                                "DONE",
                                done,
                                "Show completed jobs",
                                cx,
                            ))
                            .child(self.filter_chip(
                                "filter-err",
                                Filter::Failed,
                                "ERR",
                                errors,
                                "Show failed and stopped jobs",
                                cx,
                            ))
                            .child(self.plain_button(
                                "clear-done",
                                "CLEAR DONE",
                                "Remove completed and failed rows from the queue and history",
                                cx.listener(|this, _, _, cx| this.clear_finished(cx)),
                            ))
                            .child(self.plain_button(
                                "repair-audio",
                                &repair_label,
                                if self.repairing {
                                    "Stop audio repair after the current file"
                                } else {
                                    "Download only the missing audio and remux it into silent files"
                                },
                                cx.listener(|this, _, _, cx| {
                                    if this.repairing {
                                        this.cancel_repair(cx);
                                    } else {
                                        this.repair_all(cx);
                                    }
                                }),
                            )),
                    ),
            )
            .child(
                div()
                    .id("jobs-scroll")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(list),
            )
    }

    fn filter_chip(
        &self,
        id: &'static str,
        filter: Filter,
        label: &str,
        count: usize,
        tip: &str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on = self.filter == filter;
        let text = if count > 0 && !matches!(filter, Filter::All) {
            format!("{label} {count}")
        } else {
            label.to_string()
        };
        let tip = SharedString::from(tip.to_string());
        div()
            .id(id)
            .px(px(8.))
            .py(px(6.))
            .border_1()
            .border_color(rgb(if on { PH } else { LINE }))
            .font_family(MONO)
            .text_size(px(10.))
            .text_color(rgb(if on { PH } else { MUTED }))
            .cursor_pointer()
            .hover(|style| style.border_color(rgb(LINE2)).text_color(rgb(INK)))
            .tooltip(move |window, cx| console_tooltip(tip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
            .child(text)
    }

    fn job_row(&self, index: usize, job: &JobSnapshot, cx: &mut Context<Self>) -> impl IntoElement {
        let (tone, state_label) = state_tone(&job.state);
        let percent = if matches!(job.state, JobState::Done(_)) {
            100.0
        } else {
            job.percent()
        };
        let speed = self.speeds.get(&job.id).copied().unwrap_or(0.0);
        let speed_label = if matches!(job.state, JobState::Running) {
            rate_label(speed)
        } else {
            "—".to_string()
        };

        let percent_label = match &job.state {
            JobState::Queued => "—".to_string(),
            JobState::Failed(_) => "ERR".to_string(),
            JobState::Done(_) => "100%".to_string(),
            _ => match (job.total, speed) {
                (Some(total), speed) if speed > 1.0 => {
                    match eta_label(total.saturating_sub(job.done), speed) {
                        Some(eta) => format!("{percent:.0}% · {eta}"),
                        None => format!("{percent:.0}%"),
                    }
                }
                _ => format!("{percent:.0}%"),
            },
        };

        let detail = match &job.state {
            JobState::Failed(error) => short_error(error),
            JobState::Done(path) => path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("saved")
                .to_string(),
            JobState::Canceled => {
                format!("stopped · {}", human_bytes(job.done))
            }
            _ => match job.total {
                Some(total) => format!("{} / {}", human_bytes(job.done), human_bytes(total)),
                None => human_bytes(job.done),
            },
        };
        let audio_note = if job.silent && !job.repaired {
            " · NO AUDIO"
        } else {
            ""
        };

        let mut meter = div().w(px(190.)).h(px(12.)).flex().gap(px(2.));
        let lit = ((percent / 100.0) * METER_SEGMENTS as f32).round() as usize;
        for segment in 0..METER_SEGMENTS {
            let on = segment < lit;
            meter = meter.child(
                div()
                    .flex_1()
                    .h_full()
                    .bg(rgb(if on { tone } else { TRACK })),
            );
        }

        let id = job.id;
        let mut actions = div().w(px(133.)).flex().justify_end().gap(px(5.));
        let can_repair = job.silent && !job.repaired && matches!(job.state, JobState::Done(_));
        match &job.state {
            JobState::Queued | JobState::Running => {
                actions = actions
                    .child(self.icon_button(
                        ("stop", id),
                        "■",
                        "Stop this download; retry resumes from the .part file",
                        cx.listener(move |this, _, _, cx| this.stop_job(id, cx)),
                    ))
                    .child(self.icon_button(
                        ("copy", id),
                        "⧉",
                        "Copy the page link this job was downloaded from",
                        cx.listener(move |this, _, _, cx| this.copy_link(id, cx)),
                    ));
            }
            JobState::Failed(_) | JobState::Canceled => {
                actions = actions
                    .child(self.icon_button(
                        ("retry", id),
                        "▶",
                        "Retry and resume from the saved .part file",
                        cx.listener(move |this, _, _, cx| this.retry_job(id, cx)),
                    ))
                    .child(self.icon_button(
                        ("copy", id),
                        "⧉",
                        "Copy the page link this job was downloaded from",
                        cx.listener(move |this, _, _, cx| this.copy_link(id, cx)),
                    ))
                    .child(self.icon_button(
                        ("again", id),
                        "↺",
                        "Redownload this URL with the same or a different format",
                        cx.listener(move |this, _, window, cx| this.redownload_job(id, window, cx)),
                    ))
                    .child(self.icon_button(
                        ("remove", id),
                        "×",
                        "Remove this row from the queue and history",
                        cx.listener(move |this, _, _, cx| this.remove_job(id, cx)),
                    ));
            }
            JobState::Done(path) => {
                let path = path.clone();
                actions = actions.child(self.icon_button(
                    ("reveal", id),
                    "↗",
                    "Show the downloaded file in Explorer",
                    cx.listener(move |this, _, _, _cx| {
                        if !this.modal_open {
                            reveal(&path);
                        }
                    }),
                ));
                if can_repair {
                    actions = actions.child(self.icon_button(
                        ("audio", id),
                        "♪",
                        "Repair audio: download only the missing sound and remux it into this file",
                        cx.listener(move |this, _, _, cx| this.repair_job(id, cx)),
                    ));
                }
                actions = actions
                    .child(self.icon_button(
                        ("copy", id),
                        "⧉",
                        "Copy the page link this job was downloaded from",
                        cx.listener(move |this, _, _, cx| this.copy_link(id, cx)),
                    ))
                    .child(self.icon_button(
                        ("again", id),
                        "↺",
                        "Redownload this URL with the same or a different format",
                        cx.listener(move |this, _, window, cx| this.redownload_job(id, window, cx)),
                    ))
                    .child(self.icon_button(
                        ("remove", id),
                        "×",
                        "Remove this row from the queue and history",
                        cx.listener(move |this, _, _, cx| this.remove_job(id, cx)),
                    ));
            }
        }

        div()
            .id(("job", id as usize))
            .px(px(14.))
            .py_3()
            .flex()
            .items_center()
            .gap(px(14.))
            .border_1()
            .border_color(rgb(LINE))
            .bg(rgb(PANEL))
            .hover(|style| style.border_color(rgb(LINE2)))
            .child(
                div()
                    .w(px(28.))
                    .font_family(MONO)
                    .text_size(px(10.))
                    .text_color(rgb(MUTED))
                    .child(format!("{:02}", index + 1)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(job.title.clone()),
                    )
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(9.5))
                            .text_color(rgb(MUTED))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(format!("{} · {}{}", job.format_id, detail, audio_note)),
                    )
                    .when(!job.state.is_active(), |this| {
                        this.child(
                            div()
                                .font_family(MONO)
                                .text_size(px(9.))
                                .text_color(rgb(PH_DIM))
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .text_ellipsis()
                                .child(job.source.clone()),
                        )
                    }),
            )
            .child(meter)
            .child(
                div()
                    .w(px(88.))
                    .flex()
                    .justify_end()
                    .font_family(MONO)
                    .text_size(px(10.))
                    .text_color(rgb(MUTED))
                    .whitespace_nowrap()
                    .child(percent_label),
            )
            .child(
                div()
                    .w(px(68.))
                    .flex()
                    .justify_end()
                    .font_family(MONO)
                    .text_size(px(10.))
                    .text_color(rgb(INK))
                    .whitespace_nowrap()
                    .child(speed_label),
            )
            .child(
                div()
                    .w(px(44.))
                    .flex()
                    .justify_end()
                    .font_family(MONO)
                    .text_size(px(9.))
                    .text_color(rgb(tone))
                    .child(state_label),
            )
            .child(actions)
    }

    fn right_col(&self, snapshots: &[JobSnapshot]) -> impl IntoElement {
        let disk = disk_space(&self.output_dir);
        let active = snapshots.iter().filter(|job| job.state.is_active()).count();
        let queued = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Queued))
            .count();
        let done = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Done(_)))
            .count();
        let failed = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Failed(_)))
            .count();
        let stopped = snapshots
            .iter()
            .filter(|job| matches!(job.state, JobState::Canceled))
            .count();

        let (used_fraction, used_label, free_label) = match disk {
            Some((free, total)) if total > 0 => {
                let used = total.saturating_sub(free);
                (
                    used as f32 / total as f32,
                    human_bytes(used),
                    human_bytes(free),
                )
            }
            _ => (0.0, "—".to_string(), "—".to_string()),
        };

        let mut log = div().flex().flex_col().gap_1().mt_2();
        if self.events.is_empty() {
            log = log.child(
                div()
                    .font_family(MONO)
                    .text_size(px(9.5))
                    .text_color(rgb(MUTED))
                    .child("no events yet"),
            );
        }
        for line in self.events.iter() {
            let color = match line.kind {
                EventKind::Info => MUTED,
                EventKind::Good => PH,
                EventKind::Warn => AMBER,
                EventKind::Error => RED,
            };
            log = log.child(
                div()
                    .flex()
                    .gap_2()
                    .font_family(MONO)
                    .text_size(px(9.5))
                    .text_color(rgb(color))
                    .child(div().text_color(rgb(MUTED)).child(event_clock(line.at)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(line.text.clone()),
                    ),
            );
        }

        div()
            .w(px(318.))
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .px(px(18.))
                    .py_4()
                    .child(self.label("DISK"))
                    .child(self.sys_row(&self.output_dir.display().to_string(), &free_label))
                    .child(
                        div()
                            .h(px(6.))
                            .mt_2()
                            .bg(rgb(TRACK))
                            .child(div().h_full().w(px(282.0 * used_fraction)).bg(rgb(PH_DIM))),
                    )
                    .child(
                        div()
                            .mt_2()
                            .flex()
                            .justify_between()
                            .font_family(MONO)
                            .text_size(px(9.5))
                            .text_color(rgb(MUTED))
                            .child(format!("used {used_label}"))
                            .child(format!("{:.0}%", used_fraction * 100.0)),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(
                div()
                    .px(px(18.))
                    .py_4()
                    .child(self.label("CONNECTIONS"))
                    .child(self.sys_row("Fragments", "1"))
                    .child(self.sys_row("Retries", "10"))
                    .child(self.sys_row("Resume", "ON"))
                    .child(self.sys_row("Proxy", "none"))
                    .child(
                        self.sys_row(
                            "Bridge",
                            &self
                                .bridge_port
                                .map(|port| format!(":{port}"))
                                .unwrap_or_else(|| "off".to_string()),
                        ),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .px(px(18.))
                    .py_4()
                    .child(self.label("EVENT LOG"))
                    .child(
                        div()
                            .id("event-scroll")
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .child(log),
                    ),
            )
            .child(div().h(px(1.)).bg(rgb(LINE)))
            .child(
                div()
                    .px(px(18.))
                    .py_4()
                    .child(self.label("QUEUE"))
                    .child(self.sys_row("Active", &active.to_string()))
                    .child(self.sys_row("Waiting", &queued.to_string()))
                    .child(self.sys_row("Done", &done.to_string()))
                    .child(self.sys_row("Stopped / errors", &format!("{stopped} / {failed}"))),
            )
    }

    fn footer(&self) -> impl IntoElement {
        div()
            .h(px(30.))
            .px(px(18.))
            .flex()
            .items_center()
            .gap(px(14.))
            .bg(rgb(PANEL))
            .border_t_1()
            .border_color(rgb(LINE))
            .font_family(MONO)
            .text_size(px(9.5))
            .text_color(rgb(MUTED))
            .child(div().text_color(rgb(PH)).child(">"))
            .child(format!(
                "queue --limit {} --resume on",
                self.queue.max_parallel()
            ))
            .child(
                div()
                    .flex_1()
                    .flex()
                    .justify_end()
                    .gap_4()
                    .child("CTRL+N new")
                    .child("ESC close"),
            )
    }

    fn label(&self, text: &str) -> impl IntoElement {
        div()
            .font_family(MONO)
            .text_size(px(9.5))
            .text_color(rgb(MUTED))
            .child(text.to_string())
    }

    fn sys_row(&self, left: &str, right: &str) -> impl IntoElement {
        div()
            .flex()
            .justify_between()
            .items_baseline()
            .py(px(7.))
            .border_b_1()
            .border_color(rgb(LINE))
            .font_family(MONO)
            .text_size(px(10.))
            .text_color(rgb(MUTED))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(left.to_string()),
            )
            .child(
                div()
                    .ml_2()
                    .text_color(rgb(INK))
                    .font_weight(FontWeight::MEDIUM)
                    .whitespace_nowrap()
                    .child(right.to_string()),
            )
    }

    fn square_button(
        &self,
        id: &'static str,
        glyph: &str,
        tip: &str,
        handler: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    ) -> impl IntoElement {
        let tip = SharedString::from(tip.to_string());
        div()
            .id(id)
            .size(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(rgb(LINE2))
            .font_family(MONO)
            .text_size(px(14.))
            .cursor_pointer()
            .hover(|style| style.border_color(rgb(PH)).text_color(rgb(PH)))
            .tooltip(move |window, cx| console_tooltip(tip.clone()).build(window, cx))
            .on_click(handler)
            .child(glyph.to_string())
    }

    fn plain_button(
        &self,
        id: &'static str,
        label: &str,
        tip: &str,
        handler: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    ) -> impl IntoElement {
        let tip = SharedString::from(tip.to_string());
        div()
            .id(id)
            .px(px(8.))
            .py(px(6.))
            .border_1()
            .border_color(rgb(LINE))
            .font_family(MONO)
            .text_size(px(10.))
            .text_color(rgb(MUTED))
            .cursor_pointer()
            .hover(|style| style.border_color(rgb(PH)).text_color(rgb(PH)))
            .tooltip(move |window, cx| console_tooltip(tip.clone()).build(window, cx))
            .on_click(handler)
            .child(label.to_string())
    }

    fn icon_button(
        &self,
        id: (&'static str, u64),
        glyph: &str,
        tip: &str,
        handler: impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
    ) -> impl IntoElement {
        let tip = SharedString::from(tip.to_string());
        div()
            .id(id)
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_color(rgb(LINE))
            .font_family(MONO)
            .text_size(px(10.))
            .text_color(rgb(MUTED))
            .cursor_pointer()
            .hover(|style| style.border_color(rgb(PH)).text_color(rgb(PH)))
            .tooltip(move |window, cx| console_tooltip(tip.clone()).build(window, cx))
            .on_click(handler)
            .child(glyph.to_string())
    }

    fn modal(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let summary = self
            .selection
            .as_ref()
            .map(|selection| selection.summary())
            .unwrap_or_else(|| "No matching format".to_string());
        let can_add = self.selection.is_some() && !self.busy;
        let busy_slots = self.queue.max_parallel().saturating_sub(
            self.queue
                .snapshot()
                .iter()
                .filter(|job| matches!(job.state, JobState::Running))
                .count(),
        );

        let mut rows = div().flex().flex_col();
        if self.formats.is_empty() {
            rows = rows.child(
                div()
                    .p_4()
                    .font_family(MONO)
                    .text_size(px(10.))
                    .text_color(rgb(MUTED))
                    .child("Fetch a URL to list its formats."),
            );
        } else {
            for (index, format) in self.formats.iter().enumerate() {
                let pinned = self.pinned == Some(index);
                rows = rows.child(self.format_row(index, format, pinned, cx));
            }
        }

        let title_line = self
            .info
            .as_ref()
            .map(|info| {
                let mut meta = Vec::new();
                if let Some(uploader) = &info.uploader {
                    meta.push(uploader.clone());
                }
                if let Some(duration) = info.duration_label() {
                    meta.push(duration);
                }
                meta.push(format!(
                    "{} {}",
                    info.formats.len(),
                    if info.formats.len() == 1 {
                        "format"
                    } else {
                        "formats"
                    }
                ));
                (info.title.clone(), meta.join(" · "))
            })
            .unwrap_or_else(|| ("No media loaded".to_string(), String::new()));

        div()
            .id("modal-backdrop")
            .occlude()
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .bg(rgba(0x030604C7))
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(px(760.))
                    .max_h(px(620.))
                    .flex()
                    .flex_col()
                    .bg(rgb(PANEL))
                    .border_1()
                    .border_color(rgb(LINE2))
                    .child(
                        div()
                            .px(px(18.))
                            .py(px(14.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_b_1()
                            .border_color(rgb(LINE2))
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(PH))
                                    .child("LOAD JOB"),
                            )
                            .child(self.plain_button(
                                "sheet-close",
                                "CLOSE",
                                "Close the load sheet without adding a job",
                                cx.listener(|this, _, _, cx| this.close_modal(cx)),
                            )),
                    )
                    .child(
                        div()
                            .px(px(18.))
                            .py(px(16.))
                            .flex()
                            .flex_col()
                            .gap(px(14.))
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .gap_2()
                                    .child(div().flex_1().min_w_0().child(Input::new(&self.url)))
                                    .child(
                                        div()
                                            .id("sheet-fetch")
                                            .px(px(12.))
                                            .py(px(11.))
                                            .bg(rgb(PH))
                                            .text_color(rgb(DARK_INK))
                                            .font_family(MONO)
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .cursor_pointer()
                                            .hover(|style| style.bg(rgb(0xA5E45E)))
                                            .tooltip(|window, cx| {
                                                console_tooltip(
                                                    "Fetch formats for the URL in the field",
                                                )
                                                .build(window, cx)
                                            })
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                if !this.busy {
                                                    this.fetch(window, cx);
                                                }
                                            }))
                                            .child(if self.busy { "FETCHING…" } else { "FETCH" }),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_baseline()
                                    .justify_between()
                                    .gap_3()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .child(
                                                div()
                                                    .text_size(px(12.5))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .whitespace_nowrap()
                                                    .overflow_hidden()
                                                    .text_ellipsis()
                                                    .child(title_line.0),
                                            )
                                            .child(
                                                div()
                                                    .font_family(MONO)
                                                    .text_size(px(9.5))
                                                    .text_color(rgb(MUTED))
                                                    .child(title_line.1),
                                            ),
                                    )
                                    .child(
                                        div()
                                            .font_family(MONO)
                                            .text_size(px(9.5))
                                            .text_color(rgb(MUTED))
                                            .whitespace_nowrap()
                                            .child(format!("{busy_slots} slots free")),
                                    ),
                            )
                            .when_some(self.error.clone(), |this, error| {
                                this.child(
                                    div()
                                        .font_family(MONO)
                                        .text_size(px(10.))
                                        .text_color(rgb(RED))
                                        .child(error),
                                )
                            })
                            .child(
                                div()
                                    .id("sheet-formats")
                                    .flex_1()
                                    .min_h_0()
                                    .max_h(px(280.))
                                    .overflow_y_scroll()
                                    .border_1()
                                    .border_color(rgb(LINE2))
                                    .child(rows),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap_1()
                                    .child(self.label("FORMAT SELECTOR"))
                                    .child(
                                        div().font_family(MONO).child(Input::new(&self.selector)),
                                    ),
                            )
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(10.))
                                    .text_color(rgb(MUTED))
                                    .child(summary),
                            )
                            .when(self.audio_auto, |this| {
                                this.child(
                                    div()
                                        .font_family(MONO)
                                        .text_size(px(9.5))
                                        .text_color(rgb(PH_DIM))
                                        .child(
                                            "AUDIO AUTO-MUXED · +ba added to a video-only selector",
                                        ),
                                )
                            }),
                    )
                    .child(
                        div()
                            .px(px(18.))
                            .py(px(12.))
                            .flex()
                            .items_center()
                            .justify_between()
                            .border_t_1()
                            .border_color(rgb(LINE2))
                            .child(
                                div()
                                    .font_family(MONO)
                                    .text_size(px(9.5))
                                    .text_color(rgb(MUTED))
                                    .child(format!(
                                        "{} · resume ON · limit {} · {busy_slots} slots free",
                                        self.output_dir.display(),
                                        self.queue.max_parallel()
                                    )),
                            )
                            .child(
                                div()
                                    .id("sheet-enqueue")
                                    .px(px(12.))
                                    .py(px(9.))
                                    .bg(rgb(if can_add { PH } else { LINE2 }))
                                    .text_color(rgb(if can_add { DARK_INK } else { MUTED }))
                                    .font_family(MONO)
                                    .text_size(px(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .tooltip(|window, cx| {
                                        console_tooltip(
                                            "Add the selected format to the download queue",
                                        )
                                        .build(window, cx)
                                    })
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.selection.is_some() && !this.busy {
                                            this.enqueue(cx);
                                        }
                                    }))
                                    .child("ENQUEUE"),
                            ),
                    ),
            )
    }

    fn format_row(
        &self,
        index: usize,
        format: &Format,
        pinned: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let tag = format.resolution().unwrap_or_else(|| {
            if format.vcodec.as_deref() == Some("none") {
                "AUDIO".into()
            } else if format.vcodec.is_some() {
                "VIDEO".into()
            } else {
                "MEDIA".into()
            }
        });
        let size = format
            .bytes()
            .map(human_bytes)
            .unwrap_or_else(|| "~".to_string());
        let kind = if format.is_audio_only() {
            "AUDIO ONLY"
        } else if format.is_video_only() {
            "VIDEO ONLY"
        } else {
            "MUXED"
        };
        let pin = row_selector(format);

        let mut row = div()
            .id(("format", index))
            .px(px(12.))
            .py(px(9.))
            .flex()
            .items_center()
            .gap(px(10.))
            .border_b_1()
            .border_color(rgb(LINE))
            .cursor_pointer()
            .hover(|style| style.bg(rgb(RAISE)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.pinned = Some(index);
                // A video-only row maps to `<id>+ba`, so the field shows the
                // merge that will actually run. Editing the field clears the pin.
                this.selector.update(cx, |state, cx| {
                    state.set_value(pin.clone(), window, cx);
                });
                this.recompute(cx);
                cx.notify();
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px(11.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(if pinned { INK } else { INK }))
                            .child(format!("{} · {}", tag, codecs_label(format))),
                    )
                    .child(
                        div()
                            .font_family(MONO)
                            .text_size(px(9.5))
                            .text_color(rgb(MUTED))
                            .child(format!("{} · {} · {}", format.format_id, format.ext, kind)),
                    ),
            )
            .child(
                div()
                    .w(px(92.))
                    .flex()
                    .justify_end()
                    .font_family(MONO)
                    .text_size(px(10.))
                    .text_color(rgb(MUTED))
                    .child(size),
            )
            .child(
                div()
                    .w(px(76.))
                    .flex()
                    .justify_end()
                    .font_family(MONO)
                    .text_size(px(9.5))
                    .text_color(rgb(MUTED))
                    .child(tag),
            )
            .child(
                div()
                    .w(px(58.))
                    .flex()
                    .justify_end()
                    .font_family(MONO)
                    .text_size(px(9.))
                    .text_color(rgb(if pinned { PH } else { MUTED }))
                    .child(if pinned { "PINNED" } else { "PIN" }),
            );
        if pinned {
            row = row.bg(rgb(RAISE)).border_l_2().border_color(rgb(PH));
        }
        row
    }
}

fn main() {
    gpui_kit::application()
        .with_assets(gpui_kit::assets::Assets)
        .run(move |cx| {
            gpui_kit::init(cx);
            Theme::change(ThemeMode::Dark, None, cx);
            cx.bind_keys([
                KeyBinding::new("ctrl-n", NewJob, None),
                KeyBinding::new("escape", CloseSheet, None),
            ]);

            let options = WindowOptions {
                window_bounds: Some(WindowBounds::centered(None, size(px(1440.), px(900.)), cx)),
                window_min_size: Some(size(px(1180.), px(720.))),
                titlebar: Some(TitlebarOptions {
                    title: Some("YTDLP / Transfer Console".into()),
                    appears_transparent: false,
                    traffic_light_position: None,
                }),
                ..Default::default()
            };

            gpui_kit::open_window(options, cx, |window, cx| cx.new(|cx| App::new(window, cx)))
                .expect("failed to open window");
        });
}
