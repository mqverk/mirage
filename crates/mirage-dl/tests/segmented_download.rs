//! End-to-end tests against a real loopback HTTP server.
//!
//! No external network: the server is a hand-rolled HTTP/1.1 responder bound to
//! `127.0.0.1:0`, so these tests exercise the actual segmented engine, the
//! token bucket, the SQLite state and the SHA-256 check.

use mirage_core::{ContainerId, DownloadManager, DownloadSpec, DownloadStatus};
use mirage_dl::{sha256_of_bytes, DownloadQueue};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use url::Url;

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

async fn handle(mut socket: TcpStream, payload: Arc<Vec<u8>>, support_ranges: bool) {
    let mut buf = vec![0u8; 16 * 1024];
    let mut read = 0usize;
    loop {
        let n = match socket.read(&mut buf[read..]).await {
            Ok(0) => return,
            Ok(n) => n,
            Err(_) => return,
        };
        read += n;
        if buf[..read].windows(4).any(|w| w == b"\r\n\r\n") || read == buf.len() {
            break;
        }
    }
    let head = String::from_utf8_lossy(&buf[..read]).into_owned();
    let mut lines = head.lines();
    let request = lines.next().unwrap_or_default();
    let is_head = request.starts_with("HEAD");

    let mut range: Option<(u64, u64)> = None;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("range") {
            range = value
                .trim()
                .strip_prefix("bytes=")
                .and_then(|spec| spec.split_once('-'))
                .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)));
        }
    }

    let total = payload.len() as u64;
    let response = match range {
        Some((start, end)) if support_ranges => {
            let end = end.min(total.saturating_sub(1));
            let body = &payload[start as usize..=end as usize];
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\nAccept-Ranges: bytes\r\nETag: \"e2e\"\r\nConnection: close\r\n\r\n",
                body.len()
            );
            if is_head {
                header.into_bytes()
            } else {
                [header.into_bytes(), body.to_vec()].concat()
            }
        }
        _ => {
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n{}ETag: \"e2e\"\r\nConnection: close\r\n\r\n",
                if support_ranges { "Accept-Ranges: bytes\r\n" } else { "" }
            );
            if is_head {
                header.into_bytes()
            } else {
                [header.into_bytes(), payload.to_vec()].concat()
            }
        }
    };
    let _ = socket.write_all(&response).await;
    let _ = socket.flush().await;
}

async fn serve(support_ranges: bool) -> (std::net::SocketAddr, Arc<Vec<u8>>) {
    let data = Arc::new(payload(4 * 1024 * 1024));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let served = Arc::clone(&data);
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let data = Arc::clone(&served);
            tokio::spawn(handle(socket, data, support_ranges));
        }
    });
    (addr, data)
}

async fn wait_for_terminal(queue: &DownloadQueue, id: mirage_core::DownloadId) -> DownloadStatus {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(progress) = queue.progress(id) {
            match progress.status {
                DownloadStatus::Complete
                | DownloadStatus::Failed(_)
                | DownloadStatus::Cancelled => return progress.status,
                _ => {}
            }
        }
        if tokio::time::Instant::now() > deadline {
            panic!("download did not finish within 30s");
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn spec(addr: std::net::SocketAddr, dest: std::path::PathBuf, digest: String) -> DownloadSpec {
    DownloadSpec {
        url: Url::parse(&format!("http://{addr}/file.bin")).unwrap(),
        dest,
        streams: 8,
        headers: Vec::new(),
        expected_sha256: Some(digest),
        speed_limit_bps: None,
        container: ContainerId::new(1),
        referer: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn downloads_in_parallel_segments_and_verifies_sha256() {
    let (addr, data) = serve(true).await;
    let dir = tempfile::tempdir().unwrap();
    let queue = DownloadQueue::with_concurrency(&dir.path().join("q.db"), 2).unwrap();
    let dest = dir.path().join("out.bin");

    let id = queue
        .enqueue(spec(addr, dest.clone(), sha256_of_bytes(&data)))
        .unwrap();
    let status = wait_for_terminal(&queue, id).await;
    assert_eq!(status, DownloadStatus::Complete);
    assert_eq!(std::fs::read(&dest).unwrap(), *data);

    let progress = queue.progress(id).unwrap();
    assert_eq!(progress.total_bytes, Some(data.len() as u64));
    assert_eq!(progress.downloaded_bytes, data.len() as u64);
    assert_eq!(progress.percent(), 100.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn falls_back_to_one_stream_when_ranges_are_ignored() {
    let (addr, data) = serve(false).await;
    let dir = tempfile::tempdir().unwrap();
    let queue = DownloadQueue::with_concurrency(&dir.path().join("q.db"), 2).unwrap();
    let dest = dir.path().join("single.bin");

    let id = queue
        .enqueue(spec(addr, dest.clone(), sha256_of_bytes(&data)))
        .unwrap();
    let status = wait_for_terminal(&queue, id).await;
    assert_eq!(status, DownloadStatus::Complete);
    assert_eq!(std::fs::read(&dest).unwrap(), *data);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_checksum_fails_the_download() {
    let (addr, _data) = serve(true).await;
    let dir = tempfile::tempdir().unwrap();
    let queue = DownloadQueue::with_concurrency(&dir.path().join("q.db"), 2).unwrap();
    let dest = dir.path().join("bad.bin");

    let id = queue
        .enqueue(spec(addr, dest, "0".repeat(64)))
        .unwrap();
    match wait_for_terminal(&queue, id).await {
        DownloadStatus::Failed(message) => {
            assert!(message.contains("checksum mismatch"), "got: {message}");
        }
        other => panic!("expected a checksum failure, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pause_stops_transfer_and_resume_finishes_it() {
    let (addr, data) = serve(true).await;
    let dir = tempfile::tempdir().unwrap();
    let queue = DownloadQueue::with_concurrency(&dir.path().join("q.db"), 2).unwrap();
    let dest = dir.path().join("resumed.bin");

    let id = queue
        .enqueue(spec(addr, dest.clone(), sha256_of_bytes(&data)))
        .unwrap();
    queue.pause(id).unwrap();
    assert_eq!(queue.progress(id).unwrap().status, DownloadStatus::Paused);

    queue.resume(id).unwrap();
    let status = wait_for_terminal(&queue, id).await;
    assert_eq!(status, DownloadStatus::Complete);
    assert_eq!(std::fs::read(&dest).unwrap(), *data);
}
