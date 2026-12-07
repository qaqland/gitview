use askama::Template;
use axum::{extract::State, response::Html};

use crate::config::{self, SiteConfig};
use crate::data::RepositoryPort;
use crate::error::{AppError, DomainError};
use crate::format::utc_time_without_zone;
use crate::web::AppState;

#[derive(Clone, Debug)]
pub struct RepoListRow {
    pub name: String,
    pub description: String,
    pub updated: Option<i64>,
    /// The first sync has not published yet.
    pub indexing: bool,
}

struct RepoRow {
    href: String,
    name: String,
    description: String,
    updated: String,
}

#[derive(Template)]
#[template(path = "repo_list.html")]
struct RepoListTemplate<'a> {
    title: &'a str,
    rows: Vec<RepoRow>,
}

pub async fn handler(State(state): State<AppState>) -> Result<Html<String>, AppError> {
    async {
        let config = config::current();
        let rows = load(&state.repo_port, &config.site)
            .await
            .map_err(AppError::internal)?;
        let title = config.site.title();
        let content = render_body(&rows, title)?;
        super::render(title, None, None, content).map(Html)
    }
    .await
}

pub async fn load<R: RepositoryPort>(
    repo_port: &R,
    site: &SiteConfig,
) -> Result<Vec<RepoListRow>, DomainError> {
    let repos = repo_port.list_repositories().await?;
    let mut rows = Vec::new();
    for repo in repos {
        if site.hide(&repo.name) {
            continue;
        }
        let updated = repo_port
            .head_time(&repo, site.default_ref(&repo.name))
            .await
            .ok()
            .flatten();
        let description = site.description(&repo.name, || read_description(&repo.path));
        rows.push(RepoListRow {
            name: repo.name,
            description,
            updated,
            indexing: repo.published_commit_id.is_none(),
        });
    }
    Ok(rows)
}

fn render_body(rows: &[RepoListRow], title: &str) -> Result<String, AppError> {
    let _timer = crate::debug_timing::start("render.body");
    let rows = rows
        .iter()
        .map(|row| RepoRow {
            href: crate::url::repo_route(&row.name),
            name: row.name.clone(),
            description: row.description.clone(),
            updated: match row.updated {
                _ if row.indexing => "Indexing".to_string(),
                Some(time) => utc_time_without_zone(time),
                None => "--".to_string(),
            },
        })
        .collect();
    RepoListTemplate { title, rows }
        .render()
        .map_err(AppError::internal)
}

/// The repository's own description; `None` when empty or Git's placeholder.
pub(super) fn read_description(repo_path: &str) -> Option<String> {
    let _timer = crate::debug_timing::start("fs.read_description");
    let repo = git2::Repository::open(repo_path).ok()?;
    let content = std::fs::read_to_string(repo.path().join("description")).ok()?;
    let content = content.trim();
    (!content.is_empty() && !content.starts_with("Unnamed repository;"))
        .then(|| content.to_string())
}
