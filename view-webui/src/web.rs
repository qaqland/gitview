use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwap;
use axum::{
    Router,
    extract::{Request, State},
    http::header,
    middleware,
    response::IntoResponse,
    routing::get,
};

use crate::config::{self, AppConfig, Cli};
use crate::data::{GitRepository, RepositoryPort, SqliteRepository};
use crate::error::AppError;
use crate::page;

#[derive(Clone)]
pub struct AppState {
    pub repo_port: SqliteRepository,
    pub git_port: GitRepository,
    pub config: Arc<ArcSwap<AppConfig>>,
    config_generation: Arc<AtomicU64>,
}

impl AppState {
    pub fn new(repo_port: SqliteRepository, git_port: GitRepository, config: AppConfig) -> Self {
        Self {
            repo_port,
            git_port,
            config: Arc::new(ArcSwap::from_pointee(config)),
            config_generation: Arc::new(AtomicU64::new(1)),
        }
    }

    pub fn config_generation(&self) -> u64 {
        self.config_generation.load(Ordering::Relaxed)
    }

    /// Re-reads the configuration file; a broken one leaves the old settings in place.
    pub async fn reload(&self, cli: &Cli) {
        let mut next = match AppConfig::reload(cli) {
            Ok(next) => next,
            Err(error) => {
                tracing::error!("reload failed, keeping the old configuration: {error:#}");
                return;
            }
        };
        let old = self.config.load_full();
        if next.database != old.database || next.bind != old.bind {
            tracing::warn!("changes to database or bind need a restart");
            next.database.clone_from(&old.database);
            next.bind.clone_from(&old.bind);
        }
        self.config.store(Arc::new(next));
        self.config_generation.fetch_add(1, Ordering::Relaxed);
        tracing::info!("configuration reloaded");
        self.warn_config_problems().await;
    }

    /// Startup and reload only: a repository may still be registered, and a
    /// configured ref may still be synced. Never called per request.
    pub async fn warn_config_problems(&self) {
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
                    "configured default-ref does not exist"
                ),
                Err(error) => {
                    tracing::warn!(%error, "cannot check configured default-refs");
                    return;
                }
            }
        }
    }
}

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/", get(page::repo_list::handler))
        .route("/llms.txt", get(llms_txt))
        .route("/static/view.css", get(css))
        .route("/{repo}", get(page::tree::default_handler))
        .route("/{repo}/-/refs", get(page::refs::handler))
        .route("/{repo}/-/refs/{mode}", get(page::refs::path_root_handler))
        .route(
            "/{repo}/-/refs/{mode}/{*path}",
            get(page::refs::path_handler),
        )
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
        .layer(middleware::from_fn(crate::debug_timing::scope_request))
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

async fn css() -> impl IntoResponse {
    let css = match config::current().site.css() {
        Some(path) => std::fs::read_to_string(path)
            .map(std::borrow::Cow::Owned)
            .unwrap_or(std::borrow::Cow::Borrowed(include_str!(
                "../static/view.css"
            ))),
        None => std::borrow::Cow::Borrowed(include_str!("../static/view.css")),
    };
    let mut css = css.into_owned();
    css.push_str(crate::highlight::theme_css());
    (
        [
            (header::CONTENT_TYPE, "text/css; charset=utf-8"),
            (header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        css,
    )
}

async fn not_found(State(state): State<AppState>, request: Request) -> impl IntoResponse {
    let repo_name = request
        .uri()
        .path()
        .trim_start_matches('/')
        .split('/')
        .next()
        .filter(|name| !name.is_empty());
    let repo_name = repo_name.and_then(crate::url::decode);
    let repo = match repo_name {
        Some(name) => state.repo_port.get_repository(&name).await.ok().flatten(),
        None => None,
    };
    AppError::not_found(format!("path not found: {}", request.uri().path()), repo)
}
