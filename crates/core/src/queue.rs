//! A bounded download queue.
//!
//! Each job runs [`crate::download::download_selection`] on its own thread and
//! waits for a slot when the concurrency limit is reached. Every job keeps the
//! normal `.part`/resume behaviour, so a queued download that is interrupted by
//! closing the app resumes on the next attempt.
//!
//! The queue is deliberately UI-agnostic: front ends poll [`DownloadQueue::snapshot`]
//! and re-render. No callbacks cross threads.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use serde::{Deserialize, Serialize};

use crate::download::{self, DownloadOptions};
use crate::model::Info;
use crate::selector::Selection;
use crate::Error;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum JobState {
    Queued,
    Running,
    Done(PathBuf),
    Failed(String),
    Canceled,
}

impl JobState {
    pub fn is_active(&self) -> bool {
        matches!(self, JobState::Queued | JobState::Running)
    }

    pub fn label(&self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "downloading",
            JobState::Done(_) => "done",
            JobState::Failed(_) => "failed",
            JobState::Canceled => "stopped",
        }
    }
}

#[derive(Debug, Clone)]
pub struct JobSnapshot {
    pub id: u64,
    pub title: String,
    /// The page the job was started from, kept so a console row can copy it
    /// and start a fresh download without the browser tab.
    pub source: String,
    pub format_id: String,
    pub state: JobState,
    pub done: u64,
    pub total: Option<u64>,
    /// The saved selection is video-only, so the file can exist without sound.
    pub silent: bool,
    /// Audio repair already succeeded (or found audio) for this job.
    pub repaired: bool,
}

impl JobSnapshot {
    pub fn percent(&self) -> f32 {
        match self.total {
            Some(total) if total > 0 => (self.done as f32 / total as f32 * 100.0).clamp(0.0, 100.0),
            _ => 0.0,
        }
    }
}

/// A job serialized for persistence. It keeps the resolved formats so a
/// restored job can be retried without re-extracting, and the last known
/// progress so the console can show how far it got.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedJob {
    pub id: u64,
    pub title: String,
    pub format_id: String,
    pub state: JobState,
    pub done: u64,
    pub total: Option<u64>,
    pub info: Info,
    pub selection: Selection,
    pub out_dir: PathBuf,
    pub template: String,
    /// Audio repair completed for a previously silent file. Older history
    /// payloads omit this field and deserialize as `false`.
    #[serde(default)]
    pub repaired: bool,
}

impl SavedJob {
    /// The page the download started from (a watch URL, not a format URL).
    pub fn source_url(&self) -> &str {
        &self.info.webpage_url
    }

    /// A completed job whose file was downloaded as a silent video stream and
    /// has not been repaired yet.
    pub fn needs_audio_repair(&self) -> bool {
        !self.repaired
            && self.selection.is_silent_video()
            && matches!(self.state, JobState::Done(_))
    }

    /// A selector that reproduces this job. When the saved choice was a
    /// video-only stream, best audio is appended so a redownload keeps sound.
    pub fn redownload_selector(&self) -> String {
        if self.selection.audio.is_none() {
            if let Some(video) = self.selection.video.as_ref() {
                if video.is_video_only() {
                    return format!("{}+ba", video.format_id);
                }
            }
        }
        if self.selection.format_id.trim().is_empty() {
            self.format_id.clone()
        } else {
            self.selection.format_id.clone()
        }
    }
}

struct Job {
    snapshot: JobSnapshot,
    info: Info,
    selection: Selection,
    out_dir: PathBuf,
    template: String,
    options: DownloadOptions,
    cancel: Arc<AtomicBool>,
}

impl Job {
    fn record(&self) -> SavedJob {
        SavedJob {
            id: self.snapshot.id,
            title: self.snapshot.title.clone(),
            format_id: self.snapshot.format_id.clone(),
            state: self.snapshot.state.clone(),
            done: self.snapshot.done,
            total: self.snapshot.total,
            info: self.info.clone(),
            selection: self.selection.clone(),
            out_dir: self.out_dir.clone(),
            template: self.template.clone(),
            repaired: self.snapshot.repaired,
        }
    }
}

