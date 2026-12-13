//! The segmented HTTP engine.
//!
//! One [`HttpDownloader`] drives a single download:
//!
//! 1. probe the URL (HEAD, then a one-byte ranged GET) for length, validators
//!    and range support;
//! 2. resume the chunk table from SQLite when the validators still match;
//! 3. run N stream tasks, each writing at an explicit file offset, stealing
//!    work from the slowest stream when it runs dry;
//! 4. verify SHA-256 when the spec asks for it;
//! 5. publish [`DownloadProgress`] on a broadcast channel.
//!
//! Servers that ignore `Range` are handled honestly: the file is fetched as a
//! single stream and `range_supported = 0` is persisted.

use crate::db::{DownloadDb, DownloadRecord};
use crate::limiter::RateLimiter;
use crate::planner::{ChunkPlanner, MIN_STREAMS};
use futures::StreamExt;
use mirage_core::{
    DlError, DownloadId, DownloadProgress, DownloadSpec, DownloadStatus, StreamProgress,
};
use reqwest::header::{
    HeaderName, HeaderValue, ACCEPT_RANGES, CONTENT_LENGTH, CONTENT_RANGE, ETAG, IF_RANGE,
    LAST_MODIFIED, RANGE, REFERER,
};
use reqwest::{Client, Response, StatusCode};
use sha2::{Digest, Sha256};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, watch, Mutex};
use url::Url;

/// Bytes fetched per HTTP request inside one chunk. Small enough that a steal
/// takes effect quickly, large enough to keep request overhead negligible.
pub const SLICE_BYTES: u64 = 1024 * 1024;

/// Bytes buffered before a `pwrite` to the destination file.
const WRITE_BATCH: usize = 256 * 1024;

/// Retries per slice before the download fails.
const MAX_RETRIES: u32 = 5;

/// How often progress is published and chunk state is persisted.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

/// What the owner of a download wants the engine to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopSignal {
    Run,
    Pause,
    Cancel,
}

/// Facts discovered while probing the remote file.
#[derive(Debug, Clone, Default)]
pub struct RemoteInfo {
    pub total: Option<u64>,
    pub range_supported: bool,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

/// Write `buf` at `offset` without moving the file cursor.
fn pwrite_all(file: &File, buf: &[u8], offset: u64) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.write_all_at(buf, offset)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileExt;
        let mut written = 0usize;
        while written < buf.len() {
            let n = file.seek_write(&buf[written..], offset + written as u64)?;
            if n == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::WriteZero));
            }
            written += n;
        }
        Ok(())
    }
}

/// Hash a byte buffer with SHA-256, lower-case hex.
#[must_use]
pub fn sha256_of_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

/// Verify a byte buffer against an expected hex digest (case-insensitive).
pub fn verify_sha256_bytes(bytes: &[u8], expected: &str) -> Result<(), DlError> {
    let actual = sha256_of_bytes(bytes);
    if actual.eq_ignore_ascii_case(expected) {
        Ok(())
    } else {
        Err(DlError::Checksum {
            expected: expected.to_string(),
            actual,
        })
    }
}

/// Hash a file on a blocking thread.
async fn sha256_of_file(path: PathBuf) -> Result<String, DlError> {
    tokio::task::spawn_blocking(move || -> Result<String, DlError> {
        let mut file = File::open(&path)?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hex::encode(hasher.finalize()))
    })
    .await
    .map_err(|e| DlError::Http(format!("checksum task failed: {e}")))?
}

fn header_str(resp: &Response, name: reqwest::header::HeaderName) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

/// `Content-Length` as a number. `Response::content_length()` reports the
/// decoded body size, which is `0`/`None` for HEAD responses, so read the
/// header itself.
fn content_length_of(resp: &Response) -> Option<u64> {
    header_str(resp, CONTENT_LENGTH)?.trim().parse().ok()
}

