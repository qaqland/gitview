use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::{Path, Query, State, rejection::QueryRejection},
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Response},
};

use super::{
    Layout, PageFrame, plain_text_response, ref_label, ref_route, require_repo, tsv_field,
    wants_plain_text,
};
use serde::Deserialize;

use crate::data::{RefCursor, RefKind, RefPage, RepositoryPort, short_hash};
use crate::error::AppError;
use crate::format::utc_time_without_zone;
use crate::url::{UrlRev, path_route, query as url_query};
use crate::web::AppState;

const PAGE_LIMIT: usize = 50;

#[derive(Deserialize)]
pub struct RefsQuery {
    after: Option<String>,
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
    first_href: Option<String>,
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

    let default = super::default_rev(&state, &repo).await.ok();
    let html = render_page(&repo_name, &page, kind, paginated, default.as_ref())?;
    let mut response = Html(html).into_response();
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept"));
    Ok(response)
}

fn render_page(
    repo: &str,
    page: &RefPage,
    kind: RefKind,
    paginated: bool,
    default: Option<&UrlRev>,
) -> Result<String, AppError> {
    let layout = Layout::new(PageFrame::Refs {
        repo,
        kind,
        default_rev: default,
    });
    let rows = page
        .refs
        .iter()
        .filter_map(|reference| {
            let rev = UrlRev::from_full_ref(&reference.full_name)?;
            Some(RefRow {
                name: rev.display_name().to_owned(),
                href: path_route(repo, "tree", &rev, ""),
                commit_href: path_route(repo, "commit", &reference.commit_hash, ""),
                short: short_hash(&reference.commit_hash),
                time: utc_time_without_zone(reference.time),
                default: default == Some(&rev),
            })
        })
        .collect();
    let list_href = ref_route(repo, kind);
    let next_href = page
        .next_after
        .as_ref()
        .map(|next| url_query(&list_href, &[("after", &next.to_string())]));
    let first_href = paginated.then_some(list_href);
    super::render(&RefsTemplate {
        layout,
        title: ref_label(kind),
        rows,
        first_href,
        next_href,
    })
}
