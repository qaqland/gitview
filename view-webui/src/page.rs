use askama::Template;
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::config;
use crate::data::{EntryKind, RepositoryPort, RepositoryRecord, ResolvedRev, short_hash};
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
pub struct RepoIdentity {
    pub name: String,
    /// `None` on Indexing pages so the repo name does not loop back to Indexing.
    pub href: Option<String>,
    /// Version label (e.g. `main`, `tag v1.2.0`, `85af0559`) or `commit 85af0559`.
    pub badge: Option<String>,
}

#[derive(Clone)]
pub struct PathCrumb {
    pub label: String,
    pub href: String,
    pub current: bool,
    pub mid: bool,
}

#[derive(Clone)]
pub struct PathContext {
    pub root_label: String,
    pub root_href: String,
    pub segments: Vec<PathCrumb>,
    pub ellipsis: bool,
}

#[derive(Clone)]
pub enum HeaderContext {
    Text(String),
    Path(PathContext),
}

#[derive(Clone)]
pub struct ActionItem {
    pub label: &'static str,
    /// `None` renders as `aria-current="page"`.
    pub href: Option<String>,
}

impl ActionItem {
    pub fn link(label: &'static str, href: String) -> Self {
        Self {
            label,
            href: Some(href),
        }
    }

    pub fn current(label: &'static str) -> Self {
        Self { label, href: None }
    }
}

#[derive(Clone, Default)]
pub struct PageHeader {
    pub repo: Option<RepoIdentity>,
    pub links: Vec<config::Link>,
    pub links_label: &'static str,
    pub context: Option<HeaderContext>,
    pub actions: Vec<ActionItem>,
}

impl PageHeader {
    pub fn repo_default(name: &str) -> Self {
        let config = config::current();
        Self {
            repo: Some(RepoIdentity {
                name: name.to_string(),
                href: Some(format!("{}/-/tree", repo_route(name))),
                badge: None,
            }),
            links: config.site.repo_links(name).to_vec(),
            links_label: "Repository links",
            context: None,
            actions: Vec::new(),
        }
    }

