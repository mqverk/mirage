//! Byte-range planning for segmented downloads.
//!
//! A file of known length is split into `streams` contiguous, inclusive byte
//! ranges. When a stream runs out of work it can *steal* the tail half of the
//! range that is furthest behind (largest remaining bytes), which keeps all
//! streams busy until the very end of the transfer.
//!
//! All offsets are inclusive: a chunk `{start: 0, end: 9}` covers ten bytes.

use mirage_core::DlError;

/// Smallest range we are willing to hand to a stream. Ranges below this are
/// not worth an extra HTTP request, so the planner reduces the stream count
/// instead of producing slivers.
pub const MIN_CHUNK_BYTES: u64 = 256 * 1024;

/// Lower bound on parallel streams, as mandated by the product spec.
pub const MIN_STREAMS: u8 = 8;
/// Upper bound on parallel streams.
pub const MAX_STREAMS: u8 = 32;

/// One contiguous byte range and how much of it has been written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
    pub index: u32,
    /// First byte of the range (inclusive).
    pub start: u64,
    /// Last byte of the range (inclusive).
    pub end: u64,
    /// Bytes already written, counted from `start`.
    pub downloaded: u64,
    /// Whether a stream currently owns this range.
    pub active: bool,
}

impl Chunk {
    #[must_use]
    pub fn len(&self) -> u64 {
        self.end.saturating_sub(self.start) + 1
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn remaining(&self) -> u64 {
        self.len().saturating_sub(self.downloaded)
    }

    #[must_use]
    pub fn is_done(&self) -> bool {
        self.remaining() == 0
    }

    /// Next byte that still has to be fetched.
    #[must_use]
    pub fn cursor(&self) -> u64 {
        self.start + self.downloaded
    }
}

/// Result of a successful steal: `chunk` is the new range handed to the
/// requesting stream, `victim` is the range it was carved out of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Steal {
    pub victim: u32,
    pub chunk: u32,
}

/// Owns the chunk table for one download. Not internally synchronised: callers
/// wrap it in a `tokio::sync::Mutex` when sharing it between stream tasks.
#[derive(Debug, Clone)]
pub struct ChunkPlanner {
    total: u64,
    chunks: Vec<Chunk>,
    next_index: u32,
}

impl ChunkPlanner {
    /// Split `total` bytes into at most `streams` contiguous ranges.
    ///
    /// The stream count is clamped to `MIN_STREAMS..=MAX_STREAMS` and further
    /// reduced so that no range is smaller than [`MIN_CHUNK_BYTES`] (unless the
    /// whole file is smaller than that, in which case a single range is used).
    pub fn new(total: u64, streams: u8) -> Result<Self, DlError> {
        if total == 0 {
            return Err(DlError::Http(
                "cannot plan a download of unknown or zero length".to_string(),
            ));
        }
        let ranges = Self::split(total, streams);
        let chunks = ranges
            .into_iter()
            .enumerate()
            .map(|(i, (start, end))| Chunk {
                index: i as u32,
                start,
                end,
                downloaded: 0,
                active: false,
            })
            .collect::<Vec<_>>();
        let next_index = chunks.len() as u32;
        Ok(Self {
            total,
            chunks,
            next_index,
        })
    }

    /// Pure split function: returns inclusive `(start, end)` ranges that cover
    /// `0..total` exactly once, in order.
    #[must_use]
    pub fn split(total: u64, streams: u8) -> Vec<(u64, u64)> {
        if total == 0 {
            return Vec::new();
        }
        let requested = u64::from(streams.clamp(MIN_STREAMS, MAX_STREAMS));
        let affordable = (total / MIN_CHUNK_BYTES).max(1);
        let count = requested.min(affordable).min(total);

        let base = total / count;
        let extra = total % count;
        let mut ranges = Vec::with_capacity(count as usize);
        let mut start = 0u64;
        for i in 0..count {
            let len = base + u64::from(i < extra);
            ranges.push((start, start + len - 1));
            start += len;
        }
        debug_assert_eq!(start, total);
        ranges
    }

