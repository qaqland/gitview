use std::sync::{Arc, OnceLock};

use tokio::sync::Semaphore;
use tokio::task::JoinError;

/// Bounds concurrent CPU-heavy work (highlighting, diffing, Markdown rendering)
/// so burst traffic cannot oversubscribe CPU cores and starve Tokio workers.
fn cpu_semaphore() -> &'static Arc<Semaphore> {
    static SEM: OnceLock<Arc<Semaphore>> = OnceLock::new();
    SEM.get_or_init(|| {
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2);
        // Leave headroom for Tokio async workers on small hosts, while capping
        // peak parallelism so heavy requests cannot monopolize the machine.
        let permits = cores.saturating_sub(1).clamp(1, 4);
        Arc::new(Semaphore::new(permits))
    })
}

/// Runs a blocking I/O closure on Tokio's blocking pool while preserving the
/// request's `debug_timing` context and recording the stage duration.
pub async fn spawn_blocking_io<T, F>(stage: &'static str, f: F) -> Result<T, JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let _timer = crate::debug_timing::start(stage);
    tokio::task::spawn_blocking(crate::debug_timing::bind_context(f)).await
}

/// Runs a CPU-heavy closure on the blocking pool under the shared concurrency cap.
///
/// The permit is owned by the blocking task rather than the caller's future, so
/// disconnecting a client mid-computation does not release the slot early and
/// allow oversubscription. Wait time is recorded separately as `cpu.wait`.
pub async fn spawn_cpu<T, F>(stage: &'static str, f: F) -> Result<T, JoinError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let permit = {
        let _wait = crate::debug_timing::start("cpu.wait");
        Arc::clone(cpu_semaphore())
            .acquire_owned()
            .await
            .expect("cpu semaphore is never closed")
    };
    spawn_blocking_io(stage, move || {
        let _permit = permit;
        f()
    })
    .await
}
