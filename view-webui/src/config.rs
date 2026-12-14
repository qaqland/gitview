use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use serde::Deserialize;

use crate::web::AppState;

/// Start-up arguments; everything else lives in the configuration file.
#[derive(Clone, Debug, Default)]
pub struct Cli {
    pub config: Option<PathBuf>,
    pub database: Option<String>,
    pub bind: Option<String>,
    /// `VIEW_DATABASE`: a shared default, so the configuration file beats it.
    pub env_database: Option<String>,
}

/// Effective settings. `database` and `bind` are fixed at startup; `site` is reloadable.
#[derive(Clone, Debug, Default)]
pub struct AppConfig {
    pub database: String,
    pub bind: String,
    pub site: SiteConfig,
}

impl AppConfig {
    pub fn load(cli: &Cli) -> anyhow::Result<Self> {
        // Only an implicit path may be absent at startup.
        Self::read(cli, cli.config.is_none())
    }

    pub(crate) fn reload(cli: &Cli) -> anyhow::Result<Self> {
        // A missing file on reload must not replace the active settings with defaults.
        Self::read(cli, false)
    }

    fn read(cli: &Cli, allow_missing: bool) -> anyhow::Result<Self> {
        let path = cli.config.as_deref().unwrap_or(Path::new("gitview.toml"));
        let site = SiteConfig::read(path, allow_missing)?;
        let server = &site.server;
        let database = cli
            .database
            .as_ref()
            .or(server.database.as_ref())
            .or(cli.env_database.as_ref())
            .context("database path required: use -t, server.database or VIEW_DATABASE")?
            .clone();
        let bind = cli
            .bind
            .as_ref()
            .or(server.bind.as_ref())
            .cloned()
            .unwrap_or_else(|| "127.0.0.1:3000".to_string());
        Ok(Self {
            database,
            bind,
            site,
        })
    }
}

