use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Response},
};

use super::{
    ActionItem, HeaderContext, PageHeader, plain_text_response, require_repo, tsv_field,
    wants_plain_text,
};
use crate::data::{RefRecord, RepositoryPort, RepositoryRecord, short_hash};
use crate::error::{AppError, DomainError};
use crate::format::utc_time_without_zone;
use crate::url::{display_rev, path_route, repo_route, valid_path};
use crate::web::AppState;

const QUICK_REFS_LIMIT: usize = 16;

#[derive(Clone, Debug)]
pub struct RefsPage {
    pub repo: RepositoryRecord,
    pub branches: Vec<RefRecord>,
    pub tags: Vec<RefRecord>,
    pub more_branches: bool,
    pub more_tags: bool,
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

#[derive(Clone, Copy, PartialEq, Eq)]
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
    quick: bool,
    show_branches: bool,
    show_tags: bool,
    branches: Vec<RefRow>,
    tags: Vec<RefRow>,
    more_branches: bool,
    more_tags: bool,
    all_branches_href: String,
    all_tags_href: String,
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

    if wants_plain_text(&headers) {
        let page = load_full(&state.repo_port, &repo, kind)
            .await
            .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?;
        let mut out = String::new();
        for r in &page.branches {
            let _ = writeln!(
                out,
                "{}\t{}\t{}",
                tsv_field(&r.full_name),
                r.commit_hash,
                utc_time_without_zone(r.time),
            );
        }
        for r in &page.tags {
            let _ = writeln!(
                out,
                "{}\t{}\t{}",
                tsv_field(&r.full_name),
                r.commit_hash,
                utc_time_without_zone(r.time),
            );
        }
        return Ok(plain_text_response(out, true));
    }

    let default = super::default_rev(&state, &repo).await.unwrap_or_default();
    let quick = kind.is_none();
    let page = if quick {
        load_quick(&state.repo_port, &repo, &default)
            .await
            .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?
    } else {
        load_full(&state.repo_port, &repo, kind)
            .await
            .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?
    };

    let title = match kind {
        None => "Versions",
        Some(RefKind::Tags) => "Tags",
        Some(RefKind::Branches) => "Branches",
    };

    let header_view = build_header(&repo_name, view, &path, kind, &default);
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

fn build_header(
    repo_name: &str,
    view: Option<SwitchView>,
    path: &str,
    kind: Option<RefKind>,
    default: &str,
) -> PageHeader {
    let mut header = PageHeader::repo_default(repo_name);
    if kind.is_none() {
        let view_label = view.map_or("tree", SwitchView::op);
        let target = if path.is_empty() {
            "Repository root".to_string()
        } else {
            path.split('/')
                .filter(|seg| !seg.is_empty())
                .collect::<Vec<_>>()
                .join(" / ")
        };
        header.context = Some(HeaderContext::Text(format!(
            "Versions for {view_label} · {target}"
        )));
    }
    let repo_base = repo_route(repo_name);
    let mut actions = vec![ActionItem::link("Tree", format!("{repo_base}/-/tree"))];
    if !default.is_empty() {
        actions.push(ActionItem::link(
            "History",
            path_route(repo_name, "log", default, ""),
        ));
    }
    actions.push(if kind == Some(RefKind::Tags) {
        ActionItem::current("Tags")
    } else {
        ActionItem::link("Tags", format!("{repo_base}/-/tags"))
    });
    actions.push(if kind == Some(RefKind::Branches) {
        ActionItem::current("Branches")
    } else {
        ActionItem::link("Branches", format!("{repo_base}/-/branches"))
    });
    header.actions = actions;
    header
}

pub async fn load<R: RepositoryPort>(
    repo_port: &R,
    repo: &RepositoryRecord,
) -> Result<RefsPage, DomainError> {
    load_full(repo_port, repo, None).await
}

async fn load_full<R: RepositoryPort>(
    repo_port: &R,
    repo: &RepositoryRecord,
    kind: Option<RefKind>,
) -> Result<RefsPage, DomainError> {
    let branches = if kind == Some(RefKind::Tags) {
        Vec::new()
    } else {
        repo_port.list_refs(repo.id, 0).await?
    };
    let tags = if kind == Some(RefKind::Branches) {
        Vec::new()
    } else {
        repo_port.list_refs(repo.id, 1).await?
    };
    Ok(RefsPage {
        repo: repo.clone(),
        branches,
        tags,
        more_branches: false,
        more_tags: false,
    })
}

async fn load_quick<R: RepositoryPort>(
    repo_port: &R,
    repo: &RepositoryRecord,
    default: &str,
) -> Result<RefsPage, DomainError> {
    let (branches, more_branches) = load_quick_group(repo_port, repo.id, false, default).await?;
    let (tags, more_tags) = load_quick_group(repo_port, repo.id, true, default).await?;
    Ok(RefsPage {
        repo: repo.clone(),
        branches,
        tags,
        more_branches,
        more_tags,
    })
}

async fn load_quick_group<R: RepositoryPort>(
    repo_port: &R,
    repo_id: i64,
    is_tag: bool,
    default: &str,
) -> Result<(Vec<RefRecord>, bool), DomainError> {
    let ref_type = if is_tag { 1 } else { 0 };
    let mut refs = repo_port
        .list_refs_limited(repo_id, ref_type, QUICK_REFS_LIMIT + 1)
        .await?;
    let default_in_group = !default.is_empty() && (default.starts_with("tag/") == is_tag);
    if default_in_group {
        if let Some(pos) = refs.iter().position(|r| ref_url_rev(r, is_tag) == default) {
            let item = refs.remove(pos);
            refs.insert(0, item);
        } else if refs.len() > QUICK_REFS_LIMIT
            && let Some(rec) = repo_port.get_ref(repo_id, default).await?
        {
            refs.insert(0, rec);
        }
    }
    let has_more = refs.len() > QUICK_REFS_LIMIT;
    refs.truncate(QUICK_REFS_LIMIT);
    Ok((refs, has_more))
}

fn ref_url_rev(reference: &RefRecord, is_tag: bool) -> String {
    if is_tag {
        format!("tag/{}", reference.show_name)
    } else {
        reference.show_name.clone()
    }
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
    let repo_base = repo_route(repo);
    let rows = |refs: &[RefRecord], tags: bool| {
        refs.iter()
            .map(|reference| {
                let rev = ref_url_rev(reference, tags);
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
        quick: kind.is_none(),
        show_branches: kind != Some(RefKind::Tags),
        show_tags: kind != Some(RefKind::Branches),
        branches: rows(&page.branches, false),
        tags: rows(&page.tags, true),
        more_branches: page.more_branches,
        more_tags: page.more_tags,
        all_branches_href: format!("{repo_base}/-/branches"),
        all_tags_href: format!("{repo_base}/-/tags"),
    }
    .render()
    .map_err(AppError::internal)
}
