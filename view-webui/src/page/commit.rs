use askama::Template;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Response},
};

use super::{
    Layout, PageFrame, apply_cache_headers, etag_matches, is_full_commit_hash,
    not_modified_response, require_repo, weak_etag,
};
use crate::data::{
    CommitDiffView, CommitInfo, DiffLineStats, DiffTruncation, FileDiffNotice, GitPort, LineStats,
    RepositoryPort, RepositoryRecord, ResolvedRev, short_hash,
};
use crate::error::{AppError, DomainError};
use crate::format::human_size;
use crate::url::path_route;
use crate::web::AppState;

#[derive(Clone, Debug)]
pub struct CommitPage {
    pub repo: RepositoryRecord,
    pub diff: CommitDiffView,
}

enum FileNotice {
    Binary,
    TooLarge(String),
    Incomplete,
}

struct ChangedFileRow {
    path: String,
    old_path: Option<String>,
    status: String,
    line_stats: Option<LineStats>,
    blob_href: Option<String>,
    view_label: &'static str,
    anchor: String,
    diff: Vec<DiffLine>,
    notice: Option<FileNotice>,
}

struct DiffLine {
    class: &'static str,
    text: String,
}

struct Parent {
    short: String,
    href: String,
}

#[derive(Template)]
#[template(path = "commit.html")]
struct CommitTemplate {
    layout: Layout,
    commit: CommitInfo,
    parents: Vec<Parent>,
    message: String,
    files_changed: usize,
    line_stats: DiffLineStats,
    files: Vec<ChangedFileRow>,
    diff_href: String,
    patch_href: String,
    files_truncated: bool,
    truncation_reason: Option<String>,
}

pub async fn handler(
    State(state): State<AppState>,
    Path((repo_name, raw_hash)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let (format, hash) = if let Some(h) = raw_hash.strip_suffix(".patch") {
        ("patch", h)
    } else if let Some(h) = raw_hash.strip_suffix(".diff") {
        ("diff", h)
    } else {
        ("html", raw_hash.as_str())
    };

    let repo = require_repo(&state, &repo_name).await?;
    let rev = state
        .repo_port
        .resolve_rev(repo.id, hash)
        .await
        .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?;

    let immutable = is_full_commit_hash(&rev);
    let etag = weak_etag(&state, format, &rev.commit_hash, None);
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, immutable, false));
    }

    if format == "diff" {
        let diff = state
            .git_port
            .commit_diff_raw(repo.path.clone(), rev.commit_hash.clone())
            .await
            .map_err(|e| AppError::from_domain(e, Some(repo)))?;
        let mut response = (
            [
                (
                    header::CONTENT_TYPE,
                    "text/plain; charset=utf-8".to_string(),
                ),
                (header::CONTENT_DISPOSITION, "inline".to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; sandbox".to_string(),
                ),
            ],
            diff,
        )
            .into_response();
        apply_cache_headers(&mut response, &etag, immutable, false);
        return Ok(response);
    }

    if format == "patch" {
        let patch = state
            .git_port
            .commit_format_patch(repo.path.clone(), rev.commit_hash.clone())
            .await
            .map_err(|e| AppError::from_domain(e, Some(repo)))?;
        let mut response = (
            [
                (
                    header::CONTENT_TYPE,
                    "text/plain; charset=utf-8".to_string(),
                ),
                (header::CONTENT_DISPOSITION, "inline".to_string()),
                (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
                (
                    header::CONTENT_SECURITY_POLICY,
                    "default-src 'none'; sandbox".to_string(),
                ),
            ],
            patch,
        )
            .into_response();
        apply_cache_headers(&mut response, &etag, immutable, false);
        return Ok(response);
    }

    let page = load(&state.git_port, &repo, &rev)
        .await
        .map_err(|e| AppError::from_domain(e, Some(repo)))?;
    let html = render_page(&page)?;
    let mut response = Html(html).into_response();
    apply_cache_headers(&mut response, &etag, immutable, false);
    Ok(response)
}