    /// Rebuild a planner from persisted chunks (resume after restart).
    ///
    /// The chunks must cover `0..total` contiguously and in order; anything
    /// else is rejected rather than silently producing a corrupt file.
    pub fn from_chunks(total: u64, mut chunks: Vec<Chunk>) -> Result<Self, DlError> {
        if chunks.is_empty() {
            return Err(DlError::Http(
                "no persisted chunks to resume from".to_string(),
            ));
        }
        chunks.sort_by_key(|c| c.start);
        let mut expected = 0u64;
        for chunk in &mut chunks {
            if chunk.start != expected || chunk.end < chunk.start {
                return Err(DlError::Http(format!(
                    "persisted chunk table is not contiguous at byte {expected}"
                )));
            }
            let len = chunk.len();
            chunk.downloaded = chunk.downloaded.min(len);
            chunk.active = false;
            expected = chunk.end + 1;
        }
        if expected != total {
            return Err(DlError::Http(format!(
                "persisted chunks cover {expected} bytes, expected {total}"
            )));
        }
        let next_index = chunks.iter().map(|c| c.index + 1).max().unwrap_or(0);
        Ok(Self {
            total,
            chunks,
            next_index,
        })
    }

    #[must_use]
    pub fn total(&self) -> u64 {
        self.total
    }

    #[must_use]
    pub fn chunks(&self) -> &[Chunk] {
        &self.chunks
    }

    #[must_use]
    pub fn downloaded(&self) -> u64 {
        self.chunks.iter().map(|c| c.downloaded).sum()
    }

    #[must_use]
    pub fn remaining(&self) -> u64 {
        self.chunks.iter().map(Chunk::remaining).sum()
    }

    #[must_use]
    pub fn is_complete(&self) -> bool {
        self.chunks.iter().all(Chunk::is_done)
    }

    /// Claim the first idle, unfinished range. Returns its index.
    pub fn take_next(&mut self) -> Option<u32> {
        let chunk = self.chunks.iter_mut().find(|c| !c.active && !c.is_done())?;
        chunk.active = true;
        Some(chunk.index)
    }

    /// Carve the tail half off the range with the largest remaining bytes and
    /// hand it to the caller.
    ///
    /// The victim keeps the head half, so its stream simply stops earlier; the
    /// thief starts at the new range's first byte. Ranges that would fall below
    /// [`MIN_CHUNK_BYTES`] on either side are not stolen.
    pub fn steal(&mut self) -> Option<Steal> {
        let victim_pos = self
            .chunks
            .iter()
            .enumerate()
            .filter(|(_, c)| c.active && c.remaining() >= 2 * MIN_CHUNK_BYTES)
            .max_by(|(_, a), (_, b)| {
                a.remaining().cmp(&b.remaining()).then_with(|| {
                    // Tie-break on the stream that has made the least relative
                    // progress, i.e. the genuinely slowest one.
                    let pa = a.downloaded as f64 / a.len() as f64;
                    let pb = b.downloaded as f64 / b.len() as f64;
                    pb.partial_cmp(&pa).unwrap_or(std::cmp::Ordering::Equal)
                })
            })
            .map(|(i, _)| i)?;

        let old_end = self.chunks[victim_pos].end;
        let remaining = self.chunks[victim_pos].remaining();
        let half = remaining / 2;
        if half < MIN_CHUNK_BYTES {
            return None;
        }
        let new_end = old_end - half;
        self.chunks[victim_pos].end = new_end;

        let index = self.next_index;
        self.next_index += 1;
        self.chunks.push(Chunk {
            index,
            start: new_end + 1,
            end: old_end,
            downloaded: 0,
            active: true,
        });
        Some(Steal {
            victim: self.chunks[victim_pos].index,
            chunk: index,
        })
    }

    /// Next slice of `max_bytes` for the stream that owns `index`, clamped to
    /// the (possibly shrunk) range end. `None` means the range is finished.
    pub fn next_slice(&self, index: u32, max_bytes: u64) -> Option<(u64, u64)> {
        let chunk = self.chunks.iter().find(|c| c.index == index)?;
        let from = chunk.cursor();
        if from > chunk.end {
            return None;
        }
        let to = chunk.end.min(from.saturating_add(max_bytes.max(1) - 1));
        Some((from, to))
    }

