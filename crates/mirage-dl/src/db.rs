//! SQLite persistence for download state and per-chunk completion.
//!
//! Everything needed to resume after a process restart lives here: the
//! download row (url, destination, validators, status) and one row per byte
//! range with the number of bytes already written. Chunk updates are written
//! in a single transaction so a crash can never leave the table half-updated.

use crate::planner::Chunk;
use mirage_core::{DownloadId, DownloadStatus};
use parking_lot::Mutex;
use rusqlite::{params, Connection, OptionalExtension};
use std::path::{Path, PathBuf};

/// One persisted download.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadRecord {
    pub id: DownloadId,
    pub url: String,
    pub dest: PathBuf,
    pub total_bytes: Option<u64>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub status: DownloadStatus,
    pub sha256: Option<String>,
    /// False when the server ignored `Range` and the file was fetched as a
    /// single stream.
    pub range_supported: bool,
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn from_i64(value: i64) -> u64 {
    value.max(0) as u64
}

fn db_err(err: rusqlite::Error) -> mirage_core::DlError {
    mirage_core::DlError::Io(std::io::Error::other(format!("sqlite: {err}")))
}

fn encode_status(status: &DownloadStatus) -> String {
    serde_json::to_string(status).unwrap_or_else(|_| "\"Queued\"".to_string())
}

fn decode_status(raw: &str) -> DownloadStatus {
    serde_json::from_str(raw).unwrap_or(DownloadStatus::Queued)
}

/// Thread-safe handle to the download database.
#[derive(Debug)]
pub struct DownloadDb {
    conn: Mutex<Connection>,
}