struct Shared {
    jobs: Vec<Job>,
    active: usize,
    max_parallel: usize,
    /// Threads currently alive to run jobs. Bounded by `max_parallel`.
    workers: usize,
}

pub struct DownloadQueue {
    shared: Arc<(Mutex<Shared>, Condvar)>,
    next_id: AtomicU64,
}

impl DownloadQueue {
    pub fn new(max_parallel: usize) -> Self {
        Self {
            shared: Arc::new((
                Mutex::new(Shared {
                    jobs: Vec::new(),
                    active: 0,
                    max_parallel: max_parallel.max(1),
                    workers: 0,
                }),
                Condvar::new(),
            )),
            next_id: AtomicU64::new(1),
        }
    }

    pub fn max_parallel(&self) -> usize {
        self.shared
            .0
            .lock()
            .map(|guard| guard.max_parallel)
            .unwrap_or(1)
    }

    /// Change the limit. Running jobs are not interrupted; waiting jobs start
    /// as slots free up.
    pub fn set_max_parallel(&self, limit: usize) {
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.max_parallel = limit.max(1);
        }
        self.shared.1.notify_all();
        self.ensure_workers();
    }

    pub fn enqueue(
        &self,
        info: Info,
        selection: Selection,
        out_dir: PathBuf,
        template: String,
        options: DownloadOptions,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let snapshot = JobSnapshot {
            id,
            title: info.title.clone(),
            source: info.webpage_url.clone(),
            format_id: selection.format_id.clone(),
            state: JobState::Queued,
            done: 0,
            total: selection.total_bytes(),
            silent: selection.is_silent_video(),
            repaired: false,
        };
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.jobs.push(Job {
                snapshot,
                info,
                selection,
                out_dir,
                template,
                options,
                cancel: Arc::new(AtomicBool::new(false)),
            });
        }
        self.shared.1.notify_all();
        self.ensure_workers();
        id
    }

    /// Spawn workers up to the limit, but only for jobs that are waiting or
    /// running. A large playlist therefore creates at most `max_parallel`
    /// threads, not one thread per entry.
    fn ensure_workers(&self) {
        let mut spawn = 0usize;
        if let Ok(mut guard) = self.shared.0.lock() {
            let live = guard
                .jobs
                .iter()
                .filter(|job| matches!(job.snapshot.state, JobState::Queued | JobState::Running))
                .count();
            let target = guard.max_parallel.min(live);
            if guard.workers < target {
                spawn = target - guard.workers;
                guard.workers += spawn;
            }
        }
        for _ in 0..spawn {
            let shared = Arc::clone(&self.shared);
            std::thread::spawn(move || worker_loop(shared));
        }
        self.shared.1.notify_all();
    }

    pub fn snapshot(&self) -> Vec<JobSnapshot> {
        self.shared
            .0
            .lock()
            .map(|guard| guard.jobs.iter().map(|job| job.snapshot.clone()).collect())
            .unwrap_or_default()
    }

    pub fn has_active(&self) -> bool {
        self.shared
            .0
            .lock()
            .map(|guard| guard.jobs.iter().any(|job| job.snapshot.state.is_active()))
            .unwrap_or(false)
    }

    pub fn active_count(&self) -> usize {
        self.shared
            .0
            .lock()
            .map(|guard| {
                guard
                    .jobs
                    .iter()
                    .filter(|job| job.snapshot.state.is_active())
                    .count()
            })
            .unwrap_or(0)
    }

    /// Remove finished and failed jobs, keeping active ones.
    pub fn clear_finished(&self) {
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.jobs.retain(|job| job.snapshot.state.is_active());
        }
        self.shared.1.notify_all();
    }

    /// Every job as a persistable record, including progress and state.
    pub fn saved(&self) -> Vec<SavedJob> {
        self.shared
            .0
            .lock()
            .map(|guard| guard.jobs.iter().map(Job::record).collect())
            .unwrap_or_default()
    }

    /// One job as a persistable record, used by the console's copy-link and
    /// redownload actions.
    pub fn saved_job(&self, id: u64) -> Option<SavedJob> {
        self.shared.0.lock().ok().and_then(|guard| {
            guard
                .jobs
                .iter()
                .find(|job| job.snapshot.id == id)
                .map(Job::record)
        })
    }

    /// Mark a completed job's audio repair as done. Persisted through
    /// [`DownloadQueue::saved`], so the offer does not return after a restart.
    pub fn mark_repaired(&self, id: u64) -> bool {
        if let Ok(mut guard) = self.shared.0.lock() {
            if let Some(job) = guard.jobs.iter_mut().find(|job| job.snapshot.id == id) {
                job.snapshot.repaired = true;
                return true;
            }
        }
        false
    }

    /// Restore a saved job without starting it. A job that was queued or
    /// running when the process ended becomes stopped, keeping its last
    /// progress; retry then resumes from the `.part` file.
    pub fn restore(&self, saved: SavedJob) {
        let state = match saved.state {
            JobState::Queued | JobState::Running => JobState::Canceled,
            other => other,
        };
        let total = saved.total.or_else(|| saved.selection.total_bytes());
        if let Ok(mut guard) = self.shared.0.lock() {
            if guard.jobs.iter().any(|job| job.snapshot.id == saved.id) {
                return;
            }
            guard.jobs.push(Job {
                snapshot: JobSnapshot {
                    id: saved.id,
                    title: saved.title,
                    source: saved.info.webpage_url.clone(),
                    format_id: saved.format_id,
                    state,
                    done: saved.done,
                    total,
                    silent: saved.selection.is_silent_video(),
                    repaired: saved.repaired,
                },
                info: saved.info,
                selection: saved.selection,
                out_dir: saved.out_dir,
                template: saved.template,
                options: DownloadOptions::default(),
                cancel: Arc::new(AtomicBool::new(false)),
            });
            let next = guard
                .jobs
                .iter()
                .map(|job| job.snapshot.id)
                .max()
                .unwrap_or(0)
                + 1;
            self.next_id.fetch_max(next, Ordering::Relaxed);
        }
    }

    /// Stop a job. Queued jobs stop immediately; running jobs stop at the next
    /// chunk boundary and keep their `.part` file for a later retry.
    pub fn cancel(&self, id: u64) -> bool {
        let mut found = false;
        if let Ok(mut guard) = self.shared.0.lock() {
            if let Some(job) = guard.jobs.iter_mut().find(|job| job.snapshot.id == id) {
                job.cancel.store(true, Ordering::Relaxed);
                if job.snapshot.state == JobState::Queued {
                    job.snapshot.state = JobState::Canceled;
                }
                found = true;
            }
        }
        self.shared.1.notify_all();
        found
    }

    /// Requeue a failed or stopped job. It resumes from its `.part` file.
    pub fn retry(&self, id: u64) -> bool {
        let mut queued = false;
        if let Ok(mut guard) = self.shared.0.lock() {
            if let Some(index) = guard.jobs.iter().position(|job| job.snapshot.id == id) {
                let retryable = matches!(
                    guard.jobs[index].snapshot.state,
                    JobState::Failed(_) | JobState::Canceled
                );
                if retryable {
                    guard.jobs[index].cancel = Arc::new(AtomicBool::new(false));
                    guard.jobs[index].snapshot.state = JobState::Queued;
                    guard.jobs[index].snapshot.total = guard.jobs[index].selection.total_bytes();
                    queued = true;
                }
            }
        }
        if queued {
            self.shared.1.notify_all();
            self.ensure_workers();
        }
        queued
    }

    /// Remove a job that is not active.
    pub fn remove(&self, id: u64) -> bool {
        if let Ok(mut guard) = self.shared.0.lock() {
            if let Some(index) = guard.jobs.iter().position(|job| job.snapshot.id == id) {
                if guard.jobs[index].snapshot.state.is_active() {
                    return false;
                }
                guard.jobs.remove(index);
                drop(guard);
                self.shared.1.notify_all();
                return true;
            }
        }
        false
    }
}

