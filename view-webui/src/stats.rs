//! Periodic HTTP and disk cache summary logging.
//!
//! Emits compact `INFO` summaries every hour (`window=1h`) and every 24 hours
//! (`window=24h`) using independent delta snapshots so short bursts remain
//! visible without clearing the underlying monotonic counters. On Unix,
//! `SIGUSR1` logs a cumulative `window=total` summary on demand without
//! disturbing the periodic windows, and graceful shutdown emits a final
//! cumulative summary when any traffic occurred.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior, interval_at};

use crate::cache::CacheStatsSnapshot;
use crate::timing::HttpStatsSnapshot;
use crate::web::AppState;

const HOURLY_INTERVAL: Duration = Duration::from_secs(3600);
const HOURS_PER_DAY: u64 = 24;

struct SummaryTracker {
    started_at: Instant,
    prev_1h_http: HttpStatsSnapshot,
    prev_24h_http: HttpStatsSnapshot,
    prev_1h_cache: Option<CacheStatsSnapshot>,
    prev_24h_cache: Option<CacheStatsSnapshot>,
    hours_elapsed: u64,
}

impl SummaryTracker {
    fn new(http: HttpStatsSnapshot, cache: Option<CacheStatsSnapshot>) -> Self {
        Self {
            started_at: Instant::now(),
            prev_1h_http: http,
            prev_24h_http: http,
            prev_1h_cache: cache,
            prev_24h_cache: cache,
            hours_elapsed: 0,
        }
    }

    fn on_hour_tick(&mut self, http: HttpStatsSnapshot, cache: Option<CacheStatsSnapshot>) {
        self.hours_elapsed += 1;

        let http_1h = http.delta(&self.prev_1h_http);
        let cache_1h = cache
            .zip(self.prev_1h_cache)
            .map(|(cur, prev)| cur.delta(&prev));
        self.prev_1h_http = http;
        self.prev_1h_cache = cache;
        emit_window("1h", None, http_1h, cache_1h, false);

        if self.hours_elapsed.is_multiple_of(HOURS_PER_DAY) {
            let http_24h = http.delta(&self.prev_24h_http);
            let cache_24h = cache
                .zip(self.prev_24h_cache)
                .map(|(cur, prev)| cur.delta(&prev));
            self.prev_24h_http = http;
            self.prev_24h_cache = cache;
            emit_window("24h", None, http_24h, cache_24h, false);
        }
    }

    fn emit_total(
        &self,
        http: HttpStatsSnapshot,
        cache: Option<CacheStatsSnapshot>,
        always_log: bool,
    ) {
        let uptime = format_uptime(self.started_at.elapsed());
        emit_window("total", Some(uptime.as_str()), http, cache, always_log);
    }
}

fn emit_window(
    window: &'static str,
    uptime: Option<&str>,
    http: HttpStatsSnapshot,
    cache: Option<CacheStatsSnapshot>,
    always_log: bool,
) {
    let active = !http.is_idle() || cache.is_some_and(|c| !c.is_idle());
    if !always_log && !active {
        return;
    }

    tracing::info!(
        window,
        uptime,
        requests = http.requests,
        status_304 = http.status_304,
        status_4xx = http.status_4xx,
        errors_5xx = http.errors_5xx,
        cancelled = http.cancelled,
        slow = http.slow,
        "http summary"
    );

    if let Some(cache) = cache {
        let hit_rate = format_hit_rate(cache.hits, cache.misses);
        let size_mb = format!("{:.1}", cache.bytes as f64 / (1024.0 * 1024.0));
        let max_mb = cache.max_bytes / (1024 * 1024);

        tracing::info!(
            window,
            uptime,
            hit_rate = %hit_rate,
            hits = cache.hits,
            misses = cache.misses,
            blocked = cache.blocked,
            writes = cache.writes,
            skipped_oversized = cache.skipped_oversized,
            skipped_busy = cache.skipped_busy,
            evictions = cache.evictions,
            evicted = cache.evicted,
            entries = cache.entries,
            size_mb = %size_mb,
            max_mb,
            "cache summary"
        );
    }
}

