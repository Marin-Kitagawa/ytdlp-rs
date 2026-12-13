//! Append-only event log stored in SQLite.
//!
//! The console's event panel used to be memory-only: closing the app erased
//! the only record of why a job failed. Events now go to a small SQLite file,
//! separate from job history so log retention and corruption cannot affect
//! the queue database.
//!
//! SQLite is deliberate: the app already ships it, writes are single-digit
//! microseconds at this volume, `at` is indexed for time queries, and the
//! table supports retention with a normal `DELETE`. A server database
//! (PostgreSQL, ClickHouse) or an analytical engine (DuckDB) would add an
//! install and a process for a few hundred rows per day.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection};

use crate::history::state_dir;

/// Keep the newest 20,000 events. At ordinary console volume that is months
/// of history and a few megabytes on disk.
const MAX_EVENTS: i64 = 20_000;
/// Drop events older than 180 days even when the row cap is not reached.
const MAX_AGE_MS: i64 = 180 * 24 * 60 * 60 * 1000;
/// Prune at most every 64 appends; the table is tiny, so this is cheap.
const PRUNE_EVERY: u64 = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventRecord {
    /// Unix milliseconds.
    pub at: i64,
    pub kind: String,
    pub text: String,
}

pub struct EventDb {
    conn: Connection,
    appended: u64,
}

impl EventDb {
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
             CREATE TABLE IF NOT EXISTS events (
                 id   INTEGER PRIMARY KEY,
                 at   INTEGER NOT NULL,
                 kind TEXT NOT NULL,
                 text TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS events_at ON events(at);
             CREATE TABLE IF NOT EXISTS meta (
                 key   TEXT PRIMARY KEY,
                 value TEXT NOT NULL
             );",
        )
        .map_err(|err| err.to_string())?;
        conn.execute(
            "INSERT INTO meta (key, value) VALUES ('schema_version', '1')
             ON CONFLICT(key) DO NOTHING",
            [],
        )
        .map_err(|err| err.to_string())?;
        let mut db = Self { conn, appended: 0 };
        db.prune().map_err(|err| err.to_string())?;
        Ok(db)
    }

    /// Append one event. `at` is Unix milliseconds.
    pub fn append(&mut self, at: i64, kind: &str, text: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO events (at, kind, text) VALUES (?1, ?2, ?3)",
                params![at, kind, text],
            )
            .map_err(|err| err.to_string())?;
        self.appended += 1;
        if self.appended % PRUNE_EVERY == 0 {
            if let Err(err) = self.prune() {
                eprintln!("[ytdlp-rs] could not prune event log: {err}");
            }
        }
        Ok(())
    }

    /// Newest first, matching the console's event panel.
    pub fn recent(&self, limit: usize) -> Result<Vec<EventRecord>, String> {
        let mut statement = self
            .conn
            .prepare("SELECT at, kind, text FROM events ORDER BY id DESC LIMIT ?1")
            .map_err(|err| err.to_string())?;
        let rows = statement
            .query_map(params![limit as i64], |row| {
                Ok(EventRecord {
                    at: row.get(0)?,
                    kind: row.get(1)?,
                    text: row.get(2)?,
                })
            })
            .map_err(|err| err.to_string())?;
        let mut events = Vec::new();
        for row in rows {
            events.push(row.map_err(|err| err.to_string())?);
        }
        Ok(events)
    }

    /// Apply the row cap and age retention, then release deleted pages where
    /// the build supports it.
    pub fn prune(&mut self) -> Result<(), String> {
        self.prune_to(MAX_EVENTS)?;
        let cutoff = now_ms() - MAX_AGE_MS;
        self.conn
            .execute("DELETE FROM events WHERE at < ?1", params![cutoff])
            .map_err(|err| err.to_string())?;
        // Best effort: keep the file from growing to the high-water mark.
        let _ = self.conn.execute_batch("PRAGMA incremental_vacuum(256);");
        Ok(())
    }

    fn prune_to(&mut self, max_rows: i64) -> Result<(), String> {
        self.conn
            .execute(
                "DELETE FROM events
                 WHERE id <= (
                     SELECT id FROM events ORDER BY id DESC LIMIT 1 OFFSET ?1
                 )",
                params![max_rows],
            )
            .map_err(|err| err.to_string())?;
        Ok(())
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

/// `%APPDATA%\ytdlp-rs\events.db` on Windows, XDG state elsewhere.
pub fn events_db_path() -> PathBuf {
    state_dir().join("ytdlp-rs").join("events.db")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_and_reads_newest_first() {
        let mut db = EventDb::open_in_memory().expect("memory db");
        db.append(1_000, "info", "first").expect("append");
        db.append(2_000, "error", "second").expect("append");
        let events = db.recent(10).expect("recent");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].text, "second");
        assert_eq!(events[0].kind, "error");
        assert_eq!(events[1].at, 1_000);
    }

    #[test]
    fn row_cap_keeps_the_newest() {
        let mut db = EventDb::open_in_memory().expect("memory db");
        for index in 0..8 {
            db.append(index as i64, "info", &format!("event {index}"))
                .expect("append");
        }
        db.prune_to(3).expect("prune");
        let events = db.recent(10).expect("recent");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].text, "event 7");
        assert_eq!(events[2].text, "event 5");
    }

    #[test]
    fn recent_limit_is_respected() {
        let mut db = EventDb::open_in_memory().expect("memory db");
        for index in 0..5 {
            db.append(index, "good", "ok").expect("append");
        }
        assert_eq!(db.recent(2).expect("recent").len(), 2);
    }
}
