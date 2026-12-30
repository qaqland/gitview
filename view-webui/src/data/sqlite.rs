use std::collections::BTreeMap;

use async_trait::async_trait;
use deadpool_sqlite::{Config, Hook, HookError, Pool, PoolConfig, Runtime, Timeouts};
use view_query::{LogPath, QueryError};

use crate::data::{
    HistoryPage, RefCursor, RefKind, RefPage, RepositoryPort, RepositoryRecord, ResolvedRev,
};
use crate::error::DomainError;
use crate::url::UrlRev;

#[derive(Clone)]
pub struct SqliteRepository {
    pool: Pool,
}

impl SqliteRepository {
    pub fn new(path: impl Into<String>) -> anyhow::Result<Self> {
        let path = path.into();
        anyhow::ensure!(
            std::path::Path::new(&path).exists(),
            "database not found: {path}"
        );
        let max_size = std::thread::available_parallelism()
            .map(|n| n.get() * 2)
            .unwrap_or(8)
            .clamp(4, 16);
        let mut cfg = Config::new(path);
        cfg.pool = Some(PoolConfig {
            max_size,
            timeouts: Timeouts::wait_millis(5_000),
            ..Default::default()
        });
        let pool = cfg
            .builder(Runtime::Tokio1)?
            .post_create(Hook::async_fn(|conn, _| {
                Box::pin(async move {
                    conn.interact(|conn| view_query::configure_connection(conn))
                        .await
                        .map_err(|err| HookError::Message(err.to_string().into()))?
                        .map_err(|err| HookError::Message(err.to_string().into()))
                })
            }))
            .build()?;
        Ok(Self { pool })
    }

    async fn interact<T, F>(&self, operation: &'static str, f: F) -> Result<T, DomainError>
    where
        T: Send + 'static,
        F: FnOnce(&rusqlite::Connection) -> Result<T, DomainError> + Send + 'static,
    {
        let conn = {
            let _timer = crate::timing::start("sqlite.pool_wait");
            self.pool.get().await?
        };
        let _timer = crate::timing::start(operation);
        conn.interact(move |conn| {
            let tx = conn.transaction()?;
            let result = f(&tx)?;
            tx.commit()?;
            Ok(result)
        })
        .await?
    }
}

#[async_trait]
impl RepositoryPort for SqliteRepository {
    async fn list_repositories_with_head_time(
        &self,
        preferred: BTreeMap<String, String>,
    ) -> Result<Vec<(RepositoryRecord, Option<i64>)>, DomainError> {
        self.interact("sqlite.list_repositories", move |conn| {
            view_query::list_repositories_with_head_time(conn, |name| {
                preferred.get(name).map(String::as_str)
            })
            .map_err(query_error)
        })
        .await
    }

    async fn get_repository(&self, name: &str) -> Result<Option<RepositoryRecord>, DomainError> {
        let name = name.to_string();
        self.interact("sqlite.get_repository", move |conn| {
            view_query::get_repository(conn, &name).map_err(query_error)
        })
        .await
    }

    async fn default_rev(
        &self,
        repo: &RepositoryRecord,
        preferred: Option<&str>,
    ) -> Result<UrlRev, DomainError> {
        let repo = repo.clone();
        let preferred = preferred.map(str::to_owned);
        self.interact("sqlite.default_rev", move |conn| {
            let head = view_query::head_ref(conn, &repo, preferred.as_deref())
                .map_err(query_error)?
                .ok_or(DomainError::RevNotFound)?;
            UrlRev::from_full_ref(&head.full_name).ok_or(DomainError::RevNotFound)
        })
        .await
    }

    async fn resolve_rev(&self, repo_id: i64, rev: UrlRev) -> Result<ResolvedRev, DomainError> {
        self.interact("sqlite.resolve_rev", move |conn| {
            let full;
            let query = match &rev {
                UrlRev::Commit(hash) => view_query::Rev::Commit(hash),
                _ => {
                    full = rev.full_ref().ok_or(DomainError::RevNotFound)?;
                    view_query::Rev::Ref(&full)
                }
            };
            let commit_hash = view_query::resolve_rev(conn, repo_id, query).map_err(query_error)?;
            Ok(ResolvedRev { rev, commit_hash })
        })
        .await
    }

    async fn has_ref(&self, repo_id: i64, full_name: &str) -> Result<bool, DomainError> {
        let full_name = full_name.to_string();
        self.interact("sqlite.has_ref", move |conn| {
            let found = view_query::get_ref(conn, repo_id, &full_name).map_err(query_error)?;
            Ok(found.is_some())
        })
        .await
    }

    async fn list_refs(
        &self,
        repo_id: i64,
        kind: RefKind,
        after: Option<RefCursor>,
        limit: usize,
    ) -> Result<RefPage, DomainError> {
        self.interact("sqlite.list_refs", move |conn| {
            view_query::list_refs(conn, repo_id, kind, after.as_ref(), limit).map_err(query_error)
        })
        .await
    }

    async fn root_log(
        &self,
        repo_id: i64,
        start_commit_hash: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<HistoryPage, DomainError> {
        let start_commit_hash = start_commit_hash.to_string();
        let after = after.map(str::to_owned);
        self.interact("sqlite.root_log", move |conn| {
            view_query::root_log(conn, repo_id, &start_commit_hash, after.as_deref(), limit)
                .map_err(query_error)
        })
        .await
    }

    async fn path_log(
        &self,
        repo_id: i64,
        path: &str,
        start_commit_hash: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<HistoryPage, DomainError> {
        let path = path.to_string();
        let start_commit_hash = start_commit_hash.to_string();
        let after = after.map(str::to_owned);
        self.interact("sqlite.path_log", move |conn| {
            view_query::path_log(
                conn,
                repo_id,
                &start_commit_hash,
                LogPath::ByName(&path),
                after.as_deref(),
                limit,
            )
            .map_err(query_error)
        })
        .await
    }
}

fn query_error(err: QueryError) -> DomainError {
    match err {
        QueryError::RepoNotFound => DomainError::RepoNotFound,
        QueryError::InvalidLogPath => DomainError::PathNotFound,
        QueryError::RevNotFound | QueryError::InvalidHash | QueryError::InvalidCursor => {
            DomainError::RevNotFound
        }
        // Callers validate limits and parse cursors before querying.
        err @ (QueryError::InvalidLimit | QueryError::InvalidRefCursor) => {
            DomainError::Internal(err.to_string())
        }
        QueryError::AmbiguousHash => DomainError::AmbiguousHash,
        QueryError::IncompleteIndex(reason) => {
            DomainError::Internal(format!("index is incomplete or inconsistent: {reason}"))
        }
        QueryError::Sqlite(err) => DomainError::Sqlite(err),
    }
}
