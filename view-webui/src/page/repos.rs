use std::collections::BTreeMap;
use std::fmt::Write as _;

use askama::Template;
use axum::{
    extract::State,
    http::{HeaderMap, HeaderValue, header},
    response::{Html, IntoResponse, Response},
};

use crate::config::{self, SiteConfig};
use crate::data::RepositoryPort;
use crate::error::{AppError, DomainError};
use crate::format::utc_time_without_zone;
use crate::markdown::{PREVIEW_LIMIT, render_markdown_document};
use crate::web::AppState;

use super::{Layout, PageFrame, plain_text_response, tsv_field, wants_plain_text};

#[derive(Clone, Debug)]
pub struct RepoListRow {
    pub name: String,
    pub description: String,
    pub updated: Option<i64>,
    /// The first sync hasn't published yet.
    pub indexing: bool,
}

struct RepoRow {
    href: Option<String>,
    name: String,
    description: String,
    updated: String,
}

#[derive(Template)]
#[template(path = "repos.html")]
struct RepoListTemplate<'a> {
    layout: Layout,
    title: &'a str,
    rows: Vec<RepoRow>,
    readme: Option<String>,
}

pub async fn handler(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let config = config::current();
    let rows = load(&state.repo_port, &config.site)
        .await
        .map_err(AppError::internal)?;
    if wants_plain_text(&headers) {
        let mut out = String::new();
        for row in &rows {
            let updated = format_updated(row);
            let _ = writeln!(
                out,
                "{}\t{}\t{}",
                tsv_field(&row.name),
                updated,
                tsv_field(&row.description),
            );
        }
        return Ok(plain_text_response(out, true));
    }
    let title = config.site.title();
    let readme = load_readme(&config.site);
    let html = render_page(&rows, title, readme)?;
    let mut response = Html(html).into_response();
    response
        .headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept"));
    Ok(response)
}

pub async fn load<R: RepositoryPort>(
    repo_port: &R,
    site: &SiteConfig,
) -> Result<Vec<RepoListRow>, DomainError> {
    let mut preferred = BTreeMap::new();
    for name in site.repo_names() {
        if let Some(default_ref) = site.default_ref(name) {
            preferred.insert(name.to_string(), default_ref.to_string());
        }
    }
    let repos = repo_port
        .list_repositories_with_head_time(preferred)
        .await?;

    let visible: Vec<_> = repos
        .into_iter()
        .filter(|(repo, _)| !site.hide(&repo.name))
        .collect();

    // Read repo description files off the async worker thread, only for repos
    // without an explicit per-repo description in config.
    let need_fs: Vec<(usize, String)> = visible
        .iter()
        .enumerate()
        .filter(|(_, (repo, _))| !site.has_explicit_description(&repo.name))
        .map(|(idx, (repo, _))| (idx, repo.path.clone()))
        .collect();

    let fs_descriptions = if need_fs.is_empty() {
        Vec::new()
    } else {
        crate::runtime::spawn_blocking_io("fs.read_description", move || {
            need_fs
                .into_iter()
                .map(|(idx, path)| (idx, read_description_raw(&path)))
                .collect::<Vec<_>>()
        })
        .await?
    };

    let mut desc_map: BTreeMap<usize, Option<String>> = fs_descriptions.into_iter().collect();
    let mut rows = Vec::with_capacity(visible.len());
    for (idx, (repo, updated)) in visible.into_iter().enumerate() {
        let own = desc_map.remove(&idx).flatten();
        let description = site.description(&repo.name, || own);
        rows.push(RepoListRow {
            name: repo.name,
            description,
            updated,
            indexing: repo.published_commit_id.is_none(),
        });
    }
    Ok(rows)
}

/// The configured local Markdown file; missing or unsuitable files show nothing.
fn load_readme(site: &SiteConfig) -> Option<String> {
    let path = site.readme()?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() > PREVIEW_LIMIT || bytes.contains(&0) {
        return None;
    }
    let text = std::str::from_utf8(&bytes).ok()?;
    Some(render_markdown_document(text))
}

fn format_updated(row: &RepoListRow) -> String {
    match row.updated {
        _ if row.indexing => "Indexing".to_string(),
        Some(time) => utc_time_without_zone(time),
        None => "--".to_string(),
    }
}

fn render_page(
    rows: &[RepoListRow],
    title: &str,
    readme: Option<String>,
) -> Result<String, AppError> {
    let rows = rows
        .iter()
        .map(|row| RepoRow {
            href: (!row.indexing).then(|| crate::url::repo_route(&row.name)),
            name: row.name.clone(),
            description: row.description.clone(),
            updated: format_updated(row),
        })
        .collect();
    super::render(&RepoListTemplate {
        layout: Layout::new(PageFrame::Home),
        title,
        rows,
        readme,
    })
}

/// The repo's own description; `None` when empty or Git's placeholder.
pub(super) fn read_description(repo_path: &str) -> Option<String> {
    let _timer = crate::debug_timing::start("fs.read_description");
    read_description_raw(repo_path)
}

fn read_description_raw(repo_path: &str) -> Option<String> {
    let repo = git2::Repository::open(repo_path).ok()?;
    let content = std::fs::read_to_string(repo.path().join("description")).ok()?;
    let content = content.trim();
    (!content.is_empty() && !content.starts_with("Unnamed repository;"))
        .then(|| content.to_string())
}
