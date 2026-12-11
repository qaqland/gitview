use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::{Html, IntoResponse, Redirect, Response},
};

use crate::data::git::is_preview_path;
use crate::data::{EntryKind, GitPort, ReadmeView, RepositoryRecord, ResolvedRev, TreeEntryView};
use crate::error::{AppError, DomainError};
use crate::web::AppState;

use super::{
    PathView, RepoHeader, apply_cache_headers, etag_matches, header_status, is_full_commit_hash,
    join_path, not_modified_response, parent_path, path_route, path_row, plain_text_response,
    repo_context_at_rev_for_repo, require_repo, split_tail, tsv_field, wants_plain_text, weak_etag,
};

#[derive(Clone, Debug)]
pub struct TreePage {
    pub repo: RepositoryRecord,
    pub rev: ResolvedRev,
    pub rev_name: String,
    pub path: String,
    pub entries: Vec<TreeEntryView>,
    pub readme: Option<ReadmeView>,
}

struct TreeRow {
    href: String,
    name: String,
    mode: String,
    size: String,
    kind_label: &'static str,
}

#[derive(Template)]
#[template(path = "tree.html")]
struct TreeTemplate<'a> {
    parent_href: Option<String>,
    rows: Vec<TreeRow>,
    readme: Option<&'a ReadmeView>,
    readme_href: String,
}

pub async fn default_handler(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
) -> Result<Redirect, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let default_rev = super::default_rev(&state, &repo).await?;
    Ok(Redirect::temporary(&path_route(
        &repo_name,
        "tree",
        &default_rev,
        "",
    )))
}

pub async fn handler(
    State(state): State<AppState>,
    Path((repo_name, tail)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let (rev, path) = split_tail(&tail, false).map_err(|error| error.with_repo(repo.clone()))?;
    let repo_ctx = repo_context_at_rev_for_repo(&state, repo, &rev)
        .await
        .map_err(|e| e.with_path(&rev, &path))?;

    let plain = wants_plain_text(&headers);
    let immutable = is_full_commit_hash(&repo_ctx.rev.input);
    let etag = weak_etag(
        &state,
        if plain { "txt" } else { "html" },
        &repo_ctx.rev.commit_hash,
        None,
    );
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, immutable, true));
    }

    let page = load(
        &state.git_port,
        &repo_ctx.repo,
        &repo_ctx.rev,
        path.clone(),
        !plain,
    )
    .await
    .map_err(|e| AppError::from_domain(e, Some(repo_ctx.repo.clone())).with_path(&rev, &path))?;

    let mut response = if plain {
        let mut out = String::new();
        for entry in &page.entries {
            let size = entry
                .size
                .map(|s| s.to_string())
                .unwrap_or_else(|| "-".to_string());
            let name = entry.kind.display_name(&entry.name);
            let _ = writeln!(out, "{}\t{}\t{}", entry.mode, size, tsv_field(&name));
        }
        plain_text_response(out, true)
    } else {
        let content = render_body(&page)?;
        let mut header = RepoHeader::new(&page.repo.name);
        header.status = Some(header_status(
            &page.repo.name,
            &page.rev,
            &page.path,
            PathView::Tree,
        ));
        header.path = Some(path_row(
            &page.repo,
            &page.rev_name,
            &page.path,
            false,
            PathView::Tree,
        ));
        let title = format!("{} - Tree {}", page.repo.name, page.path);
        Html(super::render(&title, Some(&header), content)?).into_response()
    };

    apply_cache_headers(&mut response, &etag, immutable, true);
    Ok(response)
}

pub async fn load<G: GitPort>(
    git_port: &G,
    repo: &RepositoryRecord,
    rev: &ResolvedRev,
    path: String,
    include_readme: bool,
) -> Result<TreePage, DomainError> {
    let data = git_port
        .read_tree(
            repo.path.clone(),
            rev.clone(),
            repo.name.clone(),
            path.clone(),
            include_readme,
        )
        .await?;
    Ok(TreePage {
        repo: repo.clone(),
        rev: rev.clone(),
        rev_name: rev.input.clone(),
        path,
        entries: data.entries,
        readme: data.readme,
    })
}

fn render_body(page: &TreePage) -> Result<String, AppError> {
    let _timer = crate::debug_timing::start("render.body");
    let repo_name = &page.repo.name;
    let rev = &page.rev_name;
    let path = &page.path;
    let parent_href =
        (!path.is_empty()).then(|| path_route(repo_name, "tree", rev, &parent_path(path)));
    let rows = page
        .entries
        .iter()
        .map(|entry| {
            let child_path = join_path(path, &entry.name);
            let op = match entry.kind {
                EntryKind::Blob if entry.mode != "120000" && is_preview_path(&entry.name) => {
                    "preview"
                }
                EntryKind::Blob => "blob",
                _ => "tree",
            };
            TreeRow {
                href: if matches!(entry.kind, EntryKind::Blob | EntryKind::Tree) {
                    path_route(repo_name, op, rev, &child_path)
                } else {
                    String::new()
                },
                name: entry.kind.display_name(&entry.name),
                mode: entry.mode.clone(),
                size: entry.kind.display_size(entry.size),
                kind_label: match entry.kind {
                    EntryKind::Commit => "Submodule",
                    EntryKind::Other => "Unsupported object",
                    EntryKind::Blob if entry.mode == "120000" => "Symbolic link",
                    EntryKind::Blob if entry.mode == "100755" => "Executable",
                    _ => "",
                },
            }
        })
        .collect();
    TreeTemplate {
        parent_href,
        rows,
        readme: page.readme.as_ref(),
        readme_href: page
            .readme
            .as_ref()
            .map(|readme| {
                let op = if readme.html.is_some() {
                    "preview"
                } else {
                    "blob"
                };
                path_route(repo_name, op, rev, &readme.path)
            })
            .unwrap_or_default(),
    }
    .render()
    .map_err(AppError::internal)
}
