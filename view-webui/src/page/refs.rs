use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Response},
};

use super::{
    Action, ActionItem, Layout, PageHeader, plain_text_response, require_repo, sort_actions,
    tsv_field, wants_plain_text,
};
use serde::Deserialize;

use crate::data::{RefCursor, RefKind, RefPage, RepositoryPort, short_hash};
use crate::error::AppError;
use crate::format::utc_time_without_zone;
use crate::url::{display_rev, path_route, query as url_query, repo_route, url_rev};
use crate::web::AppState;

const PAGE_LIMIT: usize = 50;

#[derive(Deserialize)]
pub struct RefsQuery {
    after: Option<String>,
}

fn title(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Branch => "Branches",
        RefKind::Tag => "Tags",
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
    respond(state, repo_name, RefKind::Tag, query, headers).await
}

pub async fn branches_handler(
    State(state): State<AppState>,
    Path(repo_name): Path<String>,
    query: Result<Query<RefsQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    respond(state, repo_name, RefKind::Branch, query, headers).await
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
    let page = state
        .repo_port
        .list_refs(repo.id, kind, after, PAGE_LIMIT)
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
    let title = title(kind);
    let layout = Layout::new(
        format!("{repo_name} - {title}"),
        Some(build_header(&repo_name, kind, &default)),
    );
    let html = render_page(&repo_name, &page, kind, paginated, &default, layout)?;
    let mut response = Html(html).into_response();
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept"));
    Ok(response)
}

fn build_header(repo_name: &str, kind: RefKind, default: &str) -> PageHeader {
    let mut header = PageHeader::repo_default(repo_name);
    let repo_base = repo_route(repo_name);
    let mut actions = vec![ActionItem::link(
        Action::Tree,
        format!("{repo_base}/-/tree"),
    )];
    if !default.is_empty() {
        actions.push(ActionItem::link(
            Action::History,
            path_route(repo_name, "log", default, ""),
        ));
    }
    for other in [RefKind::Tag, RefKind::Branch] {
        let action = match other {
            RefKind::Tag => Action::Tags,
            RefKind::Branch => Action::Branches,
        };
        actions.push(if other == kind {
            ActionItem::current(action)
        } else {
            let op = title(other).to_lowercase();
            ActionItem::link(action, format!("{repo_base}/-/{op}"))
        });
    }
    sort_actions(&mut actions);
    header.actions = actions;
    header
}

fn render_page(
    repo: &str,
    page: &RefPage,
    kind: RefKind,
    paginated: bool,
    default: &str,
    layout: Layout,
) -> Result<String, AppError> {
    let rows = page
        .refs
        .iter()
        .map(|reference| {
            let rev = url_rev(&reference.full_name);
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
    let list_href = format!("{}/-/{}", repo_route(repo), title(kind).to_lowercase());
    let next_href = page
        .next_after
        .as_ref()
        .map(|next| url_query(&list_href, &[("after", &next.to_string())]));
    super::render(&RefsTemplate {
        layout,
        title: title(kind),
        rows,
        first_href: if paginated { list_href } else { String::new() },
        next_href,
    })
}
