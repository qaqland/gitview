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
    let blob = "/paths/-/blob/main/docs/%E4%B8%AD%E6%96%87.md";
    assert!(tree.contains(&format!("href=\"{blob}\">中文.md</a>")));
    assert!(tree.contains("href=\"/paths/-/blob/main/docs/with%20space.txt\""));

    let preview = html(&app, blob, StatusCode::OK).await;
    assert!(preview.contains("<p>text</p>"));
    let code = html(&app, &format!("{blob}?view=code"), StatusCode::OK).await;
    assert!(code.contains("id=\"L1\"") && !code.contains("<p>text</p>"));
}

#[tokio::test]
async fn refs_and_directory_redirects_keep_the_browsing_context() {
    let app = app();
    for (uri, target) in [
        ("/paths", "/paths/-/tree/main"),
        ("/paths/-/tree", "/paths/-/tree/main"),
        ("/paths/-/blob/main/docs", "/paths/-/tree/main/docs"),
        (
            "/refs/-/refs/blob/my.txt?to=branch-00001",
            "/refs/-/blob/branch-00001/my.txt",
        ),
        (
            "/refs/-/refs/blob/my.txt?to=tag%2Ftag-00001",
            "/refs/-/blob/tag/tag-00001/my.txt",
        ),
        (
            "/paths/-/refs/history/note.txt?to=main",
            "/paths/-/history/main/note.txt",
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
            "/refs/-/refs/blob/my.txt?to=branch-00001",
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
    let page = html(&app, "/linear/-/history/main", StatusCode::OK).await;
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
    for (uri, disposition) in [
        (raw.to_owned(), "inline"),
        (
            format!("{raw}?download=1"),
            "attachment; filename*=UTF-8''with%20space.txt",
        ),
    ] {
        let (status, headers, body) = get(&app, &uri).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "text/plain; charset=utf-8");
        assert_eq!(headers["content-disposition"], disposition);
        assert_eq!(headers["x-content-type-options"], "nosniff");
        assert_eq!(
            headers["content-security-policy"],
            "default-src 'none'; sandbox"
        );
        assert_eq!(&body[..], b"text\n");
    }

    let diff = html(&app, "/paths/-/diff/main/note.txt", StatusCode::OK).await;
    assert!(diff.contains("+second"));
    let commit = html(&app, "/paths/-/commit/main", StatusCode::OK).await;
    let (before, _) = commit.split_once("\">Raw patch</a>").expect("patch link");
    let (_, patch) = before.rsplit_once("href=\"").unwrap();
    assert!(patch.starts_with("/paths/-/commit/") && patch.ends_with(".patch"));
    let (status, headers, body) = get(&app, patch).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/x-patch; charset=utf-8");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(
        headers["content-security-policy"],
        "default-src 'none'; sandbox"
    );
    assert!(
        headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );
    assert!(std::str::from_utf8(&body).unwrap().contains("+second"));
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
        "/paths/-/refs/blob/docs?to=main",
    ] {
        html(&app, uri, StatusCode::NOT_FOUND).await;
    }
    for uri in [
        "/paths/-/blob/main/note.txt?view=invalid",
        "/refs/-/refs/tree?kind=tags",
        "/paths/-/raw/main/note.txt?download=invalid",
    ] {
        html(&app, uri, StatusCode::BAD_REQUEST).await;
    }
}
