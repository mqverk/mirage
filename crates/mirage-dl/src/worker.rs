//! The download queue: validation, global concurrency, pause/resume/cancel.
//!
//! [`DownloadQueue`] is the concrete [`mirage_core::DownloadManager`]. It owns
//! the SQLite state, hands work to [`HttpDownloader`] and keeps the in-memory
//! progress map that the UI reads.

use crate::db::{DownloadDb, DownloadRecord};
use crate::http_downloader::{HttpDownloader, StopSignal};
use crate::limiter::RateLimiter;
use crate::planner::{MAX_STREAMS, MIN_STREAMS};
use mirage_core::{
    ContainerId, DlError, DownloadId, DownloadManager, DownloadProgress, DownloadSpec,
    DownloadStatus,
};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{broadcast, watch, Semaphore};
use tokio::task::JoinHandle;

/// How many downloads may transfer at the same time by default.
pub const DEFAULT_MAX_CONCURRENT: usize = 3;

/// Streams used when a persisted download is restored without its original spec.
const RESTORE_STREAMS: u8 = 8;

struct Entry {
    spec: DownloadSpec,
    progress: DownloadProgress,
    stop: watch::Sender<StopSignal>,
    task: Option<JoinHandle<()>>,
    limiter: RateLimiter,
    /// Bumped on every resume so a stale task cannot touch this entry.
    generation: u64,
}

/// Queue of HTTP downloads with a global concurrency cap.
pub struct DownloadQueue {
    db: Arc<DownloadDb>,
    tx: broadcast::Sender<DownloadProgress>,
    entries: Arc<RwLock<HashMap<DownloadId, Entry>>>,
    permits: Arc<Semaphore>,
    next_id: AtomicU64,
    speed_limit: Arc<AtomicU64>,
    handle: tokio::runtime::Handle,
}

impl DownloadQueue {
    /// Open the queue on `db_path` with [`DEFAULT_MAX_CONCURRENT`] slots.
    ///
    /// Must be called from inside a Tokio runtime: downloads are spawned onto
    /// the current runtime.
    pub fn new(db_path: &Path) -> Result<Self, DlError> {
        Self::with_concurrency(db_path, DEFAULT_MAX_CONCURRENT)
    }

