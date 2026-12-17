use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Response},
};

use super::{
    ActionItem, Layout, PageHeader, plain_text_response, require_repo, tsv_field, wants_plain_text,
};
use serde::Deserialize;

use crate::data::{RefCursor, RefRecord, RepositoryPort, RepositoryRecord, short_hash};
use crate::error::{AppError, DomainError};
use crate::format::utc_time_without_zone;
use crate::url::{display_rev, path_route, query as url_query, repo_route};
use crate::web::AppState;

const PAGE_LIMIT: usize = 50;

#[derive(Clone, Debug)]
pub struct RefsPage {
    pub repo: RepositoryRecord,
    pub refs: Vec<RefRecord>,
    pub next_after: Option<RefCursor>,
}

#[derive(Deserialize)]
pub struct RefsQuery {
    after: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum RefKind {
    Branches,
    Tags,
}

impl RefKind {
    fn title(self) -> &'static str {
        match self {
            Self::Branches => "Branches",
            Self::Tags => "Tags",
        }
    }

    fn is_tag(self) -> bool {
        self == Self::Tags
    }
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
    layout: Layout,
    title: &'static str,
    rows: Vec<RefRow>,
    first_href: String,
    next_href: Option<String>,
}

pub async fn tags_handler(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
    query: Result<Query<RefsQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    respond(state, repo_name, RefKind::Tags, query, headers).await
}

pub async fn branches_handler(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
    query: Result<Query<RefsQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    respond(state, repo_name, RefKind::Branches, query, headers).await
}

async fn respond(
    state: AppState,
    repo_name: String,
    kind: RefKind,
    query: Result<Query<RefsQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let after = match query.map(|Query(q)| q.after.map(|a| a.parse::<RefCursor>())) {
        Ok(None) => None,
        Ok(Some(Ok(after))) => Some(after),
        Ok(Some(Err(_))) | Err(_) => {
            return Err(AppError::bad_request(
                "Invalid refs parameters.",
                Some(repo),
            ));
        }
    };
    let paginated = after.is_some();
    let page = load_page(&state.repo_port, &repo, kind, after)
        .await
        .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?;

    if wants_plain_text(&headers) {
        let mut out = String::new();
        for r in &page.refs {
            let _ = writeln!(
                out,
                "{}\t{}\t{}",
                tsv_field(&r.full_name),
                r.commit_hash,
                utc_time_without_zone(r.time),
            );
        }
        if let Some(next) = &page.next_after {
            let _ = writeln!(out, "# next: {next}");
        }
        return Ok(plain_text_response(out, true));
    }

    let default = super::default_rev(&state, &repo).await.unwrap_or_default();
    let title = kind.title();
    let layout = Layout::new(
        format!("{repo_name} - {title}"),
        Some(build_header(&repo_name, kind, &default)),
    );
    let html = render_page(&page, kind, paginated, &default, layout)?;
    let mut response = Html(html).into_response();
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept"));
    Ok(response)
}

fn build_header(repo_name: &str, kind: RefKind, default: &str) -> PageHeader {
    let mut header = PageHeader::repo_default(repo_name);
    let repo_base = repo_route(repo_name);
    let mut actions = vec![ActionItem::link("Tree", format!("{repo_base}/-/tree"))];
    if !default.is_empty() {
        actions.push(ActionItem::link(
            "History",
            path_route(repo_name, "log", default, ""),
        ));
    }
    for other in [RefKind::Tags, RefKind::Branches] {
        let label = other.title();
        actions.push(if other == kind {
            ActionItem::current(label)
        } else {
            ActionItem::link(label, format!("{repo_base}/-/{}", label.to_lowercase()))
        });
    }
    header.actions = actions;
    header
}

async fn load_page<R: RepositoryPort>(
    repo_port: &R,
    repo: &RepositoryRecord,
    kind: RefKind,
    after: Option<RefCursor>,
) -> Result<RefsPage, DomainError> {
    let (refs, next_after) = repo_port
        .list_refs(repo.id, i64::from(kind.is_tag()), after, PAGE_LIMIT)
        .await?;
    Ok(RefsPage {
        repo: repo.clone(),
        refs,
        next_after,
    })
}

fn ref_url_rev(reference: &RefRecord, is_tag: bool) -> String {
    if is_tag {
        format!("tag/{}", reference.show_name)
    } else {
        reference.show_name.clone()
    }
}

fn render_page(
    page: &RefsPage,
    kind: RefKind,
    paginated: bool,
    default: &str,
    layout: Layout,
) -> Result<String, AppError> {
    let repo = &page.repo.name;
    let rows = page
        .refs
        .iter()
        .map(|reference| {
            let rev = ref_url_rev(reference, kind.is_tag());
            RefRow {
                name: display_rev(&rev),
                href: path_route(repo, "tree", &rev, ""),
                commit_href: path_route(repo, "commit", &reference.commit_hash, ""),
                short: short_hash(&reference.commit_hash),
                time: utc_time_without_zone(reference.time),
                default: rev == default,
            }
        })
        .collect();
    let list_href = format!("{}/-/{}", repo_route(repo), kind.title().to_lowercase());
    let next_href = page
        .next_after
        .as_ref()
        .map(|next| url_query(&list_href, &[("after", &next.to_string())]));
    super::render(&RefsTemplate {
        layout,
        title: kind.title(),
        rows,
        first_href: if paginated { list_href } else { String::new() },
        next_href,
    })
}