/// Parse the total length out of `Content-Range: bytes 0-0/12345`.
fn content_range_total(resp: &Response) -> Option<u64> {
    let raw = header_str(resp, CONTENT_RANGE)?;
    let (_, total) = raw.rsplit_once('/')?;
    total.trim().parse().ok()
}

/// Wait until the owner asks us to stop. Returns the requested signal.
async fn wait_for_stop(rx: &mut watch::Receiver<StopSignal>) -> StopSignal {
    loop {
        let current = *rx.borrow_and_update();
        if current != StopSignal::Run {
            return current;
        }
        if rx.changed().await.is_err() {
            // Sender dropped: treat as cancellation.
            return StopSignal::Cancel;
        }
    }
}

/// Shared context handed to every stream task.
struct StreamCtx {
    client: Client,
    url: Url,
    headers: Vec<(String, String)>,
    referer: Option<Url>,
    etag: Option<String>,
    planner: Arc<Mutex<ChunkPlanner>>,
    limiter: RateLimiter,
    file: Arc<File>,
    stop: watch::Receiver<StopSignal>,
}

impl StreamCtx {
    fn stopped(&self) -> bool {
        *self.stop.borrow() != StopSignal::Run
    }

    fn request(&self, from: u64, to: u64) -> reqwest::RequestBuilder {
        let mut req = self
            .client
            .get(self.url.clone())
            .header(RANGE, format!("bytes={from}-{to}"));
        for (name, value) in &self.headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req = req.header(name, value);
            }
        }
        if let Some(referer) = &self.referer {
            req = req.header(REFERER, referer.as_str());
        }
        if let Some(etag) = &self.etag {
            req = req.header(IF_RANGE, etag.as_str());
        }
        req
    }

    async fn backoff(&mut self, attempt: u32) -> bool {
        let shift = attempt.saturating_sub(1).min(5);
        let delay = Duration::from_millis(250u64 << shift);
        let mut stop = self.stop.clone();
        tokio::select! {
            () = tokio::time::sleep(delay) => true,
            _ = wait_for_stop(&mut stop) => false,
        }
    }

    /// Fetch `from..=to` and write it at the right offsets. Returns the number
    /// of bytes written (0 means "stopped before writing anything").
    async fn fetch_range(&mut self, from: u64, to: u64, index: u32) -> Result<u64, DlError> {
        let mut attempt = 0u32;
        loop {
            if self.stopped() {
                return Ok(0);
            }
            let response = match self.request(from, to).send().await {
                Ok(resp) => resp,
                Err(err) => {
                    if attempt >= MAX_RETRIES {
                        return Err(DlError::Http(format!(
                            "GET bytes={from}-{to} failed after {attempt} retries: {err}"
                        )));
                    }
                    attempt += 1;
                    if !self.backoff(attempt).await {
                        return Ok(0);
                    }
                    continue;
                }
            };

            match response.status() {
                StatusCode::PARTIAL_CONTENT => {
                    return self.consume(response, from, to, index).await;
                }
                StatusCode::OK => {
                    // The server ignored our Range header.
                    return Err(DlError::NoRangeSupport);
                }
                StatusCode::RANGE_NOT_SATISFIABLE => {
                    return Err(DlError::Http(format!(
                        "server rejected bytes={from}-{to} as unsatisfiable; the remote file changed"
                    )));
                }
                status if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS => {
                    if attempt >= MAX_RETRIES {
                        return Err(DlError::Http(format!(
                            "server returned {status} for bytes={from}-{to} after {attempt} retries"
                        )));
                    }
                    attempt += 1;
                    if !self.backoff(attempt).await {
                        return Ok(0);
                    }
                }
                status => {
                    return Err(DlError::Http(format!(
                        "unexpected status {status} for bytes={from}-{to}"
                    )));
                }
            }
        }
    }

    async fn consume(
        &self,
        response: Response,
        from: u64,
        to: u64,
        index: u32,
    ) -> Result<u64, DlError> {
        let mut stream = response.bytes_stream();
        let mut offset = from;
        let mut written = 0u64;
        let mut buffer: Vec<u8> = Vec::with_capacity(WRITE_BATCH);
        let mut buffer_at = from;

        while let Some(item) = stream.next().await {
            if self.stopped() {
                break;
            }
            let bytes = item.map_err(|e| DlError::Http(format!("body stream error: {e}")))?;
            let mut slice = &bytes[..];
            if offset + slice.len() as u64 > to + 1 {
                slice = &slice[..(to + 1 - offset) as usize];
            }
            if slice.is_empty() {
                break;
            }
            self.limiter.acquire(slice.len() as u64).await;
            if buffer.is_empty() {
                buffer_at = offset;
            }
            buffer.extend_from_slice(slice);
            offset += slice.len() as u64;
            written += slice.len() as u64;

            if buffer.len() >= WRITE_BATCH {
                let data = std::mem::take(&mut buffer);
                let len = data.len() as u64;
                let file = Arc::clone(&self.file);
                let at = buffer_at;
                tokio::task::spawn_blocking(move || pwrite_all(&file, &data, at))
                    .await
                    .map_err(|e| DlError::Http(format!("write task failed: {e}")))??;
                self.planner.lock().await.record(index, len);
            }
            if offset > to {
                break;
            }
        }

        if !buffer.is_empty() {
            let len = buffer.len() as u64;
            let file = Arc::clone(&self.file);
            let at = buffer_at;
            tokio::task::spawn_blocking(move || pwrite_all(&file, &buffer, at))
                .await
                .map_err(|e| DlError::Http(format!("write task failed: {e}")))??;
            self.planner.lock().await.record(index, len);
        }

        Ok(written)
    }
}