    pub fn with_concurrency(db_path: &Path, max_concurrent: usize) -> Result<Self, DlError> {
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            DlError::Http("DownloadQueue must be created inside a Tokio runtime".to_string())
        })?;
        let db = Arc::new(DownloadDb::open(db_path)?);
        let next_id = db.max_id()?.saturating_add(1).max(1);
        let (tx, _) = broadcast::channel(256);
        Ok(Self {
            db,
            tx,
            entries: Arc::new(RwLock::new(HashMap::new())),
            permits: Arc::new(Semaphore::new(max_concurrent.max(1))),
            next_id: AtomicU64::new(next_id),
            speed_limit: Arc::new(AtomicU64::new(0)),
            handle,
        })
    }

    #[must_use]
    pub fn db(&self) -> Arc<DownloadDb> {
        Arc::clone(&self.db)
    }

    /// Re-register downloads that were interrupted by a process restart.
    ///
    /// They come back as `Paused` with their persisted byte counts, ready for
    /// [`DownloadManager::resume`].
    pub fn restore_interrupted(&self) -> Result<usize, DlError> {
        let records = self.db.list()?;
        let mut restored = 0usize;
        for record in records {
            if matches!(
                record.status,
                DownloadStatus::Complete | DownloadStatus::Cancelled
            ) {
                continue;
            }
            let url = match url::Url::parse(&record.url) {
                Ok(url) => url,
                Err(err) => {
                    tracing::warn!(download = %record.id, error = %err, "skipping unrestorable download");
                    continue;
                }
            };
            let spec = DownloadSpec {
                url,
                dest: record.dest.clone(),
                streams: RESTORE_STREAMS,
                headers: Vec::new(),
                expected_sha256: record.sha256.clone(),
                speed_limit_bps: None,
                container: ContainerId::new(0),
                referer: None,
            };
            let progress = DownloadProgress {
                id: record.id,
                url: spec.url.clone(),
                file_name: spec
                    .dest
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| format!("download-{}", record.id.raw())),
                status: DownloadStatus::Paused,
                total_bytes: record.total_bytes,
                downloaded_bytes: 0,
                speed_bps: 0,
                eta_secs: None,
                streams: Vec::new(),
                error: None,
            };
            let (stop_tx, _) = watch::channel(StopSignal::Pause);
            let limiter = RateLimiter::new(None);
            self.db.update_status(record.id, &DownloadStatus::Paused)?;
            self.entries.write().insert(
                record.id,
                Entry {
                    spec,
                    progress,
                    stop: stop_tx,
                    task: None,
                    limiter,
                    generation: 0,
                },
            );
            restored += 1;
        }
        Ok(restored)
    }

    fn spawn_run(
        &self,
        id: DownloadId,
        spec: DownloadSpec,
        stop_rx: watch::Receiver<StopSignal>,
        limiter: RateLimiter,
        generation: u64,
    ) -> JoinHandle<()> {
        let db = Arc::clone(&self.db);
        let tx = self.tx.clone();
        let entries = Arc::clone(&self.entries);
        let permits = Arc::clone(&self.permits);

        self.handle.spawn(async move {
            // Wait for a global slot without blocking the runtime.
            let permit = match permits.acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => return,
            };

            // A pause or cancel may have arrived while we were queued.
            {
                let guard = entries.read();
                match guard.get(&id) {
                    Some(entry)
                        if entry.generation == generation
                            && !matches!(
                                entry.progress.status,
                                DownloadStatus::Paused | DownloadStatus::Cancelled
                            ) => {}
                    _ => return,
                }
            }

            let downloader = match HttpDownloader::new(
                id,
                spec,
                Arc::clone(&db),
                tx.clone(),
                stop_rx,
                limiter,
            ) {
                Ok(downloader) => downloader,
                Err(err) => {
                    let message = err.to_string();
                    let _ = db.update_status(id, &DownloadStatus::Failed(message.clone()));
                    publish_failure(&entries, &tx, id, message);
                    return;
                }
            };

            let status = downloader.run().await;
            drop(permit);

            // The downloader persists the discovered length; mirror it into the
            // in-memory progress so a finished download reports 100%.
            let persisted_total = db.load(id).ok().flatten().and_then(|r| r.total_bytes);

            let snapshot = {
                let mut guard = entries.write();
                match guard.get_mut(&id) {
                    Some(entry) => {
                        // A cancel or resume that landed after the run finished wins.
                        if entry.generation != generation
                            || entry.progress.status == DownloadStatus::Cancelled
                        {
                            None
                        } else {
                            entry.progress.status = status.clone();
                            entry.progress.speed_bps = 0;
                            entry.progress.eta_secs = None;
                            if entry.progress.total_bytes.is_none() {
                                entry.progress.total_bytes = persisted_total;
                            }
                            if status == DownloadStatus::Complete {
                                if let Some(total) = entry.progress.total_bytes {
                                    entry.progress.downloaded_bytes = total;
                                }
                            }
                            if let DownloadStatus::Failed(message) = &status {
                                entry.progress.error = Some(message.clone());
                            }
                            entry.task = None;
                            Some(entry.progress.clone())
                        }
                    }
                    None => None,
                }
            };
            if let Some(progress) = snapshot {
                let _ = tx.send(progress);
            }
        })
    }

    fn entry_error(id: DownloadId) -> DlError {
        DlError::Http(format!("download {id} is not known to this queue"))
    }
}

fn publish_failure(
    entries: &Arc<RwLock<HashMap<DownloadId, Entry>>>,
    tx: &broadcast::Sender<DownloadProgress>,
    id: DownloadId,
    message: String,
) {
    let snapshot = {
        let mut guard = entries.write();
        match guard.get_mut(&id) {
            Some(entry) => {
                entry.progress.status = DownloadStatus::Failed(message.clone());
                entry.progress.error = Some(message);
                entry.task = None;
                Some(entry.progress.clone())
            }
            None => None,
        }
    };
    if let Some(progress) = snapshot {
        let _ = tx.send(progress);
    }
}

impl DownloadManager for DownloadQueue {
    fn enqueue(&self, spec: DownloadSpec) -> Result<DownloadId, DlError> {
        if !(MIN_STREAMS..=MAX_STREAMS).contains(&spec.streams) {
            return Err(DlError::Http(format!(
                "streams must be {MIN_STREAMS}..={MAX_STREAMS}, got {}",
                spec.streams
            )));
        }
        if spec.dest.file_name().is_none() {
            return Err(DlError::Http(format!(
                "destination {} is not a file path",
                spec.dest.display()
            )));
        }

        let id = DownloadId::new(self.next_id.fetch_add(1, Ordering::Relaxed));
        let file_name = spec
            .dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("download-{}", id.raw()));

