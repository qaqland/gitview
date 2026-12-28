use std::{
    env,
    io::{self, IsTerminal},
    net::SocketAddr,
    path::PathBuf,
    time::Instant,
};

use anyhow::{Context, Result, anyhow, ensure};
use axum::{ServiceExt, extract::Request};
use getopts::Options;
use tokio::net::TcpListener;
use tower_http::normalize_path::NormalizePath;
use tracing_subscriber::EnvFilter;

use app::cache::DiskCache;
use app::config::{AppConfig, Cli};
use app::data::{GitRepository, SqliteRepository};
use app::web::{AppState, router};

const USAGE: &str = "Usage: view-webui [-c CONFIG] [-t DB] [-b ADDR]";
// Keep third-party crates at WARN while showing this service's lifecycle logs.
const DEFAULT_LOG_FILTER: &str = "warn,app=info,view_webui=info";

/// `None` when `-h` or `-v` already answered.
fn parse_args() -> Result<Option<Cli>> {
    let mut opts = Options::new();
    opts.optopt("c", "", "Lua configuration file", "CONFIG");
    opts.optopt("t", "", "SQLite database (or VIEW_DATABASE)", "DB");
    opts.optopt("b", "", "Listen address (default 127.0.0.1:3000)", "ADDR");
    opts.optflag("h", "help", "Show this help");
    opts.optflag("v", "", "Show the version");
    let matches = opts
        .parse(env::args_os().skip(1))
        .map_err(|err| anyhow!("{err}\n{USAGE}"))?;
    if matches.opt_present("h") {
        print!("{}", opts.usage(USAGE));
        return Ok(None);
    }
    if matches.opt_present("v") {
        println!("view-webui {}", app::VERSION);
        return Ok(None);
    }
    ensure!(matches.free.is_empty(), "unexpected argument\n{USAGE}");
    let env_database = match env::var("VIEW_DATABASE") {
        Err(env::VarError::NotPresent) => None,
        value => Some(value.context("VIEW_DATABASE")?),
    };
    Ok(Some(Cli {
        config: matches.opt_str("c").map(PathBuf::from),
        database: matches.opt_str("t"),
        bind: matches.opt_str("b"),
        env_database,
    }))
}

fn log_filter() -> EnvFilter {
    match env::var(EnvFilter::DEFAULT_ENV) {
        Ok(value) if !value.trim().is_empty() => EnvFilter::builder().parse_lossy(value),
        _ => EnvFilter::new(DEFAULT_LOG_FILTER),
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(log_filter())
        .with_ansi(io::stdout().is_terminal())
        .init();

    let Some(cli) = parse_args()? else {
        return Ok(());
    };
    let config = AppConfig::load(&cli)?;
    let cache = match config.cache_dir.as_deref() {
        Some(dir) => DiskCache::open(dir, config.cache_max_bytes)?,
        None => DiskCache::disabled(),
    };
    tracing::info!(
        version = app::VERSION,
        config = %config.source,
        database = %config.database,
        cache = cache
            .dir()
            .map(|p| p.display().to_string())
            .as_deref()
            .unwrap_or("disabled"),
        "starting"
    );

    let repo_port = SqliteRepository::new(&config.database)?;
    let git_port = GitRepository::new();
    let bind: SocketAddr = config.bind.parse()?;
    let state = AppState::with_cache(repo_port, git_port, cache.clone(), config);
    state.warn_config_problems().await;
    // Initialize syntax/theme OnceLocks before accepting requests so the first
    // request never pays cold-start latency or blocks an async worker.
    let warmup_started = Instant::now();
    app::highlight::warmup();
    tracing::debug!(
        elapsed_ms = warmup_started.elapsed().as_millis() as u64,
        "syntax highlighting warmed up"
    );
    #[cfg(unix)]
    reload_on_hangup(state.clone(), cli)?;

    let listener = TcpListener::bind(bind).await?;
    let bind = listener.local_addr().unwrap_or(bind);
    let summary_logger = app::stats::spawn_summary_logger(&state)?;
    tracing::info!(%bind, "listening");
    // Outside the router: trimming must happen before route matching.
    let app = NormalizePath::trim_trailing_slash(router(state));
    axum::serve(listener, ServiceExt::<Request>::into_make_service(app))
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    cache.flush().await;
    summary_logger.shutdown().await;
    tracing::info!("shutdown complete");
    Ok(())
}

#[cfg(unix)]
fn reload_on_hangup(state: AppState, cli: Cli) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};

    let mut hangup = signal(SignalKind::hangup())?;
    tokio::spawn(async move {
        while hangup.recv().await.is_some() {
            state.reload(&cli).await;
        }
    });
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl+C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install signal handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    let signal = tokio::select! {
        _ = ctrl_c => "SIGINT",
        _ = terminate => "SIGTERM",
    };
    tracing::info!(signal, "signal received, starting graceful shutdown");
}