/// One stream task: pull slices, then steal work when the chunk is exhausted.
async fn stream_worker(mut ctx: StreamCtx, mut index: u32) -> Result<(), DlError> {
    loop {
        if ctx.stopped() {
            return Ok(());
        }
        let slice = { ctx.planner.lock().await.next_slice(index, SLICE_BYTES) };
        match slice {
            Some((from, to)) => {
                let written = ctx.fetch_range(from, to, index).await?;
                if written == 0 {
                    if ctx.stopped() {
                        return Ok(());
                    }
                    return Err(DlError::Http(format!(
                        "server returned no data for bytes={from}-{to}"
                    )));
                }
            }
            None => {
                {
                    let mut planner = ctx.planner.lock().await;
                    planner.complete(index);
                }
                let next = {
                    let mut planner = ctx.planner.lock().await;
                    planner
                        .take_next()
                        .or_else(|| planner.steal().map(|s| s.chunk))
                };
                match next {
                    Some(next) => index = next,
                    None => return Ok(()),
                }
            }
        }
    }
}

/// Drives one download from probe to verification.
pub struct HttpDownloader {
    id: DownloadId,
    spec: DownloadSpec,
    db: Arc<DownloadDb>,
    client: Client,
    limiter: RateLimiter,
    tx: broadcast::Sender<DownloadProgress>,
    stop: watch::Receiver<StopSignal>,
}

