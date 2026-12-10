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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use crate::download::{self, DownloadOptions};
use crate::model::Info;
use crate::selector::Selection;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JobState {
    Queued,
    Running,
    Done(PathBuf),
    Failed(String),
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
        }
    }
}

#[derive(Debug, Clone)]
pub struct JobSnapshot {
    pub id: u64,
    pub title: String,
    pub format_id: String,
    pub state: JobState,
    pub done: u64,
    pub total: Option<u64>,
}

impl JobSnapshot {
    pub fn percent(&self) -> f32 {
        match self.total {
            Some(total) if total > 0 => (self.done as f32 / total as f32 * 100.0).clamp(0.0, 100.0),
            _ => 0.0,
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
}

struct Shared {
    jobs: Vec<Job>,
    active: usize,
    max_parallel: usize,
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
            format_id: selection.format_id.clone(),
            state: JobState::Queued,
            done: 0,
            total: selection.total_bytes(),
        };
        if let Ok(mut guard) = self.shared.0.lock() {
            guard.jobs.push(Job {
                snapshot,
                info,
                selection,
                out_dir,
                template,
                options,
            });
        }
        let shared = Arc::clone(&self.shared);
        std::thread::spawn(move || run_job(shared, id));
        id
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
    }
}

impl Default for DownloadQueue {
    fn default() -> Self {
        Self::new(1)
    }
}

fn run_job(shared: Arc<(Mutex<Shared>, Condvar)>, id: u64) {
    let (lock, cvar) = &*shared;
    let mut guard = match lock.lock() {
        Ok(guard) => guard,
        Err(_) => return,
    };
    while guard.active >= guard.max_parallel {
        guard = match cvar.wait(guard) {
            Ok(guard) => guard,
            Err(_) => return,
        };
    }
    guard.active += 1;

    let Some(index) = guard.jobs.iter().position(|job| job.snapshot.id == id) else {
        guard.active = guard.active.saturating_sub(1);
        cvar.notify_all();
        return;
    };
    guard.jobs[index].snapshot.state = JobState::Running;
    let (info, selection, out_dir, template, options) = {
        let job = &guard.jobs[index];
        (
            job.info.clone(),
            job.selection.clone(),
            job.out_dir.clone(),
            job.template.clone(),
            job.options.clone(),
        )
    };
    drop(guard);

    let progress_shared = Arc::clone(&shared);
    let result = download::download_selection(
        &selection,
        &info,
        &out_dir,
        &template,
        &options,
        &mut |_label, done, total| {
            if let Ok(mut guard) = progress_shared.0.lock() {
                if let Some(job) = guard.jobs.iter_mut().find(|job| job.snapshot.id == id) {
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
    if let Some(job) = guard.jobs.iter_mut().find(|job| job.snapshot.id == id) {
        match result {
            Ok(path) => {
                job.snapshot.done = job.snapshot.total.unwrap_or(job.snapshot.done);
                job.snapshot.state = JobState::Done(path);
            }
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
    fn limit_is_raised_to_at_least_one() {
        let queue = DownloadQueue::new(0);
        assert_eq!(queue.max_parallel(), 1);
        queue.set_max_parallel(0);
        assert_eq!(queue.max_parallel(), 1);
    }
}
