use std::collections::BTreeMap;

use async_trait::async_trait;

use crate::error::DomainError;

pub mod git;
pub mod sqlite;

pub use git::GitRepository;
pub use sqlite::SqliteRepository;
pub use view_query::{HistoryPage, RefCursor, RefKind, RefPage, RefRecord, RepositoryRecord};

#[derive(Clone, Debug)]
pub struct ResolvedRev {
    pub input: String,
    pub commit_hash: String,
}

#[async_trait]
pub trait RepositoryPort: Send + Sync + 'static {
    async fn list_repositories_with_head_time(
        &self,
        preferred: BTreeMap<String, String>,
    ) -> Result<Vec<(RepositoryRecord, Option<i64>)>, DomainError>;
    async fn get_repository(&self, name: &str) -> Result<Option<RepositoryRecord>, DomainError>;
    /// `preferred` is a full ref name; one that does not exist is skipped.
    async fn default_rev(
        &self,
        repo: &RepositoryRecord,
        preferred: Option<&str>,
    ) -> Result<String, DomainError>;
    async fn resolve_rev(&self, repo_id: i64, rev: &str) -> Result<ResolvedRev, DomainError>;
    /// Whether this exact full ref name exists; used to check the configuration.
    async fn has_ref(&self, repo_id: i64, full_name: &str) -> Result<bool, DomainError>;
    /// Newest first.
    async fn list_refs(
        &self,
        repo_id: i64,
        kind: RefKind,
        after: Option<RefCursor>,
        limit: usize,
    ) -> Result<RefPage, DomainError>;

    async fn root_log(
        &self,
        repo_id: i64,
        start_commit_hash: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<HistoryPage, DomainError>;

    async fn path_log(
        &self,
        repo_id: i64,
        path: &str,
        start_commit_hash: &str,
        after: Option<&str>,
        limit: usize,
    ) -> Result<HistoryPage, DomainError>;
}

#[async_trait]
pub trait GitPort: Send + Sync + 'static {
    async fn read_tree(
        &self,
        repo_path: String,
        rev: ResolvedRev,
        repo_name: String,
        path: String,
        include_readme: bool,
    ) -> Result<TreeData, DomainError>;
    async fn path_kind(
        &self,
        repo_path: String,
        hash: String,
        path: String,
    ) -> Result<Option<EntryKind>, DomainError>;
    async fn read_blob_view(
        &self,
        repo_path: String,
        hash: String,
        path: String,
    ) -> Result<BlobLookup, DomainError>;
    async fn read_preview(
        &self,
        repo_path: String,
        rev: ResolvedRev,
        repo_name: String,
        path: String,
    ) -> Result<PreviewLookup, DomainError>;
    async fn read_raw_blob(
        &self,
        repo_path: String,
        hash: String,
        path: String,
    ) -> Result<RawBlobLookup, DomainError>;
    async fn commit_diff(
        &self,
        repo_path: String,
        hash: String,
    ) -> Result<CommitDiffView, DomainError>;
    /// Pure unified diff for a commit (`/{repo}/-/commit/{hash}.diff`).
    async fn commit_diff_raw(&self, repo_path: String, hash: String)
    -> Result<String, DomainError>;
    /// Standard `git format-patch` / mbox output (`/{repo}/-/commit/{hash}.patch`).
    async fn commit_format_patch(
        &self,
        repo_path: String,
        hash: String,
    ) -> Result<String, DomainError>;
    async fn read_commits(
        &self,
        repo_path: String,
        hashes: Vec<String>,
    ) -> Result<Vec<CommitInfo>, DomainError>;
}

pub fn short_hash(hash: &str) -> String {
    hash.chars().take(8).collect()
}

#[derive(Clone, Debug)]
pub struct TreeData {
    pub entries: Vec<TreeEntryView>,
    pub readme: Option<ReadmeView>,
}

#[derive(Clone, Debug)]
pub struct ReadmeView {
    pub path: String,
    pub html: Option<String>,
}

#[derive(Clone, Debug)]
pub struct TreeEntryView {
    pub name: String,
    pub mode: String,
    pub kind: EntryKind,
    pub size: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    Tree,
    Blob,
    Commit,
    Other,
}

#[derive(Clone, Debug)]
pub enum BlobContent {
    Text { size: usize, lines: Vec<String> },
    Binary { size: usize },
    TooLarge { size: usize },
}

#[derive(Clone, Debug)]
pub enum BlobLookup {
    Tree,
    Submodule,
    Blob(BlobContent),
}

#[derive(Clone, Debug)]
pub enum PreviewLookup {
    Tree,
    Submodule,
    NotPreviewable,
    Html { size: usize, html: String },
}

#[derive(Clone, Debug)]
pub enum RawBlobLookup {
    Tree,
    Submodule,
    Blob { bytes: Vec<u8>, is_text: bool },
}

#[derive(Clone, Debug)]
pub struct CommitInfo {
    pub hash: String,
    pub short_hash: String,
    pub subject: String,
    pub message: String,
    pub author: String,
    pub author_email: String,
    pub time_label: String,
    pub authored_at: String,
    pub parent_hashes: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct LogPage {
    pub entries: Vec<CommitInfo>,
    pub next_after: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineStats {
    pub additions: usize,
    pub deletions: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineStats {
    Complete(LineStats),
    Partial(LineStats),
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffTruncation {
    Files(usize),
    Lines(usize),
    FileSize(usize),
    LineLength(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileDiffNotice {
    Binary,
    TooLarge(usize),
    Incomplete,
}

#[derive(Clone, Debug)]
pub struct ChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: String,
    pub line_stats: Option<LineStats>,
    pub is_submodule: bool,
    pub patch_lines: Vec<String>,
    pub notice: Option<FileDiffNotice>,
}

#[derive(Clone, Debug)]
pub struct CommitDiffView {
    pub commit: CommitInfo,
    pub files_changed: usize,
    pub line_stats: DiffLineStats,
    pub files: Vec<ChangedFile>,
    pub truncation: Option<DiffTruncation>,
}

impl EntryKind {
    pub fn display_name(self, name: &str) -> String {
        if self == EntryKind::Tree {
            format!("{name}/")
        } else {
            name.to_string()
        }
    }

    pub fn display_size(self, size: Option<u64>) -> String {
        if self == EntryKind::Blob {
            size.map(crate::format::human_size)
                .unwrap_or_else(|| "--".to_string())
        } else {
            "--".to_string()
        }
    }
}
