use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::{Html, IntoResponse, Response},
};
use serde::Deserialize;

use crate::data::{EntryKind, GitPort, LogPage, RepositoryPort, RepositoryRecord, ResolvedRev};
use crate::error::{AppError, DomainError};
use crate::web::AppState;

use super::{
    PathView, RepoHeader, apply_cache_headers, etag_matches, header_status, not_modified_response,
    path_route, path_row, plain_text_response, repo_context_at_rev_for_repo, require_repo,
    split_tail, tsv_field, wants_plain_text, weak_etag,
};

#[derive(Clone, Debug)]
pub struct HistoryPageView {
    pub repo: RepositoryRecord,
    pub rev: ResolvedRev,
    pub rev_name: String,
    pub path: Option<String>,
    pub log: LogPage,
    pub is_file: bool,
}

#[derive(Deserialize)]
pub struct HistoryQuery {
    after: Option<String>,
}

struct HistoryEntry {
    href: String,
    short: String,
    subject: String,
    author: String,
    time: String,
}

#[derive(Template)]
#[template(path = "history.html")]
struct HistoryTemplate {
    entries: Vec<HistoryEntry>,
    older_href: Option<String>,
    latest_href: String,
    title: String,
}

pub async fn handler(
    State(state): State<AppState>,
    Path((repo_name, tail)): Path<(String, String)>,
    query: Result<Query<HistoryQuery>, axum::extract::rejection::QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let Query(query) = query
        .map_err(|_| AppError::bad_request("Invalid history parameters.", Some(repo.clone())))?;
    let (rev, path) = split_tail(&tail, false).map_err(|error| error.with_repo(repo.clone()))?;
    let path = (!path.is_empty()).then_some(path);
    let repo_ctx = repo_context_at_rev_for_repo(&state, repo, &rev)
        .await
        .map_err(|e| e.with_path(&rev, path.as_deref().unwrap_or("")))?;

    let plain = wants_plain_text(&headers);
    let etag = weak_etag(
        &state,
        if plain { "log-txt" } else { "log-html" },
        &repo_ctx.rev.commit_hash,
        query.after.as_deref(),
    );
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, false, true));
    }

    let page = load(
        &state.repo_port,
        &state.git_port,
        &repo_ctx.repo,
        &repo_ctx.rev,
        path.clone(),
        query.after.as_deref(),
        30,
        !plain,
    )
    .await
    .map_err(|e| {
        AppError::from_domain(e, Some(repo_ctx.repo.clone()))
            .with_path(&rev, path.as_deref().unwrap_or(""))
    })?;

    let mut response = if plain {
        let mut out = String::new();
        for entry in &page.log.entries {
            let _ = writeln!(
                out,
                "{}\t{}\t{}\t{}",
                entry.hash,
                entry.time_label,
                tsv_field(&entry.author),
                tsv_field(&entry.subject),
            );
        }
        if let Some(next) = &page.log.next_after {
            let _ = writeln!(out, "# next: {next}");
        }
        plain_text_response(out, true)
    } else {
        let content = render_body(&page, query.after.is_some())?;
        let path = page.path.as_deref().unwrap_or("");
        let mut header = RepoHeader::new(&repo_ctx.repo.name);
        header.status = Some(header_status(
            &repo_ctx.repo.name,
            &page.rev,
            path,
            PathView::Log,
        ));
        header.path = Some(path_row(
            &repo_ctx.repo,
            &page.rev_name,
            path,
            page.is_file,
            PathView::Log,
        ));
        Html(super::render(
            &format!("{} - History", repo_ctx.repo.name),
            Some(&header),
            content,
        )?)
        .into_response()
    };

    apply_cache_headers(&mut response, &etag, false, true);
    Ok(response)
}

#[allow(clippy::too_many_arguments)]
pub async fn load<R: RepositoryPort, G: GitPort>(
    repo_port: &R,
    git_port: &G,
    repo: &RepositoryRecord,
    rev: &ResolvedRev,
    path: Option<String>,
    after: Option<&str>,
    limit: usize,
    detect_kind: bool,
) -> Result<HistoryPageView, DomainError> {
    let kind = if detect_kind && path.is_some() {
        git_port
            .path_kind(
                repo.path.clone(),
                rev.commit_hash.clone(),
                path.clone().unwrap_or_default(),
            )
            .await?
    } else {
        None
    };
    let history = match path.as_deref() {
        Some(path) => {
            repo_port
                .path_log(repo.id, path, &rev.commit_hash, after, limit)
                .await?
        }
        None => {
            repo_port
                .root_log(repo.id, &rev.commit_hash, after, limit)
                .await?
        }
    };
    let entries = if history.hashes.is_empty() {
        Vec::new()
    } else {
        git_port
            .read_commits(repo.path.clone(), history.hashes)
            .await?
    };
    let previous_kind = if detect_kind && path.is_some() && kind.is_none() {
        if let Some(parent) = entries
            .first()
            .and_then(|entry| entry.parent_hashes.first())
        {
            git_port
                .path_kind(
                    repo.path.clone(),
                    parent.clone(),
                    path.clone().unwrap_or_default(),
                )
                .await?
        } else {
            None
        }
    } else {
        kind
    };
    let is_file = previous_kind != Some(EntryKind::Tree) && path.is_some();
    Ok(HistoryPageView {
        repo: repo.clone(),
        rev: rev.clone(),
        rev_name: rev.input.clone(),
        path,
        is_file,
        log: LogPage {
            entries,
            next_after: history.next_after,
        },
    })
}

fn render_body(page: &HistoryPageView, paginated: bool) -> Result<String, AppError> {
    let _timer = crate::debug_timing::start("render.body");
    let repo = &page.repo.name;
    let rev = &page.rev_name;
    let entries = page
        .log
        .entries
        .iter()
        .map(|entry| HistoryEntry {
            href: path_route(repo, "commit", &entry.hash, ""),
            short: entry.short_hash.clone(),
            subject: entry.subject.clone(),
            author: entry.author.clone(),
            time: entry.time_label.clone(),
        })
        .collect();
    let older_href = page.log.next_after.as_ref().map(|after| {
        format!(
            "{}?after={after}",
            path_route(repo, "log", rev, page.path.as_deref().unwrap_or(""))
        )
    });
    HistoryTemplate {
        entries,
        older_href,
        latest_href: if paginated {
            path_route(repo, "log", rev, page.path.as_deref().unwrap_or(""))
        } else {
            String::new()
        },
        title: page
            .path
            .as_ref()
            .map(|path| format!("Log of {path}"))
            .unwrap_or_else(|| "Commit log".to_string()),
    }
    .render()
    .map_err(AppError::internal)
}
