//! Token-bucket bandwidth limiter shared by every stream of one download.
//!
//! The bucket holds up to one second worth of bytes (`rate` tokens), refills
//! continuously, and is drained by [`RateLimiter::acquire`]. All clones share
//! the same bucket, so N parallel streams cannot exceed the configured rate in
//! aggregate.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::Instant;

#[derive(Debug)]
struct Bucket {
    tokens: f64,
    last_refill: Instant,
}

#[derive(Debug)]
struct Inner {
    bucket: Mutex<Bucket>,
    /// Bytes per second; `0` means unlimited.
    rate: AtomicU64,
}

/// Cloneable handle to one shared token bucket.
#[derive(Debug, Clone)]
pub struct RateLimiter {
    inner: Arc<Inner>,
}

impl RateLimiter {
    /// `None` or `Some(0)` means unlimited.
    #[must_use]
    pub fn new(rate_bytes_per_sec: Option<u64>) -> Self {
        let rate = rate_bytes_per_sec.unwrap_or(0);
        Self {
            inner: Arc::new(Inner {
                bucket: Mutex::new(Bucket {
                    // Start with a full second of credit so the first request
                    // is not artificially delayed.
                    tokens: rate as f64,
                    last_refill: Instant::now(),
                }),
                rate: AtomicU64::new(rate),
            }),
        }
    }

    /// Change the rate at runtime. Existing waiters pick the new rate up on
    /// their next refill.
    pub fn set_rate(&self, rate_bytes_per_sec: Option<u64>) {
        let rate = rate_bytes_per_sec.unwrap_or(0);
        self.inner.rate.store(rate, Ordering::Relaxed);
        if let Ok(mut bucket) = self.inner.bucket.try_lock() {
            bucket.tokens = bucket.tokens.min(rate as f64);
        }
    }

    #[must_use]
    pub fn rate(&self) -> u64 {
        self.inner.rate.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn is_unlimited(&self) -> bool {
        self.rate() == 0
    }

    /// Wait until `bytes` may be sent, then debit them from the bucket.
    ///
    /// Requests larger than the bucket capacity are served in successive
    /// refills, so a single huge read still respects the configured rate.
    pub async fn acquire(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut remaining = bytes as f64;
        loop {
            let rate = self.rate();
            if rate == 0 {
                return;
            }
            let wait = {
                let mut bucket = self.inner.bucket.lock().await;
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(bucket.last_refill);
                bucket.last_refill = now;
                let capacity = rate as f64;
                bucket.tokens = (bucket.tokens + elapsed.as_secs_f64() * capacity).min(capacity);

                // A single request may be larger than the bucket; debit it in
                // capacity-sized instalments so the rate still holds.
                let take = remaining.min(capacity);
                if bucket.tokens >= take {
                    bucket.tokens -= take;
                    remaining -= take;
                    if remaining <= 0.0 {
                        return;
                    }
                    0.0
                } else {
                    let deficit = take - bucket.tokens;
                    bucket.tokens = 0.0;
                    deficit / capacity
                }
            };
            if wait > 0.0 {
                // Sleep outside the lock so other streams can refill/consume.
                tokio::time::sleep(Duration::from_secs_f64(wait)).await;
            } else {
                tokio::task::yield_now().await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn unlimited_limiter_never_waits() {
        let limiter = RateLimiter::new(None);
        let start = Instant::now();
        limiter.acquire(10 * 1024 * 1024).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(limiter.is_unlimited());
    }

    #[tokio::test(start_paused = true)]
    async fn first_bucket_is_free_then_rate_is_enforced() {
        let limiter = RateLimiter::new(Some(1000));
        let start = Instant::now();
        // One full second of credit is available immediately.
        limiter.acquire(1000).await;
        assert_eq!(start.elapsed(), Duration::ZERO);

        // The next 1000 bytes need a full second of refill.
        limiter.acquire(1000).await;
        assert_eq!(start.elapsed(), Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn admits_the_configured_bytes_per_interval() {
        let limiter = RateLimiter::new(Some(4096));
        let start = Instant::now();
        // Drain the initial burst.
        limiter.acquire(4096).await;
        assert_eq!(start.elapsed(), Duration::ZERO);

        // Four 1024-byte reads take exactly one second in total.
        for _ in 0..4 {
            limiter.acquire(1024).await;
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_secs(1) && elapsed < Duration::from_millis(1100),
            "expected ~1s for 4096 bytes at 4096 B/s, got {elapsed:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn shared_bucket_across_clones() {
        let limiter = RateLimiter::new(Some(2000));
        let a = limiter.clone();
        let b = limiter.clone();
        let start = Instant::now();
        a.acquire(2000).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
        // The clone sees the drained bucket.
        b.acquire(1000).await;
        assert_eq!(start.elapsed(), Duration::from_millis(500));
    }

    #[tokio::test(start_paused = true)]
    async fn oversized_request_is_served_in_refills() {
        let limiter = RateLimiter::new(Some(1000));
        let start = Instant::now();
        limiter.acquire(2500).await;
        // 1000 free + 1500 at 1000 B/s.
        assert_eq!(start.elapsed(), Duration::from_millis(1500));
    }

    #[tokio::test(start_paused = true)]
    async fn set_rate_changes_enforcement() {
        let limiter = RateLimiter::new(Some(1000));
        limiter.acquire(1000).await;
        limiter.set_rate(Some(10_000));
        let start = Instant::now();
        limiter.acquire(1000).await;
        assert!(start.elapsed() <= Duration::from_millis(100));
        assert_eq!(limiter.rate(), 10_000);
    }
}