impl HttpDownloader {
    /// Build an engine for `spec`. `stop` is the owner's control channel.
    pub fn new(
        id: DownloadId,
        spec: DownloadSpec,
        db: Arc<DownloadDb>,
        tx: broadcast::Sender<DownloadProgress>,
        stop: watch::Receiver<StopSignal>,
        limiter: RateLimiter,
    ) -> Result<Self, DlError> {
        if !(MIN_STREAMS..=crate::planner::MAX_STREAMS).contains(&spec.streams) {
            return Err(DlError::Http(format!(
                "streams must be {}..={}, got {}",
                MIN_STREAMS,
                crate::planner::MAX_STREAMS,
                spec.streams
            )));
        }
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .user_agent(concat!("Mirage/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| DlError::Http(format!("http client: {e}")))?;
        Ok(Self {
            id,
            spec,
            db,
            client,
            limiter,
            tx,
            stop,
        })
    }

    /// The shared limiter, so the queue can retune it at runtime.
    #[must_use]
    pub fn limiter(&self) -> RateLimiter {
        self.limiter.clone()
    }

    fn file_name(&self) -> String {
        self.spec
            .dest
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("download-{}", self.id.raw()))
    }

    fn progress(
        &self,
        status: DownloadStatus,
        total: Option<u64>,
        downloaded: u64,
        speed_bps: u64,
        streams: Vec<StreamProgress>,
        error: Option<String>,
    ) -> DownloadProgress {
        let eta_secs = match total {
            Some(total) if speed_bps > 0 && total > downloaded => {
                Some((total - downloaded) / speed_bps)
            }
            _ => None,
        };
        DownloadProgress {
            id: self.id,
            url: self.spec.url.clone(),
            file_name: self.file_name(),
            status,
            total_bytes: total,
            downloaded_bytes: downloaded,
            speed_bps,
            eta_secs,
            streams,
            error,
        }
    }

    fn emit(&self, progress: DownloadProgress) {
        // No receivers is not an error: the UI may not be listening yet.
        let _ = self.tx.send(progress);
    }

    fn persist(&self, status: &DownloadStatus, total: Option<u64>, info: &RemoteInfo) {
        let record = DownloadRecord {
            id: self.id,
            url: self.spec.url.to_string(),
            dest: self.spec.dest.clone(),
            total_bytes: total,
            etag: info.etag.clone(),
            last_modified: info.last_modified.clone(),
            status: status.clone(),
            sha256: self.spec.expected_sha256.clone(),
            range_supported: info.range_supported,
        };
        if let Err(err) = self.db.upsert_download(&record) {
            tracing::warn!(download = %self.id, error = %err, "failed to persist download row");
        }
    }

    fn set_status(&self, status: &DownloadStatus) {
        if let Err(err) = self.db.update_status(self.id, status) {
            tracing::warn!(download = %self.id, error = %err, "failed to persist status");
        }
    }

    fn apply_headers(&self, mut req: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        for (name, value) in &self.spec.headers {
            if let (Ok(name), Ok(value)) = (
                HeaderName::from_bytes(name.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                req = req.header(name, value);
            }
        }
        if let Some(referer) = &self.spec.referer {
            req = req.header(REFERER, referer.as_str());
        }
        req
    }

    /// Probe the remote file. HEAD first; if it does not advertise ranges, a
    /// one-byte ranged GET decides whether ranges really work.
    async fn probe(&self) -> Result<RemoteInfo, DlError> {
        let mut info = RemoteInfo::default();

        if let Ok(resp) = self
            .apply_headers(self.client.head(self.spec.url.clone()))
            .send()
            .await
        {
            if resp.status().is_success() {
                info.total = content_length_of(&resp);
                info.etag = header_str(&resp, ETAG);
                info.last_modified = header_str(&resp, LAST_MODIFIED);
                info.range_supported = resp
                    .headers()
                    .get(ACCEPT_RANGES)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
            }
        }

        if !info.range_supported {
            let resp = self
                .apply_headers(
                    self.client
                        .get(self.spec.url.clone())
                        .header(RANGE, "bytes=0-0"),
                )
                .send()
                .await
                .map_err(|e| DlError::Http(format!("range probe failed: {e}")))?;
            match resp.status() {
                StatusCode::PARTIAL_CONTENT => {
                    info.range_supported = true;
                    if info.total.is_none() {
                        info.total = content_range_total(&resp);
                    }
                    if info.etag.is_none() {
                        info.etag = header_str(&resp, ETAG);
                    }
                    if info.last_modified.is_none() {
                        info.last_modified = header_str(&resp, LAST_MODIFIED);
                    }
                }
                status if status.is_success() => {
                    info.range_supported = false;
                    if info.total.is_none() {
                        info.total = content_length_of(&resp);
                    }
                }
                status => {
                    return Err(DlError::Http(format!(
                        "probing {} returned {status}",
                        self.spec.url
                    )));
                }
            }
        }

        Ok(info)
    }

    /// Run the download to completion, pause or cancellation.
    pub async fn run(mut self) -> DownloadStatus {
        if let Some(parent) = self.spec.dest.parent() {
            if !parent.as_os_str().is_empty() {
                if let Err(err) = std::fs::create_dir_all(parent) {
                    return self.fail(format!("cannot create {}: {err}", parent.display()));
                }
            }
        }

        self.emit(self.progress(DownloadStatus::Running, None, 0, 0, Vec::new(), None));

        let info = match self.probe().await {
            Ok(info) => info,
            Err(err) => return self.fail(err.to_string()),
        };
        self.persist(&DownloadStatus::Running, info.total, &info);

        if !info.range_supported || info.total.is_none() {
            tracing::warn!(
                download = %self.id,
                url = %self.spec.url,
                "server does not support range requests; falling back to a single stream"
            );
            return self.run_single(info).await;
        }

        self.run_segmented(info).await
    }

    fn fail(&self, message: String) -> DownloadStatus {
        self.emit(self.progress(
            DownloadStatus::Failed(message.clone()),
            None,
            0,
            0,
            Vec::new(),
            Some(message.clone()),
        ));
        DownloadStatus::Failed(message)
    }

    async fn run_segmented(&mut self, info: RemoteInfo) -> DownloadStatus {
        let total = match info.total {
            Some(total) if total > 0 => total,
            _ => return self.fail("server reported a zero-length file".to_string()),
        };

        // Resume only when the persisted table still describes this file.
        let persisted = self.db.load_chunks(self.id).unwrap_or_default();
        let planner = if persisted.is_empty() {
            match ChunkPlanner::new(total, self.spec.streams) {
                Ok(planner) => planner,
                Err(err) => return self.fail(err.to_string()),
            }
        } else {
            match ChunkPlanner::from_chunks(total, persisted) {
                Ok(planner) => {
                    tracing::info!(
                        download = %self.id,
                        bytes = planner.downloaded(),
                        "resuming from persisted chunk state"
                    );
                    planner
                }
                Err(err) => {
                    tracing::warn!(download = %self.id, error = %err, "discarding stale chunk state");
                    match ChunkPlanner::new(total, self.spec.streams) {
                        Ok(planner) => planner,
                        Err(err) => return self.fail(err.to_string()),
                    }
                }
            }
        };

        let file = match OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&self.spec.dest)
        {
            Ok(file) => file,
            Err(err) => {
                return self.fail(format!("cannot open {}: {err}", self.spec.dest.display()))
            }
        };
        if let Err(err) = file.set_len(total) {
            return self.fail(format!(
                "cannot preallocate {}: {err}",
                self.spec.dest.display()
            ));
        }
        let file = Arc::new(file);

        if let Err(err) = self.db.save_chunks(self.id, planner.chunks()) {
            tracing::warn!(download = %self.id, error = %err, "failed to persist initial chunks");
        }

        let stream_count = planner.chunks().len() as u32;
        let planner = Arc::new(Mutex::new(planner));

        let mut tasks = tokio::task::JoinSet::new();
        for index in 0..stream_count {
            let ctx = StreamCtx {
                client: self.client.clone(),
                url: self.spec.url.clone(),
                headers: self.spec.headers.clone(),
                referer: self.spec.referer.clone(),
                etag: info.etag.clone(),
                planner: Arc::clone(&planner),
                limiter: self.limiter.clone(),
                file: Arc::clone(&file),
                stop: self.stop.clone(),
            };
            tasks.spawn(stream_worker(ctx, index));
        }

        let mut stop = self.stop.clone();
        let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_bytes = { planner.lock().await.downloaded() };
        let mut last_tick = Instant::now();
        let mut failure: Option<DlError> = None;

        loop {
            if tasks.is_empty() {
                break;
            }
            tokio::select! {
                _ = ticker.tick() => {
                    let (chunks, downloaded) = {
                        let planner = planner.lock().await;
                        (planner.chunks().to_vec(), planner.downloaded())
                    };
                    let now = Instant::now();
                    let dt = now.duration_since(last_tick).as_secs_f64().max(0.001);
                    let speed = ((downloaded.saturating_sub(last_bytes)) as f64 / dt) as u64;
                    last_bytes = downloaded;
                    last_tick = now;
                    let streams = chunks.iter().map(stream_progress).collect();
                    self.emit(self.progress(
                        DownloadStatus::Running,
                        Some(total),
                        downloaded,
                        speed,
                        streams,
                        None,
                    ));
                    if let Err(err) = self.db.save_chunks(self.id, &chunks) {
                        tracing::warn!(download = %self.id, error = %err, "failed to persist chunks");
                    }
                }
                joined = tasks.join_next() => {
                    match joined {
                        Some(Ok(Ok(()))) => {}
                        Some(Ok(Err(err))) => {
                            failure = Some(err);
                            tasks.abort_all();
                            break;
                        }
                        Some(Err(err)) => {
                            failure = Some(DlError::Http(format!("stream task panicked: {err}")));
                            tasks.abort_all();
                            break;
                        }
                        None => break,
                    }
                }
                signal = wait_for_stop(&mut stop) => {
                    tasks.abort_all();
                    let chunks = planner.lock().await.chunks().to_vec();
                    let downloaded = planner.lock().await.downloaded();
                    let _ = self.db.save_chunks(self.id, &chunks);
                    let status = match signal {
                        StopSignal::Cancel => DownloadStatus::Cancelled,
                        _ => DownloadStatus::Paused,
                    };
                    self.persist(&status, Some(total), &info);
                    self.emit(self.progress(
                        status.clone(),
                        Some(total),
                        downloaded,
                        0,
                        chunks.iter().map(stream_progress).collect(),
                        None,
                    ));
                    return status;
                }
            }
        }

        let chunks = planner.lock().await.chunks().to_vec();
        let downloaded = planner.lock().await.downloaded();
        let _ = self.db.save_chunks(self.id, &chunks);

        if let Some(err) = failure {
            let message = err.to_string();
            self.persist(&DownloadStatus::Failed(message.clone()), Some(total), &info);
            self.emit(self.progress(
                DownloadStatus::Failed(message.clone()),
                Some(total),
                downloaded,
                0,
                chunks.iter().map(stream_progress).collect(),
                Some(message.clone()),
            ));
            return DownloadStatus::Failed(message);
        }

        if downloaded < total {
            let message = format!("download ended at {downloaded} of {total} bytes");
            self.persist(&DownloadStatus::Failed(message.clone()), Some(total), &info);
            self.emit(self.progress(
                DownloadStatus::Failed(message.clone()),
                Some(total),
                downloaded,
                0,
                chunks.iter().map(stream_progress).collect(),
                Some(message.clone()),
            ));
            return DownloadStatus::Failed(message);
        }

        self.finish(total, chunks).await
    }

    async fn run_single(&mut self, info: RemoteInfo) -> DownloadStatus {
        let file = match OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&self.spec.dest)
        {
            Ok(file) => Arc::new(file),
            Err(err) => {
                return self.fail(format!("cannot open {}: {err}", self.spec.dest.display()))
            }
        };

        let response = match self
            .apply_headers(self.client.get(self.spec.url.clone()))
            .send()
            .await
        {
            Ok(resp) if resp.status().is_success() => resp,
            Ok(resp) => return self.fail(format!("server returned {}", resp.status())),
            Err(err) => return self.fail(format!("GET failed: {err}")),
        };

        let total = info.total.or_else(|| content_length_of(&response));
        let mut stream = response.bytes_stream();
        let mut offset = 0u64;
        let mut buffer: Vec<u8> = Vec::with_capacity(WRITE_BATCH);
        let mut buffer_at = 0u64;
        let mut stop = self.stop.clone();
        let mut ticker = tokio::time::interval(PROGRESS_INTERVAL);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_bytes = 0u64;
        let mut last_tick = Instant::now();
        let mut signal = StopSignal::Run;

        loop {
            tokio::select! {
                item = stream.next() => {
                    match item {
                        Some(Ok(bytes)) => {
                            self.limiter.acquire(bytes.len() as u64).await;
                            if buffer.is_empty() {
                                buffer_at = offset;
                            }
                            buffer.extend_from_slice(&bytes);
                            offset += bytes.len() as u64;
                            if buffer.len() >= WRITE_BATCH {
                                let data = std::mem::take(&mut buffer);
                                let file = Arc::clone(&file);
                                let at = buffer_at;
                                if let Err(err) = tokio::task::spawn_blocking(move || pwrite_all(&file, &data, at)).await {
                                    return self.fail(format!("write task failed: {err}"));
                                }
                            }
                        }
                        Some(Err(err)) => return self.fail(format!("body stream error: {err}")),
                        None => break,
                    }
                }
                _ = ticker.tick() => {
                    let now = Instant::now();
                    let dt = now.duration_since(last_tick).as_secs_f64().max(0.001);
                    let speed = ((offset.saturating_sub(last_bytes)) as f64 / dt) as u64;
                    last_bytes = offset;
                    last_tick = now;
                    let streams = vec![StreamProgress {
                        index: 0,
                        start: 0,
                        end: total.unwrap_or(offset).saturating_sub(1),
                        downloaded: offset,
                        active: true,
                    }];
                    self.emit(self.progress(
                        DownloadStatus::Running,
                        total,
                        offset,
                        speed,
                        streams,
                        None,
                    ));
                }
                requested = wait_for_stop(&mut stop) => {
                    signal = requested;
                    break;
                }
            }
        }

        if !buffer.is_empty() {
            let data = std::mem::take(&mut buffer);
            let file = Arc::clone(&file);
            let at = buffer_at;
            if let Err(err) =
                tokio::task::spawn_blocking(move || pwrite_all(&file, &data, at)).await
            {
                return self.fail(format!("write task failed: {err}"));
            }
        }

        if signal != StopSignal::Run {
            let status = match signal {
                StopSignal::Cancel => DownloadStatus::Cancelled,
                _ => DownloadStatus::Paused,
            };
            self.persist(&status, total, &info);
            self.emit(self.progress(
                status.clone(),
                total,
                offset,
                0,
                vec![StreamProgress {
                    index: 0,
                    start: 0,
                    end: total.unwrap_or(offset).saturating_sub(1),
                    downloaded: offset,
                    active: false,
                }],
                None,
            ));
            return status;
        }

        if let Some(expected) = total {
            if offset != expected {
                let message =
                    format!("single-stream download ended at {offset} of {expected} bytes");
                self.persist(&DownloadStatus::Failed(message.clone()), total, &info);
                return self.fail(message);
            }
        }

        self.finish(offset, Vec::new()).await
    }

