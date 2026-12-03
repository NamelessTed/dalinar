//! Settings → Downloads (34): persisted alongside the queue (its own file,
//! so a corrupt queue never loses the Settings card's values and vice
//! versa), plus the bandwidth limiter every transfer shares.

use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::config::DEFAULT_MAX_DOWNLOADS;

pub const SETTINGS_FILE: &str = "settings.json";

/// What `GET /api/downloads/settings` answers and `PUT` saves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadSettings {
    #[serde(default = "default_max_concurrent")]
    pub max_concurrent: usize,
    #[serde(default)]
    pub bandwidth_limit_mbps: Option<f64>,
}

fn default_max_concurrent() -> usize {
    DEFAULT_MAX_DOWNLOADS
}

impl Default for DownloadSettings {
    fn default() -> Self {
        Self {
            max_concurrent: DEFAULT_MAX_DOWNLOADS,
            bandwidth_limit_mbps: None,
        }
    }
}

/// `GET /api/downloads/settings` and the `download_settings` topic.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DownloadSettingsView {
    /// In effect right now: `max_downloads_override`'s value when the CLI
    /// flag or environment variable set it, else the saved setting.
    pub max_concurrent: usize,
    /// `"cli"` or `"env"` when `max_concurrent` is set outside the UI,
    /// which then wins over it; `null` when Settings → Downloads controls
    /// it.
    pub max_concurrent_override: Option<&'static str>,
    /// MB/s across every running download; `null` = unlimited.
    pub bandwidth_limit_mbps: Option<f64>,
}

#[derive(Debug)]
pub enum SettingsError {
    /// "Downloads at once" must be 1 through 8.
    InvalidMaxConcurrent,
    /// The bandwidth limit must be a positive, finite number of MB/s.
    InvalidBandwidthLimit,
}

/// How many bytes/second a token bucket may hold before it starts waiting:
/// a short burst so a freshly (re)started transfer doesn't stall on its
/// first chunk, without materially loosening the limit over any longer
/// window.
const BURST_SECONDS: f64 = 1.0;

struct LimiterState {
    /// Bytes/second; `None` = unlimited (the common case stays lock-free
    /// to check via [`BandwidthLimiter::unlimited`]).
    bytes_per_sec: Option<f64>,
    available: f64,
    last_refill: tokio::time::Instant,
}

/// Throttles the combined rate of every running download (34): shared by
/// every transfer task, so the limit is on their *total* bytes/second, not
/// each one's.
pub struct BandwidthLimiter {
    state: Mutex<LimiterState>,
}

impl BandwidthLimiter {
    pub fn new(limit_mbps: Option<f64>) -> Self {
        Self {
            state: Mutex::new(LimiterState {
                bytes_per_sec: limit_mbps.map(mbps_to_bytes),
                available: 0.0,
                last_refill: tokio::time::Instant::now(),
            }),
        }
    }

    /// Change the limit live (34): takes effect on the next chunk any
    /// transfer asks for, without restarting them.
    pub fn set_limit(&self, limit_mbps: Option<f64>) {
        let mut s = self.state.lock().unwrap();
        s.bytes_per_sec = limit_mbps.map(mbps_to_bytes);
        s.available = 0.0;
        s.last_refill = tokio::time::Instant::now();
    }

    /// Wait until `bytes` has been paid for out of the shared budget
    /// (returns at once when unlimited). Call once per chunk, after
    /// reading it and before using it, so the wait paces the *next* chunk
    /// rather than the one already in hand.
    ///
    /// Concurrent callers (every running download shares one limiter, for
    /// the *total* rate across them) each debit the same pool at once,
    /// which can drive it negative; a caller then waits exactly as long as
    /// its own debit needs to be repaid by the limit's rate, so the total
    /// bytes released across every caller still averages out to the
    /// limit.
    pub async fn take(&self, bytes: u64) {
        let wait = {
            let mut s = self.state.lock().unwrap();
            let Some(limit) = s.bytes_per_sec else {
                return;
            };
            let now = tokio::time::Instant::now();
            let elapsed = now.saturating_duration_since(s.last_refill).as_secs_f64();
            // The cap only bounds a *credit* built up while idle (a
            // burst); a debit below zero is never clamped, so it still
            // reflects the full wait a caller (or several, overlapping)
            // must repay.
            s.available = (s.available + elapsed * limit).min(limit * BURST_SECONDS);
            s.last_refill = now;
            s.available -= bytes as f64;
            (s.available < 0.0).then(|| Duration::from_secs_f64(-s.available / limit))
        };
        if let Some(d) = wait {
            tokio::time::sleep(d).await;
        }
    }
}

fn mbps_to_bytes(mbps: f64) -> f64 {
    mbps * 1_000_000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn unlimited_never_waits() {
        let limiter = BandwidthLimiter::new(None);
        let start = tokio::time::Instant::now();
        limiter.take(10_000_000).await;
        assert_eq!(start.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_limit_paces_bytes_over_time() {
        // 1 MB/s; asking for 3 MB after the burst is spent takes
        // measurable (virtual) time.
        let limiter = BandwidthLimiter::new(Some(1.0));
        limiter.take(1_000_000).await; // spend the initial burst
        let start = tokio::time::Instant::now();
        limiter.take(3_000_000).await;
        assert!(start.elapsed() >= Duration::from_millis(2900));
    }

    #[tokio::test(start_paused = true)]
    async fn raising_the_limit_live_speeds_up_the_next_wait() {
        let limiter = BandwidthLimiter::new(Some(1.0));
        limiter.take(1_000_000).await;
        limiter.set_limit(Some(1_000.0)); // much faster, takes effect at once
        let start = tokio::time::Instant::now();
        limiter.take(1_000_000).await;
        assert!(start.elapsed() < Duration::from_millis(100));
    }
}