    pub fn indexing(name: &str) -> Self {
        Self {
            repo: Some(RepoIdentity {
                name: name.to_string(),
                href: None,
                badge: None,
            }),
            links: Vec::new(),
            links_label: "Repository links",
            context: None,
            actions: Vec::new(),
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
    repo: Option<&'a RepoIdentity>,
    links: &'a [config::Link],
    links_label: &'a str,
    context_text: Option<&'a str>,
    context_path: Option<&'a PathContext>,
    actions: &'a [ActionItem],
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
    header: Option<&PageHeader>,
    content_html: String,
) -> Result<String, AppError> {
    let config = config::current();
    let (repo, links, links_label, context_text, context_path, actions) = match header {
        Some(h) => {
            let (context_text, context_path) = match &h.context {
                Some(HeaderContext::Text(text)) if !text.is_empty() => (Some(text.as_str()), None),
                Some(HeaderContext::Path(path)) => (None, Some(path)),
                _ => (None, None),
            };
            (
                h.repo.as_ref(),
                h.links.as_slice(),
                h.links_label,
                context_text,
                context_path,
                h.actions.as_slice(),
            )
        }
        None => (None, &[][..], "Site links", None, None, &[][..]),
    };
    let header = HeaderTemplate {
        site_title: config.site.title(),
        repo,
        links,
        links_label,
        context_text,
        context_path,
        actions,
    };
    render_page(title, header, content_html)
}

/// The repository list, the only page with the site description and site links.
pub fn render_home(title: &str, content_html: String) -> Result<String, AppError> {
    let config = config::current();
    let desc = config.site.site_description();
    let header = PageHeader {
        repo: None,
        links: config.site.links().to_vec(),
        links_label: "Site links",
        context: (!desc.is_empty()).then(|| HeaderContext::Text(desc.to_string())),
        actions: Vec::new(),
    };
    render(title, Some(&header), content_html)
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
    let header = error.repo.as_ref().map(|repo| {
        if error.indexing {
            PageHeader::indexing(&repo.name)
        } else {
            PageHeader::repo_default(&repo.name)
        }
    });
    let repo_name = error.repo.as_deref().map(|r| r.name.as_str());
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
            root_href: repo_name
                .map(|name| path_route(name, "tree", error.rev.as_deref().unwrap_or(""), ""))
                .unwrap_or_else(|| "/".to_string()),
            refs_href: repo_name
                .map(|name| format!("{}/-/refs", repo_route(name)))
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

pub fn format_rev_label(rev: &ResolvedRev) -> String {
    let is_commit = rev.input.len() >= 8 && rev.input.bytes().all(|b| b.is_ascii_hexdigit());
    if is_commit {
        short_hash(&rev.commit_hash)
    } else if let Some(tag) = rev.input.strip_prefix("tag/") {
        format!("tag {}", tag.replace(':', "/"))
    } else {
        display_rev(&rev.input)
    }
}

pub fn commit_header(repo: &str, commit_hash: &str, actions: Vec<ActionItem>) -> PageHeader {
    let mut header = PageHeader::repo_default(repo);
    if let Some(identity) = &mut header.repo {
        identity.badge = Some(format!("commit {}", short_hash(commit_hash)));
    }
    header.actions = actions;
    header
}

pub fn path_header(
    repository: &RepositoryRecord,
    rev: &ResolvedRev,
    path: &str,
    view: PathView,
    current_kind: Option<EntryKind>,
    previewable: bool,
) -> PageHeader {
    let repo = &repository.name;
    let rev_input = &rev.input;
    let rev_label = format_rev_label(rev);
    let rev_root_href = path_route(repo, "tree", rev_input, "");
    let config = config::current();

    let identity = RepoIdentity {
        name: repo.to_string(),
        href: Some(rev_root_href.clone()),
        badge: Some(rev_label),
    };

    let context = if path.is_empty() {
        if view == PathView::Tree {
            let desc = config
                .site
                .description(repo, || repo_list::read_description(&repository.path));
            let desc = desc.trim();
            (!desc.is_empty()).then(|| HeaderContext::Text(desc.to_string()))
        } else {
            None
        }
    } else {
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let mut current = String::new();
        let mut segments = Vec::with_capacity(parts.len());
        for (idx, part) in parts.iter().enumerate() {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            let last = idx + 1 == parts.len();
            let op = if view == PathView::Log {
                "log"
            } else if last {
                view.op()
            } else {
                "tree"
            };
            segments.push(PathCrumb {
                label: (*part).to_string(),
                href: path_route(repo, op, rev_input, &current),
                current: last,
                mid: false,
            });
        }
        let ellipsis = segments.len() > 1;
        if ellipsis {
            let cut = segments.len() - 1;
            for seg in segments.iter_mut().take(cut) {
                seg.mid = true;
            }
        }
        Some(HeaderContext::Path(PathContext {
            root_label: repo.to_string(),
            root_href: rev_root_href,
            segments,
            ellipsis,
        }))
    };

    let versions_href = refs_base(repo, view.op(), path);
    let repo_base = repo_route(repo);
    let mut actions = match view {
        PathView::Tree => {
            if path.is_empty() {
                vec![
                    ActionItem::current("Tree"),
                    ActionItem::link("History", path_route(repo, "log", rev_input, "")),
                    ActionItem::link("Tags", format!("{repo_base}/-/tags")),
                    ActionItem::link("Branches", format!("{repo_base}/-/branches")),
                ]
            } else {
                vec![
                    ActionItem::current("Tree"),
                    ActionItem::link("History", path_route(repo, "log", rev_input, path)),
                    ActionItem::link("Versions", versions_href),
                ]
            }
        }
        PathView::Blob => {
            let mut items = vec![
                ActionItem::current("Blob"),
                ActionItem::link("History", path_route(repo, "log", rev_input, path)),
                ActionItem::link("Raw", path_route(repo, "raw", rev_input, path)),
            ];
            if previewable {
                items.push(ActionItem::link(
                    "Preview",
                    path_route(repo, "preview", rev_input, path),
                ));
            }
            items.push(ActionItem::link("Versions", versions_href));
            items
        }
        PathView::Preview => vec![
            ActionItem::link("Blob", path_route(repo, "blob", rev_input, path)),
            ActionItem::link("History", path_route(repo, "log", rev_input, path)),
            ActionItem::link("Raw", path_route(repo, "raw", rev_input, path)),
            ActionItem::current("Preview"),
            ActionItem::link("Versions", versions_href),
        ],
        PathView::Log => {
            if path.is_empty() {
                vec![
                    ActionItem::link("Tree", path_route(repo, "tree", rev_input, "")),
                    ActionItem::current("History"),
                    ActionItem::link("Tags", format!("{repo_base}/-/tags")),
                    ActionItem::link("Branches", format!("{repo_base}/-/branches")),
                ]
            } else {
                match current_kind {
                    Some(EntryKind::Blob) => vec![
                        ActionItem::link("Blob", path_route(repo, "blob", rev_input, path)),
                        ActionItem::current("History"),
                        ActionItem::link("Raw", path_route(repo, "raw", rev_input, path)),
                        ActionItem::link("Versions", versions_href),
                    ],
                    Some(EntryKind::Tree) => vec![
                        ActionItem::link("Tree", path_route(repo, "tree", rev_input, path)),
                        ActionItem::current("History"),
                        ActionItem::link("Versions", versions_href),
                    ],
                    _ => vec![
                        ActionItem::current("History"),
                        ActionItem::link("Versions", versions_href),
                    ],
                }
            }
        }
    };
    actions.shrink_to_fit();

    PageHeader {
        repo: Some(identity),
        links: config.site.repo_links(repo).to_vec(),
        links_label: "Repository links",
        context,
        actions,
    }
}
