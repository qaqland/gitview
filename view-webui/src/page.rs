use std::sync::LazyLock;

use askama::Template;
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};

use crate::config;
use crate::data::{
    CommitInfo, EntryKind, RefKind, RepositoryPort, RepositoryRecord, ResolvedRev, short_hash,
};
use crate::debug_timing;
use crate::error::AppError;
pub use crate::url::path_route;
use crate::url::{display_rev, op_route, valid_path};
use crate::web::AppState;

pub mod blob;
pub mod commit;
pub mod history;
pub mod refs;
pub mod repos;
pub mod tree;

const IMMUTABLE_CACHE: &str = "public, max-age=31536000, immutable";

/// Keeps ETags from one process from matching after a restart with another configuration.
static INSTANCE: LazyLock<String> = LazyLock::new(|| {
    let started = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    format!("{:x}", started.as_millis())
});

#[derive(Clone, Copy, PartialEq, Eq)]
enum PathView<'a> {
    Tree {
        description: Option<&'a str>,
    },
    Blob {
        previewable: bool,
    },
    Preview,
    Log {
        current_kind: Option<EntryKind>,
        previewable: bool,
    },
}

impl PathView<'_> {
    fn crumb_op(self) -> &'static str {
        match self {
            Self::Log { .. } => "log",
            Self::Tree { .. } | Self::Blob { .. } | Self::Preview => "tree",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Tree { .. } => "Tree",
            Self::Blob { .. } => "Blob",
            Self::Preview => "Preview",
            Self::Log { .. } => "History",
        }
    }

    fn action(self) -> Action {
        match self {
            Self::Tree { .. } => Action::Tree,
            Self::Blob { .. } => Action::Blob,
            Self::Preview => Action::Preview,
            Self::Log { .. } => Action::History,
        }
    }

    fn entry_kind(self, path: &str) -> Option<EntryKind> {
        match self {
            Self::Tree { .. } => Some(EntryKind::Tree),
            Self::Blob { .. } | Self::Preview => Some(EntryKind::Blob),
            Self::Log { current_kind, .. } => {
                if path.is_empty() {
                    Some(EntryKind::Tree)
                } else {
                    current_kind
                }
            }
        }
    }

    fn previewable(self) -> bool {
        match self {
            Self::Tree { .. } => false,
            Self::Blob { previewable } | Self::Log { previewable, .. } => previewable,
            Self::Preview => true,
        }
    }
}

enum PageFrame<'a> {
    Home,
    Path {
        repo: &'a RepositoryRecord,
        rev: &'a ResolvedRev,
        path: &'a str,
        view: PathView<'a>,
    },
    Commit {
        repo: &'a str,
        commit: &'a CommitInfo,
    },
    Refs {
        repo: &'a str,
        kind: RefKind,
        default_rev: Option<&'a str>,
    },
    Indexing {
        repo: Option<&'a str>,
    },
    Error {
        repo: Option<&'a str>,
        resolved_rev: Option<&'a str>,
        status: StatusCode,
    },
}

#[derive(Clone)]
struct RepoIdentity {
    name: String,
    /// `None` on Indexing pages so the repo name does not loop back to Indexing.
    href: Option<String>,
    /// Version label (e.g. `main`, `tag v1.2.0`, `85af0559`) or `commit 85af0559`.
    badge: Option<String>,
}

#[derive(Clone)]
struct PathCrumb {
    label: String,
    /// `None` renders as `aria-current="location"`.
    href: Option<String>,
    mid: bool,
}

#[derive(Clone)]
struct PathContext {
    root_label: String,
    root_href: String,
    segments: Vec<PathCrumb>,
    ellipsis: bool,
}

#[derive(Clone)]
enum HeaderContext {
    Text(String),
    Path(PathContext),
}

/// Header actions; declaration order is the left-to-right display order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Action {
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
    fn label(self) -> &'static str {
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
struct ActionItem {
    action: Action,
    /// `None` renders as `aria-current="page"`.
    href: Option<String>,
}

