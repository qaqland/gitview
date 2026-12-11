use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Response},
};

use super::{RepoHeader, plain_text_response, require_repo, tsv_field, wants_plain_text};
use crate::data::{RefRecord, RepositoryPort, RepositoryRecord, short_hash};
use crate::error::{AppError, DomainError};
use crate::format::utc_time_without_zone;
use crate::url::{display_rev, path_route, valid_path};
use crate::web::AppState;

#[derive(Clone, Debug)]
pub struct RefsPage {
    pub repo: RepositoryRecord,
    pub branches: Vec<RefRecord>,
    pub tags: Vec<RefRecord>,
}

#[derive(Clone, Copy)]
pub enum SwitchView {
    Tree,
    Blob,
    Preview,
    Log,
}

impl SwitchView {
    fn op(self) -> &'static str {
        match self {
            Self::Tree => "tree",
            Self::Blob => "blob",
            Self::Preview => "preview",
            Self::Log => "log",
        }
    }
}

#[derive(Clone, Copy)]
pub enum RefKind {
    Branches,
    Tags,
}

struct RefRow {
    name: String,
    href: String,
    commit_href: String,
    short: String,
    time: String,
    default: bool,
}

#[derive(Template)]
#[template(path = "refs.html")]
struct RefsTemplate {
    title: &'static str,
    show_branches: bool,
    show_tags: bool,
    branches: Vec<RefRow>,
    tags: Vec<RefRow>,
    switching: bool,
    context: String,
}

pub async fn handler(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    respond(state, repo_name, String::new(), None, None, headers).await
}

pub async fn tags_handler(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    respond(
        state,
        repo_name,
        String::new(),
        None,
        Some(RefKind::Tags),
        headers,
    )
    .await
}

pub async fn branches_handler(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    respond(
        state,
        repo_name,
        String::new(),
        None,
        Some(RefKind::Branches),
        headers,
    )
    .await
}

pub async fn path_handler(
    State(state): State<AppState>,
    Path((repo_name, mode, path)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    path_respond(state, repo_name, mode, path, headers).await
}

pub async fn path_root_handler(
    State(state): State<AppState>,
    Path((repo_name, mode)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    path_respond(state, repo_name, mode, String::new(), headers).await
}

async fn path_respond(
    state: AppState,
    repo_name: String,
    mode: String,
    path: String,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let view = match mode.as_str() {
        "tree" => SwitchView::Tree,
        "blob" => SwitchView::Blob,
        "preview" => SwitchView::Preview,
        "log" => SwitchView::Log,
        _ => {
            return Err(AppError::bad_request(
                "Unknown view in refs path.",
                Some(repo),
            ));
        }
    };
    respond(state, repo_name, path, Some(view), None, headers).await
}

async fn respond(
    state: AppState,
    repo_name: String,
    path: String,
    view: Option<SwitchView>,
    kind: Option<RefKind>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    if !valid_path(&path) {
        return Err(AppError::bad_request(
            "Invalid version switch context.",
            Some(repo),
        ));
    }
    let page = load(&state.repo_port, &repo)
        .await
        .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?;

    if wants_plain_text(&headers) {
        let mut out = String::new();
        if !matches!(kind, Some(RefKind::Tags)) {
            for r in &page.branches {
                let _ = writeln!(
                    out,
                    "{}\t{}\t{}",
                    tsv_field(&r.full_name),
                    r.commit_hash,
                    utc_time_without_zone(r.time),
                );
            }
        }
        if !matches!(kind, Some(RefKind::Branches)) {
            for r in &page.tags {
                let _ = writeln!(
                    out,
                    "{}\t{}\t{}",
                    tsv_field(&r.full_name),
                    r.commit_hash,
                    utc_time_without_zone(r.time),
                );
            }
        }
        return Ok(plain_text_response(out, true));
    }

    let default = super::default_rev(&state, &repo).await.unwrap_or_default();
    let title = match (view, kind) {
        (Some(_), _) => "Switch version",
        (None, Some(RefKind::Tags)) => "Tags",
        _ => "Branches",
    };
    let header_view = RepoHeader::new(&repo_name);
    let content = render_body(&page, view, &path, kind, &default, title)?;
    let html = super::render(
        &format!("{repo_name} - {title}"),
        Some(&header_view),
        content,
    )?;
    let mut response = Html(html).into_response();
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept"));
    Ok(response)
}

pub async fn load<R: RepositoryPort>(
    repo_port: &R,
    repo: &RepositoryRecord,
) -> Result<RefsPage, DomainError> {
    let branches = repo_port.list_refs(repo.id, 0).await?;
    let tags = repo_port.list_refs(repo.id, 1).await?;
    Ok(RefsPage {
        repo: repo.clone(),
        branches,
        tags,
    })
}

fn render_body(
    page: &RefsPage,
    view: Option<SwitchView>,
    path: &str,
    kind: Option<RefKind>,
    default: &str,
    title: &'static str,
) -> Result<String, AppError> {
    let _timer = crate::debug_timing::start("render.body");
    let repo = &page.repo.name;
    let rows = |refs: &[RefRecord], tags: bool| {
        refs.iter()
            .map(|reference| {
                let rev = if tags {
                    format!("tag/{}", reference.show_name)
                } else {
                    reference.show_name.clone()
                };
                let href = if let Some(view) = view {
                    path_route(repo, view.op(), &rev, path)
                } else {
                    path_route(repo, "tree", &rev, "")
                };
                RefRow {
                    name: display_rev(&rev),
                    href,
                    commit_href: path_route(repo, "commit", &reference.commit_hash, ""),
                    short: short_hash(&reference.commit_hash),
                    time: utc_time_without_zone(reference.time),
                    default: rev == default,
                }
            })
            .collect()
    };
    RefsTemplate {
        title,
        show_branches: !matches!(kind, Some(RefKind::Tags)),
        show_tags: !matches!(kind, Some(RefKind::Branches)),
        branches: rows(&page.branches, false),
        tags: rows(&page.tags, true),
        switching: view.is_some(),
        context: format!(
            "Continue viewing {} of {}.",
            match view {
                Some(SwitchView::Log) => "log",
                _ => "content",
            },
            if path.is_empty() {
                "the repository root"
            } else {
                path
            }
        ),
    }
    .render()
    .map_err(AppError::internal)
}
