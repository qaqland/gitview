use axum::{
    http::StatusCode,
    response::{IntoResponse, Response},
};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum DomainError {
    #[error("repository not found")]
    RepoNotFound,
    #[error("revision not found")]
    RevNotFound,
    #[error("path not found")]
    PathNotFound,
    #[error("ambiguous commit hash")]
    AmbiguousHash,
    #[error("patch exceeds export size limit")]
    PayloadTooLarge,
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("git error: {0}")]
    Git(#[from] git2::Error),
    #[error("database pool error: {0}")]
    SqlitePool(#[from] deadpool_sqlite::PoolError),
    #[error("database worker error: {0}")]
    SqliteInteract(#[from] deadpool_sqlite::InteractError),
    #[error("background task error: {0}")]
    Join(#[from] tokio::task::JoinError),
    #[error("internal error: {0}")]
    Internal(String),
}

/// Internal error detail carried on the response for request-level logging;
/// never rendered into user-facing HTML.
#[derive(Clone, Debug)]
pub(crate) struct InternalErrorCause(pub(crate) String);

use crate::url::UrlRev;

#[derive(Clone, Debug)]
pub struct AppError {
    pub status: StatusCode,
    pub message: String,
    pub repo: Option<Box<crate::data::RepositoryRecord>>,
    pub rev: Option<UrlRev>,
    pub path: Option<String>,
    rev_resolved: bool,
    /// Registered, but the first sync has not published yet.
    pub indexing: bool,
    internal_error: Option<String>,
}

impl AppError {
    pub fn not_found(
        message: impl Into<String>,
        repo: Option<crate::data::RepositoryRecord>,
    ) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            message: message.into(),
            repo: repo.map(Box::new),
            rev: None,
            path: None,
            rev_resolved: false,
            indexing: false,
            internal_error: None,
        }
    }

    pub fn bad_request(
        message: impl Into<String>,
        repo: Option<crate::data::RepositoryRecord>,
    ) -> Self {
        let mut error = Self::not_found(message, repo);
        error.status = StatusCode::BAD_REQUEST;
        error
    }

    /// Temporary, so neither a 404 nor a cacheable 200.
    pub fn indexing(repo: crate::data::RepositoryRecord) -> Self {
        let mut error = Self::not_found("repository is being indexed", Some(repo));
        error.status = StatusCode::SERVICE_UNAVAILABLE;
        error.indexing = true;
        error
    }

    pub fn internal(message: impl std::fmt::Display) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            message: "internal server error".to_string(),
            repo: None,
            rev: None,
            path: None,
            rev_resolved: false,
            indexing: false,
            internal_error: Some(message.to_string()),
        }
    }

    pub fn from_domain(err: DomainError, repo: Option<crate::data::RepositoryRecord>) -> Self {
        let status = match &err {
            DomainError::RepoNotFound
            | DomainError::RevNotFound
            | DomainError::PathNotFound
            | DomainError::AmbiguousHash => StatusCode::NOT_FOUND,
            DomainError::PayloadTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let (message, internal_error) = if status == StatusCode::INTERNAL_SERVER_ERROR {
            ("internal server error".to_string(), Some(err.to_string()))
        } else {
            (err.to_string(), None)
        };
        Self {
            status,
            message,
            repo: repo.map(Box::new),
            rev: None,
            path: None,
            rev_resolved: false,
            indexing: false,
            internal_error,
        }
    }

    /// Record request context without assuming that the revision is valid.
    pub fn with_path(mut self, rev: &UrlRev, path: &str) -> Self {
        self.rev = Some(rev.clone());
        self.path = Some(path.to_string());
        self
    }

    /// Record request context after successfully resolving the revision.
    pub fn with_resolved_path(mut self, rev: &UrlRev, path: &str) -> Self {
        self.rev_resolved = true;
        self.with_path(rev, path)
    }

    pub fn resolved_rev(&self) -> Option<&UrlRev> {
        self.rev_resolved.then_some(self.rev.as_ref()).flatten()
    }

    pub fn with_repo(mut self, repo: crate::data::RepositoryRecord) -> Self {
        self.repo = Some(Box::new(repo));
        self
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = self.status;
        let html = crate::page::render_error(&self);
        let mut response =
            (status, [("content-type", "text/html; charset=utf-8")], html).into_response();
        if let Some(error) = self.internal_error {
            response.extensions_mut().insert(InternalErrorCause(error));
        }
        response
    }
}
