use std::sync::{Arc, OnceLock};

use arc_swap::ArcSwap;
use axum::{
    Router,
    extract::{Request, State},
    http::header,
    middleware,
    response::IntoResponse,
    routing::get,
};

use crate::cache::DiskCache;
use crate::config::{self, AppConfig, Cli};
use crate::data::{GitRepository, RepositoryPort, SqliteRepository};
use crate::error::AppError;
use crate::page;
use crate::timing::HttpMetrics;

/// Top-level static routes registered ahead of `/{repo}`.
const STATIC_TOP_LEVEL_ROUTES: &[&str] = &["llms.txt"];

#[derive(Clone)]
pub struct AppState {
    pub repo_port: SqliteRepository,
    pub git_port: GitRepository,
    pub cache: DiskCache,
    pub http_metrics: Arc<HttpMetrics>,
    pub config: Arc<ArcSwap<AppConfig>>,
}

impl AppState {
    pub fn new(repo_port: SqliteRepository, git_port: GitRepository, config: AppConfig) -> Self {
        Self::with_cache(repo_port, git_port, DiskCache::disabled(), config)
    }

    pub fn with_cache(
        repo_port: SqliteRepository,
        git_port: GitRepository,
        cache: DiskCache,
        config: AppConfig,
    ) -> Self {
        Self {
            repo_port,
            git_port,
            cache,
            http_metrics: Arc::new(HttpMetrics::default()),
            config: Arc::new(ArcSwap::from_pointee(config)),
        }
    }

    /// Re-reads the configuration file; a broken one leaves the old settings in place.
    pub async fn reload(&self, cli: &Cli) {
        if cli.config.is_none() {
            return;
        }
        let cli = cli.clone();
        let result =
            crate::runtime::spawn_blocking_io("config.reload", move || AppConfig::load(&cli)).await;
        let mut next = match result {
            Ok(Ok(next)) => next,
            Ok(Err(error)) => {
                tracing::error!("reload failed, keeping the old configuration: {error:#}");
                return;
            }
            Err(error) => {
                tracing::error!("reload task failed, keeping the old configuration: {error}");
                return;
            }
        };
        let old = self.config.load_full();
        if next.database != old.database
            || next.bind != old.bind
            || next.cache_dir != old.cache_dir
            || next.cache_max_bytes != old.cache_max_bytes
        {
            tracing::warn!("changes to server settings (database, bind, cache) need a restart");
            next.database.clone_from(&old.database);
            next.bind.clone_from(&old.bind);
            next.cache_dir.clone_from(&old.cache_dir);
            next.cache_max_bytes = old.cache_max_bytes;
        }
        next.generation = old.generation + 1;
        let next = Arc::new(next);
        self.config.store(Arc::clone(&next));
        tracing::info!(config = %next.source, generation = next.generation, "configuration reloaded");
        self.warn_config_problems().await;
    }

    /// Startup and reload only: a repository may still be registered, and a
    /// configured ref may still be synced. Never called per request.
    pub async fn warn_config_problems(&self) {
        for &name in STATIC_TOP_LEVEL_ROUTES {
            if let Ok(Some(_)) = self.repo_port.get_repository(name).await {
                tracing::warn!(
                    repo = name,
                    "repository entry '/{name}' is shadowed by a static route"
                );
            }
        }
        let config = self.config.load_full();
        for name in config.site.repo_names() {
            let repo = match self.repo_port.get_repository(name).await {
                Ok(Some(repo)) => repo,
                Ok(None) => {
                    tracing::warn!(repo = name, "configured repository is not registered");
                    continue;
                }
                Err(error) => {
                    tracing::warn!(%error, "cannot check configured repositories");
                    return;
                }
            };
            let Some(preferred) = config.site.default_ref(name) else {
                continue;
            };
            match self.repo_port.has_ref(repo.id, preferred).await {
                Ok(true) => {}
                Ok(false) => tracing::warn!(
                    repo = name,
                    default_ref = preferred,
                    "configured default_ref does not exist"
                ),
                Err(error) => {
                    tracing::warn!(%error, "cannot check configured default refs");
                    return;
                }
            }
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(page::repos::handler))
        .route("/llms.txt", get(llms_txt))
        .route("/static/view.css", get(css))
        .route("/{repo}", get(page::tree::default_handler))
        .route("/{repo}/-", get(page::tree::default_handler))
        .route("/{repo}/-/tags", get(page::refs::tags_handler))
        .route("/{repo}/-/branches", get(page::refs::branches_handler))
        .route("/{repo}/-/tree", get(page::tree::default_handler))
        .route("/{repo}/-/tree/{*tail}", get(page::tree::handler))
        .route("/{repo}/-/blob/{*tail}", get(page::blob::handler))
        .route(
            "/{repo}/-/preview/{*tail}",
            get(page::blob::preview_handler),
        )
        .route("/{repo}/-/raw/{*tail}", get(page::blob::raw_blob))
        .route("/{repo}/-/log/{*tail}", get(page::history::handler))
        .route("/{repo}/-/commit/{hash}", get(page::commit::handler))
        .fallback(not_found)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            config::scope_request,
        ))
        .layer(middleware::from_fn_with_state(
            Arc::clone(&state.http_metrics),
            crate::timing::scope_request,
        ))
        .with_state(state)
}

async fn llms_txt() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        include_str!("../static/llms.txt"),
    )
}

fn stylesheet() -> &'static str {
    static CSS: OnceLock<String> = OnceLock::new();
    CSS.get_or_init(|| {
        let mut css = String::from(include_str!("../static/view.css"));
        css.push_str(crate::highlight::theme_css());
        css
    })
}

async fn css() -> impl IntoResponse {
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        stylesheet(),
    )
}

async fn not_found(State(state): State<AppState>, request: Request) -> impl IntoResponse {
    let repo_name = crate::url::repo_from_path(request.uri().path());
    let repo = match repo_name {
        Some(name) => state.repo_port.get_repository(&name).await.ok().flatten(),
        None => None,
    };
    AppError::not_found(format!("path not found: {}", request.uri().path()), repo)
}
