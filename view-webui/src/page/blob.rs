use askama::Template;
use axum::{
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, header},
    response::{Html, IntoResponse, Redirect, Response},
};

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

#[derive(Template)]
#[template(path = "blob.html")]
struct BlobTemplate {
    layout: Layout,
    too_large: bool,
    loc: usize,
    size: String,
    display_limit: String,
    lines: Option<Vec<String>>,
    permalink: String,
    raw_href: String,
    title: String,
}

#[derive(Template)]
#[template(path = "preview.html")]
struct PreviewTemplate {
    layout: Layout,
    size: String,
    html: String,
    title: String,
}

pub async fn handler(
    State(state): State<AppState>,
    Path((repo_name, tail)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let (rev, path) = split_tail(&tail, false).map_err(|error| error.with_repo(repo.clone()))?;
    let ctx = repo_context_at_rev_for_repo(&state, repo, &rev)
        .await
        .map_err(|e| e.with_path(&rev, &path))?;

    let immutable = is_full_commit_hash(&ctx.rev.input);
    let etag = weak_etag(&state, "blob", &ctx.rev.commit_hash, None);
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, immutable, false));
    }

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
                Redirect::temporary(&path_route(&repo_name, "tree", &rev, &path)).into_response(),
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

    let html = render_blob_page(&ctx, &path, content).await?;
    let mut response = Html(html).into_response();
    apply_cache_headers(&mut response, &etag, immutable, false);
    Ok(response)
}

pub async fn preview_handler(
    State(state): State<AppState>,
    Path((repo_name, tail)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let repo = require_repo(&state, &repo_name).await?;
    let (rev, path) = split_tail(&tail, false).map_err(|error| error.with_repo(repo.clone()))?;
    let ctx = repo_context_at_rev_for_repo(&state, repo, &rev)
        .await
        .map_err(|e| e.with_path(&rev, &path))?;

    let immutable = is_full_commit_hash(&ctx.rev.input);
    let etag = weak_etag(&state, "preview", &ctx.rev.commit_hash, None);
    if etag_matches(&headers, &etag) {
        return Ok(not_modified_response(&etag, immutable, false));
    }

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

    let (size, preview_html) = match lookup {
        PreviewLookup::Tree => {
            return Ok(
                Redirect::temporary(&path_route(&repo_name, "tree", &rev, &path)).into_response(),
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
                Redirect::temporary(&path_route(&repo_name, "blob", &rev, &path)).into_response(),
            );
        }
        PreviewLookup::Html { size, html } => (size, html),
    };

    let html = render_preview_page(&ctx, &path, size, preview_html)?;
    let mut response = Html(html).into_response();
    apply_cache_headers(&mut response, &etag, immutable, false);
    Ok(response)
}

async fn render_blob_page(
    ctx: &RepoContext,
    path: &str,
    content: BlobContent,
) -> Result<String, AppError> {
    let previewable = is_preview_path(path)
        && matches!(&content, BlobContent::Text { size, .. } if *size <= PREVIEW_LIMIT);
    let (too_large, loc, size, lines) = match content {
        BlobContent::Text { size, lines } => {
            let loc = lines.len();
            let rendered = render_lines(
                path,
                size,
                lines,
                crate::config::current().site.highlight_size_limit(),
            )
            .await?;
            (false, loc, size, Some(rendered))
        }
        BlobContent::Binary { size } => (false, 0, size, None),
        BlobContent::TooLarge { size } => (true, 0, size, None),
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
    html: String,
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
    let ctx = repo_context_at_rev_for_repo(&state, repo, &rev)
        .await
        .map_err(|e| e.with_path(&rev, &path))?;

    let immutable = is_full_commit_hash(&ctx.rev.input);
    let etag = weak_etag(&state, "raw", &ctx.rev.commit_hash, None);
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
/// Highlighting is CPU-bound, so it runs via `runtime::spawn_cpu`.
async fn render_lines(
    path: &str,
    size: usize,
    lines: Vec<String>,
    highlight_size_limit: i64,
) -> Result<Vec<String>, AppError> {
    const ESCAPE_OFFLOAD_THRESHOLD: usize = 64 * 1024;
    if !crate::highlight::within_size_limit(size, highlight_size_limit) {
        if size > ESCAPE_OFFLOAD_THRESHOLD {
            return crate::runtime::spawn_cpu("render.source", move || escape_lines(&lines))
                .await
                .map_err(AppError::internal);
        }
        let _timer = crate::debug_timing::start("render.source");
        return Ok(escape_lines(&lines));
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
