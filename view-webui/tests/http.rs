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
        "/refs/-/branches",
        "/refs/-/tags",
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
async fn tag_pages_cover_every_tag_once_in_order() {
    let app = app();
    let mut rows = Vec::new();
    let mut uri = "/refs/-/tags".to_string();
    let mut pages = 0;
    loop {
        html(&app, &uri, StatusCode::OK).await;
        let text = plain(&app, &uri).await;
        pages += 1;
        let mut next = None;
        for line in text.lines() {
            if let Some(cursor) = line.strip_prefix("# next: ") {
                next = Some(app::url::query("/refs/-/tags", &[("after", cursor)]));
            } else {
                let mut fields = line.split('\t');
                let name = fields.next().unwrap().to_string();
                let time = fields.nth(1).unwrap().to_string();
                rows.push((time, name));
            }
        }
        match next {
            Some(next) => uri = next,
            None => break,
        }
    }
    assert!(pages > 1, "fixture should span several pages");
    let mut expected = rows.clone();
    expected.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    expected.dedup();
    assert_eq!(rows, expected);
    assert_eq!(rows.len(), 90);

    html(&app, "/refs/-/tags?after=nope", StatusCode::BAD_REQUEST).await;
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
async fn explicit_sha1_and_sha256_repos_render_and_cache_consistently() {
    const IMMUTABLE: &str = "public, max-age=31536000, immutable";
    let app = app();

    for (paths_repo, refs_repo, hash_len) in [
        ("paths-sha1", "refs-sha1", 40usize),
        ("paths-sha256", "refs-sha256", 64usize),
    ] {
        let log = plain(&app, &format!("/{paths_repo}/-/log/main")).await;
        let tip = log
            .lines()
            .next()
            .and_then(|line| line.split('\t').next())
            .expect("tip commit hash");
        assert_eq!(tip.len(), hash_len, "{paths_repo}");

        for uri in [
            format!("/{paths_repo}/-/tree/main"),
            format!("/{paths_repo}/-/tree/main/docs"),
            format!("/{paths_repo}/-/blob/main/docs/%E4%B8%AD%E6%96%87.md"),
            format!("/{paths_repo}/-/preview/main/docs/%E4%B8%AD%E6%96%87.md"),
            format!("/{paths_repo}/-/log/main"),
            format!("/{paths_repo}/-/log/main/note.txt"),
            format!("/{paths_repo}/-/commit/main"),
            format!("/{paths_repo}/-/branches"),
            format!("/{refs_repo}/-/tags"),
            format!("/{refs_repo}/-/tree/tag/tag-00001"),
            format!("/{refs_repo}/-/tree/tag/annotated-00001"),
            format!("/{refs_repo}/-/blob/tag/annotated-00001/my.txt"),
            format!("/{refs_repo}/-/log/tag/annotated-00001"),
        ] {
            html(&app, &uri, StatusCode::OK).await;
        }

        let (status, _, body) = get(
            &app,
            &format!("/{paths_repo}/-/raw/main/docs/with%20space.txt"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{paths_repo} raw");
        assert_eq!(&body[..], b"text\n");

        let (status, headers, body) =
            get(&app, &format!("/{paths_repo}/-/commit/{tip}.diff")).await;
        assert_eq!(status, StatusCode::OK, "{paths_repo} diff");
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
        assert!(std::str::from_utf8(&body).unwrap().contains("+second"));

        let (status, headers, body) =
            get(&app, &format!("/{paths_repo}/-/commit/{tip}.patch")).await;
        assert_eq!(status, StatusCode::OK, "{paths_repo} patch");
        assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
        let patch = std::str::from_utf8(&body).unwrap();
        assert!(patch.starts_with(&format!("From {tip} ")));
        assert!(patch.contains("+second"));

        // Raw bytes at a full commit hash (both cases) are immutable; HTML follows the
        // configuration, and refs and prefixes can move, so those revalidate.
        let tip_upper = tip.to_ascii_uppercase();
        let mut cache_cases: Vec<(&str, bool)> = vec![
            (tip, true),
            (&tip_upper, true),
            ("main", false),
            (&tip[..8], false),
        ];
        if hash_len == 64 {
            // 40-char prefix of a SHA-256 hash must resolve without immutable caching.
            cache_cases.push((&tip[..40], false));
        }
        for (rev, full) in cache_cases {
            for (uri, immutable) in [
                (format!("/{paths_repo}/-/tree/{rev}"), false),
                (format!("/{paths_repo}/-/blob/{rev}/note.txt"), false),
                (format!("/{paths_repo}/-/raw/{rev}/note.txt"), full),
                (format!("/{paths_repo}/-/commit/{rev}"), false),
            ] {
                let (status, headers, _) = get(&app, &uri).await;
                assert_eq!(status, StatusCode::OK, "{uri}");
                assert_eq!(
                    headers[header::CACHE_CONTROL],
                    if immutable { IMMUTABLE } else { "no-cache" },
                    "{uri}"
                );
            }
        }
    }
}
