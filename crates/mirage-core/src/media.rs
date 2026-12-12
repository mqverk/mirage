//! Media sniffing, yt-dlp format selection and FFmpeg post-processing.

use crate::DownloadId;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MediaKind {
    Video,
    Audio,
    Hls,
    Dash,
    Image,
    Pdf,
    Torrent,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaCandidate {
    pub url: Url,
    pub kind: MediaKind,
    pub mime: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub duration_secs: Option<u64>,
    pub title: Option<String>,
    pub page_url: Option<Url>,
    /// True when yt-dlp reports support for this URL.
    pub yt_dlp_supported: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FormatOption {
    pub format_id: String,
    pub label: String,
    pub ext: String,
    pub height: Option<u32>,
    pub fps: Option<u32>,
    pub abr_kbps: Option<u32>,
    pub filesize: Option<u64>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaJob {
    pub url: Url,
    pub format_id: String,
    pub output_dir: PathBuf,
    pub subtitles: bool,
    pub sponsorblock: bool,
    pub embed_metadata: bool,
    pub playlist: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerFormat {
    Mp4,
    Mkv,
    WebM,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    Flac,
    Opus,
    Mp3,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FfmpegOp {
    Remux(ContainerFormat),
    ExtractAudio(AudioFormat),
    Trim {
        start_ms: u64,
        end_ms: Option<u64>,
    },
    Compress {
        target_mb: u32,
    },
    ToGif {
        fps: u8,
        width: u32,
    },
    ToWebp {
        fps: u8,
        width: u32,
    },
}

pub trait MediaPipeline: Send + Sync {
    fn probe(&self, url: &Url) -> Result<Vec<FormatOption>, crate::MediaError>;
    fn enqueue(&self, job: MediaJob) -> Result<DownloadId, crate::MediaError>;
    fn post_process(
        &self,
        input: &std::path::Path,
        op: FfmpegOp,
    ) -> Result<PathBuf, crate::MediaError>;
    /// Batch-extract assets from a page's DOM (images/video/audio/pdf).
    fn rip_page(&self, page_url: &Url, html: &str) -> Vec<MediaCandidate>;
}
