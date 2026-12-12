use std::sync::Arc;
use tokio::sync::Mutex;

#[derive(Debug, Clone)]
pub struct Chunk {
    pub id: usize,
    pub start: u64,
    pub end: u64,
    pub downloaded: u64,
    pub active: bool,
}

#[derive(Clone)]
pub struct ChunkPlanner {
    chunks: Arc<Mutex<Vec<Chunk>>>,
}

impl ChunkPlanner {
    pub fn new(total_size: u64, num_streams: usize) -> Self {
        let chunk_size = total_size / num_streams as u64;
        let mut chunks = Vec::new();

        for i in 0..num_streams {
            let start = i as u64 * chunk_size;
            let end = if i == num_streams - 1 {
                total_size - 1
            } else {
                start + chunk_size - 1
            };

            chunks.push(Chunk {
                id: i,
                start,
                end,
                downloaded: 0,
                active: false,
            });
        }

        Self {
            chunks: Arc::new(Mutex::new(chunks)),
        }
    }

    pub async fn get_available_chunk(&self) -> Option<Chunk> {
        let mut chunks = self.chunks.lock().await;
        for chunk in chunks.iter_mut() {
            if !chunk.active && chunk.start + chunk.downloaded <= chunk.end {
                chunk.active = true;
                return Some(chunk.clone());
            }
        }
        None
    }

    pub async fn steal_chunk(&self) -> Option<Chunk> {
        let mut chunks = self.chunks.lock().await;
        let mut max_remaining = 0;
        let mut target_idx = None;

        for (i, chunk) in chunks.iter().enumerate() {
            if chunk.active {
                let remaining = chunk.end.saturating_sub(chunk.start + chunk.downloaded);
                if remaining > max_remaining && remaining > 1024 * 1024 {
                    // Only steal if > 1MB remaining
                    max_remaining = remaining;
                    target_idx = Some(i);
                }
            }
        }

        if let Some(idx) = target_idx {
            let chunk = &mut chunks[idx];
            let remaining = chunk.end - (chunk.start + chunk.downloaded);
            let half = remaining / 2;
            let new_end = chunk.end;
            chunk.end -= half;

            let new_chunk = Chunk {
                id: chunks.len(),
                start: chunk.end + 1,
                end: new_end,
                downloaded: 0,
                active: true,
            };

            chunks.push(new_chunk.clone());
            return Some(new_chunk);
        }

        None
    }

    pub async fn update_progress(&self, id: usize, bytes: u64) {
        let mut chunks = self.chunks.lock().await;
        if let Some(chunk) = chunks.iter_mut().find(|c| c.id == id) {
            chunk.downloaded += bytes;
        }
    }

    pub async fn mark_complete(&self, id: usize) {
        let mut chunks = self.chunks.lock().await;
        if let Some(chunk) = chunks.iter_mut().find(|c| c.id == id) {
            chunk.active = false;
        }
    }

    pub async fn get_chunks(&self) -> Vec<Chunk> {
        self.chunks.lock().await.clone()
    }
}
