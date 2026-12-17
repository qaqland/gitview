//! Configuration and publication changes as seen by one running router.

mod helpers;

use std::fs;

use app::{
    config::{AppConfig, Cli},
    web::{AppState, router},
};
use axum::{Router, http::StatusCode};
use helpers::{FIXTURE_DB, html, redirect, state};
use rusqlite::{Connection, OpenFlags};

struct Site {
    _temp: tempfile::TempDir,
    cli: Cli,
    state: AppState,
    app: Router,
}

impl Site {
    fn new(config: &str) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let file = temp.path().join("gitview.toml");
        fs::write(&file, config).unwrap();
        let cli = Cli {
            config: Some(file),
            database: Some(FIXTURE_DB.into()),
            ..Cli::default()
        };
        let state = state(FIXTURE_DB, AppConfig::load(&cli).unwrap());
        let app = router(state.clone());
        Self {
            _temp: temp,
            cli,
            state,
            app,
        }
    }

    async fn reload(&self, config: &str) {
        fs::write(self.cli.config.as_ref().unwrap(), config).unwrap();
        self.state.reload(&self.cli).await;
    }
}

#[tokio::test]
async fn unpublished_repo_is_unavailable_until_publication() {
    // Only the UI's publication marker varies; never write to the shared fixture.
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("view.db");
    let db = db.to_str().unwrap();
    Connection::open_with_flags(FIXTURE_DB, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open fixture database")
        .execute("VACUUM INTO ?1", [db])
        .unwrap();
    let snapshot = Connection::open(db).unwrap();
    let tip: i64 = snapshot
        .query_row(
            "SELECT published_commit_id FROM repositories WHERE repository_name='paths'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let publication =
        "UPDATE repositories SET published_commit_id=?1 WHERE repository_name='paths'";
    snapshot.execute(publication, [None::<i64>]).unwrap();

    let app = router(state(db, AppConfig::default()));
    html(&app, "/", StatusCode::OK).await;
    for uri in ["/paths", "/paths/-/tree/main", "/paths/-/branches"] {
        html(&app, uri, StatusCode::SERVICE_UNAVAILABLE).await;
    }
    snapshot.execute(publication, [tip]).unwrap();
    html(&app, "/", StatusCode::OK).await;
    redirect(&app, "/paths", "/paths/-/tree/main").await;
}

#[tokio::test]
async fn hide_only_affects_the_list() {
    let site = Site::new("[repos.paths]\nhide = true");
    let config = site.state.config.load_full();
    assert!(!config.site.hide("linear") && config.site.hide("paths"));
    html(&site.app, "/paths/-/tree/main", StatusCode::OK).await;

    site.reload("[defaults]\nhide = true\n[repos.paths]\nhide = false")
        .await;
    let config = site.state.config.load_full();
    assert!(config.site.hide("linear") && !config.site.hide("paths"));
}

#[tokio::test]
async fn default_ref_branch_tag_and_fallback() {
    let site = Site::new("[repos.refs]\ndefault-ref = \"branch-00001\"");
    redirect(&site.app, "/refs", "/refs/-/tree/branch-00001").await;

    site.reload("[repos.refs]\ndefault-ref = \"refs/tags/tag-00001\"")
        .await;
    redirect(&site.app, "/refs", "/refs/-/tree/tag/tag-00001").await;

    site.reload("[repos.refs]\ndefault-ref = \"gone\"").await;
    redirect(&site.app, "/refs", "/refs/-/tree/main").await;
}

#[tokio::test]
async fn reload_keeps_the_old_configuration_on_error() {
    let site = Site::new("[repos.paths]\ndescription = \"one\"");
    let description = || site.state.config.load().site.description("paths", || None);
    assert_eq!(description(), "one");

    site.reload("[repos.paths]\ndescription = \"two\"").await;
    assert_eq!(description(), "two");

    site.reload("[repos.paths]\ndescripton = \"three\"").await;
    assert_eq!(description(), "two");

    // bind needs a restart, but the rest of the file still applies.
    let bind = site.state.config.load().bind.clone();
    site.reload("[server]\nbind = \"127.0.0.1:9\"\n[repos.paths]\ndescription = \"four\"")
        .await;
    assert_eq!(site.state.config.load().bind, bind);
    assert_eq!(description(), "four");
}