fn format_hit_rate(hits: u64, misses: u64) -> String {
    let total = hits.saturating_add(misses);
    if total == 0 {
        return "n/a".to_string();
    }
    if hits == 0 {
        return "0.0%".to_string();
    }
    if misses == 0 {
        return "100.0%".to_string();
    }
    // Avoid rounding to "0.0%" or "100.0%" while both hits and misses are non-zero.
    let pct = (hits as f64 * 100.0 / total as f64).clamp(0.1, 99.9);
    format!("{pct:.1}%")
}

fn format_uptime(elapsed: Duration) -> String {
    let secs = elapsed.as_secs();
    if secs >= 86_400 {
        format!("{}d{}h", secs / 86_400, (secs % 86_400) / 3600)
    } else if secs >= 3600 {
        format!("{}h{}m", secs / 3600, (secs % 3600) / 60)
    } else if secs >= 60 {
        format!("{}m{}s", secs / 60, secs % 60)
    } else {
        format!("{secs}s")
    }
}

/// Handle to the background summary logger task.
pub struct SummaryLogger {
    stop: Arc<Notify>,
    handle: Option<JoinHandle<()>>,
}

impl SummaryLogger {
    /// Stops the periodic timer and emits a final cumulative summary if any
    /// traffic was served.
    pub async fn shutdown(mut self) {
        self.stop.notify_one();
        if let Some(handle) = self.handle.take() {
            let _ = handle.await;
        }
    }
}

impl Drop for SummaryLogger {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

#[cfg(unix)]
type Usr1Signal = Option<tokio::signal::unix::Signal>;
#[cfg(not(unix))]
type Usr1Signal = ();

async fn recv_usr1(sig: &mut Usr1Signal) -> Option<()> {
    #[cfg(unix)]
    match sig {
        Some(stream) => stream.recv().await,
        None => std::future::pending().await,
    }
    #[cfg(not(unix))]
    {
        let _ = sig;
        std::future::pending().await
    }
}

/// Spawns the background task that logs `1h` and `24h` summaries (and `total`
/// on `SIGUSR1` on Unix or at shutdown).
pub fn spawn_summary_logger(state: &AppState) -> Result<SummaryLogger> {
    let http_metrics = Arc::clone(&state.http_metrics);
    let cache = state.cache.clone();
    let mut tracker = SummaryTracker::new(http_metrics.snapshot(), cache.stats_snapshot());
    let stop = Arc::new(Notify::new());
    let stop_task = Arc::clone(&stop);

    #[cfg(unix)]
    let mut usr1: Usr1Signal = Some({
        use tokio::signal::unix::{SignalKind, signal};
        signal(SignalKind::user_defined1())?
    });
    #[cfg(not(unix))]
    let mut usr1: Usr1Signal = ();

    let handle = tokio::spawn(async move {
        let mut ticker = interval_at(Instant::now() + HOURLY_INTERVAL, HOURLY_INTERVAL);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let shutdown = stop_task.notified();
        tokio::pin!(shutdown);

        loop {
            tokio::select! {
                _ = &mut shutdown => {
                    tracker.emit_total(http_metrics.snapshot(), cache.stats_snapshot(), false);
                    break;
                }
                _ = ticker.tick() => {
                    tracker.on_hour_tick(http_metrics.snapshot(), cache.stats_snapshot());
                }
                sig = recv_usr1(&mut usr1) => {
                    match sig {
                        Some(()) => {
                            tracker.emit_total(http_metrics.snapshot(), cache.stats_snapshot(), true);
                        }
                        None => {
                            #[cfg(unix)]
                            {
                                usr1 = None;
                            }
                        }
                    }
                }
            }
        }
    });

    Ok(SummaryLogger {
        stop,
        handle: Some(handle),
    })
}