impl Default for DownloadQueue {
    fn default() -> Self {
        Self::new(1)
    }
}

struct Claim {
    id: u64,
    info: Info,
    selection: Selection,
    out_dir: PathBuf,
    template: String,
    options: DownloadOptions,
    cancel: Arc<AtomicBool>,
}

/// One worker thread. Claims queued jobs while slots are free and exits when
/// the queue has no waiting work, so a large playlist never creates one thread
/// per entry.
fn worker_loop(shared: Arc<(Mutex<Shared>, Condvar)>) {
    let (lock, cvar) = &*shared;
    loop {
        let claim = {
            let mut guard = match lock.lock() {
                Ok(guard) => guard,
                Err(_) => return,
            };
            loop {
                let has_queued = guard
                    .jobs
                    .iter()
                    .any(|job| job.snapshot.state == JobState::Queued);
                if !has_queued {
                    guard.workers = guard.workers.saturating_sub(1);
                    cvar.notify_all();
                    return;
                }
                if guard.active >= guard.max_parallel {
                    guard = match cvar.wait(guard) {
                        Ok(guard) => guard,
                        Err(_) => return,
                    };
                    continue;
                }
                let index = guard
                    .jobs
                    .iter()
                    .position(|job| job.snapshot.state == JobState::Queued)
                    .expect("checked above");
                guard.jobs[index].snapshot.state = JobState::Running;
                guard.active += 1;
                let job = &guard.jobs[index];
                break Claim {
                    id: job.snapshot.id,
                    info: job.info.clone(),
                    selection: job.selection.clone(),
                    out_dir: job.out_dir.clone(),
                    template: job.template.clone(),
                    options: job.options.clone(),
                    cancel: job.cancel.clone(),
                };
            }
        };
        run_claim(&shared, claim);
    }
}

