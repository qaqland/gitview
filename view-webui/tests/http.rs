mod helpers;

use app::web::router;
use axum::{Router, http::StatusCode};
use helpers::{FIXTURE_DB, get, html, redirect, state};

fn app() -> Router {
    router(state(FIXTURE_DB, Default::default()))
}

#[tokio::test]
async fn tree_links_open_encoded_paths_and_markdown_views() {
    let app = app();
    let tree = html(&app, "/paths/-/tree/main/docs", StatusCode::OK).await;
    let preview_url = "/paths/-/preview/main/docs/%E4%B8%AD%E6%96%87.md";
    let blob_url = "/paths/-/blob/main/docs/%E4%B8%AD%E6%96%87.md";
    assert!(tree.contains(&format!("href=\"{preview_url}\">中文.md</a>")));
    assert!(tree.contains("href=\"/paths/-/blob/main/docs/with%20space.txt\""));

    let preview = html(&app, preview_url, StatusCode::OK).await;
    assert!(preview.contains("<p>text</p>") && !preview.contains("id=\"L1\""));
    let code = html(&app, blob_url, StatusCode::OK).await;
    assert!(code.contains("id=\"L1\"") && !code.contains("<p>text</p>"));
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
    for (uri, link) in [
        ("/refs/-/refs", "/refs/-/tree/main"),
        ("/refs/-/branches", "/refs/-/tree/branch-00001"),
        ("/refs/-/tags", "/refs/-/tree/tag/tag-00001"),
        (
            "/refs/-/refs/blob/my.txt",
            "/refs/-/blob/branch-00001/my.txt",
        ),
        (
            "/refs/-/refs/preview/my.txt",
            "/refs/-/preview/branch-00001/my.txt",
        ),
    ] {
        assert!(
            html(&app, uri, StatusCode::OK)
                .await
                .contains(&format!("href=\"{link}\"")),
            "{uri}"
        );
    }
}

#[tokio::test]
async fn older_commits_link_leads_back_to_latest() {
    let app = app();
    let page = html(&app, "/linear/-/log/main", StatusCode::OK).await;
    let (before, _) = page
        .split_once("\">Older commits</a>")
        .expect("pagination link");
    let (_, older) = before.rsplit_once("href=\"").unwrap();
    assert!(older.starts_with("/linear/-/log/main?after="));
    let page = html(&app, older, StatusCode::OK).await;
    assert!(page.contains("href=\"/linear/-/log/main\">Latest commits</a>"));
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

    let commit = html(&app, "/paths/-/commit/main", StatusCode::OK).await;
    let (before_diff, _) = commit.split_once("\">Raw diff</a>").expect("diff link");
    let (_, diff_url) = before_diff.rsplit_once("href=\"").unwrap();
    assert!(diff_url.starts_with("/paths/-/commit/") && diff_url.ends_with(".diff"));
    let (status, headers, body) = get(&app, diff_url).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert!(std::str::from_utf8(&body).unwrap().contains("+second"));

    let (before, _) = commit.split_once("\">Raw patch</a>").expect("patch link");
    let (_, patch) = before.rsplit_once("href=\"").unwrap();
    assert!(patch.starts_with("/paths/-/commit/") && patch.ends_with(".patch"));
    let (status, headers, body) = get(&app, patch).await;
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
