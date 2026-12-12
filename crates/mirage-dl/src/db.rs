use mirage_core::{DownloadId, DownloadStatus};
use rusqlite::{params, Connection, Result};
use std::path::{Path, PathBuf};
use url::Url;

pub struct DownloadDb {
    conn: Connection,
}

impl DownloadDb {
    pub fn new(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS downloads (
                id INTEGER PRIMARY KEY,
                url TEXT NOT NULL,
                dest TEXT NOT NULL,
                status TEXT NOT NULL,
                total_bytes INTEGER,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                sha256 TEXT
            )",
            [],
        )?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS chunks (
                download_id INTEGER,
                chunk_index INTEGER,
                start_offset INTEGER NOT NULL,
                end_offset INTEGER NOT NULL,
                downloaded INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (download_id, chunk_index),
                FOREIGN KEY (download_id) REFERENCES downloads(id) ON DELETE CASCADE
            )",
            [],
        )?;
        Ok(Self { conn })
    }

    pub fn save_download(
        &self,
        id: DownloadId,
        url: &Url,
        dest: &Path,
        status: DownloadStatus,
        total_bytes: Option<u64>,
        sha256: Option<&str>,
    ) -> Result<()> {
        let status_str = serde_json::to_string(&status).unwrap_or_else(|_| "Queued".to_string());
        self.conn.execute(
            "INSERT OR REPLACE INTO downloads (id, url, dest, status, total_bytes, sha256)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                id.raw(),
                url.as_str(),
                dest.to_string_lossy(),
                status_str,
                total_bytes,
                sha256,
            ],
        )?;
        Ok(())
    }

    pub fn update_status(&self, id: DownloadId, status: DownloadStatus) -> Result<()> {
        let status_str = serde_json::to_string(&status).unwrap_or_else(|_| "Queued".to_string());
        self.conn.execute(
            "UPDATE downloads SET status = ?1 WHERE id = ?2",
            params![status_str, id.raw()],
        )?;
        Ok(())
    }

    pub fn save_chunk(
        &self,
        download_id: DownloadId,
        index: u8,
        start: u64,
        end: u64,
        downloaded: u64,
    ) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO chunks (download_id, chunk_index, start_offset, end_offset, downloaded)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![download_id.raw(), index, start, end, downloaded],
        )?;
        Ok(())
    }

    pub fn get_chunks(&self, download_id: DownloadId) -> Result<Vec<(u8, u64, u64, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT chunk_index, start_offset, end_offset, downloaded FROM chunks WHERE download_id = ?1",
        )?;
        let rows = stmt.query_map(params![download_id.raw()], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
        let mut chunks = Vec::new();
        for row in rows {
            chunks.push(row?);
        }
        Ok(chunks)
    }

    pub fn delete_download(&self, id: DownloadId) -> Result<()> {
        self.conn.execute("DELETE FROM downloads WHERE id = ?1", params![id.raw()])?;
        Ok(())
    }
}