pub async fn load<G: GitPort>(
    git_port: &G,
    repo: &RepositoryRecord,
    rev: &ResolvedRev,
) -> Result<CommitPage, DomainError> {
    let diff = git_port
        .commit_diff(repo.path.clone(), rev.commit_hash.clone())
        .await?;
    Ok(CommitPage {
        repo: repo.clone(),
        diff,
    })
}

fn render_page(page: &CommitPage) -> Result<String, AppError> {
    let repo = &page.repo.name;
    let diff = &page.diff;
    let c = &diff.commit;
    let layout = Layout::new(PageFrame::Commit { repo, commit: c });
    let files = diff
        .files
        .iter()
        .enumerate()
        .map(|(idx, file)| {
            let deleted = file.status == "deleted";
            let view_rev = if deleted {
                c.parent_hashes.first().map(String::as_str)
            } else {
                Some(c.hash.as_str())
            };
            let view_path = if deleted {
                file.old_path.as_deref().unwrap_or(&file.path)
            } else {
                &file.path
            };
            ChangedFileRow {
                path: file.path.clone(),
                old_path: file.old_path.clone(),
                status: file.status.clone(),
                line_stats: file.line_stats,
                blob_href: view_rev
                    .filter(|_| !file.is_submodule)
                    .map(|rev| path_route(repo, "blob", rev, view_path)),
                view_label: if file.is_submodule {
                    "Submodule"
                } else if deleted {
                    "View before deletion"
                } else {
                    "View file"
                },
                anchor: format!("diff-{}", idx + 1),
                diff: file
                    .patch_lines
                    .iter()
                    .map(|line| DiffLine {
                        class: diff_line_class(line),
                        text: line.clone(),
                    })
                    .collect(),
                notice: file.notice.map(|notice| match notice {
                    FileDiffNotice::Binary => FileNotice::Binary,
                    FileDiffNotice::TooLarge(limit) => {
                        FileNotice::TooLarge(human_size(limit as u64))
                    }
                    FileDiffNotice::Incomplete => FileNotice::Incomplete,
                }),
            }
        })
        .collect();
    super::render(&CommitTemplate {
        layout,
        commit: c.clone(),
        parents: c
            .parent_hashes
            .iter()
            .map(|hash| Parent {
                short: short_hash(hash),
                href: path_route(repo, "commit", hash, ""),
            })
            .collect(),
        message: c
            .message
            .split_once('\n')
            .map(|(_, body)| body.trim().to_string())
            .unwrap_or_default(),
        files_changed: diff.files_changed,
        line_stats: diff.line_stats,
        files,
        diff_href: path_route(repo, "commit", &format!("{}.diff", c.hash), ""),
        patch_href: path_route(repo, "commit", &format!("{}.patch", c.hash), ""),
        files_truncated: matches!(diff.truncation, Some(DiffTruncation::Files(_))),
        truncation_reason: truncation_reason(diff.truncation),
    })
}

fn truncation_reason(truncation: Option<DiffTruncation>) -> Option<String> {
    match truncation? {
        DiffTruncation::Files(max) => Some(format!("Only the first {max} files are shown.")),
        DiffTruncation::Lines(max) => Some(format!("Only the first {max} diff lines are shown.")),
        DiffTruncation::FileSize(max) => Some(format!(
            "Diffs for files over {} are not shown.",
            human_size(max as u64)
        )),
        DiffTruncation::LineLength(max) => {
            Some(format!("Diff lines over {max} characters are shortened."))
        }
    }
}

pub(super) fn diff_line_class(line: &str) -> &'static str {
    const HEADERS: [&str; 11] = [
        "diff --git ",
        "index ",
        "new file mode ",
        "deleted file mode ",
        "old mode ",
        "new mode ",
        "similarity index ",
        "rename from ",
        "rename to ",
        "Binary files ",
        "GIT binary patch",
    ];
    if HEADERS.iter().any(|prefix| line.starts_with(prefix))
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
    {
        "diff-head"
    } else if line.starts_with('+') {
        "diff-add"
    } else if line.starts_with('-') {
        "diff-del"
    } else if line.starts_with("@@") {
        "diff-hunk"
    } else {
        ""
    }
}
