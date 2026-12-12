//! Segmented downloads and torrents.

use crate::{ContainerId, DownloadId, TorrentId};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tokio::sync::broadcast;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadSpec {
    pub url: Url,
    pub dest: PathBuf,
    /// 8..=32 parallel range streams.
    pub streams: u8,
    pub headers: Vec<(String, String)>,
    pub expected_sha256: Option<String>,
    pub speed_limit_bps: Option<u64>,
    pub container: ContainerId,
    pub referer: Option<Url>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadStatus {
    Queued,
    Running,
    Paused,
    Verifying,
    Complete,
    Failed(String),
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamProgress {
    pub index: u8,
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    pub active: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub id: DownloadId,
    pub url: Url,
    pub file_name: String,
    pub status: DownloadStatus,
    pub total_bytes: Option<u64>,
    pub downloaded_bytes: u64,
    pub speed_bps: u64,
    pub eta_secs: Option<u64>,
    pub streams: Vec<StreamProgress>,
    pub error: Option<String>,
}

impl DownloadProgress {
    #[must_use]
    pub fn percent(&self) -> f32 {
        match self.total_bytes {
            Some(total) if total > 0 => (self.downloaded_bytes as f32 / total as f32) * 100.0,
            _ => 0.0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentSpec {
    /// `magnet:` URI or path to a `.torrent` file.
    pub source: String,
    pub dest: PathBuf,
    pub sequential: bool,
    /// Indices to download; empty means all.
    pub files: Vec<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TorrentProgress {
    pub id: TorrentId,
    pub name: String,
    pub status: DownloadStatus,
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub peers: u32,
    pub seeds: u32,
    pub speed_bps: u64,
    pub files: Vec<(String, u64, u64)>,
}

pub trait DownloadManager: Send + Sync {
    fn enqueue(&self, spec: DownloadSpec) -> Result<DownloadId, crate::DlError>;
    fn pause(&self, id: DownloadId) -> Result<(), crate::DlError>;
    fn resume(&self, id: DownloadId) -> Result<(), crate::DlError>;
    fn cancel(&self, id: DownloadId) -> Result<(), crate::DlError>;
    fn progress(&self, id: DownloadId) -> Option<DownloadProgress>;
    fn list(&self) -> Vec<DownloadProgress>;
    fn subscribe(&self) -> broadcast::Receiver<DownloadProgress>;
    fn set_speed_limit(&self, bps: Option<u64>);
}

pub trait TorrentEngine: Send + Sync {
    fn add(&self, spec: TorrentSpec) -> Result<TorrentId, crate::DlError>;
    fn pause(&self, id: TorrentId) -> Result<(), crate::DlError>;
    fn resume(&self, id: TorrentId) -> Result<(), crate::DlError>;
    fn remove(&self, id: TorrentId, delete_files: bool) -> Result<(), crate::DlError>;
    fn list(&self) -> Vec<TorrentProgress>;
    fn subscribe(&self) -> broadcast::Receiver<TorrentProgress>;
}
