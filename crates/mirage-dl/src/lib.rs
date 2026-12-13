//! `mirage-dl` — the segmented HTTP downloader and BitTorrent engine.
//!
//! * [`planner`] splits a known-length file into contiguous ranges and lets a
//!   finished stream steal work from the slowest one.
//! * [`db`] persists download rows and per-chunk progress in SQLite so a
//!   download survives a restart.
//! * [`limiter`] is a shared token bucket, one per download, so N streams
//!   cannot exceed the configured aggregate rate.
//! * [`http_downloader`] is the engine: probe, resume, N range streams,
//!   SHA-256 verification, progress on a broadcast channel.
//! * [`worker`] is the queue and the [`mirage_core::DownloadManager`] impl.
//! * [`torrent`] is the librqbit 9.1 engine and the
//!   [`mirage_core::TorrentEngine`] impl.
//! * [`DownloadService`] wires both halves together for the browser.

pub mod db;
pub mod http_downloader;
pub mod limiter;
pub mod planner;
pub mod torrent;
pub mod worker;

pub use db::{DownloadDb, DownloadRecord};
pub use http_downloader::{
    sha256_of_bytes, sha256_of_file_blocking, verify_sha256_bytes, HttpDownloader, RemoteInfo,
    StopSignal,
};
pub use limiter::RateLimiter;
pub use planner::{Chunk, ChunkPlanner, Steal, MAX_STREAMS, MIN_CHUNK_BYTES, MIN_STREAMS};
pub use torrent::TorrentEngineImpl;
pub use worker::{DownloadQueue, DEFAULT_MAX_CONCURRENT};

use mirage_core::DlError;
use std::path::Path;
use std::sync::Arc;

/// Both download halves, sharing one data directory.
pub struct DownloadService {
    downloads: Arc<DownloadQueue>,
    torrents: Arc<TorrentEngineImpl>,
}

impl DownloadService {
    /// Open (or create) the download state under `data_dir`.
    ///
    /// Interrupted HTTP downloads come back as `Paused`, ready to resume.
    /// Must be called inside a Tokio runtime.
    pub async fn new(data_dir: impl AsRef<Path>) -> Result<Self, DlError> {
        let dir = data_dir.as_ref();
        std::fs::create_dir_all(dir)?;
        let downloads = Arc::new(DownloadQueue::new(&dir.join("downloads.db"))?);
        let restored = downloads.restore_interrupted()?;
        if restored > 0 {
            tracing::info!(restored, "restored interrupted downloads");
        }
        let torrents = Arc::new(TorrentEngineImpl::new(dir.join("torrents")).await?);
        Ok(Self {
            downloads,
            torrents,
        })
    }

    #[must_use]
    pub fn downloads(&self) -> Arc<DownloadQueue> {
        Arc::clone(&self.downloads)
    }

    #[must_use]
    pub fn torrents(&self) -> Arc<TorrentEngineImpl> {
        Arc::clone(&self.torrents)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_surface_is_reexported() {
        // Compile-time check that the facade exposes the documented types.
        let _ = MIN_STREAMS;
        let _ = MAX_STREAMS;
        let _ = MIN_CHUNK_BYTES;
        let _ = DEFAULT_MAX_CONCURRENT;
        let _: fn(&[u8]) -> String = sha256_of_bytes;
        let _: fn(&[u8], &str) -> Result<(), DlError> = verify_sha256_bytes;
    }
}