/// The configuration file. Keys are only accepted in the tables that define them.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct SiteConfig {
    server: ServerTable,
    site: SiteTable,
    defaults: DefaultsTable,
    repos: BTreeMap<String, RepoTable>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct ServerTable {
    database: Option<String>,
    bind: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct SiteTable {
    title: Option<String>,
    description: String,
    links: Vec<SiteLink>,
    css: Option<PathBuf>,
    highlight_size_limit: Option<KibiBytes>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SiteLink {
    #[serde(deserialize_with = "link_label")]
    pub label: String,
    #[serde(deserialize_with = "link_url")]
    pub url: String,
}

fn link_label<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let label = String::deserialize(de)?;
    if label.trim().is_empty() {
        return Err(serde::de::Error::custom("site link label is empty"));
    }
    Ok(label)
}

/// Written verbatim into `href`, so only schemes that cannot run script.
fn link_url<'de, D: serde::Deserializer<'de>>(de: D) -> Result<String, D::Error> {
    let url = String::deserialize(de)?;
    // `//host` and `/\host` leave the site.
    let local = url
        .strip_prefix('/')
        .is_some_and(|path| !path.starts_with(['/', '\\']));
    let external =
        url::Url::parse(&url).is_ok_and(|url| matches!(url.scheme(), "http" | "https" | "mailto"));
    // The parser drops tabs and newlines that a browser would keep.
    if (local || external) && !url.contains(char::is_control) {
        Ok(url)
    } else {
        Err(serde::de::Error::custom(format!(
            "invalid URL {url:?}, expected http://, https://, mailto: or /path"
        )))
    }
}

fn optional_link_url<'de, D: serde::Deserializer<'de>>(de: D) -> Result<Option<String>, D::Error> {
    link_url(de).map(Some)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct DefaultsTable {
    description: Option<String>,
    hide: Option<bool>,
    clone_url: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
struct RepoTable {
    description: Option<String>,
    default_ref: Option<RefName>,
    hide: Option<bool>,
    #[serde(deserialize_with = "optional_link_url")]
    homepage: Option<String>,
    clone_url: Option<String>,
}

/// Written in KiB, held in bytes.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(try_from = "i64")]
struct KibiBytes(i64);

impl TryFrom<i64> for KibiBytes {
    type Error = String;

    fn try_from(value: i64) -> Result<Self, String> {
        value
            .checked_mul(1024)
            .map(Self)
            .ok_or_else(|| format!("size {value} is out of range"))
    }
}

/// A full `refs/heads/` or `refs/tags/` name; short names mean branches.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "String")]
struct RefName(String);

impl TryFrom<String> for RefName {
    type Error = String;

    fn try_from(value: String) -> Result<Self, String> {
        let full = if value.starts_with("refs/") {
            value
        } else {
            format!("refs/heads/{value}")
        };
        let short = full
            .strip_prefix("refs/heads/")
            .or_else(|| full.strip_prefix("refs/tags/"));
        match short {
            Some(short) if !short.is_empty() => Ok(Self(full)),
            _ => Err(format!(
                "invalid ref {full:?}, expected a branch name, refs/heads/NAME or refs/tags/NAME"
            )),
        }
    }
}

impl SiteConfig {
    fn read(path: &Path, allow_missing: bool) -> anyhow::Result<Self> {
        let text = match std::fs::read_to_string(path) {
            Err(err) if allow_missing && err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            result => result.with_context(|| format!("cannot read {}", path.display()))?,
        };
        let base = path.parent().unwrap_or(Path::new(""));
        Self::parse(&text, base).with_context(|| format!("invalid config {}", path.display()))
    }

    /// Relative paths in the file are relative to `base`, the file's directory.
    fn parse(text: &str, base: &Path) -> anyhow::Result<Self> {
        let mut config: Self = toml::from_str(text)?;
        if let Some(database) = &mut config.server.database {
            // Both halves are UTF-8 unless the directory itself is not.
            *database = base
                .join(&*database)
                .into_os_string()
                .into_string()
                .map_err(|path| anyhow::anyhow!("database path is not UTF-8: {path:?}"))?;
        }
        if let Some(css) = &mut config.site.css {
            *css = base.join(&*css);
        }
        Ok(config)
    }

    pub fn title(&self) -> &str {
        self.site.title.as_deref().unwrap_or("projects")
    }

    pub(crate) fn site_description(&self) -> &str {
        self.site.description.trim()
    }

    pub(crate) fn links(&self) -> &[SiteLink] {
        &self.site.links
    }

    /// Replaces the built-in stylesheet; re-read per request.
    pub fn css(&self) -> Option<&Path> {
        self.site.css.as_deref()
    }

    /// In bytes. 0 disables highlighting, negative always highlights.
    pub fn highlight_size_limit(&self) -> i64 {
        self.site
            .highlight_size_limit
            .map_or(64 * 1024, |limit| limit.0)
    }

    pub fn has_explicit_description(&self, repo: &str) -> bool {
        self.repos
            .get(repo)
            .is_some_and(|table| table.description.is_some())
    }

    /// `own` reads the repository's description file, only when it is needed.
    pub fn description(&self, repo: &str, own: impl FnOnce() -> Option<String>) -> String {
        self.repos
            .get(repo)
            .and_then(|table| table.description.clone())
            .or_else(own)
            .or_else(|| self.defaults.description.clone())
            .unwrap_or_default()
    }

    /// Full name of the configured ref; the recorded HEAD and further fallbacks
    /// are up to `view_query::head_rev`.
    pub fn default_ref(&self, repo: &str) -> Option<&str> {
        let name = self.repos.get(repo)?.default_ref.as_ref()?;
        Some(&name.0)
    }

    /// Hidden repositories are only left out of the list, not blocked.
    pub fn hide(&self, repo: &str) -> bool {
        self.repos
            .get(repo)
            .and_then(|table| table.hide)
            .or(self.defaults.hide)
            .unwrap_or(false)
    }

    pub fn homepage(&self, repo: &str) -> Option<&str> {
        self.repos.get(repo)?.homepage.as_deref()
    }

    /// `{name}` is replaced verbatim, without URL encoding.
    pub fn clone_url(&self, repo: &str) -> Option<String> {
        self.repos
            .get(repo)
            .and_then(|table| table.clone_url.as_ref())
            .or(self.defaults.clone_url.as_ref())
            .map(|url| url.replace("{name}", repo))
    }

    pub fn repo_names(&self) -> impl Iterator<Item = &str> {
        self.repos.keys().map(String::as_str)
    }
}

tokio::task_local! {
    static CURRENT: Arc<AppConfig>;
}

/// Pins one configuration snapshot per request, so a reload never mixes two
/// configurations in one page. Error pages read it too, and they have no state.
pub(crate) async fn scope_request(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    CURRENT
        .scope(state.config.load_full(), next.run(request))
        .await
}

/// The request's snapshot, or the built-in defaults outside a request.
pub(crate) fn current() -> Arc<AppConfig> {
    CURRENT.try_with(Arc::clone).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> SiteConfig {
        SiteConfig::parse(text, Path::new("/etc/gitview")).unwrap()
    }

    fn parse_error(text: &str) -> String {
        let error = SiteConfig::parse(text, Path::new("")).unwrap_err();
        format!("{error:#}")
    }

    fn load(text: &str, mut cli: Cli) -> anyhow::Result<AppConfig> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gitview.toml");
        std::fs::write(&path, text).unwrap();
        cli.config = Some(path);
        AppConfig::load(&cli)
    }

    #[test]
    fn empty_file_means_builtin_defaults() {
        let site = parse("");
        assert_eq!(site.title(), "projects");
        assert_eq!(site.css(), None);
        assert_eq!(site.highlight_size_limit(), 64 * 1024);
        assert_eq!(site.description("x", || None), "");
        assert_eq!(site.default_ref("x"), None);
        assert!(!site.hide("x"));
        assert_eq!(site.homepage("x"), None);
        assert_eq!(site.clone_url("x"), None);
    }

    #[test]
    fn database_and_bind_order() {
        let env = Cli {
            env_database: Some("env.db".to_string()),
            ..Cli::default()
        };
        let args = Cli {
            database: Some("cli.db".to_string()),
            bind: Some("127.0.0.1:2".to_string()),
            ..env.clone()
        };
        let file = "[server]\ndatabase = \"/file.db\"\nbind = \"127.0.0.1:1\"";
        for (text, cli, database, bind) in [
            (file, args, "cli.db", "127.0.0.1:2"),
            (file, env.clone(), "/file.db", "127.0.0.1:1"),
            ("", env, "env.db", "127.0.0.1:3000"),
        ] {
            let config = load(text, cli).unwrap();
            assert_eq!(config.database, database);
            assert_eq!(config.bind, bind);
        }
        let error = load("", Cli::default()).unwrap_err();
        assert!(error.to_string().contains("database path required"));
    }

    #[test]
    fn highlight_size_limit_is_in_kib() {
        let config = parse("[site]\nhighlight-size-limit = 1");
        assert_eq!(config.highlight_size_limit(), 1024);
        let config = parse("[site]\nhighlight-size-limit = -1");
        assert!(config.highlight_size_limit() < 0);
    }

    #[test]
    fn relative_paths_start_at_the_file() {
        let config = parse("[server]\ndatabase = \"view.db\"\n[site]\ncss = \"site.css\"");
        assert_eq!(
            config.server.database.as_deref(),
            Some("/etc/gitview/view.db")
        );
        assert_eq!(config.css(), Some(Path::new("/etc/gitview/site.css")));
    }

    #[test]
    fn errors_name_the_line() {
        for text in [
            "[site]\ntitel = \"x\"",
            "[site]\ntitle = 1",
            "[defaults]\ndefault-ref = \"main\"",
            "[defaults]\nhomepage = \"https://example.org\"",
            "[repos.\"x\"]\nhomepage = \"javascript:alert(1)\"",
            "[repos.\"x\"]\ndefault-ref = \"refs/notes/x\"",
            "[repos.\"x\"]\ndefault-ref = \"\"",
            "[repos.\"x\"]\ndefault-ref = \"refs/tags/\"",
            "[site]\nhighlight-size-limit = 9223372036854775807",
            "[server]\ncss = \"site.css\"",
            "[repos.\"x\"]\n[repos.\"x\"]",
            "[[site.links]]\nurl = \"javascript:alert(1)\"\nlabel = \"x\"",
            "[[site.links]]\nlabel = \"\"\nurl = \"/\"",
            "[[site.links]]\nhref = \"/y\"",
        ] {
            let error = parse_error(text);
            assert!(error.contains("line 2"), "{text}: {error}");
        }
        // An unquoted dot nests tables instead of naming "foo.bar".
        parse_error("[repos.foo.bar]\nhide = true");
    }

    #[test]
    fn site_links() {
        for url in [
            "https://example.org",
            "http://x",
            "mailto:a@b",
            "/linux",
            "/",
        ] {
            let config = parse(&format!("[[site.links]]\nlabel = \"x\"\nurl = {url:?}"));
            assert_eq!(config.links()[0].url, url);
        }
        for url in [
            "//evil",
            "/\\evil",
            "javascript:x",
            "ftp://x",
            "linux",
            "/a\tb",
            "",
        ] {
            let text = format!("[[site.links]]\nlabel = \"x\"\nurl = {url:?}");
            assert!(parse_error(&text).contains("invalid URL"), "{url}");
        }
        let error = parse_error("[[site.links]]\nlabel = \" \"\nurl = \"/\"");
        assert!(error.contains("label is empty"), "{error}");
    }

    #[test]
    fn description_order() {
        let own = || Some("own".to_string());
        let config = parse(
            r#"
            [defaults]
            description = "default"
            [repos."x"]
            description = "repo"
            [repos."blank"]
            description = ""
        "#,
        );
        assert_eq!(config.description("x", own), "repo");
        assert_eq!(config.description("blank", own), "");
        assert_eq!(config.description("y", own), "own");
        assert_eq!(config.description("y", || None), "default");
    }

    #[test]
    fn default_ref_is_a_full_name() {
        let config = parse(
            r#"
            [repos."branch"]
            default-ref = "feature/x"
            [repos."full"]
            default-ref = "refs/heads/main"
            [repos."tag"]
            default-ref = "refs/tags/v1.0"
        "#,
        );
        assert_eq!(config.default_ref("branch"), Some("refs/heads/feature/x"));
        assert_eq!(config.default_ref("full"), Some("refs/heads/main"));
        assert_eq!(config.default_ref("tag"), Some("refs/tags/v1.0"));
        assert_eq!(config.default_ref("other"), None);
    }

    #[test]
    fn hide_works_both_ways() {
        let config = parse("[repos.\"x\"]\nhide = true");
        assert!(config.hide("x"));
        assert!(!config.hide("y"));
        let config = parse("[defaults]\nhide = true\n[repos.\"x\"]\nhide = false");
        assert!(!config.hide("x"));
        assert!(config.hide("y"));
    }

    #[test]
    fn urls_and_quoted_names() {
        let config = parse(
            r#"
            [defaults]
            clone-url = "https://git.example.org/{name}.git"
            [repos."我的 笔记"]
            homepage = "https://example.org"
            [repos."a.b"]
            clone-url = "ssh://git@example.org/{name}"
        "#,
        );
        assert_eq!(config.homepage("我的 笔记"), Some("https://example.org"));
        assert_eq!(config.homepage("a.b"), None);
        assert_eq!(
            config.clone_url("我的 笔记").as_deref(),
            Some("https://git.example.org/我的 笔记.git")
        );
        assert_eq!(
            config.clone_url("a.b").as_deref(),
            Some("ssh://git@example.org/a.b")
        );
    }
}