impl DownloadDb {
    /// Open (or create) the database at `path`.
    pub fn open(path: &Path) -> Result<Self, mirage_core::DlError> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path).map_err(db_err)?;
        Self::init(conn)
    }

    /// In-memory database, used by tests and by ephemeral containers.
    pub fn in_memory() -> Result<Self, mirage_core::DlError> {
        let conn = Connection::open_in_memory().map_err(db_err)?;
        Self::init(conn)
    }

    fn init(conn: Connection) -> Result<Self, mirage_core::DlError> {
        // `PRAGMA journal_mode` returns a row, so it cannot go through
        // `pragma_update` (which uses `execute`).
        let _mode: String = conn
            .query_row("PRAGMA journal_mode=WAL", [], |row| row.get(0))
            .map_err(db_err)?;
        conn.pragma_update(None, "foreign_keys", true)
            .map_err(db_err)?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS downloads (
                 id              INTEGER PRIMARY KEY,
                 url             TEXT    NOT NULL,
                 dest            TEXT    NOT NULL,
                 total_bytes     INTEGER,
                 etag            TEXT,
                 last_modified   TEXT,
                 status          TEXT    NOT NULL,
                 sha256          TEXT,
                 range_supported INTEGER NOT NULL DEFAULT 1,
                 created_at      INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS chunks (
                 download_id  INTEGER NOT NULL,
                 chunk_index  INTEGER NOT NULL,
                 start_offset INTEGER NOT NULL,
                 end_offset   INTEGER NOT NULL,
                 downloaded   INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (download_id, chunk_index),
                 FOREIGN KEY (download_id) REFERENCES downloads(id) ON DELETE CASCADE
             );
             CREATE INDEX IF NOT EXISTS chunks_by_download ON chunks(download_id);",
        )
        .map_err(db_err)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    /// Insert or replace the download row.
    pub fn upsert_download(&self, record: &DownloadRecord) -> Result<(), mirage_core::DlError> {
        let conn = self.conn.lock();
        conn.execute(
            "INSERT INTO downloads
                 (id, url, dest, total_bytes, etag, last_modified, status, sha256, range_supported)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 url             = excluded.url,
                 dest            = excluded.dest,
                 total_bytes     = excluded.total_bytes,
                 etag            = excluded.etag,
                 last_modified   = excluded.last_modified,
                 status          = excluded.status,
                 sha256          = excluded.sha256,
                 range_supported = excluded.range_supported",
            params![
                to_i64(record.id.raw()),
                record.url,
                record.dest.to_string_lossy(),
                record.total_bytes.map(to_i64),
                record.etag,
                record.last_modified,
                encode_status(&record.status),
                record.sha256,
                if record.range_supported { 1i64 } else { 0i64 },
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Update only the status column.
    pub fn update_status(
        &self,
        id: DownloadId,
        status: &DownloadStatus,
    ) -> Result<(), mirage_core::DlError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE downloads SET status = ?1 WHERE id = ?2",
            params![encode_status(status), to_i64(id.raw())],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Store the HTTP validators discovered during probing.
    pub fn set_validators(
        &self,
        id: DownloadId,
        total_bytes: Option<u64>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        range_supported: bool,
    ) -> Result<(), mirage_core::DlError> {
        let conn = self.conn.lock();
        conn.execute(
            "UPDATE downloads
                SET total_bytes = ?1, etag = ?2, last_modified = ?3, range_supported = ?4
              WHERE id = ?5",
            params![
                total_bytes.map(to_i64),
                etag,
                last_modified,
                if range_supported { 1i64 } else { 0i64 },
                to_i64(id.raw())
            ],
        )
        .map_err(db_err)?;
        Ok(())
    }

    /// Replace the whole chunk table for `id` inside one transaction.
    pub fn save_chunks(
        &self,
        id: DownloadId,
        chunks: &[Chunk],
    ) -> Result<(), mirage_core::DlError> {
        let mut conn = self.conn.lock();
        let tx = conn.transaction().map_err(db_err)?;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO chunks
                         (download_id, chunk_index, start_offset, end_offset, downloaded)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(download_id, chunk_index) DO UPDATE SET
                         start_offset = excluded.start_offset,
                         end_offset   = excluded.end_offset,
                         downloaded   = excluded.downloaded",
                )
                .map_err(db_err)?;
            for chunk in chunks {
                stmt.execute(params![
                    to_i64(id.raw()),
                    chunk.index,
                    to_i64(chunk.start),
                    to_i64(chunk.end),
                    to_i64(chunk.downloaded)
                ])
                .map_err(db_err)?;
            }
        }
        tx.commit().map_err(db_err)?;
        Ok(())
    }

    /// Load the persisted chunk table, ordered by index.
    pub fn load_chunks(&self, id: DownloadId) -> Result<Vec<Chunk>, mirage_core::DlError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT chunk_index, start_offset, end_offset, downloaded
                   FROM chunks WHERE download_id = ?1 ORDER BY chunk_index",
            )
            .map_err(db_err)?;
        let rows = stmt
            .query_map(params![to_i64(id.raw())], |row| {
                Ok(Chunk {
                    index: row.get(0)?,
                    start: from_i64(row.get(1)?),
                    end: from_i64(row.get(2)?),
                    downloaded: from_i64(row.get(3)?),
                    active: false,
                })
            })
            .map_err(db_err)?;
        let mut chunks = Vec::new();
        for row in rows {
            chunks.push(row.map_err(db_err)?);
        }
        Ok(chunks)
    }

    /// Load one download row.
    pub fn load(&self, id: DownloadId) -> Result<Option<DownloadRecord>, mirage_core::DlError> {
        let conn = self.conn.lock();
        conn.query_row(
            "SELECT id, url, dest, total_bytes, etag, last_modified, status, sha256, range_supported
               FROM downloads WHERE id = ?1",
            params![to_i64(id.raw())],
            row_to_record,
        )
        .optional()
        .map_err(db_err)
    }

    /// All persisted downloads, newest first.
    pub fn list(&self) -> Result<Vec<DownloadRecord>, mirage_core::DlError> {
        let conn = self.conn.lock();
        let mut stmt = conn
            .prepare(
                "SELECT id, url, dest, total_bytes, etag, last_modified, status, sha256, range_supported
                   FROM downloads ORDER BY id DESC",
            )
            .map_err(db_err)?;
        let rows = stmt.query_map([], row_to_record).map_err(db_err)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row.map_err(db_err)?);
        }
        Ok(out)
    }

    /// Highest id in use, so a restarted process does not reuse ids.
    pub fn max_id(&self) -> Result<u64, mirage_core::DlError> {
        let conn = self.conn.lock();
        let max: Option<i64> = conn
            .query_row("SELECT MAX(id) FROM downloads", [], |row| row.get(0))
            .map_err(db_err)?;
        Ok(max.unwrap_or(0).max(0) as u64)
    }

    /// Remove a download and (via cascade) its chunks.
    pub fn delete(&self, id: DownloadId) -> Result<(), mirage_core::DlError> {
        let conn = self.conn.lock();
        conn.execute(
            "DELETE FROM downloads WHERE id = ?1",
            params![to_i64(id.raw())],
        )
        .map_err(db_err)?;
        Ok(())
    }
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let status: String = row.get(6)?;
    let dest: String = row.get(2)?;
    Ok(DownloadRecord {
        id: DownloadId::new(row.get::<_, i64>(0)? as u64),
        url: row.get(1)?,
        dest: PathBuf::from(dest),
        total_bytes: row.get::<_, Option<i64>>(3)?.map(from_i64),
        etag: row.get(4)?,
        last_modified: row.get(5)?,
        status: decode_status(&status),
        sha256: row.get(7)?,
        range_supported: row.get::<_, i64>(8)? != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::planner::ChunkPlanner;

    fn record(id: u64) -> DownloadRecord {
        DownloadRecord {
            id: DownloadId::new(id),
            url: "https://example.test/big.iso".to_string(),
            dest: PathBuf::from("/tmp/big.iso"),
            total_bytes: Some(8 * 1024 * 1024),
            etag: Some("\"abc123\"".to_string()),
            last_modified: Some("Wed, 21 Oct 2026 07:28:00 GMT".to_string()),
            status: DownloadStatus::Queued,
            sha256: None,
            range_supported: true,
        }
    }

    #[test]
    fn round_trip_download_and_chunks() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state.db");
        let id = DownloadId::new(7);

        let chunks = {
            let db = DownloadDb::open(&path).unwrap();
            db.upsert_download(&record(7)).unwrap();
            let mut planner = ChunkPlanner::new(8 * 1024 * 1024, 8).unwrap();
            for _ in 0..8 {
                let idx = planner.take_next().unwrap();
                planner.record(idx, 4096);
                planner.release(idx);
            }
            db.save_chunks(id, planner.chunks()).unwrap();
            db.update_status(id, &DownloadStatus::Paused).unwrap();
            planner.chunks().to_vec()
        };

        // Reopen: this is the restart path.
        let db = DownloadDb::open(&path).unwrap();
        let loaded = db.load(id).unwrap().expect("record");
        assert_eq!(loaded.url, "https://example.test/big.iso");
        assert_eq!(loaded.total_bytes, Some(8 * 1024 * 1024));
        assert_eq!(loaded.etag.as_deref(), Some("\"abc123\""));
        assert_eq!(loaded.status, DownloadStatus::Paused);
        assert!(loaded.range_supported);

        let restored = db.load_chunks(id).unwrap();
        assert_eq!(restored.len(), chunks.len());
        assert_eq!(restored, chunks);
        let planner = ChunkPlanner::from_chunks(8 * 1024 * 1024, restored).unwrap();
        assert_eq!(planner.downloaded(), 8 * 4096);
    }

    #[test]
    fn save_chunks_replaces_previous_state() {
        let db = DownloadDb::in_memory().unwrap();
        let id = DownloadId::new(1);
        db.upsert_download(&record(1)).unwrap();

        let mut planner = ChunkPlanner::new(4 * 1024 * 1024, 8).unwrap();
        let idx = planner.take_next().unwrap();
        planner.record(idx, 100);
        db.save_chunks(id, planner.chunks()).unwrap();

        planner.record(idx, 900);
        db.save_chunks(id, planner.chunks()).unwrap();

        let loaded = db.load_chunks(id).unwrap();
        assert_eq!(loaded.len(), planner.chunks().len());
        assert_eq!(loaded[0].downloaded, 1000);
    }

    #[test]
    fn delete_cascades_to_chunks() {
        let db = DownloadDb::in_memory().unwrap();
        let id = DownloadId::new(3);
        db.upsert_download(&record(3)).unwrap();
        let planner = ChunkPlanner::new(4 * 1024 * 1024, 8).unwrap();
        db.save_chunks(id, planner.chunks()).unwrap();
        assert_eq!(db.load_chunks(id).unwrap().len(), 8);

        db.delete(id).unwrap();
        assert!(db.load(id).unwrap().is_none());
        assert!(db.load_chunks(id).unwrap().is_empty());
    }

    #[test]
    fn max_id_and_list() {
        let db = DownloadDb::in_memory().unwrap();
        assert_eq!(db.max_id().unwrap(), 0);
        db.upsert_download(&record(4)).unwrap();
        db.upsert_download(&record(9)).unwrap();
        assert_eq!(db.max_id().unwrap(), 9);
        let all = db.list().unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].id, DownloadId::new(9));
    }

    #[test]
    fn validators_are_persisted() {
        let db = DownloadDb::in_memory().unwrap();
        let id = DownloadId::new(5);
        db.upsert_download(&record(5)).unwrap();
        db.set_validators(id, Some(1234), Some("etag-2"), None, false)
            .unwrap();
        let loaded = db.load(id).unwrap().unwrap();
        assert_eq!(loaded.total_bytes, Some(1234));
        assert_eq!(loaded.etag.as_deref(), Some("etag-2"));
        assert!(!loaded.range_supported);
    }
}
