use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Mutex;

#[derive(Clone)]
pub struct RateLimiter {
    rate_bytes_per_sec: Arc<AtomicU64>,
    state: Arc<Mutex<LimiterState>>,
}

struct LimiterState {
    tokens: f64,
    last_update: Instant,
}

impl RateLimiter {
    pub fn new(rate_bytes_per_sec: Option<u64>) -> Self {
        Self {
            rate_bytes_per_sec: Arc::new(AtomicU64::new(rate_bytes_per_sec.unwrap_or(0))),
            state: Arc::new(Mutex::new(LimiterState {
                tokens: 0.0,
                last_update: Instant::now(),
            })),
        }
    }

    pub fn set_rate(&self, rate_bytes_per_sec: Option<u64>) {
        self.rate_bytes_per_sec.store(rate_bytes_per_sec.unwrap_or(0), Ordering::Relaxed);
    }

    pub async fn consume(&self, amount: u64) {
        let rate = self.rate_bytes_per_sec.load(Ordering::Relaxed);
        if rate == 0 {
            return;
        }

        let mut state = self.state.lock().await;
        let now = Instant::now();
        let elapsed = now.duration_since(state.last_update).as_secs_f64();
        state.last_update = now;

        state.tokens += elapsed * (rate as f64);
        let max_tokens = rate as f64; // max 1 sec burst
        if state.tokens > max_tokens {
            state.tokens = max_tokens;
        }

        if state.tokens >= amount as f64 {
            state.tokens -= amount as f64;
        } else {
            let needed = amount as f64 - state.tokens;
            let wait_secs = needed / (rate as f64);
            state.tokens = 0.0;
            drop(state);
            tokio::time::sleep(Duration::from_secs_f64(wait_secs)).await;
        }
    }
}
