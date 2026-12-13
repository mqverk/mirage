//! The BitTorrent engine, backed by librqbit 9.1.
//!
//! [`TorrentEngineImpl`] owns one librqbit [`Session`] rooted at a download
//! directory. Torrents are tracked by Mirage ids so the rest of the browser
//! never sees librqbit's `usize` handles.
//!
//! Sequential mode: librqbit 9.1 has no global "download in order" flag. It
//! does prioritise the pieces an active read stream is waiting on, so a
//! sequential torrent opens a stream on its first selected file and drains it
//! in the background. That is a real mechanism, not a flag we pretend to set.

use librqbit::api::TorrentIdOrHash;
use librqbit::{
    AddTorrent, AddTorrentOptions, ManagedTorrent, Session, TorrentStats, TorrentStatsState,
};

/// `librqbit::torrent_state` is private; the alias is public API in spirit.
type ManagedTorrentHandle = Arc<ManagedTorrent>;
use mirage_core::{
    DlError, DownloadStatus, TorrentEngine, TorrentId, TorrentProgress, TorrentSpec,
};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

/// How often live torrent progress is published.
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);

struct Tracked {
    /// `None` until librqbit has resolved the metadata and handed back a handle.
    handle: Option<ManagedTorrentHandle>,
    name: String,
    total_bytes: u64,
    files: Vec<(String, u64)>,
    error: Option<String>,
    paused: bool,
}

/// librqbit-backed [`TorrentEngine`].
pub struct TorrentEngineImpl {
    session: Arc<Session>,
    tx: broadcast::Sender<TorrentProgress>,
    torrents: Arc<RwLock<HashMap<TorrentId, Tracked>>>,
    next_id: AtomicU64,
    handle: tokio::runtime::Handle,
}

impl TorrentEngineImpl {
    /// Start a session rooted at `download_dir`.
    ///
    /// Must be called inside a Tokio runtime; the session starts a DHT node and
    /// a TCP listener, so this performs real network setup.
    pub async fn new(download_dir: PathBuf) -> Result<Self, DlError> {
        let handle = tokio::runtime::Handle::try_current().map_err(|_| {
            DlError::Torrent("TorrentEngineImpl must be created inside a Tokio runtime".to_string())
        })?;
        std::fs::create_dir_all(&download_dir)?;
        let session = Session::new(download_dir)
            .await
            .map_err(|e| DlError::Torrent(format!("librqbit session: {e}")))?;
        let (tx, _) = broadcast::channel(256);
        let engine = Self {
            session,
            tx,
            torrents: Arc::new(RwLock::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            handle,
        };
        engine.spawn_progress_loop();
        Ok(engine)
    }

    /// The underlying librqbit session, for callers that need streaming.
    #[must_use]
    pub fn session(&self) -> Arc<Session> {
        Arc::clone(&self.session)
    }

    fn spawn_progress_loop(&self) {
        let torrents = Arc::clone(&self.torrents);
        let tx = self.tx.clone();
        self.handle.spawn(async move {
            let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let snapshot: Vec<TorrentProgress> = {
                    let guard = torrents.read();
                    guard
                        .iter()
                        .map(|(id, tracked)| progress_of(*id, tracked))
                        .collect()
                };
                if snapshot.is_empty() {
                    continue;
                }
                for progress in snapshot {
                    let _ = tx.send(progress);
                }
            }
        });
    }

    fn unknown(id: TorrentId) -> DlError {
        DlError::Torrent(format!("torrent {id} is not known to this engine"))
    }
}

/// A torrent source must be a magnet link or an existing `.torrent` file.
fn validate_source(source: &str) -> Result<(), DlError> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return Err(DlError::Torrent("empty torrent source".to_string()));
    }
    if trimmed.starts_with("magnet:") {
        return Ok(());
    }
    if Path::new(trimmed).is_file() {
        return Ok(());
    }
    Err(DlError::Torrent(format!(
        "{trimmed} is neither a magnet link nor an existing .torrent file"
    )))
}

fn status_of(stats: &TorrentStats) -> DownloadStatus {
    match &stats.state {
        TorrentStatsState::Initializing { paused } => {
            if *paused {
                DownloadStatus::Paused
            } else {
                DownloadStatus::Queued
            }
        }
        TorrentStatsState::Paused => DownloadStatus::Paused,
        TorrentStatsState::Error => DownloadStatus::Failed(
            stats
                .error
                .clone()
                .unwrap_or_else(|| "torrent error".to_string()),
        ),
        TorrentStatsState::Live => {
            if stats.finished {
                DownloadStatus::Complete
            } else {
                DownloadStatus::Running
            }
        }
    }
}

