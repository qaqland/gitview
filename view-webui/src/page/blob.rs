use askama::Template;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::{Deserialize, Serialize};

use super::{
    Layout, PageFrame, PathView, RepoContext, apply_cache_headers, etag_matches,
    is_full_commit_hash, not_modified_response, path_route, repo_context_at_rev_for_repo,
    require_repo, split_tail, weak_etag,
};
use crate::data::git::BLOB_DISPLAY_LIMIT;
use crate::data::{BlobContent, BlobLookup, GitPort, PreviewLookup, RawBlobLookup};
use crate::error::AppError;
use crate::format::human_size;
use crate::markdown::{PREVIEW_LIMIT, is_preview_path};
use crate::web::AppState;

/// Post-highlight blob view cached on disk (independent of site config and ref alias).
#[derive(Clone, Debug, Serialize, Deserialize)]
enum CachedBlob {
    Text { size: usize, lines: Vec<String> },
    Binary { size: usize },
    TooLarge { size: usize },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct CachedPreview {
    size: usize,
    html: String,
}

#[derive(Template)]
#[template(path = "blob.html")]
struct BlobTemplate<'a> {
    layout: Layout,
    too_large: bool,
    loc: usize,
    size: String,
    display_limit: String,
    lines: Option<&'a [String]>,
    permalink: String,
    raw_href: String,
    title: String,
}

#[derive(Template)]
#[template(path = "preview.html")]
struct PreviewTemplate<'a> {
    layout: Layout,
    size: String,
    html: &'a str,
    title: String,
}

pub async fn handler(
    State(state): State<AppState>,
    Path((repo_name, tail)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let (rev, path) = split_tail(&tail, false).map_err(|error| error.with_repo(repo.clone()))?;
    let ctx = repo_context_at_rev_for_repo(&state, repo, rev.clone())
        .await
        .map_err(|e| e.with_path(&rev, &path))?;

    let etag = weak_etag("blob", &ctx.rev.commit_hash, None, true);
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, false, false));
    }

    let cache_key = state
        .cache
        .key("blob", &[&ctx.repo.name, &ctx.rev.commit_hash, &path]);
    let hit = state.cache.get::<CachedBlob>(cache_key.as_ref()).await;
    let (cached, from_cache) = if let Some(hit) = hit {
        (hit, true)
    } else {
        let lookup = state
            .git_port
            .read_blob_view(
                ctx.repo.path.clone(),
                ctx.rev.commit_hash.clone(),
                path.clone(),
            )
            .await
            .map_err(|e| {
                AppError::from_domain(e, Some(ctx.repo.clone())).with_resolved_path(&rev, &path)
            })?;

        let content = match lookup {
            BlobLookup::Tree => {
                return Ok(
                    Redirect::temporary(&path_route(&repo_name, "tree", &rev, &path))
                        .into_response(),
                );
            }
            BlobLookup::Submodule => {
                return Err(AppError::not_found(
                    "This path is a submodule, not a file in this repository.",
                    Some(ctx.repo),
                )
                .with_resolved_path(&rev, &path));
            }
            BlobLookup::Blob(content) => content,
        };

        let rendered = match content {
            BlobContent::Text { size, lines } => CachedBlob::Text {
                size,
                lines: render_lines(&path, size, lines).await?,
            },
            BlobContent::Binary { size } => CachedBlob::Binary { size },
            BlobContent::TooLarge { size } => CachedBlob::TooLarge { size },
        };
        (rendered, false)
    };

    let html = render_blob_page(&ctx, &path, &cached)?;
    if !from_cache && let Some(key) = cache_key {
        state.cache.put(key, cached);
    }
    let mut response = Html(html).into_response();
    apply_cache_headers(&mut response, &etag, false, false);
    Ok(response)
}

pub async fn preview_handler(
    State(state): State<AppState>,
    Path((repo_name, tail)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let (rev, path) = split_tail(&tail, false).map_err(|error| error.with_repo(repo.clone()))?;
    let ctx = repo_context_at_rev_for_repo(&state, repo, rev.clone())
        .await
        .map_err(|e| e.with_path(&rev, &path))?;

    let etag = weak_etag("preview", &ctx.rev.commit_hash, None, true);
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, false, false));
    }

    let rev_key = ctx.rev.rev.to_string();
    let cache_key = state.cache.key(
        "preview",
        &[&ctx.repo.name, &ctx.rev.commit_hash, &rev_key, &path],
    );
    let hit = state.cache.get::<CachedPreview>(cache_key.as_ref()).await;
    let (cached, from_cache) = if let Some(hit) = hit {
        (hit, true)
    } else {
        let lookup = state
            .git_port
            .read_preview(
                ctx.repo.path.clone(),
                ctx.rev.clone(),
                ctx.repo.name.clone(),
                path.clone(),
            )
            .await
            .map_err(|e| {
                AppError::from_domain(e, Some(ctx.repo.clone())).with_resolved_path(&rev, &path)
            })?;

        match lookup {
            PreviewLookup::Tree => {
                return Ok(
                    Redirect::temporary(&path_route(&repo_name, "tree", &rev, &path))
                        .into_response(),
                );
            }
            PreviewLookup::Submodule => {
                return Err(AppError::not_found(
                    "This path is a submodule, not a file in this repository.",
                    Some(ctx.repo),
                )
                .with_resolved_path(&rev, &path));
            }
            PreviewLookup::NotPreviewable => {
                return Ok(
                    Redirect::temporary(&path_route(&repo_name, "blob", &rev, &path))
                        .into_response(),
                );
            }
            PreviewLookup::Html { size, html } => (CachedPreview { size, html }, false),
        }
    };

    let html = render_preview_page(&ctx, &path, cached.size, &cached.html)?;
    if !from_cache && let Some(key) = cache_key {
        state.cache.put(key, cached);
    }
    let mut response = Html(html).into_response();
    apply_cache_headers(&mut response, &etag, false, false);
    Ok(response)
}

