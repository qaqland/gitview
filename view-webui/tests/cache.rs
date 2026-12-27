//! End-to-end interface tests for the bounded on-disk cache across HTTP routes.

#[allow(dead_code)]
mod helpers;

use std::fs;

use app::{
    cache::DiskCache,
    config::{AppConfig, Cli},
    data::{GitRepository, SqliteRepository},
    web::{AppState, router},
};
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode, header},
};
use helpers::{FIXTURE_DB, get};
use tower::ServiceExt;

#[tokio::test]
async fn disk_cache_hits_skip_git_and_rendering_and_preserve_live_config() {
    let temp = tempfile::tempdir().unwrap();
    let cfg_path = temp.path().join("gitview.lua");
    fs::write(
        &cfg_path,
        r#"
server {
    cache_dir = "disk-cache",
    cache_max_mb = 32,
}
site {
    title = "initial-title",
}
"#,
    )
    .unwrap();

    let cli = Cli {
        config: Some(cfg_path.clone()),
        database: Some(FIXTURE_DB.into()),
        ..Cli::default()
    };
    let config = AppConfig::load(&cli).unwrap();
    assert_eq!(config.cache_dir, Some(temp.path().join("disk-cache")));
    assert_eq!(config.cache_max_bytes, 32 * 1024 * 1024);

    let cache =
        DiskCache::open(config.cache_dir.as_ref().unwrap(), config.cache_max_bytes).unwrap();
    let state = AppState::with_cache(
        SqliteRepository::new(FIXTURE_DB).unwrap(),
        GitRepository::new(),
        cache.clone(),
        config,
    );
    let app = router(state.clone());

    for (uri, expensive_stage, is_html) in [
        (
            "/paths/-/blob/main/docs/%E4%B8%AD%E6%96%87.md",
            "render.source",
            true,
        ),
        (
            "/paths/-/preview/main/docs/%E4%B8%AD%E6%96%87.md",
            "git.read_preview",
            true,
        ),
        ("/paths/-/tree/main/docs", "git.read_tree", true),
        ("/paths/-/commit/main", "git.commit_diff", true),
        ("/paths/-/commit/main.diff", "git.commit_diff_raw", false),
        (
            "/paths/-/commit/main.patch",
            "git.commit_format_patch",
            false,
        ),
    ] {
        // The DoorKeeper admits a key on its second miss; both misses do the expensive work.
        let mut first = None;
        for _ in 0..2 {
            let (s1, h1, b1) = get(&app, uri).await;
            assert_eq!(s1, StatusCode::OK, "{uri}");
            let st1 = h1["server-timing"].to_str().unwrap();
            assert!(
                st1.contains("cache.read;"),
                "expected cache.read on {uri}: {st1}"
            );
            assert!(
                st1.contains(expensive_stage),
                "expected {expensive_stage} on miss for {uri}: {st1}"
            );
            cache.flush().await;
            first.get_or_insert((h1, b1));
        }
        let (h1, b1) = first.unwrap();

        // Second request: cache hit, skips expensive work and preserves headers/plain bodies.
        let (s2, h2, b2) = get(&app, uri).await;
        assert_eq!(s2, StatusCode::OK, "{uri}");
        let st2 = h2["server-timing"].to_str().unwrap();
        assert!(
            st2.contains("cache.read;"),
            "expected cache.read on {uri}: {st2}"
        );
        assert!(
            !st2.contains(expensive_stage),
            "expected {expensive_stage} skipped on hit for {uri}: {st2}"
        );
        assert_eq!(h1[header::ETAG], h2[header::ETAG], "{uri}");
        if !is_html {
            assert_eq!(b1, b2, "plain body mismatch between miss and hit on {uri}");
        }
    }

    // Plain-text tree uses its own cache key and returns identical TSV on hit.
    let plain_req = || {
        Request::builder()
            .uri("/paths/-/tree/main/docs")
            .header(header::ACCEPT, "text/plain")
            .body(Body::empty())
            .unwrap()
    };
    let mut p1 = None;
    for _ in 0..2 {
        let r1 = app.clone().oneshot(plain_req()).await.unwrap();
        assert_eq!(r1.status(), StatusCode::OK);
        assert!(
            r1.headers()["server-timing"]
                .to_str()
                .unwrap()
                .contains("git.read_tree")
        );
        p1.get_or_insert(to_bytes(r1.into_body(), 1 << 20).await.unwrap());
        cache.flush().await;
    }
    let p1 = p1.unwrap();
    let r2 = app.clone().oneshot(plain_req()).await.unwrap();
    assert_eq!(r2.status(), StatusCode::OK);
    assert!(
        !r2.headers()["server-timing"]
            .to_str()
            .unwrap()
            .contains("git.read_tree")
    );
    let p2 = to_bytes(r2.into_body(), 1 << 20).await.unwrap();
    assert_eq!(p1, p2);

    // Config reload takes effect immediately (bumping HTML ETag) while keeping cached data.
    let (_, before_headers, _) = get(&app, "/paths/-/commit/main").await;
    fs::write(
        &cfg_path,
        r#"
server {
    cache_dir = "other-dir",
    cache_max_mb = 64,
}
site {
    title = "reloaded-title",
}
"#,
    )
    .unwrap();
    state.reload(&cli).await;
    assert_eq!(
        state.config.load().cache_dir,
        Some(temp.path().join("disk-cache"))
    );
    assert_eq!(state.config.load().cache_max_bytes, 32 * 1024 * 1024);
    assert_eq!(state.config.load().site.title(), "reloaded-title");

    let (status, after_headers, _) = get(&app, "/paths/-/commit/main").await;
    assert_eq!(status, StatusCode::OK);
    let st = after_headers["server-timing"].to_str().unwrap();
    assert!(!st.contains("git.commit_diff"), "expected cache hit: {st}");
    assert_ne!(before_headers[header::ETAG], after_headers[header::ETAG]);
}
