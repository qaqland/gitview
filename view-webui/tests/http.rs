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

#[tokio::test]
async fn file_history_returns_to_blob_and_omits_deleted_links() {
    let app = app();

    // Existing file history links back to Blob and Raw at the same rev and path.
    let file_log = html(
        &app,
        "/paths/-/log/main/docs/with%20space.txt",
        StatusCode::OK,
    )
    .await;
    assert!(file_log.contains(r#"<a href="/paths/-/blob/main/docs/with%20space.txt">Blob</a>"#));
    assert!(
        file_log.contains(r#"<span class="action-current" aria-current="page">History</span>"#)
    );
    assert!(file_log.contains(r#"<a href="/paths/-/raw/main/docs/with%20space.txt">Raw</a>"#));
    assert!(file_log.contains(r#"<a href="/paths/-/refs/log/docs/with%20space.txt">Versions</a>"#));
    assert!(!file_log.contains(">Tree</a>"));
    assert!(!file_log.contains(">Tags</a>"));
    // Rev badge stays in Layer 1; root crumb goes to rev root Tree and mid directory stays in Log.
    assert!(file_log.contains(r#"<span class="rev-badge">main</span>"#));
    assert!(file_log.contains(r#"<li><a href="/paths/-/tree/main">paths</a></li>"#));
    assert!(file_log.contains(r#"<li class="crumb-ellipsis" aria-hidden="true">…</li>"#));
    assert!(file_log.contains(r#"<li class="crumb-mid"><a href="/paths/-/log/main/docs">docs</a></li>"#));

    // Find the commit where `note.txt` was removed via plain-text log so the test survives fixture regen.
    let log_txt = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/paths/-/log/main/note.txt")
                .header(header::ACCEPT, "text/plain")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(log_txt.status(), StatusCode::OK);
    let log_txt = String::from_utf8(
        to_bytes(log_txt.into_body(), 4 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let remove_hash = log_txt
        .lines()
        .find(|line| line.ends_with("\tremove note"))
        .and_then(|line| line.split('\t').next())
        .expect("remove note commit in paths fixture");

    // Deleted file history must not emit 404 Blob/Raw/Tree links.
    let deleted_log = html(
        &app,
        &format!("/paths/-/log/{remove_hash}/note.txt"),
        StatusCode::OK,
    )
    .await;
    assert!(
        deleted_log.contains(r#"<span class="action-current" aria-current="page">History</span>"#)
    );
    assert!(deleted_log.contains(r#"<a href="/paths/-/refs/log/note.txt">Versions</a>"#));
    assert!(!deleted_log.contains(">Blob</a>"));
    assert!(!deleted_log.contains(">Raw</a>"));
    assert!(!deleted_log.contains(">Tree</a>"));
}

#[tokio::test]
async fn header_identity_tag_context_and_versions_plain_text() {
    let app = app();

    // Tag file view keeps rev badge in Layer 1 and starts Layer 2 breadcrumbs with repo root.
    let tag_blob = html(&app, "/refs/-/blob/tag/tag-00001/my.txt", StatusCode::OK).await;
    assert!(tag_blob.contains(r#"<a href="/refs/-/tree/tag/tag-00001">refs</a>"#));
    assert!(tag_blob.contains(r#"<span class="rev-badge">tag tag-00001</span>"#));
    assert!(tag_blob.contains(r#"<li><a href="/refs/-/tree/tag/tag-00001">refs</a></li><li><span class="current" aria-current="location">my.txt</span></li>"#));
    assert!(tag_blob.contains(r#"<span class="action-current" aria-current="page">Blob</span>"#));
    assert!(tag_blob.contains(r#"<a href="/refs/-/refs/blob/my.txt">Versions</a>"#));
    assert!(!tag_blob.contains(">Tags</a>"));
    assert!(!tag_blob.contains(">Branches</a>"));

    // Root Tree shows rev badge without trailing colon, plus root-only Tags/Branches (no Versions).
    let root_tree = html(&app, "/refs/-/tree/tag/tag-00001", StatusCode::OK).await;
    assert!(root_tree.contains(r#"<span class="rev-badge">tag tag-00001</span>"#));
    assert!(root_tree.contains(r#"<span class="action-current" aria-current="page">Tree</span>"#));
    assert!(!root_tree.contains(">Versions</a>"));
    assert!(root_tree.contains(r#"<a href="/refs/-/tags">Tags</a>"#));
    assert!(root_tree.contains(r#"<a href="/refs/-/branches">Branches</a>"#));

    let root_log = html(&app, "/refs/-/log/tag/tag-00001", StatusCode::OK).await;
    assert!(
        root_log.contains(r#"<span class="action-current" aria-current="page">History</span>"#)
    );
    assert!(!root_log.contains(">Versions</a>"));
    assert!(root_log.contains(r#"<a href="/refs/-/tags">Tags</a>"#));
    assert!(root_log.contains(r#"<a href="/refs/-/branches">Branches</a>"#));

    // Commit page shows `commit <short>` badge and omits Layer 2 context.
    let commit = html(&app, "/paths/-/commit/main", StatusCode::OK).await;
    assert!(commit.contains(r#"<span class="rev-badge">commit "#));
    assert!(!commit.contains("class=\"context-text\""));
    assert!(!commit.contains("class=\"crumbs\""));

    // Tags/Branches pages have full tables and current-state nav.
    let tags = html(&app, "/refs/-/tags", StatusCode::OK).await;
    assert!(tags.contains(r#"<span class="action-current" aria-current="page">Tags</span>"#));
    assert!(tags.contains(r#"<a href="/refs/-/branches">Branches</a>"#));
    assert!(tags.contains(r#"<table class="list refs-list">"#));

    // Versions HTML is truncated to 16 tags with `All tags`, while TSV stays complete (90+ tags).
    let versions = html(&app, "/refs/-/refs/tree", StatusCode::OK).await;
    assert!(versions.contains("Versions for tree · Repository root"));
    assert!(versions.contains("class=\"quick-refs\""));
    assert!(versions.contains(r#"<a class="all-refs" href="/refs/-/tags">All tags</a>"#));

    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/refs/-/refs")
                .header(header::ACCEPT, "text/plain")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = String::from_utf8(
        to_bytes(response.into_body(), 4 << 20)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let tag_lines = body.lines().filter(|l| l.starts_with("refs/tags/")).count();
    assert!(tag_lines >= 90, "expected full TSV tags, got {tag_lines}");
}