fn render_blob_page(
    ctx: &RepoContext,
    path: &str,
    content: &CachedBlob,
) -> Result<String, AppError> {
    let previewable = is_preview_path(path)
        && matches!(content, CachedBlob::Text { size, .. } if *size <= PREVIEW_LIMIT);
    let (too_large, loc, size, lines) = match content {
        CachedBlob::Text { size, lines } => (false, lines.len(), *size, Some(lines.as_slice())),
        CachedBlob::Binary { size } => (false, 0, *size, None),
        CachedBlob::TooLarge { size } => (true, 0, *size, None),
    };
    super::render(&BlobTemplate {
        layout: Layout::new(PageFrame::Path {
            repo: &ctx.repo,
            rev: &ctx.rev,
            path,
            view: PathView::Blob { previewable },
        }),
        too_large,
        loc,
        size: human_size(size as u64),
        display_limit: human_size(BLOB_DISPLAY_LIMIT as u64),
        lines,
        permalink: path_route(&ctx.repo.name, "blob", &ctx.rev.commit_hash, path),
        raw_href: path_route(&ctx.repo.name, "raw", &ctx.rev.commit_hash, path),
        title: path.to_string(),
    })
}

fn render_preview_page(
    ctx: &RepoContext,
    path: &str,
    size: usize,
    html: &str,
) -> Result<String, AppError> {
    super::render(&PreviewTemplate {
        layout: Layout::new(PageFrame::Path {
            repo: &ctx.repo,
            rev: &ctx.rev,
            path,
            view: PathView::Preview,
        }),
        size: human_size(size as u64),
        html,
        title: format!("Preview of {path}"),
    })
}

pub async fn raw_blob(
    State(state): State<AppState>,
    Path((repo_name, tail)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let (rev, path) = split_tail(&tail, true).map_err(|error| error.with_repo(repo.clone()))?;
    let ctx = repo_context_at_rev_for_repo(&state, repo, rev.clone())
        .await
        .map_err(|e| e.with_path(&rev, &path))?;

    let immutable = is_full_commit_hash(&ctx.rev);
    let etag = weak_etag("raw", &ctx.rev.commit_hash, None, false);
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, immutable, false));
    }

    let lookup = state
        .git_port
        .read_raw_blob(ctx.repo.path.clone(), ctx.rev.commit_hash, path.clone())
        .await
        .map_err(|e| {
            AppError::from_domain(e, Some(ctx.repo.clone())).with_resolved_path(&rev, &path)
        })?;

    let (bytes, is_text) = match lookup {
        RawBlobLookup::Blob { bytes, is_text } => (bytes, is_text),
        RawBlobLookup::Tree | RawBlobLookup::Submodule => {
            return Err(AppError::not_found("path not found", Some(ctx.repo))
                .with_resolved_path(&rev, &path));
        }
    };

    let content_type = raw_content_type(&bytes, is_text);
    let disposition = if content_type == "application/octet-stream" {
        format!(
            "attachment; filename*=UTF-8''{}",
            crate::url::segment(path.rsplit('/').next().unwrap_or("file")).replace(':', "%3A")
        )
    } else {
        "inline".to_string()
    };
    let mut response = (
        [
            (header::CONTENT_TYPE, content_type.to_string()),
            (header::CONTENT_DISPOSITION, disposition),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_string()),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox".to_string(),
            ),
        ],
        Body::from(bytes),
    )
        .into_response();
    apply_cache_headers(&mut response, &etag, immutable, false);
    Ok(response)
}

fn raw_content_type(bytes: &[u8], text: bool) -> &'static str {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        "image/png"
    } else if bytes.starts_with(b"\xff\xd8\xff") {
        "image/jpeg"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        "image/webp"
    } else if text {
        "text/plain; charset=utf-8"
    } else {
        "application/octet-stream"
    }
}

/// Highlighted or HTML-escaped lines, ready for the template's `|safe`.
/// Highlighting and large-file escaping are CPU-bound, so they run via `runtime::spawn_cpu`.
async fn render_lines(
    path: &str,
    size: usize,
    lines: Vec<String>,
) -> Result<Vec<String>, AppError> {
    if size > crate::highlight::MAX_HIGHLIGHT_BYTES {
        return crate::runtime::spawn_cpu("render.source", move || escape_lines(&lines))
            .await
            .map_err(AppError::internal);
    }
    let path = path.to_string();
    crate::runtime::spawn_cpu("render.source", move || {
        crate::highlight::highlight_lines(&path, &lines).unwrap_or_else(|| escape_lines(&lines))
    })
    .await
    .map_err(AppError::internal)
}

fn escape_lines(lines: &[String]) -> Vec<String> {
    lines
        .iter()
        .map(|line| html_escape::encode_text(line).into_owned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::raw_content_type;
    #[test]
    fn raw_never_executes_html_or_svg() {
        assert_eq!(
            raw_content_type(b"<script>alert(1)</script>", true),
            "text/plain; charset=utf-8"
        );
        assert_eq!(
            raw_content_type(b"<svg onload='alert(1)'></svg>", true),
            "text/plain; charset=utf-8"
        );
        assert_eq!(raw_content_type(b"\x89PNG\r\n\x1a\n", false), "image/png");
        assert_eq!(
            raw_content_type(b"\0binary", false),
            "application/octet-stream"
        );
    }
}
