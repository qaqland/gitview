use std::collections::BTreeMap;

use async_trait::async_trait;
use deadpool_sqlite::{Config, Hook, HookError, Pool, Runtime};
use view_query::{LogPath, QueryError, RefKind};

use crate::data::{HistoryPage, RefRecord, RepositoryPort, RepositoryRecord, ResolvedRev};
use crate::error::DomainError;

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
        let cfg = Config::new(path);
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
            let _timer = crate::debug_timing::start("sqlite.pool_wait");
            self.pool.get().await?
        };
        let _timer = crate::debug_timing::start(operation);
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
    ) -> Result<String, DomainError> {
        let repo = repo.clone();
        let preferred = preferred.map(str::to_owned);
        self.interact("sqlite.default_rev", move |conn| {
            let rev =
                view_query::head_rev(conn, &repo, preferred.as_deref()).map_err(query_error)?;
            Ok(url_rev(&rev.input))
        })
        .await
    }

    async fn resolve_rev(&self, repo_id: i64, rev: &str) -> Result<ResolvedRev, DomainError> {
        let rev = rev.to_string();
        self.interact("sqlite.resolve_rev", move |conn| {
            let resolved = if rev.len() >= 8 && rev.bytes().all(|b| b.is_ascii_hexdigit()) {
                view_query::resolve_hash(conn, repo_id, &rev)
            } else {
                view_query::resolve_ref(conn, repo_id, &full_ref_name(&rev))
            }
            .map_err(query_error)?;
            Ok(ResolvedRev {
                input: rev,
                commit_hash: resolved.commit_hash,
            })
        })
        .await
    }

    async fn has_ref(&self, repo_id: i64, full_name: &str) -> Result<bool, DomainError> {
        let full_name = full_name.to_string();
        let exists = self
            .interact("sqlite.has_ref", move |conn| {
                let exists = match view_query::resolve_ref(conn, repo_id, &full_name) {
                    Ok(_) => true,
                    Err(QueryError::RevNotFound) => false,
                    Err(error) => return Err(query_error(error)),
                };
                Ok(exists)
            })
            .await?;
        Ok(exists)
    }

    async fn list_refs(&self, repo_id: i64, ref_type: i64) -> Result<Vec<RefRecord>, DomainError> {
        let kind = if ref_type == 0 {
            RefKind::Branch
        } else {
            RefKind::Tag
        };
        self.interact("sqlite.list_refs", move |conn| {
            let refs = view_query::list_refs(conn, repo_id, kind).map_err(query_error)?;
            Ok(refs.into_iter().map(map_ref).collect())
        })
        .await
    }

    async fn list_refs_limited(
        &self,
        repo_id: i64,
        ref_type: i64,
        limit: usize,
    ) -> Result<Vec<RefRecord>, DomainError> {
        let kind = if ref_type == 0 {
            RefKind::Branch
        } else {
            RefKind::Tag
        };
        self.interact("sqlite.list_refs_limited", move |conn| {
            let refs =
                view_query::list_refs_limited(conn, repo_id, kind, limit).map_err(query_error)?;
            Ok(refs.into_iter().map(map_ref).collect())
        })
        .await
    }

    async fn get_ref(&self, repo_id: i64, rev: &str) -> Result<Option<RefRecord>, DomainError> {
        let full_name = full_ref_name(rev);
        self.interact("sqlite.get_ref", move |conn| {
            let record = view_query::get_ref(conn, repo_id, &full_name).map_err(query_error)?;
            Ok(record.map(map_ref))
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

fn map_ref(record: view_query::RefRecord) -> RefRecord {
    RefRecord {
        full_name: record.full_name,
        show_name: record.show_name.replace('/', ":"),
        commit_hash: record.commit_hash,
        time: record.time,
    }
}

/// Branch names travel as `:` in URLs, tags are prefixed with `tag/`.
fn full_ref_name(rev: &str) -> String {
    let name = rev.replace(':', "/");
    match name.strip_prefix("tag/") {
        Some(tag) => format!("refs/tags/{tag}"),
        None => format!("refs/heads/{name}"),
    }
}

fn url_rev(full_name: &str) -> String {
    if let Some(tag) = full_name.strip_prefix("refs/tags/") {
        format!("tag/{}", tag.replace('/', ":"))
    } else {
        full_name
            .strip_prefix("refs/heads/")
            .unwrap_or(full_name)
            .replace('/', ":")
    }
}

fn query_error(err: QueryError) -> DomainError {
    match err {
        QueryError::RepoNotFound => DomainError::RepoNotFound,
        QueryError::InvalidLogPath => DomainError::PathNotFound,
        QueryError::RevNotFound
        | QueryError::InvalidHash
        | QueryError::InvalidLimit
        | QueryError::InvalidCursor => DomainError::RevNotFound,
        QueryError::AmbiguousHash => DomainError::AmbiguousHash,
        QueryError::IncompleteIndex(reason) => {
            DomainError::Internal(format!("index is incomplete or inconsistent: {reason}"))
        }
        QueryError::Sqlite(err) => DomainError::Sqlite(err),
    }
}
