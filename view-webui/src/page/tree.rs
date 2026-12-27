use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::{Html, IntoResponse, Redirect, Response},
};

use crate::config;
use crate::data::{
    EntryKind, GitPort, ReadmeView, RepositoryRecord, ResolvedRev, TreeData, TreeEntryView,
};
use crate::error::AppError;
use crate::format::human_size;
use crate::markdown::{PREVIEW_LIMIT, is_preview_path};
use crate::web::AppState;

use super::{
    Layout, PageFrame, PathView, apply_cache_headers, etag_matches, is_full_commit_hash, join_path,
    not_modified_response, parent_path, path_route, plain_text_response,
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
    href: Option<String>,
    name: String,
    mode: String,
    size: String,
    kind_label: &'static str,
}

#[derive(Template)]
#[template(path = "tree.html")]
struct TreeTemplate<'a> {
    layout: Layout,
    parent_href: Option<String>,
    rows: Vec<TreeRow>,
    readme: Option<&'a ReadmeView>,
    readme_href: Option<String>,
    preview_limit: String,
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
    let immutable = plain && is_full_commit_hash(&repo_ctx.rev);
    let etag = weak_etag(
        if plain { "txt" } else { "html" },
        &repo_ctx.rev.commit_hash,
        None,
        !plain,
    );
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, immutable, true));
    }

    let include_readme = !plain;
    let cache_key = if include_readme {
        state.cache.key(
            "tree",
            &[
                &repo_ctx.repo.name,
                &repo_ctx.rev.commit_hash,
                &repo_ctx.rev.input,
                &path,
            ],
        )
    } else {
        state.cache.key(
            "tree.plain",
            &[&repo_ctx.repo.name, &repo_ctx.rev.commit_hash, &path],
        )
    };
    let hit = state.cache.get::<TreeData>(cache_key.as_ref()).await;
    let (data, from_cache) = if let Some(hit) = hit {
        (hit, true)
    } else {
        let data = state
            .git_port
            .read_tree(
                repo_ctx.repo.path.clone(),
                repo_ctx.rev.clone(),
                repo_ctx.repo.name.clone(),
                path.clone(),
                include_readme,
            )
            .await
            .map_err(|e| {
                AppError::from_domain(e, Some(repo_ctx.repo.clone()))
                    .with_resolved_path(&rev, &path)
            })?;
        (data, false)
    };
    let page = TreePage {
        repo: repo_ctx.repo.clone(),
        rev: repo_ctx.rev.clone(),
        rev_name: repo_ctx.rev.input.clone(),
        path: path.clone(),
        entries: data.entries,
        readme: data.readme,
    };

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
        let description = if page.path.is_empty() {
            let config = config::current();
            let own = if config.site.has_explicit_description(&page.repo.name) {
                None
            } else {
                let repo_path = page.repo.path.clone();
                crate::runtime::spawn_blocking_io("fs.read_description", move || {
                    super::repos::read_description(&repo_path)
                })
                .await
                .map_err(AppError::internal)?
            };
            Some(config.site.description(&page.repo.name, || own))
        } else {
            None
        };
        Html(render_page(&page, description.as_deref())?).into_response()
    };

    if !from_cache && let Some(key) = cache_key {
        state.cache.put(
            key,
            TreeData {
                entries: page.entries,
                readme: page.readme,
            },
        );
    }

    apply_cache_headers(&mut response, &etag, immutable, true);
    Ok(response)
}

fn render_page(page: &TreePage, description: Option<&str>) -> Result<String, AppError> {
    let repo_name = &page.repo.name;
    let rev = &page.rev_name;
    let path = &page.path;
    let layout = Layout::new(PageFrame::Path {
        repo: &page.repo,
        rev: &page.rev,
        path,
        view: PathView::Tree { description },
    });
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
                href: matches!(entry.kind, EntryKind::Blob | EntryKind::Tree)
                    .then(|| path_route(repo_name, op, rev, &child_path)),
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
    let readme_href = page.readme.as_ref().map(|readme| {
        let op = if readme.html.is_some() {
            "preview"
        } else {
            "blob"
        };
        path_route(repo_name, op, rev, &readme.path)
    });
    super::render(&TreeTemplate {
        layout,
        parent_href,
        rows,
        readme: page.readme.as_ref(),
        readme_href,
        preview_limit: human_size(PREVIEW_LIMIT as u64),
    })
}
