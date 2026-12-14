use askama::Template;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Response},
};

use super::{
    ActionLink, PathRow, RepoHeader, apply_cache_headers, commit_status, etag_matches,
    is_full_commit_hash, not_modified_response, require_repo, weak_etag,
};
use crate::data::{
    CommitDiffView, CommitInfo, GitPort, RepositoryPort, RepositoryRecord, ResolvedRev, short_hash,
};
use crate::error::{AppError, DomainError};
use crate::url::path_route;
use crate::web::AppState;

#[derive(Clone, Debug)]
pub struct CommitPage {
    pub repo: RepositoryRecord,
    pub diff: CommitDiffView,
}

struct ChangedFileRow {
    path: String,
    old_path: Option<String>,
    status: String,
    additions: usize,
    deletions: usize,
    blob_href: String,
    view_label: &'static str,
    anchor: String,
    diff: Vec<DiffLine>,
    is_binary: bool,
    too_large: bool,
    truncated: bool,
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
    commit: CommitInfo,
    parents: Vec<Parent>,
    message: String,
    files_changed: usize,
    insertions: usize,
    deletions: usize,
    files: Vec<ChangedFileRow>,
    diff_href: String,
    patch_href: String,
    files_truncated: bool,
    truncated: bool,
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

    let immutable = is_full_commit_hash(hash);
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
    let mut header_view = RepoHeader::new(&page.repo.name);
    header_view.status = Some(commit_status(&page.diff.commit.hash));
    header_view.path = Some(PathRow {
        description: String::new(),
        homepage: None,
        clone_url: None,
        root_repo_href: None,
        crumbs: Vec::new(),
        ellipsis: false,
        actions: commit_actions(&page),
        current_action: "",
    });
    let content = render_body(&page)?;
    let html = super::render(
        &format!(
            "{} - {} - {}",
            page.repo.name, page.diff.commit.short_hash, page.diff.commit.subject
        ),
        Some(&header_view),
        content,
    )?;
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

fn commit_actions(page: &CommitPage) -> Vec<ActionLink> {
    let diff = &page.diff;
    let repo = &page.repo.name;
    let mut actions = vec![ActionLink {
        label: "Browse tree",
        href: path_route(repo, "tree", &diff.commit.hash, ""),
    }];
    if let Some(parent) = diff.commit.parent_hashes.first() {
        actions.push(ActionLink {
            label: "Parent",
            href: path_route(repo, "commit", parent, ""),
        });
    }
    actions.push(ActionLink {
        label: "Raw diff",
        href: path_route(repo, "commit", &format!("{}.diff", diff.commit.hash), ""),
    });
    actions.push(ActionLink {
        label: "Raw patch",
        href: path_route(repo, "commit", &format!("{}.patch", diff.commit.hash), ""),
    });
    actions
}

fn render_body(page: &CommitPage) -> Result<String, AppError> {
    let _timer = crate::debug_timing::start("render.body");
    let repo = &page.repo.name;
    let diff = &page.diff;
    let c = &diff.commit;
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
                additions: file.additions,
                deletions: file.deletions,
                blob_href: view_rev
                    .filter(|_| !file.is_submodule)
                    .map(|rev| path_route(repo, "blob", rev, view_path))
                    .unwrap_or_default(),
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
                is_binary: file.is_binary,
                too_large: file.too_large,
                truncated: file.truncated,
            }
        })
        .collect();
    CommitTemplate {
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
        insertions: diff.insertions,
        deletions: diff.deletions,
        files,
        diff_href: path_route(repo, "commit", &format!("{}.diff", c.hash), ""),
        patch_href: path_route(repo, "commit", &format!("{}.patch", c.hash), ""),
        files_truncated: diff.files_truncated,
        truncated: diff.truncated,
    }
    .render()
    .map_err(AppError::internal)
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
