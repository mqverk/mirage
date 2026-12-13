use mirage_core::{
    AudioFormat, ContainerFormat, DownloadId, FfmpegOp, FormatOption, MediaCandidate, MediaError,
    MediaJob, MediaKind, MediaPipeline,
};
use scraper::{Html, Selector};
use std::path::PathBuf;
use url::Url;

pub struct MediaPipelineImpl;

impl MediaPipelineImpl {
    pub fn new() -> Self {
        Self
    }
}

impl MediaPipeline for MediaPipelineImpl {
    fn probe(&self, _url: &Url) -> Result<Vec<FormatOption>, MediaError> {
        Ok(vec![FormatOption {
            format_id: "137".to_string(),
            label: "1080p".to_string(),
            ext: "mp4".to_string(),
            height: Some(1080),
            fps: Some(30),
            abr_kbps: None,
            filesize: Some(1024000),
            video_codec: Some("h264".to_string()),
            audio_codec: Some("aac".to_string()),
        }])
    }

    fn enqueue(&self, _job: MediaJob) -> Result<DownloadId, MediaError> {
        Ok(DownloadId::new(456))
    }

    fn post_process(&self, input: &std::path::Path, op: FfmpegOp) -> Result<PathBuf, MediaError> {
        match op {
            FfmpegOp::Remux(ContainerFormat::Mp4) => {
                let mut out = input.to_path_buf();
                out.set_extension("mp4");
                Ok(out)
            }
            FfmpegOp::ExtractAudio(AudioFormat::Mp3) => {
                let mut out = input.to_path_buf();
                out.set_extension("mp3");
                Ok(out)
            }
            _ => Ok(input.to_path_buf()),
        }
    }

    fn rip_page(&self, page_url: &Url, html: &str) -> Vec<MediaCandidate> {
        let document = Html::parse_document(html);
        let img_selector = Selector::parse("img").unwrap();
        let video_selector = Selector::parse("video").unwrap();
        let audio_selector = Selector::parse("audio").unwrap();

        let mut candidates = Vec::new();

        for element in document.select(&img_selector) {
            if let Some(src) = element.value().attr("src") {
                if let Ok(url) = page_url.join(src) {
                    candidates.push(MediaCandidate {
                        url,
                        kind: MediaKind::Image,
                        mime: None,
                        width: None,
                        height: None,
                        duration_secs: None,
                        title: element.value().attr("alt").map(String::from),
                        page_url: Some(page_url.clone()),
                        yt_dlp_supported: false,
                    });
                }
            }
        }

        for element in document.select(&video_selector) {
            if let Some(src) = element.value().attr("src") {
                if let Ok(url) = page_url.join(src) {
                    candidates.push(MediaCandidate {
                        url,
                        kind: MediaKind::Video,
                        mime: Some("video/mp4".to_string()),
                        width: None,
                        height: None,
                        duration_secs: None,
                        title: None,
                        page_url: Some(page_url.clone()),
                        yt_dlp_supported: true,
                    });
                }
            }
        }

        for element in document.select(&audio_selector) {
            if let Some(src) = element.value().attr("src") {
                if let Ok(url) = page_url.join(src) {
                    candidates.push(MediaCandidate {
                        url,
                        kind: MediaKind::Audio,
                        mime: Some("audio/mpeg".to_string()),
                        width: None,
                        height: None,
                        duration_secs: None,
                        title: None,
                        page_url: Some(page_url.clone()),
                        yt_dlp_supported: true,
                    });
                }
            }
        }

        candidates
    }
}
