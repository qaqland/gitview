use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::Request,
    http::{HeaderName, HeaderValue, Method, StatusCode},
    middleware::Next,
    response::Response,
};

use crate::error::InternalErrorCause;

const SLOW_REQUEST_THRESHOLD: Duration = Duration::from_millis(500);
const MAX_LOG_PATH_BYTES: usize = 256;

tokio::task_local! {
    static CONTEXT: TimingContext;
}

#[derive(Clone)]
struct TimingContext {
    inner: Arc<TimingInner>,
}

struct TimingInner {
    started: Instant,
    stages: Mutex<Vec<StageTiming>>,
}

#[derive(Clone)]
struct StageTiming {
    name: &'static str,
    total: Duration,
}

struct TimingSnapshot {
    total: Duration,
    stages: Vec<StageTiming>,
}

pub(crate) struct Timer {
    active: Option<(TimingContext, &'static str, Instant)>,
}

impl TimingContext {
    fn new() -> Self {
        Self {
            inner: Arc::new(TimingInner {
                started: Instant::now(),
                stages: Mutex::new(Vec::new()),
            }),
        }
    }

    fn record(&self, name: &'static str, elapsed: Duration) {
        let mut stages = self
            .inner
            .stages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(stage) = stages.iter_mut().find(|stage| stage.name == name) {
            stage.total += elapsed;
        } else {
            stages.push(StageTiming {
                name,
                total: elapsed,
            });
        }
    }

    fn snapshot(&self) -> TimingSnapshot {
        let stages = self
            .inner
            .stages
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        TimingSnapshot {
            total: self.inner.started.elapsed(),
            stages,
        }
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        if let Some((context, name, started)) = self.active.take() {
            context.record(name, started.elapsed());
        }
    }
}

const SERVER_TIMING: HeaderName = HeaderName::from_static("server-timing");

/// Times every request, reports stages through `Server-Timing`, and emits
/// request logs for server errors (`ERROR`), slow requests (`WARN`), and all
/// requests at `DEBUG`.
pub(crate) async fn scope_request(request: Request, next: Next) -> Response {
    let method = request.method().clone();
    let uri = request.uri().clone();
    let context = TimingContext::new();
    let mut response = CONTEXT.scope(context.clone(), next.run(request)).await;
    let snapshot = context.snapshot();
    if let Ok(value) = HeaderValue::from_str(&server_timing(&snapshot)) {
        response.headers_mut().insert(SERVER_TIMING, value);
    }
    log_request(&method, uri.path(), &response, &snapshot);
    response
}

pub(crate) fn request_elapsed() -> Option<Duration> {
    CONTEXT
        .try_with(|context| context.inner.started.elapsed())
        .ok()
}

pub(crate) fn start(name: &'static str) -> Timer {
    let active = CONTEXT
        .try_with(|context| (context.clone(), name, Instant::now()))
        .ok();
    Timer { active }
}

/// Task-local context does not automatically follow `spawn_blocking`.
pub(crate) fn bind_context<F, T>(f: F) -> impl FnOnce() -> T
where
    F: FnOnce() -> T,
{
    let context = CONTEXT.try_with(Clone::clone).ok();
    move || match context {
        Some(context) => CONTEXT.sync_scope(context, f),
        None => f(),
    }
}

fn server_timing(snapshot: &TimingSnapshot) -> String {
    let mut header = String::new();
    for stage in &snapshot.stages {
        if !header.is_empty() {
            header.push_str(", ");
        }
        header.extend(stage.name.chars().map(token_char));
        let _ = write!(header, ";dur={}", whole_millis(stage.total));
    }
    if !header.is_empty() {
        header.push_str(", ");
    }
    let _ = write!(header, "total;dur={}", whole_millis(snapshot.total));
    header
}

/// Whole milliseconds, matching the footer's precision. `as_millis` alone would
/// truncate, so a 0.9ms stage would read as 0 instead of 1.
fn whole_millis(duration: Duration) -> u128 {
    (duration + Duration::from_micros(500)).as_millis()
}

/// Metric names are RFC 7230 tokens; one stray character drops the whole metric.
fn token_char(c: char) -> char {
    if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
        c
    } else {
        '_'
    }
}

fn log_request(method: &Method, raw_path: &str, response: &Response, snapshot: &TimingSnapshot) {
    let status = response.status();
    let cause = response
        .extensions()
        .get::<InternalErrorCause>()
        .map(|cause| cause.0.as_str());
    // 503 is used for repositories still being indexed, not server failures.
    let error = cause.or_else(|| {
        (status.is_server_error() && status != StatusCode::SERVICE_UNAVAILABLE)
            .then_some("internal server error")
    });
    let is_slow = snapshot.total >= SLOW_REQUEST_THRESHOLD;
    if error.is_none() && !is_slow && !tracing::enabled!(tracing::Level::DEBUG) {
        return;
    }

    let path = truncate_path(raw_path, MAX_LOG_PATH_BYTES);
    let total_ms = whole_millis(snapshot.total) as u64;
    let stages = format_stages(&snapshot.stages);

    macro_rules! emit {
        ($level:ident, $msg:literal) => {
            tracing::$level!(
                %method,
                path = path.as_ref(),
                status = status.as_u16(),
                total_ms,
                stages = stages.as_deref(),
                error = error.map(tracing::field::debug),
                $msg
            );
        };
    }

    if error.is_some() {
        emit!(error, "request failed");
    } else if is_slow {
        emit!(warn, "slow request");
    } else {
        emit!(debug, "request");
    }
}

fn format_stages(stages: &[StageTiming]) -> Option<String> {
    if stages.is_empty() {
        return None;
    }
    let mut summary = String::new();
    for stage in stages {
        if !summary.is_empty() {
            summary.push(' ');
        }
        let _ = write!(summary, "{}={}ms", stage.name, whole_millis(stage.total));
    }
    Some(summary)
}

fn truncate_path(path: &str, max_bytes: usize) -> Cow<'_, str> {
    if path.len() <= max_bytes {
        return Cow::Borrowed(path);
    }
    let mut end = max_bytes;
    while end > 0 && !path.is_char_boundary(end) {
        end -= 1;
    }
    Cow::Owned(format!("{}...", &path[..end]))
}