impl ActionItem {
    fn link(action: Action, href: String) -> Self {
        Self {
            action,
            href: Some(href),
        }
    }

    fn current(action: Action) -> Self {
        Self { action, href: None }
    }

    fn label(&self) -> &'static str {
        self.action.label()
    }
}

fn action_item(
    action: Action,
    current: Option<Action>,
    href: impl FnOnce() -> String,
) -> ActionItem {
    if Some(action) == current {
        ActionItem::current(action)
    } else {
        ActionItem::link(action, href())
    }
}

fn sort_actions(actions: &mut [ActionItem]) {
    actions.sort_by_key(|item| item.action);
}

#[derive(Clone)]
struct PageHeader {
    repo: Option<RepoIdentity>,
    links: Vec<config::Link>,
    links_label: &'static str,
    context: Option<HeaderContext>,
    actions: Vec<ActionItem>,
}

impl PageHeader {
    fn site(config: &config::AppConfig, show_description: bool) -> Self {
        let context = if show_description {
            let desc = config.site.site_description();
            (!desc.is_empty()).then(|| HeaderContext::Text(desc.to_string()))
        } else {
            None
        };
        Self {
            repo: None,
            links: config.site.links().to_vec(),
            links_label: "Site links",
            context,
            actions: Vec::new(),
        }
    }

    fn repo(
        config: &config::AppConfig,
        name: &str,
        href: Option<String>,
        badge: Option<String>,
        context: Option<HeaderContext>,
        mut actions: Vec<ActionItem>,
    ) -> Self {
        sort_actions(&mut actions);
        Self {
            repo: Some(RepoIdentity {
                name: name.to_string(),
                href,
                badge,
            }),
            links: config.site.repo_links(name).to_vec(),
            links_label: "Repository links",
            context,
            actions,
        }
    }
}

pub struct RepoContext {
    pub repo: RepositoryRecord,
    pub rev: ResolvedRev,
}

/// Page frame read by `page.html`; every page template extends it.
struct Layout {
    title: String,
    site_title: String,
    head_include: String,
    header: PageHeader,
}

impl Layout {
    fn new(frame: PageFrame<'_>) -> Self {
        let config = config::current();
        let site_title = config.site.title();
        let (title, header) = match frame {
            PageFrame::Home => (site_title.to_string(), PageHeader::site(&config, true)),
            PageFrame::Path {
                repo,
                rev,
                path,
                view,
            } => {
                let title = if path.is_empty() {
                    format!("{} - {}", repo.name, view.label())
                } else {
                    format!("{} - {} - {path}", repo.name, view.label())
                };
                (title, path_header(&config, repo, rev, path, view))
            }
            PageFrame::Commit { repo, commit } => {
                let title = format!("{repo} - {} - {}", commit.short_hash, commit.subject);
                (title, commit_header(&config, repo, commit))
            }
            PageFrame::Refs {
                repo,
                kind,
                default_rev,
            } => {
                let title = format!("{repo} - {}", ref_label(kind));
                (title, refs_header(&config, repo, kind, default_rev))
            }
            PageFrame::Indexing { repo } => {
                let title = format!("{} - Indexing", repo.unwrap_or(site_title));
                let header = match repo {
                    Some(name) => PageHeader::repo(&config, name, None, None, None, Vec::new()),
                    None => PageHeader::site(&config, false),
                };
                (title, header)
            }
            PageFrame::Error {
                repo,
                resolved_rev,
                status,
            } => {
                let reason = status_reason(status);
                let title = format!(
                    "{} - {} {reason}",
                    repo.unwrap_or(site_title),
                    status.as_u16()
                );
                let header = match repo {
                    Some(name) => PageHeader::repo(
                        &config,
                        name,
                        Some(repo_tree_href(name, resolved_rev)),
                        None,
                        None,
                        Vec::new(),
                    ),
                    None => PageHeader::site(&config, false),
                };
                (title, header)
            }
        };
        Self {
            title,
            site_title: site_title.to_string(),
            head_include: config.site.head_include().to_string(),
            header,
        }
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

fn ref_label(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Branch => "Branches",
        RefKind::Tag => "Tags",
    }
}

fn ref_route(repo: &str, kind: RefKind) -> String {
    op_route(
        repo,
        match kind {
            RefKind::Branch => "branches",
            RefKind::Tag => "tags",
        },
    )
}

fn repo_tree_href(repo: &str, rev: Option<&str>) -> String {
    match rev {
        Some(rev) => path_route(repo, "tree", rev, ""),
        None => op_route(repo, "tree"),
    }
}

fn status_reason(status: StatusCode) -> &'static str {
    status.canonical_reason().unwrap_or("Error")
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
    reason: &'static str,
    message: String,
    location: String,
    root_href: String,
    root_label: &'static str,
    refs_href: Option<String>,
}