fn run_claim(shared: &Arc<(Mutex<Shared>, Condvar)>, claim: Claim) {
    let (lock, cvar) = &**shared;
    let mut options = claim.options;
    options.cancel = Some(claim.cancel);

    let progress_shared = Arc::clone(shared);
    let result = download::download_selection(
        &claim.selection,
        &claim.info,
        &claim.out_dir,
        &claim.template,
        &options,
        &mut |_label, done, total| {
            if let Ok(mut guard) = progress_shared.0.lock() {
                if let Some(job) = guard
                    .jobs
                    .iter_mut()
                    .find(|job| job.snapshot.id == claim.id)
                {
                    job.snapshot.done = done;
                    if total.is_some() {
                        job.snapshot.total = total;
                    }
                }
            }
        },
    );

    let mut guard = match lock.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    if let Some(job) = guard
        .jobs
        .iter_mut()
        .find(|job| job.snapshot.id == claim.id)
    {
        match result {
            Ok(path) => {
                job.snapshot.done = job.snapshot.total.unwrap_or(job.snapshot.done);
                job.snapshot.state = JobState::Done(path);
            }
            Err(Error::Canceled) => job.snapshot.state = JobState::Canceled,
            Err(error) => job.snapshot.state = JobState::Failed(error.to_string()),
        }
    }
    guard.active = guard.active.saturating_sub(1);
    cvar.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Format;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    fn job_info(id: &str, url: String) -> (Info, Format) {
        let mut info = Info::new("test", &format!("https://example.test/{id}"));
        info.id = id.to_string();
        info.title = format!("Job {id}");
        info.ext = Some("bin".into());
        let format = Format {
            format_id: "0".into(),
            url,
            ext: "bin".into(),
            ..Default::default()
        };
        info.formats = vec![format.clone()];
        (info, format)
    }

    fn selection_for(format: Format) -> Selection {
        Selection {
            video: Some(format),
            format_id: "0".into(),
            ..Default::default()
        }
    }

    fn saved_with(selection: Selection) -> SavedJob {
        let (mut info, _) = job_info("v", "https://example.test/v".into());
        info.webpage_url = "https://www.youtube.com/watch?v=abc".into();
        let format_id = selection.format_id.clone();
        SavedJob {
            id: 1,
            title: info.title.clone(),
            format_id,
            state: JobState::Done(PathBuf::from("out.mp4")),
            done: 10,
            total: Some(10),
            info,
            selection,
            out_dir: PathBuf::from("."),
            template: String::new(),
            repaired: false,
        }
    }

    fn video(id: &str, acodec: Option<&str>) -> Format {
        Format {
            format_id: id.into(),
            vcodec: Some("avc1.4D401F".into()),
            acodec: acodec.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn redownload_selector_adds_audio_to_video_only_history() {
        let selection = selection_for(video("137", Some("none")));
        let saved = saved_with(selection);
        assert_eq!(saved.source_url(), "https://www.youtube.com/watch?v=abc");
        assert_eq!(saved.redownload_selector(), "137+ba");
    }

    #[test]
    fn redownload_selector_keeps_merged_audio_and_muxed_choices() {
        let mut merged = selection_for(video("137", Some("none")));
        merged.audio = Some(Format {
            format_id: "140".into(),
            vcodec: Some("none".into()),
            acodec: Some("mp4a.40.2".into()),
            ..Default::default()
        });
        merged.format_id = "137+140".into();
        assert_eq!(saved_with(merged).redownload_selector(), "137+140");

        let muxed = selection_for(video("135", Some("mp4a.40.2")));
        let mut muxed = muxed;
        muxed.format_id = "135".into();
        assert_eq!(saved_with(muxed).redownload_selector(), "135");

        let mut audio_only = Selection::default();
        audio_only.audio = Some(Format {
            format_id: "251".into(),
            vcodec: Some("none".into()),
            acodec: Some("opus".into()),
            ..Default::default()
        });
        audio_only.format_id = "251".into();
        assert_eq!(saved_with(audio_only).redownload_selector(), "251");
    }

    #[test]
    fn redownload_selector_leaves_unknown_codecs_alone() {
        // `acodec: None` means unknown, not "no audio"; do not risk changing
        // a muxed format into an invalid merge.
        let mut selection = selection_for(video("137", None));
        selection.format_id = "137".into();
        assert_eq!(saved_with(selection).redownload_selector(), "137");
    }

    #[test]
    fn saved_job_round_trips_source_and_selector() {
        let queue = DownloadQueue::new(1);
        queue.restore(saved_with(selection_for(video("137", Some("none")))));
        let record = queue.saved_job(1).expect("restored job");
        assert_eq!(record.source_url(), "https://www.youtube.com/watch?v=abc");
        assert_eq!(record.redownload_selector(), "137+ba");
        assert!(queue.saved_job(99).is_none());
    }

    #[test]
    fn repair_state_is_recorded_and_restored() {
        let queue = DownloadQueue::new(1);
        queue.restore(saved_with(selection_for(video("137", Some("none")))));
        let snapshot = &queue.snapshot()[0];
        assert!(snapshot.silent);
        assert!(!snapshot.repaired);
        assert!(queue.mark_repaired(1));
        assert!(queue.snapshot()[0].repaired);
        assert!(queue.saved_job(1).expect("job").repaired);

        let restored = DownloadQueue::new(1);
        restored.restore(queue.saved_job(1).expect("job"));
        assert!(restored.snapshot()[0].repaired);
    }

    #[test]
    fn runs_two_jobs_with_one_slot_and_resumes_normally() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().expect("accept");
                let mut buffer = [0u8; 2048];
                let _ = socket.read(&mut buffer);
                std::thread::sleep(Duration::from_millis(120));
                let body = b"payload";
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(header.as_bytes()).expect("header");
                socket.write_all(body).expect("body");
            }
        });

        let dir = std::env::temp_dir().join(format!("ytdlp-rs-queue-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let queue = DownloadQueue::new(1);
        let mut max_running = 0usize;
        for id in ["a", "b"] {
            let (info, format) = job_info(id, format!("http://{address}/{id}"));
            queue.enqueue(
                info,
                selection_for(format),
                dir.clone(),
                "%(id)s.%(ext)s".into(),
                DownloadOptions::default(),
            );
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshots = queue.snapshot();
            let running = snapshots
                .iter()
                .filter(|job| job.state == JobState::Running)
                .count();
            max_running = max_running.max(running);
            let done = snapshots
                .iter()
                .filter(|job| matches!(job.state, JobState::Done(_)))
                .count();
            if done == 2 {
                break;
            }
            assert!(Instant::now() < deadline, "queue timed out: {snapshots:?}");
            std::thread::sleep(Duration::from_millis(25));
        }

        assert_eq!(max_running, 1, "the concurrency limit was exceeded");
        assert_eq!(std::fs::read(dir.join("a.bin")).unwrap(), b"payload");
        assert_eq!(std::fs::read(dir.join("b.bin")).unwrap(), b"payload");
        assert!(!queue.has_active());

        server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_slots_run_two_jobs_concurrently() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let mut sockets = Vec::new();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().expect("accept");
                let mut buffer = [0u8; 2048];
                let _ = socket.read(&mut buffer);
                sockets.push(socket);
            }
            // Hold both requests open so both jobs are in flight together.
            std::thread::sleep(Duration::from_millis(300));
            for mut socket in sockets {
                let body = b"payload";
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(header.as_bytes()).expect("header");
                socket.write_all(body).expect("body");
            }
        });

        let dir = std::env::temp_dir().join(format!("ytdlp-rs-queue-par-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let queue = DownloadQueue::new(2);
        for id in ["c", "d"] {
            let (info, format) = job_info(id, format!("http://{address}/{id}"));
            queue.enqueue(
                info,
                selection_for(format),
                dir.clone(),
                "%(id)s.%(ext)s".into(),
                DownloadOptions::default(),
            );
        }

        let mut max_running = 0usize;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshots = queue.snapshot();
            max_running = max_running.max(
                snapshots
                    .iter()
                    .filter(|job| job.state == JobState::Running)
                    .count(),
            );
            let done = snapshots
                .iter()
                .filter(|job| matches!(job.state, JobState::Done(_)))
                .count();
            if done == 2 {
                break;
            }
            assert!(Instant::now() < deadline, "queue timed out: {snapshots:?}");
            std::thread::sleep(Duration::from_millis(20));
        }

        assert_eq!(max_running, 2, "both slots should have run together");
        server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn raising_the_limit_starts_waiting_jobs() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            let mut sockets = Vec::new();
            for _ in 0..3 {
                let (mut socket, _) = listener.accept().expect("accept");
                let mut buffer = [0u8; 2048];
                let _ = socket.read(&mut buffer);
                sockets.push(socket);
            }
            // All three must be in flight before any response is written.
            std::thread::sleep(Duration::from_millis(150));
            for mut socket in sockets {
                let body = b"payload";
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(header.as_bytes()).expect("header");
                socket.write_all(body).expect("body");
            }
        });

        let dir = std::env::temp_dir().join(format!("ytdlp-rs-queue-raise-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let queue = DownloadQueue::new(1);
        let mut ids = Vec::new();
        for id in ["m", "n", "o"] {
            let (info, format) = job_info(id, format!("http://{address}/{id}"));
            ids.push(queue.enqueue(
                info,
                selection_for(format),
                dir.clone(),
                "%(id)s.%(ext)s".into(),
                DownloadOptions::default(),
            ));
        }
        wait_for(
            &queue,
            ids[0],
            |state| matches!(state, JobState::Running),
            Duration::from_secs(10),
        );
        queue.set_max_parallel(3);

        let mut max_running = 0usize;
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshots = queue.snapshot();
            max_running = max_running.max(
                snapshots
                    .iter()
                    .filter(|job| job.state == JobState::Running)
                    .count(),
            );
            let done = snapshots
                .iter()
                .filter(|job| matches!(job.state, JobState::Done(_)))
                .count();
            if done == 3 {
                break;
            }
            assert!(Instant::now() < deadline, "queue timed out: {snapshots:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(max_running, 3, "raising the limit should start waiters");

        server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn restored_jobs_keep_progress_and_become_stopped() {
        let (info, format) = job_info("p", "https://example.test/p".to_string());
        let selection = selection_for(format);
        let dir = std::env::temp_dir().join("ytdlp-rs-restore-test");
        let queue = DownloadQueue::new(1);
        let saved = SavedJob {
            id: 7,
            title: "Job p".to_string(),
            format_id: "0".to_string(),
            state: JobState::Running,
            done: 42,
            total: Some(100),
            info,
            selection,
            out_dir: dir,
            template: "%(id)s.%(ext)s".to_string(),
            repaired: false,
        };

        queue.restore(saved.clone());
        let restored = queue.snapshot();
        assert_eq!(restored.len(), 1);
        assert_eq!(restored[0].id, 7);
        assert_eq!(restored[0].state, JobState::Canceled);
        assert_eq!(restored[0].done, 42);
        assert_eq!(restored[0].percent(), 42.0);
        assert_eq!(queue.saved()[0].state, JobState::Canceled);

        // Restoring the same id twice must not duplicate the row.
        queue.restore(saved);
        assert_eq!(queue.snapshot().len(), 1);
    }

    #[test]
    fn limit_is_raised_to_at_least_one() {
        let queue = DownloadQueue::new(0);
        assert_eq!(queue.max_parallel(), 1);
        queue.set_max_parallel(0);
        assert_eq!(queue.max_parallel(), 1);
    }

    fn wait_for(
        queue: &DownloadQueue,
        id: u64,
        wanted: impl Fn(&JobState) -> bool,
        timeout: Duration,
    ) -> JobState {
        let deadline = Instant::now() + timeout;
        loop {
            let snapshots = queue.snapshot();
            if let Some(job) = snapshots.iter().find(|job| job.id == id) {
                if wanted(&job.state) {
                    return job.state.clone();
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for job {id}: {snapshots:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn serve_one(listener: &TcpListener, body: &[u8], hold: Duration, trickle: bool) {
        let (mut socket, _) = listener.accept().expect("accept");
        let mut buffer = [0u8; 2048];
        let _ = socket.read(&mut buffer);
        let header = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        socket.write_all(header.as_bytes()).expect("header");
        if trickle {
            let split = body.len().min(4096);
            socket.write_all(&body[..split]).expect("first chunk");
            socket.flush().ok();
            std::thread::sleep(hold);
            let _ = socket.write_all(&body[split..]);
        } else {
            std::thread::sleep(hold);
            socket.write_all(body).expect("body");
        }
    }

    #[test]
    fn cancel_stops_a_running_job_and_retry_finishes_it() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let body = vec![b'x'; 64 * 1024];
        let server_body = body.clone();
        let server = std::thread::spawn(move || {
            // The first request trickles, so the job is mid-stream when stopped.
            serve_one(&listener, &server_body, Duration::from_millis(400), true);
            // The retry ignores Range and sends the whole body again.
            serve_one(&listener, &server_body, Duration::ZERO, false);
        });

        let dir = std::env::temp_dir().join(format!("ytdlp-rs-queue-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let queue = DownloadQueue::new(1);
        let (info, format) = job_info("s", format!("http://{address}/s"));
        let id = queue.enqueue(
            info,
            selection_for(format),
            dir.clone(),
            "%(id)s.%(ext)s".into(),
            DownloadOptions::default(),
        );

        wait_for(
            &queue,
            id,
            |state| matches!(state, JobState::Running),
            Duration::from_secs(10),
        );
        // Wait until at least one chunk has landed, so the stop is a real one.
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let done = queue.snapshot()[0].done;
            if done > 0 {
                break;
            }
            assert!(Instant::now() < deadline, "no progress before cancel");
            std::thread::sleep(Duration::from_millis(10));
        }

        assert!(queue.cancel(id));
        let stopped = wait_for(
            &queue,
            id,
            |state| matches!(state, JobState::Canceled),
            Duration::from_secs(10),
        );
        assert_eq!(stopped, JobState::Canceled);

        let part = dir.join("s.bin.part");
        let kept = std::fs::metadata(&part)
            .expect("the .part file survives a stop")
            .len();
        assert!(kept > 0, "a stopped job keeps its partial bytes");

        assert!(queue.retry(id));
        wait_for(
            &queue,
            id,
            |state| matches!(state, JobState::Done(_)),
            Duration::from_secs(10),
        );
        assert_eq!(std::fs::read(dir.join("s.bin")).unwrap(), body);
        assert!(!part.exists(), "the .part file is renamed on success");

        server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn queued_job_stops_before_its_slot_opens() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            serve_one(&listener, b"payload", Duration::from_millis(300), false);
            serve_one(&listener, b"payload", Duration::ZERO, false);
        });

        let dir = std::env::temp_dir().join(format!("ytdlp-rs-queue-wait-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let queue = DownloadQueue::new(1);
        let (info, format) = job_info("e", format!("http://{address}/e"));
        let first = queue.enqueue(
            info,
            selection_for(format),
            dir.clone(),
            "%(id)s.%(ext)s".into(),
            DownloadOptions::default(),
        );
        wait_for(
            &queue,
            first,
            |state| matches!(state, JobState::Running),
            Duration::from_secs(10),
        );

        let (info, format) = job_info("f", format!("http://{address}/f"));
        let second = queue.enqueue(
            info,
            selection_for(format),
            dir.clone(),
            "%(id)s.%(ext)s".into(),
            DownloadOptions::default(),
        );
        assert!(queue.cancel(second), "a queued job stops at once");

        wait_for(
            &queue,
            first,
            |state| matches!(state, JobState::Done(_)),
            Duration::from_secs(10),
        );
        let state = wait_for(
            &queue,
            second,
            |state| matches!(state, JobState::Canceled),
            Duration::from_secs(10),
        );
        assert_eq!(state, JobState::Canceled);
        assert!(
            !dir.join("f.bin").exists(),
            "a stopped queued job never writes"
        );

        assert!(queue.retry(second));
        wait_for(
            &queue,
            second,
            |state| matches!(state, JobState::Done(_)),
            Duration::from_secs(10),
        );
        assert_eq!(std::fs::read(dir.join("f.bin")).unwrap(), b"payload");

        server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_only_accepts_inactive_jobs() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = std::thread::spawn(move || {
            serve_one(&listener, b"payload", Duration::from_millis(200), false);
        });

        let dir = std::env::temp_dir().join(format!("ytdlp-rs-queue-rm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");

        let queue = DownloadQueue::new(1);
        let (info, format) = job_info("g", format!("http://{address}/g"));
        let id = queue.enqueue(
            info,
            selection_for(format),
            dir.clone(),
            "%(id)s.%(ext)s".into(),
            DownloadOptions::default(),
        );
        assert!(!queue.remove(id), "an active job cannot be removed");
        assert!(!queue.retry(id), "a running job cannot be retried");

        wait_for(
            &queue,
            id,
            |state| matches!(state, JobState::Done(_)),
            Duration::from_secs(10),
        );
        assert!(queue.remove(id));
        assert!(queue.snapshot().is_empty());
        assert!(!queue.remove(id), "removing twice is a no-op");
        assert!(!queue.cancel(9999), "unknown ids are rejected");

        server.join().expect("server");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
