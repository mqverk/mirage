//! Error types, one per subsystem so callers can match precisely.

use crate::TabId;

#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("tab {0} not found")]
    TabNotFound(TabId),
    #[error("invalid url: {0}")]
    InvalidUrl(String),
    #[error("engine backend failure: {0}")]
    Backend(String),
    #[error("engine is shut down")]
    Shutdown,
}

#[derive(Debug, thiserror::Error)]
pub enum NetError {
    #[error("tor bootstrap failed: {0}")]
    TorBootstrap(String),
    #[error("circuit rotation failed: {0}")]
    Rotation(String),
    #[error("vpn error: {0}")]
    Vpn(String),
    #[error("dns error: {0}")]
    Dns(String),
    #[error("kill switch engaged: network blocked")]
    KillSwitch,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum PrivacyError {
    #[error("filter list parse error: {0}")]
    ListParse(String),
    #[error("invalid rule: {0}")]
    InvalidRule(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum DlError {
    #[error("http error: {0}")]
    Http(String),
    #[error("server does not support range requests")]
    NoRangeSupport,
    #[error("checksum mismatch: expected {expected}, got {actual}")]
    Checksum { expected: String, actual: String },
    #[error("torrent error: {0}")]
    Torrent(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error("yt-dlp not available: {0}")]
    YtDlpMissing(String),
    #[error("ffmpeg not available: {0}")]
    FfmpegMissing(String),
    #[error("probe failed: {0}")]
    Probe(String),
    #[error("process failed: {0}")]
    Process(String),
}

#[derive(Debug, thiserror::Error)]
pub enum VaultError {
    #[error("vault is locked")]
    Locked,
    #[error("wrong password or corrupted vault")]
    BadPassword,
    #[error("crypto failure: {0}")]
    Crypto(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Debug, thiserror::Error)]
pub enum ProfileError {
    #[error("container {0} not found")]
    ContainerNotFound(crate::ContainerId),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}
