//! Bandwidth cap: a token bucket shared by every connection in a job.
//!
//! The cap has to be enforced in one place, not per connection. Eight sockets
//! each limited to "20 MB/s" is a 160 MB/s cap, which is not what anyone means
//! when they set a limit — so all of them draw from this single bucket.
//!
//! A bucket rather than a fixed sleep because downloads arrive in bursts: a
//! chunk is either ~16 KB or a whole 8 MB segment depending on how reqwest
//! frames it, and pacing each one individually would stutter the transfer
//! without changing the average.

use std::sync::Arc;
use std::time::{Duration, Instant};

/// Bytes the bucket may hold beyond the per-second allowance, expressed as a
/// fraction of a second. A little slack absorbs uneven chunk sizes; too much and
/// the cap stops meaning anything over short intervals.
const BURST_SECONDS: f64 = 0.5;

/// Never make a caller sleep for less than this. Thousands of sub-millisecond
/// sleeps cost more in scheduling than they save in bandwidth.
const MIN_SLEEP: Duration = Duration::from_millis(5);

/// How long a single wait may last. The limiter re-checks after this even if the
/// full debt is not paid, so lowering the cap mid-transfer takes effect promptly.
const MAX_SLEEP: Duration = Duration::from_millis(250);

pub struct RateLimiter {
    /// Bytes per second. Zero disables the limiter entirely.
    rate: u64,
    bucket: tokio::sync::Mutex<Bucket>,
}

struct Bucket {
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    /// `bytes_per_sec` of zero means unlimited, and `take` becomes a no-op.
    pub fn new(bytes_per_sec: u64) -> Arc<Self> {
        Arc::new(Self {
            rate: bytes_per_sec,
            bucket: tokio::sync::Mutex::new(Bucket {
                tokens: capacity(bytes_per_sec),
                last: Instant::now(),
            }),
        })
    }

    pub fn unlimited() -> Arc<Self> {
        Self::new(0)
    }

    pub fn is_limited(&self) -> bool {
        self.rate > 0
    }

    /// Wait until `n` bytes may be spent, then spend them.
    ///
    /// Bytes are debited *after* they arrive rather than reserved before, so the
    /// cap is enforced over time rather than by holding back a request that is
    /// already in flight. A single chunk larger than the bucket is allowed
    /// through and paid off afterwards, which is why `tokens` may go negative.
    pub async fn take(&self, n: u64) {
        if self.rate == 0 || n == 0 {
            return;
        }
        loop {
            let wait = {
                let mut b = self.bucket.lock().await;
                let now = Instant::now();
                b.tokens = refill(
                    b.tokens,
                    capacity(self.rate),
                    self.rate as f64,
                    now.duration_since(b.last).as_secs_f64(),
                );
                b.last = now;

                if b.tokens >= n as f64 {
                    b.tokens -= n as f64;
                    return;
                }
                wait_for(n as f64 - b.tokens, self.rate as f64)
            };
            tokio::time::sleep(wait).await;
        }
    }
}

/// Tokens after `elapsed` seconds of accrual, never above `capacity`.
fn refill(tokens: f64, capacity: f64, rate: f64, elapsed: f64) -> f64 {
    (tokens + rate * elapsed.max(0.0)).min(capacity)
}

/// How long `deficit` bytes take to accrue, clamped so the caller neither
/// busy-loops nor sleeps through a settings change.
fn wait_for(deficit: f64, rate: f64) -> Duration {
    if rate <= 0.0 {
        return MIN_SLEEP;
    }
    let secs = (deficit / rate).max(0.0);
    Duration::from_secs_f64(secs).clamp(MIN_SLEEP, MAX_SLEEP)
}

fn capacity(rate: u64) -> f64 {
    rate as f64 * BURST_SECONDS
}

/// Megabits per second as the UI expresses it, to bytes per second as the bucket
/// needs it. Zero stays zero, meaning no cap.
///
/// Mbps rather than MB/s because that is the unit an internet plan is sold in —
/// "1 Gbps" is the number the user knows about their own line.
pub fn mbps_to_bytes(mbps: u64) -> u64 {
    mbps.saturating_mul(1_000_000) / 8
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn refill_accrues_at_the_configured_rate() {
        // 1 MB/s for half a second, from empty.
        assert_eq!(refill(0.0, 10_000_000.0, 1_000_000.0, 0.5), 500_000.0);
    }

    #[test]
    fn refill_never_exceeds_capacity() {
        // Otherwise a job left paused overnight would bank hours of allowance and
        // blow straight through the cap the moment it resumed.
        assert_eq!(refill(0.0, 1000.0, 1_000_000.0, 60.0), 1000.0);
    }

    #[test]
    fn refill_ignores_a_clock_that_went_backwards() {
        assert_eq!(refill(500.0, 1000.0, 100.0, -5.0), 500.0);
    }

    #[test]
    fn wait_covers_the_deficit_at_the_configured_rate() {
        // 100 KB owed at 1 MB/s is 100 ms.
        assert_eq!(wait_for(100_000.0, 1_000_000.0), Duration::from_millis(100));
    }

    #[test]
    fn wait_is_clamped_at_both_ends() {
        assert_eq!(wait_for(1.0, 1_000_000_000.0), MIN_SLEEP);
        // A huge debt still re-checks promptly, so lowering the cap mid-transfer
        // is not ignored for the next twenty seconds.
        assert_eq!(wait_for(1e12, 1_000.0), MAX_SLEEP);
    }

    #[test]
    fn zero_rate_means_unlimited_not_frozen() {
        let l = RateLimiter::unlimited();
        assert!(!l.is_limited());
    }

    #[test]
    fn mbps_converts_to_bytes_per_second() {
        assert_eq!(mbps_to_bytes(8), 1_000_000);
        assert_eq!(mbps_to_bytes(1000), 125_000_000); // a 1 Gbps line
        assert_eq!(mbps_to_bytes(0), 0, "zero must stay uncapped");
    }

    // These measure with tokio's clock, not `std::time::Instant`. Under
    // `start_paused` the virtual clock only advances at a `sleep`, so a std
    // Instant reports real wall time and the assertions mean nothing; with the
    // tokio clock they hold whether or not the paused runtime is in effect.

    #[tokio::test(start_paused = true)]
    async fn take_paces_spending_to_the_cap() {
        // 1 MB/s. The bucket starts with half a second of slack, so the first
        // 500 KB is free and the next 1 MB must take about a second.
        let l = RateLimiter::new(1_000_000);
        let start = tokio::time::Instant::now();
        for _ in 0..15 {
            l.take(100_000).await;
        }
        let elapsed = start.elapsed().as_secs_f64();
        assert!(
            elapsed >= 0.9,
            "1.5 MB at 1 MB/s finished in {elapsed}s — the cap did nothing"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn unlimited_never_sleeps() {
        // 10 GB through an uncapped limiter. Anything but a no-op would park
        // here for hours of virtual time.
        let l = RateLimiter::unlimited();
        let start = tokio::time::Instant::now();
        for _ in 0..1000 {
            l.take(10_000_000).await;
        }
        assert!(start.elapsed() < Duration::from_millis(500));
    }
}