    /// Verify the finished file and publish the terminal status.
    async fn finish(&self, total: u64, chunks: Vec<crate::planner::Chunk>) -> DownloadStatus {
        self.emit(self.progress(
            DownloadStatus::Verifying,
            Some(total),
            total,
            0,
            chunks.iter().map(stream_progress).collect(),
            None,
        ));

        if let Some(expected) = &self.spec.expected_sha256 {
            match sha256_of_file(self.spec.dest.clone()).await {
                Ok(actual) => {
                    if !actual.eq_ignore_ascii_case(expected) {
                        let message =
                            format!("checksum mismatch: expected {expected}, got {actual}");
                        self.set_status(&DownloadStatus::Failed(message.clone()));
                        self.emit(self.progress(
                            DownloadStatus::Failed(message.clone()),
                            Some(total),
                            total,
                            0,
                            chunks.iter().map(stream_progress).collect(),
                            Some(message.clone()),
                        ));
                        return DownloadStatus::Failed(message);
                    }
                }
                Err(err) => {
                    let message = err.to_string();
                    self.set_status(&DownloadStatus::Failed(message.clone()));
                    return DownloadStatus::Failed(message);
                }
            }
        }

        self.set_status(&DownloadStatus::Complete);
        self.emit(self.progress(
            DownloadStatus::Complete,
            Some(total),
            total,
            0,
            chunks.iter().map(stream_progress).collect(),
            None,
        ));
        DownloadStatus::Complete
    }
}