        let global_limit = match self.speed_limit.load(Ordering::Relaxed) {
            0 => None,
            bps => Some(bps),
        };
        let limiter = RateLimiter::new(spec.speed_limit_bps.or(global_limit));

        let record = DownloadRecord {
            id,
            url: spec.url.to_string(),
            dest: spec.dest.clone(),
            total_bytes: None,
            etag: None,
            last_modified: None,
            status: DownloadStatus::Queued,
            sha256: spec.expected_sha256.clone(),
            range_supported: true,
        };
        self.db.upsert_download(&record)?;

        let progress = DownloadProgress {
            id,
            url: spec.url.clone(),
            file_name,
            status: DownloadStatus::Queued,
            total_bytes: None,
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            streams: Vec::new(),
            error: None,
        };

        let (stop_tx, stop_rx) = watch::channel(StopSignal::Run);
        // Insert before spawning: the task reads this entry as its first act.
        self.entries.write().insert(
            id,
            Entry {
                spec: spec.clone(),
                progress: progress.clone(),
                stop: stop_tx,
                task: None,
                limiter: limiter.clone(),
                generation: 0,
            },
        );
        let task = self.spawn_run(id, spec, stop_rx, limiter, 0);
        if let Some(entry) = self.entries.write().get_mut(&id) {
            entry.task = Some(task);
        }
        let _ = self.tx.send(progress);
        Ok(id)
    }

    fn pause(&self, id: DownloadId) -> Result<(), DlError> {
        let snapshot = {
            let mut guard = self.entries.write();
            let entry = guard.get_mut(&id).ok_or_else(|| Self::entry_error(id))?;
            match entry.progress.status {
                DownloadStatus::Complete | DownloadStatus::Cancelled => {
                    return Err(DlError::Http(format!("download {id} has already finished")));
                }
                _ => {}
            }
            let _ = entry.stop.send(StopSignal::Pause);
            entry.progress.status = DownloadStatus::Paused;
            entry.progress.speed_bps = 0;
            entry.progress.eta_secs = None;
            entry.progress.clone()
        };
        self.db.update_status(id, &DownloadStatus::Paused)?;
        let _ = self.tx.send(snapshot);
        Ok(())
    }

    fn resume(&self, id: DownloadId) -> Result<(), DlError> {
        let (spec, limiter, progress) = {
            let mut guard = self.entries.write();
            let entry = guard.get_mut(&id).ok_or_else(|| Self::entry_error(id))?;
            match entry.progress.status {
                DownloadStatus::Paused | DownloadStatus::Failed(_) => {}
                DownloadStatus::Queued | DownloadStatus::Running => {
                    return Err(DlError::Http(format!("download {id} is already running")));
                }
                DownloadStatus::Complete | DownloadStatus::Cancelled => {
                    return Err(DlError::Http(format!("download {id} cannot be resumed")));
                }
                DownloadStatus::Verifying => {
                    return Err(DlError::Http(format!("download {id} is verifying")));
                }
            }
            let (stop_tx, stop_rx) = watch::channel(StopSignal::Run);
            entry.stop = stop_tx;
            entry.progress.status = DownloadStatus::Queued;
            entry.progress.error = None;
            entry.generation += 1;
            let generation = entry.generation;
            let spec = entry.spec.clone();
            let limiter = entry.limiter.clone();
            let progress = entry.progress.clone();
            let task = self.spawn_run(id, spec.clone(), stop_rx, limiter.clone(), generation);
            entry.task = Some(task);
            (spec, limiter, progress)
        };
        let _ = (spec, limiter);
        self.db.update_status(id, &DownloadStatus::Queued)?;
        let _ = self.tx.send(progress);
        Ok(())
    }

    fn cancel(&self, id: DownloadId) -> Result<(), DlError> {
        let snapshot = {
            let mut guard = self.entries.write();
            let entry = guard.get_mut(&id).ok_or_else(|| Self::entry_error(id))?;
            let _ = entry.stop.send(StopSignal::Cancel);
            if let Some(task) = entry.task.take() {
                task.abort();
            }
            entry.progress.status = DownloadStatus::Cancelled;
            entry.progress.speed_bps = 0;
            entry.progress.eta_secs = None;
            entry.progress.clone()
        };
        self.db.delete(id)?;
        let _ = self.tx.send(snapshot);
        Ok(())
    }

    fn progress(&self, id: DownloadId) -> Option<DownloadProgress> {
        self.entries.read().get(&id).map(|e| e.progress.clone())
    }

    fn list(&self) -> Vec<DownloadProgress> {
        let mut all: Vec<_> = self
            .entries
            .read()
            .values()
            .map(|e| e.progress.clone())
            .collect();
        all.sort_by_key(|p| p.id.raw());
        all
    }

    fn subscribe(&self) -> broadcast::Receiver<DownloadProgress> {
        self.tx.subscribe()
    }

    fn set_speed_limit(&self, bps: Option<u64>) {
        let value = bps.unwrap_or(0);
        self.speed_limit.store(value, Ordering::Relaxed);
        for entry in self.entries.read().values() {
            entry.limiter.set_rate(bps);
        }
    }
}