    /// Record `bytes` written for the range `index`.
    pub fn record(&mut self, index: u32, bytes: u64) {
        if let Some(chunk) = self.chunks.iter_mut().find(|c| c.index == index) {
            chunk.downloaded = (chunk.downloaded + bytes).min(chunk.len());
        }
    }

    /// Mark a range as fully written and release it.
    pub fn complete(&mut self, index: u32) {
        if let Some(chunk) = self.chunks.iter_mut().find(|c| c.index == index) {
            chunk.downloaded = chunk.len();
            chunk.active = false;
        }
    }

    /// Release a range without completing it (stream aborted).
    pub fn release(&mut self, index: u32) {
        if let Some(chunk) = self.chunks.iter_mut().find(|c| c.index == index) {
            chunk.active = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn planner(total: u64, streams: u8) -> ChunkPlanner {
        ChunkPlanner::new(total, streams).expect("planner")
    }

    #[test]
    fn split_covers_file_exactly_and_is_contiguous() {
        let total = 10_000_000u64;
        let ranges = ChunkPlanner::split(total, 16);
        assert_eq!(ranges.len(), 16);
        assert_eq!(ranges[0].0, 0);
        assert_eq!(ranges.last().unwrap().1, total - 1);
        for pair in ranges.windows(2) {
            assert_eq!(pair[0].1 + 1, pair[1].0, "ranges must be contiguous");
        }
        let covered: u64 = ranges.iter().map(|(s, e)| e - s + 1).sum();
        assert_eq!(covered, total);
    }

    #[test]
    fn split_uses_every_requested_stream_when_large_enough() {
        for streams in MIN_STREAMS..=MAX_STREAMS {
            let ranges = ChunkPlanner::split(64 * 1024 * 1024, streams);
            assert_eq!(ranges.len(), usize::from(streams));
        }
    }

    #[test]
    fn split_respects_minimum_chunk_size() {
        // 1 MiB / 256 KiB = 4 affordable ranges, even though 32 were asked for.
        let ranges = ChunkPlanner::split(1024 * 1024, 32);
        assert_eq!(ranges.len(), 4);
        for (s, e) in ranges {
            assert!(e - s + 1 >= MIN_CHUNK_BYTES);
        }
    }

    #[test]
    fn split_of_tiny_file_is_a_single_range() {
        let ranges = ChunkPlanner::split(1000, 32);
        assert_eq!(ranges, vec![(0, 999)]);
    }

    #[test]
    fn split_rejects_zero_length() {
        assert!(ChunkPlanner::new(0, 8).is_err());
        assert!(ChunkPlanner::split(0, 8).is_empty());
    }

    #[test]
    fn take_next_marks_chunks_active_and_is_exhaustive() {
        let mut p = planner(8 * 1024 * 1024, 8);
        let mut taken = Vec::new();
        while let Some(idx) = p.take_next() {
            assert!(p.chunks().iter().find(|c| c.index == idx).unwrap().active);
            taken.push(idx);
        }
        assert_eq!(taken.len(), 8);
        assert!(p.take_next().is_none());
    }

    #[test]
    fn steal_takes_the_largest_remaining_range_and_halves_it() {
        let mut p = planner(8 * 1024 * 1024, 8);
        for _ in 0..8 {
            p.take_next().expect("chunk");
        }
        // Make chunk 3 the slowest: it has written nothing while the others
        // have written most of their bytes.
        for chunk in p.chunks.iter_mut() {
            if chunk.index != 3 {
                chunk.downloaded = chunk.len() * 9 / 10;
            }
        }
        let victim_before = p.chunks().iter().find(|c| c.index == 3).unwrap().clone();
        let steal = p.steal().expect("steal should succeed");
        assert_eq!(steal.victim, 3);

        let victim_after = p.chunks().iter().find(|c| c.index == 3).unwrap().clone();
        let stolen = p
            .chunks()
            .iter()
            .find(|c| c.index == steal.chunk)
            .unwrap()
            .clone();

        assert!(victim_after.end < victim_before.end);
        assert_eq!(victim_after.end + 1, stolen.start);
        assert_eq!(stolen.end, victim_before.end);
        assert!(stolen.active);
        assert_eq!(stolen.downloaded, 0);
        // Both halves stay above the minimum chunk size.
        assert!(victim_after.remaining() >= MIN_CHUNK_BYTES);
        assert!(stolen.remaining() >= MIN_CHUNK_BYTES);
        // The two halves together still cover the original range exactly.
        assert_eq!(
            victim_after.len() + stolen.len(),
            victim_before.len() - victim_before.downloaded
        );
    }

    #[test]
    fn steal_refuses_ranges_that_are_too_small() {
        let mut p = planner(4 * 1024 * 1024, 8);
        for _ in 0..8 {
            p.take_next().expect("chunk");
        }
        // Every range now has less than 2 * MIN left.
        for chunk in p.chunks.iter_mut() {
            chunk.downloaded = chunk.len() - MIN_CHUNK_BYTES;
        }
        assert!(p.steal().is_none());
    }

    #[test]
    fn steal_ignores_idle_ranges() {
        let mut p = planner(8 * 1024 * 1024, 8);
        p.take_next();
        // Only one active chunk, and it is large: stealing is allowed from it.
        assert!(p.steal().is_some());
        // A fresh planner with nothing active has nothing to steal.
        let mut idle = planner(8 * 1024 * 1024, 8);
        assert!(idle.steal().is_none());
    }

    #[test]
    fn next_slice_stops_at_a_shrunk_end() {
        // 32 MiB over 8 streams gives 4 MiB chunks, so one 1 MiB slice does
        // not finish the chunk.
        let mut p = planner(32 * 1024 * 1024, 8);
        let idx = p.take_next().unwrap();
        let (from, to) = p.next_slice(idx, 1024 * 1024).unwrap();
        assert_eq!(from, 0);
        assert_eq!(to, 1024 * 1024 - 1);

        p.record(idx, 1024 * 1024);
        let (from2, to2) = p.next_slice(idx, 1024 * 1024).unwrap();
        assert_eq!(from2, 1024 * 1024);
        assert_eq!(to2, 2 * 1024 * 1024 - 1);

        // Simulate a steal shrinking this range to end at from2 + 100.
        let pos = p.chunks.iter().position(|c| c.index == idx).unwrap();
        p.chunks[pos].end = from2 + 100;
        let (from3, to3) = p.next_slice(idx, 1024 * 1024).unwrap();
        assert_eq!((from3, to3), (from2, from2 + 100));
        p.record(idx, 101);
        assert!(p.next_slice(idx, 1024 * 1024).is_none());
    }

    #[test]
    fn record_and_complete_track_progress() {
        let mut p = planner(8 * 1024 * 1024, 8);
        let idx = p.take_next().unwrap();
        p.record(idx, 1000);
        assert_eq!(p.downloaded(), 1000);
        p.complete(idx);
        assert!(p
            .chunks()
            .iter()
            .find(|c| c.index == idx)
            .unwrap()
            .is_done());
        assert!(!p.chunks().iter().find(|c| c.index == idx).unwrap().active);
        assert!(!p.is_complete());
    }

    #[test]
    fn from_chunks_round_trips_and_rejects_gaps() {
        let mut p = planner(8 * 1024 * 1024, 8);
        for _ in 0..8 {
            let idx = p.take_next().unwrap();
            p.record(idx, 4096);
            p.release(idx);
        }
        let restored = ChunkPlanner::from_chunks(p.total(), p.chunks().to_vec()).unwrap();
        assert_eq!(restored.downloaded(), 8 * 4096);
        assert_eq!(restored.chunks().len(), 8);
        assert!(restored.chunks().iter().all(|c| !c.active));

        let mut broken = p.chunks().to_vec();
        broken[3].start += 1;
        assert!(ChunkPlanner::from_chunks(p.total(), broken).is_err());
    }
}
