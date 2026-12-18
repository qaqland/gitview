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
pub mod repos;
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

/// Header actions; declaration order is the left-to-right display order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    History,
    Tree,
    Blob,
    Preview,
    Raw,
    Parent,
    RawDiff,
    RawPatch,
    Tags,
    Branches,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::History => "History",
            Self::Tree => "Tree",
            Self::Blob => "Blob",
            Self::Preview => "Preview",
            Self::Raw => "Raw",
            Self::Parent => "Parent",
            Self::RawDiff => "Raw diff",
            Self::RawPatch => "Raw patch",
            Self::Tags => "Tags",
            Self::Branches => "Branches",
        }
    }
}

#[derive(Clone)]
pub struct ActionItem {
    pub action: Action,
    /// `None` renders as `aria-current="page"`.
    pub href: Option<String>,
}

impl ActionItem {
    pub fn link(action: Action, href: String) -> Self {
        Self {
            action,
            href: Some(href),
        }
    }

    pub fn current(action: Action) -> Self {
        Self { action, href: None }
    }

    pub fn label(&self) -> &'static str {
        self.action.label()
    }
}

pub(crate) fn sort_actions(actions: &mut [ActionItem]) {
    actions.sort_by_key(|item| item.action);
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

/// Page frame read by `page.html`; every page template extends it.
pub struct Layout {
    title: String,
    site_title: String,
    header: PageHeader,
}

impl Layout {
    pub fn new(title: impl Into<String>, header: Option<PageHeader>) -> Self {
        Self {
            title: title.into(),
            site_title: config::current().site.title().to_string(),
            header: header.unwrap_or_default(),
        }
    }

    /// The repository list, the only page with the site description and site links.
    pub fn home(title: &str) -> Self {
        let config = config::current();
        let desc = config.site.site_description();
        let header = PageHeader {
            repo: None,
            links: config.site.links().to_vec(),
            links_label: "Site links",
            context: (!desc.is_empty()).then(|| HeaderContext::Text(desc.to_string())),
            actions: Vec::new(),
        };
        Self::new(title, Some(header))
    }

    fn context_text(&self) -> Option<&str> {
        match &self.header.context {
            Some(HeaderContext::Text(text)) if !text.is_empty() => Some(text),
            _ => None,
        }
    }

    fn context_path(&self) -> Option<&PathContext> {
        match &self.header.context {
            Some(HeaderContext::Path(path)) => Some(path),
            _ => None,
        }
    }

    fn has_path_head(&self) -> bool {
        self.context_text().is_some()
            || self.context_path().is_some()
            || !self.header.actions.is_empty()
    }

    /// Called from the footer, after the content has rendered.
    fn generated(&self) -> String {
        debug_timing::request_elapsed()
            .map(|elapsed| format!("{:.3}", elapsed.as_secs_f64()))
            .unwrap_or_default()
    }

    fn version(&self) -> &'static str {
        crate::VERSION
    }
}

fn render(page: &impl Template) -> Result<String, AppError> {
    let _timer = debug_timing::start("render");
    page.render().map_err(AppError::internal)
}

#[derive(Template)]
#[template(path = "indexing.html")]
struct IndexingTemplate {
    layout: Layout,
}

#[derive(Template)]
#[template(path = "error.html")]
struct ErrorTemplate {
    layout: Layout,
    status: u16,
    reason: String,
    message: String,
    location: String,
    root_href: String,
    root_label: &'static str,
    refs_href: String,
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
    let resolved_rev = error.resolved_rev();
    let html = if error.indexing {
        render(&IndexingTemplate {
            layout: Layout::new("Indexing", header),
        })
    } else {
        render(&ErrorTemplate {
            layout: Layout::new("Error", header),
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
            root_href: match (repo_name, resolved_rev) {
                (Some(name), Some(rev)) => path_route(name, "tree", rev, ""),
                (Some(name), None) => format!("{}/-/tree", repo_route(name)),
                (None, _) => "/".to_string(),
            },
            root_label: match (repo_name, resolved_rev) {
                (Some(_), Some(_)) => "Browse version root",
                (Some(_), None) => "Browse repository root",
                (None, _) => "Repositories",
            },
            refs_href: repo_name
                .map(|name| format!("{}/-/branches", repo_route(name)))
                .unwrap_or_default(),
        })
    };
    html.unwrap_or_else(|_| {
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

pub fn commit_header(repo: &str, commit_hash: &str, mut actions: Vec<ActionItem>) -> PageHeader {
    let mut header = PageHeader::repo_default(repo);
    if let Some(identity) = &mut header.repo {
        identity.badge = Some(format!("commit {}", short_hash(commit_hash)));
    }
    sort_actions(&mut actions);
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
                .description(repo, || repos::read_description(&repository.path));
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

    let repo_base = repo_route(repo);
    let current = match view {
        PathView::Tree => Action::Tree,
        PathView::Blob => Action::Blob,
        PathView::Preview => Action::Preview,
        PathView::Log => Action::History,
    };
    let kind = if path.is_empty() {
        Some(EntryKind::Tree)
    } else {
        current_kind
    };
    let mut set = vec![Action::History];
    match kind {
        Some(EntryKind::Tree) => {
            set.push(Action::Tree);
            if path.is_empty() {
                set.extend([Action::Tags, Action::Branches]);
            }
        }
        Some(EntryKind::Blob) => {
            set.push(Action::Blob);
            if previewable {
                set.push(Action::Preview);
            }
            set.push(Action::Raw);
        }
        _ => {}
    }
    let mut actions: Vec<ActionItem> = set
        .into_iter()
        .map(|action| {
            if action == current {
                return ActionItem::current(action);
            }
            let href = match action {
                Action::Tags => format!("{repo_base}/-/tags"),
                Action::Branches => format!("{repo_base}/-/branches"),
                Action::Tree => path_route(repo, "tree", rev_input, path),
                Action::Blob => path_route(repo, "blob", rev_input, path),
                Action::Preview => path_route(repo, "preview", rev_input, path),
                Action::Raw => path_route(repo, "raw", rev_input, path),
                _ => path_route(repo, "log", rev_input, path),
            };
            ActionItem::link(action, href)
        })
        .collect();
    actions.shrink_to_fit();

    PageHeader {
        repo: Some(identity),
        links: config.site.repo_links(repo).to_vec(),
        links_label: "Repository links",
        context,
        actions,
    }
}
