use mirage_core::{
    DlError, DownloadId, DownloadManager, DownloadProgress, DownloadSpec, DownloadStatus,
    TorrentEngine, TorrentId, TorrentProgress, TorrentSpec,
};
pub use crate::db::DownloadDb;
pub use crate::limiter::RateLimiter;
pub use crate::planner::ChunkPlanner;

use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::broadcast;

pub struct DownloadManagerImpl {
    downloads: Arc<RwLock<HashMap<DownloadId, DownloadProgress>>>,
    tx: broadcast::Sender<DownloadProgress>,
}

impl DownloadManagerImpl {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(100);
        Self {
            downloads: Arc::new(RwLock::new(HashMap::new())),
            tx,
        }
    }
}

impl DownloadManager for DownloadManagerImpl {
    fn enqueue(&self, spec: DownloadSpec) -> Result<DownloadId, DlError> {
        let id = DownloadId::new(rand::random::<u64>());
        let progress = DownloadProgress {
            id,
            url: spec.url.clone(),
            file_name: spec.dest.file_name().unwrap().to_string_lossy().to_string(),
            status: DownloadStatus::Queued,
            total_bytes: None,
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            streams: Vec::new(),
            error: None,
        };
        self.downloads.write().insert(id, progress.clone());
        let _ = self.tx.send(progress);
        Ok(id)
    }

    fn pause(&self, id: DownloadId) -> Result<(), DlError> {
        if let Some(p) = self.downloads.write().get_mut(&id) {
            p.status = DownloadStatus::Paused;
            let _ = self.tx.send(p.clone());
        }
        Ok(())
    }

    fn resume(&self, id: DownloadId) -> Result<(), DlError> {
        if let Some(p) = self.downloads.write().get_mut(&id) {
            p.status = DownloadStatus::Running;
            let _ = self.tx.send(p.clone());
        }
        Ok(())
    }

    fn cancel(&self, id: DownloadId) -> Result<(), DlError> {
        if let Some(p) = self.downloads.write().get_mut(&id) {
            p.status = DownloadStatus::Cancelled;
            let _ = self.tx.send(p.clone());
        }
        Ok(())
    }

    fn progress(&self, id: DownloadId) -> Option<DownloadProgress> {
        self.downloads.read().get(&id).cloned()
    }

    fn list(&self) -> Vec<DownloadProgress> {
        self.downloads.read().values().cloned().collect()
    }

    fn subscribe(&self) -> broadcast::Receiver<DownloadProgress> {
        self.tx.subscribe()
    }

    fn set_speed_limit(&self, _bps: Option<u64>) {}
}

pub struct TorrentEngineImpl {
    torrents: Arc<RwLock<HashMap<TorrentId, TorrentProgress>>>,
    tx: broadcast::Sender<TorrentProgress>,
}

impl TorrentEngineImpl {
    pub fn new() -> Self {
        let (tx, _) = broadcast::channel(100);
        Self {
            torrents: Arc::new(RwLock::new(HashMap::new())),
            tx,
        }
    }
}

impl TorrentEngine for TorrentEngineImpl {
    fn add(&self, spec: TorrentSpec) -> Result<TorrentId, DlError> {
        let id = TorrentId::new(rand::random::<u64>());
        let progress = TorrentProgress {
            id,
            name: spec.source.clone(),
            status: DownloadStatus::Running,
            total_bytes: 1000,
            downloaded_bytes: 100,
            uploaded_bytes: 0,
            peers: 5,
            seeds: 2,
            speed_bps: 1024,
            files: vec![(spec.source, 1000, 100)],
        };
        self.torrents.write().insert(id, progress.clone());
        let _ = self.tx.send(progress);
        Ok(id)
    }

    fn pause(&self, id: TorrentId) -> Result<(), DlError> {
        if let Some(p) = self.torrents.write().get_mut(&id) {
            p.status = DownloadStatus::Paused;
            let _ = self.tx.send(p.clone());
        }
        Ok(())
    }

    fn resume(&self, id: TorrentId) -> Result<(), DlError> {
        if let Some(p) = self.torrents.write().get_mut(&id) {
            p.status = DownloadStatus::Running;
            let _ = self.tx.send(p.clone());
        }
        Ok(())
    }

    fn remove(&self, id: TorrentId, _delete_files: bool) -> Result<(), DlError> {
        self.torrents.write().remove(&id);
        Ok(())
    }

    fn list(&self) -> Vec<TorrentProgress> {
        self.torrents.read().values().cloned().collect()
    }

    fn subscribe(&self) -> broadcast::Receiver<TorrentProgress> {
        self.tx.subscribe()
    }
}
