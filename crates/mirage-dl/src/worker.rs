use crate::limiter::RateLimiter;
use crate::planner::ChunkPlanner;
use futures::StreamExt;
use reqwest::header::RANGE;
use reqwest::Client;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::Arc;
use std::time::Duration;
use url::Url;

pub async fn run_worker(
    client: Client,
    url: Url,
    planner: ChunkPlanner,
    limiter: RateLimiter,
    file: Arc<File>,
) {
    loop {
        let chunk = match planner.get_available_chunk().await {
            Some(c) => c,
            None => match planner.steal_chunk().await {
                Some(c) => c,
                None => break, // No more chunks to download
            },
        };

        let chunk_id = chunk.id;
        let start = chunk.start + chunk.downloaded;
        let end = chunk.end;

        if start > end {
            planner.mark_complete(chunk_id).await;
            continue;
        }

        let mut retries = 0;
        let max_retries = 5;

        loop {
            let req = client
                .get(url.clone())
                .header(RANGE, format!("bytes={}-{}", start, end));

            match req.send().await {
                Ok(resp) if resp.status().is_success() => {
                    let mut stream = resp.bytes_stream();
                    let mut current_offset = start;

                    while let Some(item) = stream.next().await {
                        match item {
                            Ok(bytes) => {
                                let len = bytes.len() as u64;
                                limiter.consume(len).await;

                                let f = file.clone();
                                let b = bytes.clone();
                                let off = current_offset;

                                // Write at specific offset without changing cursor
                                tokio::task::spawn_blocking(move || {
                                    f.write_all_at(&b, off).unwrap();
                                })
                                .await
                                .unwrap();

                                current_offset += len;
                                planner.update_progress(chunk_id, len).await;
                            }
                            Err(_) => break,
                        }
                    }

                    if current_offset > end {
                        planner.mark_complete(chunk_id).await;
                        break;
                    }
                }
                _ => {
                    retries += 1;
                    if retries > max_retries {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100 * (1 << retries))).await;
                }
            }
        }
    }
}