/// Convenience constructor for a queue rooted at `dir`.
pub fn open_queue(dir: &Path) -> Result<DownloadQueue, DlError> {
    let path: PathBuf = dir.join("downloads.db");
    DownloadQueue::new(&path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use url::Url;

    fn spec(streams: u8) -> DownloadSpec {
        DownloadSpec {
            url: Url::parse("http://127.0.0.1:1/never.bin").unwrap(),
            dest: PathBuf::from("/tmp/mirage-test/never.bin"),
            streams,
            headers: Vec::new(),
            expected_sha256: None,
            speed_limit_bps: None,
            container: ContainerId::new(1),
            referer: None,
        }
    }

    fn queue() -> (tempfile::TempDir, DownloadQueue) {
        let dir = tempfile::tempdir().unwrap();
        let queue = DownloadQueue::with_concurrency(&dir.path().join("q.db"), 1).unwrap();
        (dir, queue)
    }

    #[tokio::test]
    async fn enqueue_rejects_stream_counts_outside_8_to_32() {
        let (_dir, queue) = queue();
        assert!(queue.enqueue(spec(4)).is_err());
        assert!(queue.enqueue(spec(33)).is_err());
        assert!(queue.list().is_empty());
    }

    #[tokio::test]
    async fn enqueue_accepts_valid_spec_and_lists_it() {
        let (_dir, queue) = queue();
        let id = queue.enqueue(spec(8)).unwrap();
        let progress = queue.progress(id).expect("progress");
        assert_eq!(progress.id, id);
        assert_eq!(progress.file_name, "never.bin");
        assert_eq!(queue.list().len(), 1);
    }

    #[tokio::test]
    async fn pause_then_resume_transitions() {
        let (_dir, queue) = queue();
        let id = queue.enqueue(spec(8)).unwrap();
        queue.pause(id).unwrap();
        assert_eq!(queue.progress(id).unwrap().status, DownloadStatus::Paused);
        queue.resume(id).unwrap();
        let status = queue.progress(id).unwrap().status;
        assert!(matches!(
            status,
            DownloadStatus::Queued | DownloadStatus::Running | DownloadStatus::Failed(_)
        ));
    }

    #[tokio::test]
    async fn cancel_marks_cancelled_and_drops_persisted_state() {
        let (_dir, queue) = queue();
        let id = queue.enqueue(spec(8)).unwrap();
        queue.cancel(id).unwrap();
        assert_eq!(
            queue.progress(id).unwrap().status,
            DownloadStatus::Cancelled
        );
        assert!(queue.db().load(id).unwrap().is_none());
    }

    #[tokio::test]
    async fn unknown_ids_are_reported() {
        let (_dir, queue) = queue();
        let missing = DownloadId::new(999);
        assert!(queue.pause(missing).is_err());
        assert!(queue.resume(missing).is_err());
        assert!(queue.cancel(missing).is_err());
        assert!(queue.progress(missing).is_none());
    }

    #[tokio::test]
    async fn restore_interrupted_brings_back_paused_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("q.db");
        let id = {
            let queue = DownloadQueue::with_concurrency(&path, 1).unwrap();
            let id = queue.enqueue(spec(8)).unwrap();
            queue.pause(id).unwrap();
            id
        };
        let queue = DownloadQueue::with_concurrency(&path, 1).unwrap();
        assert_eq!(queue.restore_interrupted().unwrap(), 1);
        assert_eq!(queue.progress(id).unwrap().status, DownloadStatus::Paused);
    }
}
