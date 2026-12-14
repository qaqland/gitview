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

    async fn ok(&self, uri: &str) -> String {
        html(&self.app, uri, StatusCode::OK).await
    }
}

#[tokio::test]
async fn unpublished_repo_shows_indexing_until_publication() {
    // Only the UI's publication marker varies; never write to the shared fixture.
    let temp = tempfile::tempdir().unwrap();
    let db = temp.path().join("view.db");
    let db = db.to_str().unwrap();
    Connection::open_with_flags(FIXTURE_DB, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .expect("open maketmpbin/fixtures.db (run `make -C maketmpbin repo`)")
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
    assert!(
        html(&app, "/", StatusCode::OK)
            .await
            .contains(">Indexing</td>")
    );
    for uri in ["/paths", "/paths/-/tree/main", "/paths/-/refs"] {
        assert!(
            html(&app, uri, StatusCode::SERVICE_UNAVAILABLE)
                .await
                .contains("<h1>Indexing</h1>")
        );
    }
    snapshot.execute(publication, [tip]).unwrap();
    assert!(
        !html(&app, "/", StatusCode::OK)
            .await
            .contains(">Indexing</td>")
    );
    redirect(&app, "/paths", "/paths/-/tree/main").await;
}

#[tokio::test]
async fn hide_only_affects_the_list() {
    let site = Site::new("[repos.paths]\nhide = true");
    let list = site.ok("/").await;
    assert!(list.contains("href=\"/linear\"") && !list.contains("href=\"/paths\""));
    site.ok("/paths/-/tree/main").await;

    site.reload("[defaults]\nhide = true\n[repos.paths]\nhide = false")
        .await;
    let list = site.ok("/").await;
    assert!(!list.contains("href=\"/linear\"") && list.contains("href=\"/paths\""));
}

#[tokio::test]
async fn default_ref_branch_tag_and_fallback() {
    let site = Site::new("[repos.refs]\ndefault-ref = \"branch-00001\"");
    redirect(&site.app, "/refs", "/refs/-/tree/branch-00001").await;

    site.reload("[repos.refs]\ndefault-ref = \"refs/tags/tag-00001\"")
        .await;
    redirect(&site.app, "/refs", "/refs/-/tree/tag/tag-00001").await;
    assert!(site.ok("/refs/-/tags").await.contains("default</span>"));

    site.reload("[repos.refs]\ndefault-ref = \"gone\"").await;
    redirect(&site.app, "/refs", "/refs/-/tree/main").await;
}

#[tokio::test]
async fn titles_descriptions_and_links() {
    let site = Site::new(
        r#"
        [site]
        title = "my <git>"
        description = "  my <intro>  "
        [[site.links]]
        label = "Issues & bugs"
        url = "https://example.org/issues?a=1&b=2"
        [[site.links]]
        label = "Linux"
        url = "/linux"
        [defaults]
        description = "default text"
        clone-url = "https://git.example.org/{name}.git"
        [repos.paths]
        homepage = "https://example.org/paths"
    "#,
    );
    let list = site.ok("/").await;
    assert!(list.contains("<title>my &lt;git&gt;</title>"));
    assert!(list.contains("<td>default text</td>"));
    assert!(list.contains(">my &lt;intro&gt;</div>"));
    assert!(
        list.contains(r#"<a href="https://example.org/issues?a=1&amp;b=2">Issues &amp; bugs</a>"#)
    );
    assert!(list.contains(r#"<a href="/linux">Linux</a>"#));
    let root = site.ok("/paths/-/tree/main").await;
    assert!(!root.contains("my &lt;intro&gt;"));
    assert!(root.contains("default text"));
    assert!(root.contains("href=\"https://example.org/paths\""));
    assert!(root.contains("https://git.example.org/paths.git"));
    let error = html(&site.app, "/missing", StatusCode::NOT_FOUND).await;
    assert!(error.contains("my &lt;git&gt;"));
    assert!(!error.contains("Site links"));
}

#[tokio::test]
async fn reload_keeps_the_old_configuration_on_error() {
    let site = Site::new("[repos.paths]\ndescription = \"one\"");
    assert!(site.ok("/").await.contains("<td>one</td>"));

    site.reload("[repos.paths]\ndescription = \"two\"").await;
    assert!(site.ok("/").await.contains("<td>two</td>"));

    site.reload("[repos.paths]\ndescripton = \"three\"").await;
    assert!(site.ok("/").await.contains("<td>two</td>"));

    // bind needs a restart, but the rest of the file still applies.
    let bind = site.state.config.load().bind.clone();
    site.reload("[server]\nbind = \"127.0.0.1:9\"\n[repos.paths]\ndescription = \"four\"")
        .await;
    assert_eq!(site.state.config.load().bind, bind);
    assert!(site.ok("/").await.contains("<td>four</td>"));
}
