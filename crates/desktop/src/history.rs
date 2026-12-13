//! SQLite-backed queue history.
//!
//! One row per job holds a serialized [`SavedJob`] plus its last progress.
//! The schema is intentionally tiny: the payload is the source of truth, so
//! adding fields to the queue record never needs a migration. A `meta` table
//! records the schema version for future changes.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};
use ytdlp_core::queue::SavedJob;

const SCHEMA_VERSION: &str = "1";

pub struct HistoryDb {
    conn: Connection,
}

impl HistoryDb {
    /// Open (or create) the history database. WAL keeps the frequent progress
    /// updates cheap and durable without locking the UI.
    pub fn open(path: &Path) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
        }
        let conn = Connection::open(path).map_err(|err| err.to_string())?;
        Self::init(conn)
    }

    #[cfg(test)]
    fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|err| err.to_string())?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS jobs (
                 id         INTEGER PRIMARY KEY,
                 payload    TEXT NOT NULL,
                 updated_at INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS meta (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .map_err(|err| err.to_string())?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', ?1)
             ON CONFLICT(key) DO NOTHING",
            params![SCHEMA_VERSION],
        )
        .map_err(|err| err.to_string())?;
        Ok(Self { conn })
    }

    /// Load every saved job in queue order. A corrupt payload is skipped
    /// rather than failing the whole history.
    pub fn load(&self) -> Result<Vec<SavedJob>, String> {
        let mut statement = self
            .conn
            .prepare("SELECT payload FROM jobs ORDER BY id")
            .map_err(|err| err.to_string())?;
        let rows = statement
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|err| err.to_string())?;
        let mut jobs = Vec::new();
        for row in rows {
            let payload = row.map_err(|err| err.to_string())?;
            if let Ok(job) = serde_json::from_str::<SavedJob>(&payload) {
                jobs.push(job);
            }
        }
        Ok(jobs)
    }

    /// Replace the stored history with `jobs`. Called after the queue changes,
    /// so removals and "clear finished" are reflected immediately.
    pub fn save(&mut self, jobs: &[SavedJob]) -> Result<(), String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs() as i64)
            .unwrap_or(0);
        let transaction = self.conn.transaction().map_err(|err| err.to_string())?;
        transaction
            .execute("DELETE FROM jobs", [])
            .map_err(|err| err.to_string())?;
        {
            let mut statement = transaction
                .prepare("INSERT INTO jobs (id, payload, updated_at) VALUES (?1, ?2, ?3)")
                .map_err(|err| err.to_string())?;
            for job in jobs {
                let payload = serde_json::to_string(job).map_err(|err| err.to_string())?;
                statement
                    .execute(params![job.id as i64, payload, now])
                    .map_err(|err| err.to_string())?;
            }
        }
        transaction.commit().map_err(|err| err.to_string())
    }
}

pub(crate) fn state_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_STATE_HOME").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local").join("state"))
        })
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// `%APPDATA%\ytdlp-rs\history.db` on Windows, XDG state elsewhere.
pub fn history_db_path() -> PathBuf {
    state_dir().join("ytdlp-rs").join("history.db")
}

#[cfg(test)]
mod tests {
    use super::*;
    use ytdlp_core::model::{Format, Info};
    use ytdlp_core::queue::JobState;
    use ytdlp_core::selector::Selection;

    fn sample(id: u64) -> SavedJob {
        let mut info = Info::new("test", "https://example.test/v");
        info.title = format!("Job {id}");
        let format = Format {
            format_id: "0".into(),
            url: "https://example.test/v.mp4".into(),
            ext: "mp4".into(),
            ..Default::default()
        };
        info.formats = vec![format.clone()];
        SavedJob {
            id,
            title: info.title.clone(),
            format_id: "0".into(),
            state: JobState::Canceled,
            done: 42,
            total: Some(100),
            info,
            selection: Selection {
                video: Some(format),
                format_id: "0".into(),
                ..Default::default()
            },
            out_dir: PathBuf::from("."),
            template: "%(id)s.%(ext)s".into(),
            repaired: false,
        }
    }

    #[test]
    fn round_trips_jobs_and_replaces_history() {
        let mut db = HistoryDb::open_in_memory().expect("memory db");
        assert!(db.load().expect("load").is_empty());

        db.save(&[sample(1), sample(2)]).expect("save");
        let loaded = db.load().expect("load");
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].id, 1);
        assert_eq!(loaded[0].done, 42);
        assert_eq!(loaded[0].state, JobState::Canceled);
        assert_eq!(loaded[1].title, "Job 2");

        db.save(&[sample(2)]).expect("replace");
        let loaded = db.load().expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, 2);
    }

    #[test]
    fn old_payload_without_repair_flag_still_loads() {
        let mut value = serde_json::to_value(sample(1)).expect("payload");
        value.as_object_mut().expect("object").remove("repaired");
        let job: SavedJob = serde_json::from_value(value).expect("legacy payload");
        assert!(!job.repaired);
        assert!(!job.needs_audio_repair());
    }
}
