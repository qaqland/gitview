use askama::Template;
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::config;
use crate::data::{RepositoryPort, RepositoryRecord, ResolvedRev, short_hash};
use crate::debug_timing;
use crate::error::AppError;
pub use crate::url::path_route;
use crate::url::{display_rev, repo_route, valid_path};
use crate::web::AppState;

pub mod blob;
pub mod commit;
pub mod history;
pub mod refs;
pub mod repo_list;
pub mod tree;

const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PathView {
    Tree,
    Blob,
    Preview,
    Log,
}

impl PathView {
    pub fn op(self) -> &'static str {
        match self {
            Self::Tree => "tree",
            Self::Blob => "blob",
            Self::Preview => "preview",
            Self::Log => "log",
        }
    }
}

#[derive(Clone)]
pub struct HeaderStatus {
    pub kind: &'static str,
    pub value: String,
    pub refs_href: Option<String>,
}

#[derive(Clone)]
pub struct Crumb {
    pub label: String,
    pub href: String,
    pub current: bool,
    pub mid: bool,
}

#[derive(Clone)]
pub struct ActionLink {
    pub label: &'static str,
    pub href: String,
}

#[derive(Clone)]
pub struct PathRow {
    pub description: String,
    pub homepage: Option<String>,
    pub clone_url: Option<String>,
    pub root_repo_href: Option<String>,
    pub crumbs: Vec<Crumb>,
    pub actions: Vec<ActionLink>,
    pub current_action: &'static str,
    pub ellipsis: bool,
}

#[derive(Clone)]
pub struct RepoHeader {
    pub name: String,
    pub home_href: String,
    pub status: Option<HeaderStatus>,
    pub path: Option<PathRow>,
}

impl RepoHeader {
    pub fn new(name: &str) -> Self {
        Self {
            name: name.to_string(),
            home_href: format!("{}/-/tree", repo_route(name)),
            status: None,
            path: None,
        }
    }
}

pub struct RepoContext {
    pub repo: RepositoryRecord,
    pub rev: ResolvedRev,
}

#[derive(Template)]
#[template(path = "header.html")]
struct HeaderTemplate<'a> {
    site_title: &'a str,
    site_description: &'a str,
    site_links: &'a [config::SiteLink],
    header: Option<&'a RepoHeader>,
}

#[derive(Template)]
#[template(path = "page.html")]
struct PageTemplate {
    title: String,
    header_html: String,
    content_html: String,
    generated: String,
    version: &'static str,
}

#[derive(Template)]
#[template(path = "indexing.html")]
struct IndexingTemplate;

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorTemplate {
    status: u16,
    reason: String,
    message: String,
    location: String,
    root_href: String,
    refs_href: String,
    back_href: String,
}

pub fn render(
    title: &str,
    header: Option<&RepoHeader>,
    content_html: String,
) -> Result<String, AppError> {
    let config = config::current();
    let header = HeaderTemplate {
        site_title: config.site.title(),
        site_description: "",
        site_links: &[],
        header,
    };
    render_page(title, header, content_html)
}

/// The repository list, the only page with the site introduction.
pub fn render_home(title: &str, content_html: String) -> Result<String, AppError> {
    let config = config::current();
    let header = HeaderTemplate {
        site_title: config.site.title(),
        site_description: config.site.site_description(),
        site_links: config.site.links(),
        header: None,
    };
    render_page(title, header, content_html)
}

fn render_page(
    title: &str,
    header: HeaderTemplate<'_>,
    content_html: String,
) -> Result<String, AppError> {
    let header_html = {
        let _timer = debug_timing::start("render.header");
        header.render().map_err(AppError::internal)?
    };
    let page = PageTemplate {
        title: title.to_string(),
        header_html,
        content_html,
        generated: debug_timing::request_elapsed()
            .map(|elapsed| format!("{:.3}", elapsed.as_secs_f64()))
            .unwrap_or_default(),
        version: crate::VERSION,
    };
    let _timer = debug_timing::start("render.layout");
    page.render().map_err(AppError::internal)
}

pub fn render_error(error: &AppError) -> String {
    let header = error.repo.as_ref().map(|repo| RepoHeader::new(&repo.name));
    let body = if error.indexing {
        IndexingTemplate
            .render()
            .unwrap_or_else(|_| "template error".to_string())
    } else {
        let _timer = debug_timing::start("render.error_body");
        ErrorTemplate {
            status: error.status.as_u16(),
            reason: error
                .status
                .canonical_reason()
                .unwrap_or("Error")
                .to_string(),
            message: error.message.clone(),
            location: error
                .rev
                .as_ref()
                .map(|rev| {
                    format!(
                        "{} at {}",
                        error
                            .path
                            .as_deref()
                            .filter(|p| !p.is_empty())
                            .unwrap_or("Repository root"),
                        display_rev(rev)
                    )
                })
                .unwrap_or_default(),
            root_href: header
                .as_ref()
                .map(|h| path_route(&h.name, "tree", error.rev.as_deref().unwrap_or(""), ""))
                .unwrap_or_else(|| "/".to_string()),
            refs_href: header
                .as_ref()
                .map(|h| format!("{}/-/refs", repo_route(&h.name)))
                .unwrap_or_default(),
            back_href: error.back_href.clone(),
        }
        .render()
        .unwrap_or_else(|_| "template error".to_string())
    };
    let title = if error.indexing { "Indexing" } else { "Error" };
    render(title, header.as_ref(), body).unwrap_or_else(|_| {
        format!(
            "<!doctype html><html><body><h1>Error {}</h1></body></html>",
            error.status.as_u16()
        )
    })
}