fn progress_of(id: TorrentId, tracked: &Tracked) -> TorrentProgress {
    let Some(handle) = &tracked.handle else {
        return TorrentProgress {
            id,
            name: tracked.name.clone(),
            status: match &tracked.error {
                Some(message) => DownloadStatus::Failed(message.clone()),
                None => DownloadStatus::Queued,
            },
            total_bytes: tracked.total_bytes,
            downloaded_bytes: 0,
            uploaded_bytes: 0,
            peers: 0,
            seeds: 0,
            speed_bps: 0,
            files: tracked
                .files
                .iter()
                .map(|(name, len)| (name.clone(), *len, 0))
                .collect(),
        };
    };

    let stats = handle.stats();
    let (peers, seeds, speed_bps) = match &stats.live {
        Some(live) => (
            live.snapshot.peer_stats.live,
            live.snapshot.peer_stats.live_seeders,
            live.download_speed.as_bytes(),
        ),
        None => (0, 0, 0),
    };
    let files = tracked
        .files
        .iter()
        .enumerate()
        .map(|(index, (name, len))| {
            (
                name.clone(),
                *len,
                stats.file_progress.get(index).copied().unwrap_or(0),
            )
        })
        .collect();

    TorrentProgress {
        id,
        name: handle.name().unwrap_or_else(|| tracked.name.clone()),
        status: status_of(&stats),
        total_bytes: stats.total_bytes.max(tracked.total_bytes),
        downloaded_bytes: stats.progress_bytes,
        uploaded_bytes: stats.uploaded_bytes,
        peers,
        seeds,
        speed_bps,
        files,
    }
}

impl TorrentEngine for TorrentEngineImpl {
    fn add(&self, spec: TorrentSpec) -> Result<TorrentId, DlError> {
        validate_source(&spec.source)?;
        let id = TorrentId::new(self.next_id.fetch_add(1, Ordering::Relaxed));
        let name = Path::new(&spec.source)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| spec.source.clone());

        self.torrents.write().insert(
            id,
            Tracked {
                handle: None,
                name,
                total_bytes: 0,
                files: Vec::new(),
                error: None,
                paused: false,
            },
        );
        let _ = self.tx.send(progress_of(
            id,
            &self.torrents.read().get(&id).expect("just inserted"),
        ));

        let session = Arc::clone(&self.session);
        let torrents = Arc::clone(&self.torrents);
        let tx = self.tx.clone();
        let engine_handle = self.handle.clone();
        self.handle.spawn(async move {
            let add = if spec.source.starts_with("magnet:") {
                AddTorrent::from_url(spec.source.clone())
            } else {
                match AddTorrent::from_local_filename(&spec.source) {
                    Ok(add) => add,
                    Err(err) => {
                        record_failure(&torrents, &tx, id, format!("reading torrent file: {err}"));
                        return;
                    }
                }
            };

            let mut opts = AddTorrentOptions {
                overwrite: true,
                output_folder: Some(spec.dest.to_string_lossy().into_owned()),
                ..Default::default()
            };
            if !spec.files.is_empty() {
                opts.only_files = Some(spec.files.clone());
            }

            let response = match session.add_torrent(add, Some(opts)).await {
                Ok(response) => response,
                Err(err) => {
                    record_failure(&torrents, &tx, id, format!("librqbit: {err}"));
                    return;
                }
            };
            let Some(handle) = response.into_handle() else {
                record_failure(
                    &torrents,
                    &tx,
                    id,
                    "librqbit returned a list-only response".to_string(),
                );
                return;
            };

            let (name, total_bytes, files) = describe(&handle);
            let snapshot = {
                let mut guard = torrents.write();
                match guard.get_mut(&id) {
                    Some(tracked) => {
                        tracked.handle = Some(Arc::clone(&handle));
                        tracked.name = name;
                        tracked.total_bytes = total_bytes;
                        tracked.files = files;
                        tracked.error = None;
                        progress_of(id, tracked)
                    }
                    None => return,
                }
            };
            let _ = tx.send(snapshot);

            if spec.sequential {
                let first_file = spec.files.first().copied().unwrap_or(0);
                engine_handle.spawn(async move {
                    match Arc::clone(&handle).stream(first_file).await {
                        Ok(mut stream) => {
                            let mut sink = tokio::io::sink();
                            if let Err(err) = tokio::io::copy(&mut stream, &mut sink).await {
                                tracing::warn!(
                                    file = first_file,
                                    error = %err,
                                    "sequential drain stopped"
                                );
                            }
                        }
                        Err(err) => {
                            tracing::warn!(
                                file = first_file,
                                error = %err,
                                "cannot open sequential stream; torrent continues in rarest-first order"
                            );
                        }
                    }
                });
            }
        });