pub fn render_error(error: &AppError) -> String {
    let repo_name = error.repo.as_deref().map(|r| r.name.as_str());
    let resolved_rev = error.resolved_rev();
    let html = if error.indexing {
        render(&IndexingTemplate {
            layout: Layout::new(PageFrame::Indexing { repo: repo_name }),
        })
    } else {
        render(&ErrorTemplate {
            layout: Layout::new(PageFrame::Error {
                repo: repo_name,
                resolved_rev,
                status: error.status,
            }),
            status: error.status.as_u16(),
            reason: status_reason(error.status),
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
                .map(|name| repo_tree_href(name, resolved_rev))
                .unwrap_or_else(|| "/".to_string()),
            root_label: match (repo_name, resolved_rev) {
                (Some(_), Some(_)) => "Browse version root",
                (Some(_), None) => "Browse repository root",
                (None, _) => "Repositories",
            },
            refs_href: repo_name.map(|name| ref_route(name, RefKind::Branch)),
        })
    };
    html.unwrap_or_else(|_| {
        format!(
            "<!doctype html><html><body><h1>Error {}</h1></body></html>",
            error.status.as_u16()
        )
    })
}

pub fn is_full_commit_hash(rev: &ResolvedRev) -> bool {
    rev.input.eq_ignore_ascii_case(&rev.commit_hash)
}

