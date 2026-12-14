use app::{
    config::AppConfig,
    data::{GitRepository, SqliteRepository},
    web::AppState,
};
use axum::{
    Router,
    body::{Body, Bytes, to_bytes},
    http::{HeaderMap, Request, StatusCode},
};
use tower::ServiceExt;

pub const FIXTURE_DB: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../view-utils/build/fixtures.db"
);

pub fn state(db: &str, config: AppConfig) -> AppState {
    let repo = SqliteRepository::new(db)
        .expect("open fixture database (prepare it with `just fixtures` at the top)");
    AppState::new(repo, GitRepository::new(), config)
}

pub async fn get(app: &Router, uri: &str) -> (StatusCode, HeaderMap, Bytes) {
    let response = app
        .clone()
        .oneshot(Request::builder().uri(uri).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    (
        parts.status,
        parts.headers,
        to_bytes(body, 4 << 20).await.unwrap(),
    )
}

pub async fn html(app: &Router, uri: &str, expected: StatusCode) -> String {
    let (status, headers, bytes) = get(app, uri).await;
    let body = String::from_utf8(bytes.to_vec()).unwrap();
    assert_eq!(status, expected, "{uri}: {body}");
    assert_eq!(headers["content-type"], "text/html; charset=utf-8", "{uri}");
    assert!(
        headers["server-timing"]
            .to_str()
            .unwrap()
            .contains("total;dur="),
        "{uri}"
    );
    body
}

pub async fn redirect(app: &Router, uri: &str, target: &str) {
    let (status, headers, _) = get(app, uri).await;
    assert_eq!(status, StatusCode::TEMPORARY_REDIRECT, "{uri}");
    assert_eq!(headers["location"], target, "{uri}");
    html(app, target, StatusCode::OK).await;
}