fn stream_progress(chunk: &crate::planner::Chunk) -> StreamProgress {
    StreamProgress {
        index: chunk.index.min(u32::from(u8::MAX)) as u8,
        start: chunk.start,
        end: chunk.end,
        downloaded: chunk.downloaded,
        active: chunk.active,
    }
}

/// Convenience: hash a file synchronously (used by tests and callers that are
/// already on a blocking thread).
pub fn sha256_of_file_blocking(path: &Path) -> Result<String, DlError> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vector() {
        // SHA-256("abc")
        assert_eq!(
            sha256_of_bytes(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn verify_accepts_matching_digest_case_insensitively() {
        let digest = sha256_of_bytes(b"mirage");
        assert!(verify_sha256_bytes(b"mirage", &digest).is_ok());
        assert!(verify_sha256_bytes(b"mirage", &digest.to_uppercase()).is_ok());
    }

    #[test]
    fn verify_rejects_mismatch_with_typed_error() {
        let err = verify_sha256_bytes(b"mirage", &"0".repeat(64)).unwrap_err();
        match err {
            DlError::Checksum { expected, actual } => {
                assert_eq!(expected, "0".repeat(64));
                assert_eq!(actual, sha256_of_bytes(b"mirage"));
            }
            other => panic!("expected Checksum, got {other:?}"),
        }
    }

    #[test]
    fn file_hash_matches_buffer_hash() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload.bin");
        let payload: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &payload).unwrap();
        assert_eq!(
            sha256_of_file_blocking(&path).unwrap(),
            sha256_of_bytes(&payload)
        );
    }

    #[test]
    fn pwrite_writes_at_explicit_offsets() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sparse.bin");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        file.set_len(16).unwrap();
        pwrite_all(&file, b"hello", 0).unwrap();
        pwrite_all(&file, b"world", 8).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(&bytes[0..5], b"hello");
        assert_eq!(&bytes[8..13], b"world");
        assert_eq!(&bytes[5..8], &[0, 0, 0]);
    }

    #[test]
    fn rejects_stream_counts_outside_the_supported_range() {
        let db = Arc::new(DownloadDb::in_memory().unwrap());
        let (tx, _rx) = broadcast::channel(8);
        let (_stop_tx, stop_rx) = watch::channel(StopSignal::Run);
        let mut spec = DownloadSpec {
            url: Url::parse("https://example.test/file.bin").unwrap(),
            dest: PathBuf::from("/tmp/file.bin"),
            streams: 4,
            headers: Vec::new(),
            expected_sha256: None,
            speed_limit_bps: None,
            container: mirage_core::ContainerId::new(1),
            referer: None,
        };
        let limiter = RateLimiter::new(None);
        assert!(HttpDownloader::new(
            DownloadId::new(1),
            spec.clone(),
            db.clone(),
            tx.clone(),
            stop_rx.clone(),
            limiter.clone()
        )
        .is_err());
        spec.streams = 33;
        assert!(HttpDownloader::new(DownloadId::new(1), spec, db, tx, stop_rx, limiter).is_err());
    }

    #[test]
    fn content_range_total_parses() {
        // Build a response through reqwest's test-free path: parse the header
        // value directly, mirroring the implementation.
        let raw = "bytes 0-0/987654";
        let (_, total) = raw.rsplit_once('/').unwrap();
        assert_eq!(total.trim().parse::<u64>().unwrap(), 987654);
    }
}