/// HTML is tagged with the request's configuration snapshot, the one the page renders from;
/// plain data depends only on the commit.
pub fn weak_etag(format: &str, commit_hash: &str, extra: Option<&str>, html: bool) -> String {
    let ver = crate::VERSION;
    let config = if html {
        format!("{}-{}-", *INSTANCE, config::current().generation)
    } else {
        String::new()
    };
    match extra {
        Some(extra) if !extra.is_empty() => {
            format!("W/\"{ver}-{config}{format}-{commit_hash}-{extra}\"")
        }
        _ => format!("W/\"{ver}-{config}{format}-{commit_hash}\""),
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
    // HTML follows the configuration and templates, so only bytes fixed by a full hash are immutable.
    let cache = if immutable {
        IMMUTABLE_CACHE
    } else {
        "no-cache"
    };
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static(cache));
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

fn format_rev_label(rev: &ResolvedRev) -> String {
    let is_commit = rev.input.len() >= 8 && rev.input.bytes().all(|b| b.is_ascii_hexdigit());
    if is_commit {
        short_hash(&rev.commit_hash)
    } else if let Some(tag) = rev.input.strip_prefix("tag/") {
        format!("tag {}", tag.replace(':', "/"))
    } else {
        display_rev(&rev.input)
    }
}

fn commit_header(config: &config::AppConfig, repo: &str, commit: &CommitInfo) -> PageHeader {
    let tree_href = path_route(repo, "tree", &commit.hash, "");
    let mut actions = vec![
        ActionItem::link(Action::History, path_route(repo, "log", &commit.hash, "")),
        ActionItem::link(Action::Tree, tree_href.clone()),
        ActionItem::link(
            Action::RawDiff,
            path_route(repo, "commit", &format!("{}.diff", commit.hash), ""),
        ),
        ActionItem::link(
            Action::RawPatch,
            path_route(repo, "commit", &format!("{}.patch", commit.hash), ""),
        ),
    ];
    if let Some(parent) = commit.parent_hashes.first() {
        actions.push(ActionItem::link(
            Action::Parent,
            path_route(repo, "commit", parent, ""),
        ));
    }
    PageHeader::repo(
        config,
        repo,
        Some(tree_href),
        Some(format!("commit {}", commit.short_hash)),
        None,
        actions,
    )
}

fn refs_header(
    config: &config::AppConfig,
    repo: &str,
    kind: RefKind,
    default_rev: Option<&str>,
) -> PageHeader {
    let current = Some(match kind {
        RefKind::Tag => Action::Tags,
        RefKind::Branch => Action::Branches,
    });
    let tree_href = repo_tree_href(repo, default_rev);
    let mut actions = vec![
        ActionItem::link(Action::Tree, tree_href.clone()),
        action_item(Action::Tags, current, || ref_route(repo, RefKind::Tag)),
        action_item(Action::Branches, current, || {
            ref_route(repo, RefKind::Branch)
        }),
    ];
    if let Some(rev) = default_rev {
        actions.push(ActionItem::link(
            Action::History,
            path_route(repo, "log", rev, ""),
        ));
    }
    PageHeader::repo(config, repo, Some(tree_href), None, None, actions)
}

fn path_header(
    config: &config::AppConfig,
    repository: &RepositoryRecord,
    rev: &ResolvedRev,
    path: &str,
    view: PathView<'_>,
) -> PageHeader {
    let repo = &repository.name;
    let rev_input = &rev.input;
    let rev_root_href = path_route(repo, "tree", rev_input, "");

    let context = if path.is_empty() {
        match view {
            PathView::Tree {
                description: Some(desc),
            } => {
                let desc = desc.trim();
                (!desc.is_empty()).then(|| HeaderContext::Text(desc.to_string()))
            }
            _ => None,
        }
    } else {
        let crumb_op = view.crumb_op();
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let mut current = String::new();
        let mut segments = Vec::with_capacity(parts.len());
        for (idx, part) in parts.iter().enumerate() {
            if !current.is_empty() {
                current.push('/');
            }
            current.push_str(part);
            let last = idx + 1 == parts.len();
            segments.push(PathCrumb {
                label: (*part).to_string(),
                href: (!last).then(|| path_route(repo, crumb_op, rev_input, &current)),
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
            root_href: path_route(repo, crumb_op, rev_input, ""),
            segments,
            ellipsis,
        }))
    };

    let current = Some(view.action());
    let mut actions = vec![action_item(Action::History, current, || {
        path_route(repo, "log", rev_input, path)
    })];
    match view.entry_kind(path) {
        Some(EntryKind::Tree) => {
            actions.push(action_item(Action::Tree, current, || {
                path_route(repo, "tree", rev_input, path)
            }));
            if path.is_empty() {
                actions.push(ActionItem::link(
                    Action::Tags,
                    ref_route(repo, RefKind::Tag),
                ));
                actions.push(ActionItem::link(
                    Action::Branches,
                    ref_route(repo, RefKind::Branch),
                ));
            }
        }
        Some(EntryKind::Blob) => {
            actions.push(action_item(Action::Blob, current, || {
                path_route(repo, "blob", rev_input, path)
            }));
            if view.previewable() {
                actions.push(action_item(Action::Preview, current, || {
                    path_route(repo, "preview", rev_input, path)
                }));
            }
            actions.push(ActionItem::link(
                Action::Raw,
                path_route(repo, "raw", rev_input, path),
            ));
        }
        _ => {}
    }

    PageHeader::repo(
        config,
        repo,
        Some(rev_root_href),
        Some(format_rev_label(rev)),
        context,
        actions,
    )
}