pub fn is_full_commit_hash(rev: &str) -> bool {
    rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn weak_etag(state: &AppState, format: &str, commit_hash: &str, extra: Option<&str>) -> String {
    let ver = crate::VERSION;
    let config_gen = state.config_generation();
    match extra {
        Some(extra) if !extra.is_empty() => {
            format!("W/\"{ver}-{config_gen}-{format}-{commit_hash}-{extra}\"")
        }
        _ => format!("W/\"{ver}-{config_gen}-{format}-{commit_hash}\""),
    }
}

pub fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    let target = etag.strip_prefix("W/").unwrap_or(etag);
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|val| val.to_str().ok())
        .flat_map(|val| val.split(','))
        .map(str::trim)
        .any(|candidate| {
            candidate == "*" || candidate.strip_prefix("W/").unwrap_or(candidate) == target
        })
}

pub fn not_modified_response(etag: &str, immutable: bool, vary_accept: bool) -> Response {
    let mut response = StatusCode::NOT_MODIFIED.into_response();
    apply_cache_headers(&mut response, etag, immutable, vary_accept);
    response
}

pub fn apply_cache_headers(
    response: &mut Response,
    etag: &str,
    immutable: bool,
    vary_accept: bool,
) {
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, value);
    }
    if immutable {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(IMMUTABLE_CACHE),
        );
    }
    if vary_accept {
        headers.insert(header::VARY, HeaderValue::from_static("Accept"));
    }
}

/// True only when `Accept` explicitly requests `text/plain` (ignoring `*/*` and `text/*`).
pub fn wants_plain_text(headers: &HeaderMap) -> bool {
    let mut plain_q: Option<f32> = None;
    let mut html_q: Option<f32> = None;

    for value in headers.get_all(header::ACCEPT) {
        let Ok(raw) = value.to_str() else {
            continue;
        };
        for item in raw.split(',') {
            let mut parts = item.split(';').map(str::trim);
            let Some(media_type) = parts.next() else {
                continue;
            };
            let mut q = 1.0_f32;
            for param in parts {
                if let Some(val) = param
                    .strip_prefix("q=")
                    .or_else(|| param.strip_prefix("Q="))
                    && let Ok(parsed) = val.trim().parse::<f32>()
                {
                    q = parsed.clamp(0.0, 1.0);
                }
            }
            if media_type.eq_ignore_ascii_case("text/plain") {
                plain_q = Some(plain_q.map_or(q, |prev| prev.max(q)));
            } else if media_type.eq_ignore_ascii_case("text/html") {
                html_q = Some(html_q.map_or(q, |prev| prev.max(q)));
            }
        }
    }

    match plain_q {
        Some(q) if q > 0.0 => html_q.is_none_or(|hq| q >= hq),
        _ => false,
    }
}

pub fn tsv_field(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if matches!(c, '\t' | '\r' | '\n') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

pub fn plain_text_response(body: String, vary_accept: bool) -> Response {
    let mut response =
        ([(header::CONTENT_TYPE, "text/plain; charset=utf-8")], body).into_response();
    if vary_accept {
        response
            .headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept"));
    }
    response
}

/// The default revision in URL form, honoring `default-ref`.
pub async fn default_rev(state: &AppState, repo: &RepositoryRecord) -> Result<String, AppError> {
    let config = config::current();
    state
        .repo_port
        .default_rev(repo, config.site.default_ref(&repo.name))
        .await
        .map_err(|e| AppError::from_domain(e, Some(repo.clone())))
}

pub async fn repo_context_at_rev_for_repo(
    state: &AppState,
    repo: RepositoryRecord,
    rev_name: &str,
) -> Result<RepoContext, AppError> {
    let rev = state
        .repo_port
        .resolve_rev(repo.id, rev_name)
        .await
        .map_err(|e| AppError::from_domain(e, Some(repo.clone())))?;
    Ok(RepoContext { repo, rev })
}

pub async fn require_repo(state: &AppState, repo_name: &str) -> Result<RepositoryRecord, AppError> {
    let repo = state
        .repo_port
        .get_repository(repo_name)
        .await
        .map_err(AppError::internal)?
        .ok_or_else(|| AppError::not_found("repository not found", None))?;
    if repo.published_commit_id.is_none() {
        return Err(AppError::indexing(repo));
    }
    Ok(repo)
}

pub fn split_tail(tail: &str, require_path: bool) -> Result<(String, String), AppError> {
    let parts: Vec<&str> = tail.split('/').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        return Err(AppError::not_found("revision not found", None));
    }

    let (rev, path_start) = if parts[0] == "tag" {
        if parts.len() < 2 {
            return Err(AppError::not_found("tag revision not found", None));
        }
        (format!("tag/{}", parts[1]), 2)
    } else {
        (parts[0].to_string(), 1)
    };
    let path = parts[path_start..].join("/");
    if !valid_path(&path) {
        return Err(AppError::not_found("invalid repository path", None));
    }
    if require_path && path.is_empty() {
        return Err(AppError::not_found("path not found", None));
    }
    Ok((rev, path))
}

