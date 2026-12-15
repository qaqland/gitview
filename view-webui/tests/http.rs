mod helpers;

use app::web::router;
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use helpers::{FIXTURE_DB, get, html, redirect, state};
use tower::ServiceExt;

fn app() -> Router {
    router(state(FIXTURE_DB, Default::default()))
}

async fn plain(app: &Router, uri: &str) -> String {
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri(uri)
                .header(header::ACCEPT, "text/plain")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 4 << 20).await.unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}

#[tokio::test]
async fn encoded_paths_and_repository_views() {
    let app = app();
    for uri in [
        "/paths/-/tree/main/docs",
        "/paths/-/preview/main/docs/%E4%B8%AD%E6%96%87.md",
        "/paths/-/blob/main/docs/%E4%B8%AD%E6%96%87.md",
        "/paths/-/commit/main",
        "/refs/-/refs",
        "/refs/-/branches",
        "/refs/-/tags",
        "/refs/-/refs/tree",
        "/refs/-/refs/blob/my.txt",
        "/refs/-/refs/preview/my.txt",
        "/refs/-/blob/tag/tag-00001/my.txt",
        "/refs/-/tree/tag/tag-00001",
        "/refs/-/log/tag/tag-00001",
    ] {
        html(&app, uri, StatusCode::OK).await;
    }
}

#[tokio::test]
async fn refs_and_directory_redirects_keep_the_browsing_context() {
    let app = app();
    for (uri, target) in [
        ("/paths", "/paths/-/tree/main"),
        ("/paths/-/tree", "/paths/-/tree/main"),
        ("/paths/-/blob/main/docs", "/paths/-/tree/main/docs"),
        ("/paths/-/preview/main/docs", "/paths/-/tree/main/docs"),
        (
            "/paths/-/preview/main/docs/with%20space.txt",
            "/paths/-/blob/main/docs/with%20space.txt",
        ),
    ] {
        redirect(&app, uri, target).await;
    }
}

#[tokio::test]
async fn older_commits_use_the_log_cursor() {
    let app = app();
    let uri = "/linear/-/log/main";
    html(&app, uri, StatusCode::OK).await;
    let log = plain(&app, uri).await;
    let cursor = log
        .lines()
        .find_map(|line| line.strip_prefix("# next: "))
        .expect("pagination cursor");
    html(&app, &format!("{uri}?after={cursor}"), StatusCode::OK).await;
}

#[tokio::test]
async fn raw_and_patch_downloads() {
    let app = app();
    let raw = "/paths/-/raw/main/docs/with%20space.txt";
    let (status, headers, body) = get(&app, raw).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(headers["content-disposition"], "inline");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    assert_eq!(&body[..], b"text\n");

    let (status, headers, body) = get(&app, "/paths/-/commit/main.diff").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(std::str::from_utf8(&body).unwrap().contains("+second"));

    let (status, headers, body) = get(&app, "/paths/-/commit/main.patch").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(headers["content-disposition"], "inline");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    let patch_text = std::str::from_utf8(&body).unwrap();
    assert!(patch_text.starts_with("From "));
    assert!(patch_text.contains("Subject: [PATCH] "));
    assert!(patch_text.contains("+second"));
}

#[tokio::test]
async fn stylesheet_and_error_responses() {
    let app = app();
    let (status, headers, css) = get(&app, "/static/view.css").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/css; charset=utf-8");
    assert!(!css.is_empty());

    for uri in [
        "/no-such-repo",
        "/paths/-/unknown",
        "/paths/-/blob/main/missing.txt",
        "/paths/-/history/main",
        "/paths/-/diff/main/note.txt",
    ] {
        html(&app, uri, StatusCode::NOT_FOUND).await;
    }
    html(&app, "/refs/-/refs/unknown", StatusCode::BAD_REQUEST).await;
}

#[tokio::test]
async fn file_history_remains_available_after_deletion() {
    let app = app();
    html(
        &app,
        "/paths/-/log/main/docs/with%20space.txt",
        StatusCode::OK,
    )
    .await;
    let log = plain(&app, "/paths/-/log/main/note.txt").await;
    let remove_hash = log
        .lines()
        .find(|line| line.ends_with("\tremove note"))
        .and_then(|line| line.split('\t').next())
        .expect("remove note commit in paths fixture");
    html(
        &app,
        &format!("/paths/-/log/{remove_hash}/note.txt"),
        StatusCode::OK,
    )
    .await;
}

#[tokio::test]
async fn versions_plain_text_includes_all_tags() {
    let body = plain(&app(), "/refs/-/refs").await;
    let tag_lines = body.lines().filter(|l| l.starts_with("refs/tags/")).count();
    assert!(tag_lines >= 90, "expected full TSV tags, got {tag_lines}");
}