        Ok(id)
    }

    fn pause(&self, id: TorrentId) -> Result<(), DlError> {
        let handle = {
            let mut guard = self.torrents.write();
            let tracked = guard.get_mut(&id).ok_or_else(|| Self::unknown(id))?;
            tracked.paused = true;
            tracked.handle.clone()
        };
        let Some(handle) = handle else {
            return Err(DlError::Torrent(format!(
                "torrent {id} has not resolved its metadata yet"
            )));
        };
        let session = Arc::clone(&self.session);
        self.handle.spawn(async move {
            if let Err(err) = session.pause(&handle).await {
                tracing::warn!(error = %err, "failed to pause torrent");
            }
        });
        Ok(())
    }

    fn resume(&self, id: TorrentId) -> Result<(), DlError> {
        let handle = {
            let mut guard = self.torrents.write();
            let tracked = guard.get_mut(&id).ok_or_else(|| Self::unknown(id))?;
            tracked.paused = false;
            tracked.handle.clone()
        };
        let Some(handle) = handle else {
            return Err(DlError::Torrent(format!(
                "torrent {id} has not resolved its metadata yet"
            )));
        };
        let session = Arc::clone(&self.session);
        self.handle.spawn(async move {
            if let Err(err) = session.unpause(&handle).await {
                tracing::warn!(error = %err, "failed to resume torrent");
            }
        });
        Ok(())
    }

    fn remove(&self, id: TorrentId, delete_files: bool) -> Result<(), DlError> {
        let tracked = self
            .torrents
            .write()
            .remove(&id)
            .ok_or_else(|| Self::unknown(id))?;
        if let Some(handle) = tracked.handle {
            let session = Arc::clone(&self.session);
            self.handle.spawn(async move {
                if let Err(err) = session
                    .delete(TorrentIdOrHash::Id(handle.id()), delete_files)
                    .await
                {
                    tracing::warn!(error = %err, "failed to delete torrent");
                }
            });
        }
        Ok(())
    }

    fn list(&self) -> Vec<TorrentProgress> {
        let mut all: Vec<_> = self
            .torrents
            .read()
            .iter()
            .map(|(id, tracked)| progress_of(*id, tracked))
            .collect();
        all.sort_by_key(|p| p.id.raw());
        all
    }

    fn subscribe(&self) -> broadcast::Receiver<TorrentProgress> {
        self.tx.subscribe()
    }
}

fn describe(handle: &ManagedTorrentHandle) -> (String, u64, Vec<(String, u64)>) {
    let name = handle.name().unwrap_or_else(|| "torrent".to_string());
    let metadata = handle.metadata.load();
    let Some(metadata) = metadata.as_ref() else {
        return (name, 0, Vec::new());
    };
    let files = metadata
        .file_infos
        .iter()
        .map(|info| {
            (
                info.relative_filename.to_string_lossy().into_owned(),
                info.len,
            )
        })
        .collect::<Vec<_>>();
    let total = metadata.file_infos.iter().map(|info| info.len).sum::<u64>();
    (name, total, files)
}

fn record_failure(
    torrents: &Arc<RwLock<HashMap<TorrentId, Tracked>>>,
    tx: &broadcast::Sender<TorrentProgress>,
    id: TorrentId,
    message: String,
) {
    let snapshot = {
        let mut guard = torrents.write();
        match guard.get_mut(&id) {
            Some(tracked) => {
                tracked.error = Some(message);
                progress_of(id, tracked)
            }
            None => return,
        }
    };
    let _ = tx.send(snapshot);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_unknown_sources() {
        assert!(validate_source("").is_err());
        assert!(validate_source("   ").is_err());
        assert!(validate_source("/nonexistent/file.torrent").is_err());
        assert!(validate_source("https://example.test/file.torrent").is_err());
    }

    #[test]
    fn accepts_magnet_links_and_existing_files() {
        assert!(
            validate_source("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567").is_ok()
        );
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.torrent");
        std::fs::write(&path, b"d4:infod4:name1:xe").unwrap();
        assert!(validate_source(path.to_str().unwrap()).is_ok());
    }

    fn stats(state: TorrentStatsState) -> TorrentStats {
        TorrentStats {
            state,
            file_progress: Vec::new(),
            error: None,
            progress_bytes: 0,
            uploaded_bytes: 0,
            total_bytes: 0,
            finished: false,
            live: None,
        }
    }

    #[test]
    fn status_mapping_covers_every_state() {
        assert_eq!(
            status_of(&stats(TorrentStatsState::Live)),
            DownloadStatus::Running
        );

        let mut finished = stats(TorrentStatsState::Live);
        finished.finished = true;
        assert_eq!(status_of(&finished), DownloadStatus::Complete);

        assert_eq!(
            status_of(&stats(TorrentStatsState::Paused)),
            DownloadStatus::Paused
        );

        let mut error = stats(TorrentStatsState::Error);
        error.error = Some("boom".to_string());
        assert_eq!(
            status_of(&error),
            DownloadStatus::Failed("boom".to_string())
        );

        assert_eq!(
            status_of(&stats(TorrentStatsState::Initializing { paused: true })),
            DownloadStatus::Paused
        );
        assert_eq!(
            status_of(&stats(TorrentStatsState::Initializing { paused: false })),
            DownloadStatus::Queued
        );
    }
}