pub fn join_path(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_string()
    } else {
        format!("{parent}/{child}")
    }
}

pub fn parent_path(path: &str) -> String {
    path.rsplit_once('/')
        .map(|(parent, _)| parent.to_string())
        .unwrap_or_default()
}

pub fn refs_base(repo: &str, mode: &str, path: &str) -> String {
    let encoded = path
        .split('/')
        .filter(|part| !part.is_empty())
        .map(crate::url::segment)
        .collect::<Vec<_>>()
        .join("/");
    if encoded.is_empty() {
        format!("{}/-/refs/{mode}", repo_route(repo))
    } else {
        format!("{}/-/refs/{mode}/{encoded}", repo_route(repo))
    }
}

pub fn header_status(repo: &str, rev: &ResolvedRev, path: &str, view: PathView) -> HeaderStatus {
    let is_commit = rev.input.len() >= 8 && rev.input.bytes().all(|b| b.is_ascii_hexdigit());
    HeaderStatus {
        kind: view.op(),
        value: if is_commit {
            short_hash(&rev.commit_hash)
        } else {
            display_rev(&rev.input)
        },
        refs_href: Some(refs_base(repo, view.op(), path)),
    }
}

pub fn commit_status(commit_hash: &str) -> HeaderStatus {
    HeaderStatus {
        kind: "commit",
        value: short_hash(commit_hash),
        refs_href: None,
    }
}

pub fn path_row(
    repository: &RepositoryRecord,
    rev: &str,
    path: &str,
    is_file: bool,
    view: PathView,
) -> PathRow {
    let repo = &repository.name;
    let mut crumbs = if path.is_empty() {
        Vec::new()
    } else {
        vec![Crumb {
            label: repo.to_string(),
            href: path_route(repo, "tree", rev, ""),
            current: false,
            mid: false,
        }]
    };
    let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
    let mut current = String::new();
    for (idx, part) in parts.iter().enumerate() {
        if !current.is_empty() {
            current.push('/');
        }
        current.push_str(part);
        let last = idx + 1 == parts.len();
        let op = match (view, last, is_file) {
            (PathView::Log, _, _) => "log",
            (PathView::Blob, true, _) => "blob",
            (PathView::Preview, true, _) => "preview",
            _ => "tree",
        };
        crumbs.push(Crumb {
            label: part.to_string(),
            href: path_route(repo, op, rev, &current),
            current: last,
            mid: false,
        });
    }
    if crumbs.len() > 2 {
        let cut = crumbs.len() - 2;
        for crumb in crumbs.iter_mut().take(cut) {
            crumb.mid = true;
        }
    }

    let action = |label, href| ActionLink { label, href };
    let actions = match view {
        PathView::Tree => vec![action("History", path_route(repo, "log", rev, path))],
        PathView::Blob => vec![
            action("History", path_route(repo, "log", rev, path)),
            action("Raw", path_route(repo, "raw", rev, path)),
            action("Blob", path_route(repo, "blob", rev, path)),
        ],
        PathView::Preview => vec![
            action("History", path_route(repo, "log", rev, path)),
            action("Raw", path_route(repo, "raw", rev, path)),
            action("Blob", path_route(repo, "blob", rev, path)),
            action("Preview", path_route(repo, "preview", rev, path)),
        ],
        PathView::Log => {
            let tree_path = if is_file {
                parent_path(path)
            } else {
                path.to_string()
            };
            let mut actions = vec![
                action("Tree", path_route(repo, "tree", rev, &tree_path)),
                action("History", path_route(repo, "log", rev, path)),
            ];
            if is_file {
                actions.push(action("Raw", path_route(repo, "raw", rev, path)));
            }
            actions
        }
    };
    let config = config::current();
    let site = path.is_empty().then_some(&config.site);
    PathRow {
        description: site
            .map(|site| site.description(repo, || repo_list::read_description(&repository.path)))
            .unwrap_or_default(),
        homepage: site.and_then(|site| site.homepage(repo)).map(str::to_owned),
        clone_url: site.and_then(|site| site.clone_url(repo)),
        root_repo_href: path.is_empty().then(|| repo_route(repo)),
        ellipsis: crumbs.len() > 2,
        crumbs,
        actions,
        current_action: match view {
            PathView::Log => "History",
            PathView::Blob => "Blob",
            PathView::Preview => "Preview",
            PathView::Tree => "",
        },
    }
}
