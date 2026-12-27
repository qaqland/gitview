use askama::Template;
use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Response},
};

use super::{
    Layout, PageFrame, apply_cache_headers, etag_matches, is_full_commit_hash,
    not_modified_response, require_repo, weak_etag,
};
use crate::config;
use crate::data::{
    CommitDiffView, CommitInfo, DiffLineKind, DiffLineStats, DiffTruncation, FileDiffNotice,
    GitPort, LineStats, RepositoryPort, RepositoryRecord, short_hash,
};
use crate::error::AppError;
use crate::linkify::{self, Budget, Fragment};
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
    line_stats: Option<LineStats>,
    blob_href: Option<String>,
    view_label: &'static str,
    anchor: String,
    diff: Vec<DiffLine>,
    notice: Option<FileDiffNotice>,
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
struct CommitTemplate<'a> {
    layout: Layout,
    commit: CommitInfo,
    subject_parts: Vec<Fragment<'a>>,
    parents: Vec<Parent>,
    message_parts: Vec<Fragment<'a>>,
    files_changed: usize,
    line_stats: DiffLineStats,
    files: Vec<ChangedFileRow>,
    diff_href: String,
    patch_href: String,
    files_truncated: bool,
    truncations: Vec<DiffTruncation>,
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

    let immutable = format != "html" && is_full_commit_hash(&rev);
    let etag = weak_etag(format, &rev.commit_hash, None, format == "html");
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, immutable, false));
    }

    if format == "diff" || format == "patch" {
        let kind = if format == "diff" {
            "commit.diff"
        } else {
            "commit.patch"
        };
        let key = state.cache.key(kind, &[&repo.name, &rev.commit_hash]);
        let hit = state.cache.get_bytes(key.as_ref()).await;
        let body = if let Some(hit) = hit {
            Body::from(hit)
        } else {
            let text = if format == "diff" {
                state
                    .git_port
                    .commit_diff_raw(repo.path.clone(), rev.commit_hash.clone())
                    .await
            } else {
                state
                    .git_port
                    .commit_format_patch(repo.path.clone(), rev.commit_hash.clone())
                    .await
            }
            .map_err(|e| AppError::from_domain(e, Some(repo)))?;
            let bytes = Bytes::from(text);
            if let Some(k) = key {
                state.cache.put_bytes(k, bytes.clone());
            }
            Body::from(bytes)
        };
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
            body,
        )
            .into_response();
        apply_cache_headers(&mut response, &etag, immutable, false);
        return Ok(response);
    }

    let key = state.cache.key("commit", &[&repo.name, &rev.commit_hash]);
    let hit = state.cache.get::<CommitDiffView>(key.as_ref()).await;
    let (diff, from_cache) = if let Some(hit) = hit {
        (hit, true)
    } else {
        let diff = state
            .git_port
            .commit_diff(repo.path.clone(), rev.commit_hash.clone())
            .await
            .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?;
        (diff, false)
    };
    let page = CommitPage { repo, diff };
    let html = render_page(&page)?;
    if !from_cache && let Some(k) = key {
        state.cache.put(k, page.diff);
    }
    let mut response = Html(html).into_response();
    apply_cache_headers(&mut response, &etag, immutable, false);
    Ok(response)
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
                        class: diff_line_class(line.kind),
                        text: line.text.clone(),
                    })
                    .collect(),
                notice: file.notice,
            }
        })
        .collect();
    let config = config::current();
    let tracker = config.site.tracker(repo);
    let mut budget = Budget::new();
    let subject_parts = linkify::linkify(&c.subject, tracker, &mut budget);
    let body = c
        .message
        .split_once('\n')
        .map(|(_, body)| body.trim())
        .unwrap_or("");
    let message_parts = if body.is_empty() {
        Vec::new()
    } else {
        linkify::linkify(body, tracker, &mut budget)
    };
    super::render(&CommitTemplate {
        layout,
        commit: c.clone(),
        subject_parts,
        parents: c
            .parent_hashes
            .iter()
            .map(|hash| Parent {
                short: short_hash(hash),
                href: path_route(repo, "commit", hash, ""),
            })
            .collect(),
        message_parts,
        files_changed: diff.files_changed,
        line_stats: diff.line_stats,
        files,
        diff_href: path_route(repo, "commit", &format!("{}.diff", c.hash), ""),
        patch_href: path_route(repo, "commit", &format!("{}.patch", c.hash), ""),
        files_truncated: diff
            .truncations
            .iter()
            .any(|t| matches!(t, DiffTruncation::Files { .. })),
        truncations: diff.truncations.clone(),
    })
}

fn diff_line_class(kind: DiffLineKind) -> &'static str {
    match kind {
        DiffLineKind::Header => "diff-head",
        DiffLineKind::Hunk => "diff-hunk",
        DiffLineKind::Add => "diff-add",
        DiffLineKind::Del => "diff-del",
        DiffLineKind::Context => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_notices_explain_rendered_line_budget_and_omissions() {
        assert_eq!(
            DiffTruncation::PageLines {
                shown: 2450,
                limit: 3000,
                omitted_files: 2,
            }
            .to_string(),
            "Showing 2450/3000 patch lines (2 file(s) omitted)."
        );
        assert_eq!(
            DiffTruncation::FileLines {
                omitted_files: 1,
                limit: 800,
            }
            .to_string(),
            "1 large file(s) omitted (over 800 patch lines)."
        );
        assert_eq!(
            DiffTruncation::SingleFileLines {
                shown: 2800,
                limit: 3000,
            }
            .to_string(),
            "Showing 2800/3000 patch lines."
        );
        assert!(!FileDiffNotice::Binary.offers_download());
        assert!(FileDiffNotice::Omitted.offers_download());
        assert_eq!(
            FileDiffNotice::TooManyLines {
                lines: 1200,
                limit: 800
            }
            .to_string(),
            "Diff omitted (1200 patch lines; limit 800)."
        );
    }
}
