use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context;
use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use mlua::{
    AnyUserData, Function, HookTriggers, Lua, LuaOptions, LuaSerdeExt, StdLib, Table, Value,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::tracker::Tracker;
use crate::web::AppState;

const LUA_MEMORY_LIMIT: usize = 16 * 1024 * 1024;
const LUA_MAX_INSTRUCTIONS: u32 = 1_000_000;

/// Start-up arguments; everything else lives in the configuration file.
#[derive(Clone, Debug, Default)]
pub struct Cli {
    pub config: Option<PathBuf>,
    pub database: Option<String>,
    pub bind: Option<String>,
    /// `VIEW_DATABASE`: a shared default, so the configuration file beats it.
    pub env_database: Option<String>,
}

/// Where the active settings came from, for startup and reload logs.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ConfigSource {
    #[default]
    Defaults,
    File(PathBuf),
}

impl std::fmt::Display for ConfigSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Defaults => f.write_str("defaults"),
            Self::File(path) => write!(f, "{}", path.display()),
        }
    }
}

/// Effective settings. `database`, `bind` and cache settings are fixed at startup; `site` is reloadable.
#[derive(Clone, Debug, Default)]
pub struct AppConfig {
    pub database: String,
    pub bind: String,
    pub cache_dir: Option<PathBuf>,
    pub cache_max_bytes: u64,
    pub source: ConfigSource,
    pub site: SiteConfig,
    /// Counts reloads; part of every HTML ETag.
    pub generation: u64,
}

impl AppConfig {
    pub fn load(cli: &Cli) -> anyhow::Result<Self> {
        let (site, source) = match &cli.config {
            Some(path) => (SiteConfig::read(path)?, ConfigSource::File(path.clone())),
            None => (SiteConfig::default(), ConfigSource::Defaults),
        };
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
        let cache_dir = server.cache_dir.clone();
        let cache_max_mb = server.cache_max_mb.unwrap_or(crate::cache::DEFAULT_MAX_MB);
        anyhow::ensure!(cache_max_mb > 0, "server.cache_max_mb must be at least 1");
        let cache_max_bytes = cache_max_mb.saturating_mul(1024 * 1024);
        Ok(Self {
            database,
            bind,
            cache_dir,
            cache_max_bytes,
            source,
            site,
            generation: 0,
        })
    }
}

/// The configuration file. Keys are only accepted in the blocks that define them.
#[derive(Clone, Debug, Default)]
pub struct SiteConfig {
    server: ServerTable,
    site: SiteTable,
    repos: BTreeMap<String, RepoTable>,
    head_include_html: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ServerTable {
    database: Option<String>,
    bind: Option<String>,
    cache_dir: Option<PathBuf>,
    cache_max_mb: Option<u64>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SiteTable {
    title: Option<String>,
    description: String,
    readme: Option<PathBuf>,
    head_include: Option<PathBuf>,
    links: Vec<Link>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "RawLink")]
pub struct Link {
    pub label: String,
    pub url: String,
}

impl Link {
    pub fn external(&self) -> bool {
        crate::url::is_external(&self.url)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLink {
    label: String,
    url: String,
}

impl TryFrom<RawLink> for Link {
    type Error = String;

    fn try_from(raw: RawLink) -> Result<Self, String> {
        Ok(Self {
            label: validate_link_label(raw.label)?,
            url: validate_link_url(raw.url)?,
        })
    }
}

fn validate_link_label(label: String) -> Result<String, String> {
    if label.trim().is_empty() {
        return Err("link label is empty".to_string());
    }
    Ok(label)
}

/// Written verbatim into `href`, so only schemes that cannot run script.
fn validate_link_url(url: String) -> Result<String, String> {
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
        Err(format!(
            "invalid URL {url:?}, expected http://, https://, mailto: or /path"
        ))
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RepoTable {
    description: Option<String>,
    default_ref: Option<RefName>,
    links: Vec<Link>,
    tracker: Option<Tracker>,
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

fn resolve_module_path(base: &Path, name: &str) -> mlua::Result<PathBuf> {
    if name.is_empty() {
        return Err(mlua::Error::runtime("module name is empty"));
    }
    let mut rel = PathBuf::new();
    for segment in name.split('.') {
        if segment.is_empty()
            || segment == "."
            || segment == ".."
            || segment.contains(['/', '\\', '\0'])
        {
            return Err(mlua::Error::runtime(format!(
                "invalid module name {name:?}"
            )));
        }
        rel.push(segment);
    }
    let file_candidate = base.join(&rel).with_extension("lua");
    if file_candidate.is_file() {
        return Ok(file_candidate);
    }
    let init_candidate = base.join(&rel).join("init.lua");
    if init_candidate.is_file() {
        return Ok(init_candidate);
    }
    Err(mlua::Error::runtime(format!(
        "module {name:?} not found (tried {} and {})",
        file_candidate.display(),
        init_candidate.display()
    )))
}

fn sandbox() -> mlua::Result<Lua> {
    let stdlib = StdLib::TABLE | StdLib::STRING | StdLib::UTF8 | StdLib::MATH;
    let lua = Lua::new_with(stdlib, LuaOptions::default())?;
    lua.set_memory_limit(LUA_MEMORY_LIMIT)?;
    lua.set_hook(
        HookTriggers::new().every_nth_instruction(LUA_MAX_INSTRUCTIONS),
        |_, _| Err(mlua::Error::runtime("config exceeded instruction limit")),
    )?;
    let globals = lua.globals();
    for name in ["dofile", "loadfile", "load"] {
        globals.set(name, Value::Nil)?;
    }
    Ok(lua)
}

/// Returns the block, or nil and the reason, for `config.lua` to raise at the caller.
fn decoder<T: DeserializeOwned + 'static>(lua: &Lua) -> mlua::Result<Function> {
    lua.create_function(|lua, value: Value| match lua.from_value::<T>(value) {
        Ok(block) => Ok((Some(lua.create_any_userdata(block)?), None)),
        Err(mlua::Error::DeserializeError(reason)) => Ok((None, Some(reason))),
        Err(err) => Ok((None, Some(err.to_string()))),
    })
}

fn take<T: 'static>(block: Option<AnyUserData>) -> mlua::Result<Option<T>> {
    block.map(|block| block.take()).transpose()
}

/// Runs `text` and its modules through `config.lua`; nothing Lua outlives the call.
fn collect(text: &str, name: &str, base: &Path) -> mlua::Result<SiteConfig> {
    let lua = sandbox()?;
    let decode = lua.create_table()?;
    decode.set("server", decoder::<ServerTable>(&lua)?)?;
    decode.set("site", decoder::<SiteTable>(&lua)?)?;
    decode.set("repo", decoder::<RepoTable>(&lua)?)?;

    let (text, name, base) = (text.to_owned(), format!("@{name}"), base.to_owned());
    let load = lua.create_function(move |lua, (env, module): (Table, Option<String>)| {
        let Some(module) = module else {
            return lua
                .load(&text)
                .set_name(&name)
                .set_environment(env)
                .into_function();
        };
        let path = resolve_module_path(&base, &module)?;
        let src = std::fs::read_to_string(&path).map_err(|err| {
            mlua::Error::runtime(format!("cannot read {}: {err}", path.display()))
        })?;
        lua.load(src)
            .set_name(format!("@{}", path.display()))
            .set_environment(env)
            .into_function()
    })?;

    let presets: Table = lua
        .load(include_str!("trackers.lua"))
        .set_name("=view-webui/src/trackers.lua")
        .eval()?;
    let collect: Function = lua
        .load(include_str!("config.lua"))
        .set_name("=view-webui/src/config.lua")
        .eval()?;
    let config: Table = collect.call((decode, load, presets))?;
    let mut repos = BTreeMap::new();
    for pair in config.get::<Table>("repos")?.pairs::<String, AnyUserData>() {
        let (name, block) = pair?;
        repos.insert(name, block.take()?);
    }
    Ok(SiteConfig {
        server: take(config.get("server")?)?.unwrap_or_default(),
        site: take(config.get("site")?)?.unwrap_or_default(),
        repos,
        head_include_html: String::new(),
    })
}

impl SiteConfig {
    fn read(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path)
            .with_context(|| format!("cannot read {}", path.display()))?;
        let base = path.parent().unwrap_or(Path::new(""));
        let name = path.display().to_string();
        let mut config = Self::parse(&text, &name, base)
            .with_context(|| format!("invalid config {}", path.display()))?;
        if let Some(include) = config.site.head_include.as_deref() {
            let html = std::fs::read_to_string(include)
                .with_context(|| format!("cannot read {}", include.display()))?;
            if !html.trim().is_empty() {
                config.head_include_html = html.trim_matches(['\r', '\n']).to_string();
            }
        }
        Ok(config)
    }

    /// Relative paths in the file are relative to `base`, the file's directory.
    pub(crate) fn parse(text: &str, name: &str, base: &Path) -> anyhow::Result<Self> {
        let mut config = collect(text, name, base).map_err(|err| anyhow::anyhow!("{err}"))?;
        if let Some(database) = &mut config.server.database {
            // Both halves are UTF-8 unless the directory itself is not.
            *database = base
                .join(&*database)
                .into_os_string()
                .into_string()
                .map_err(|path| anyhow::anyhow!("database path is not UTF-8: {path:?}"))?;
        }
        if let Some(cache_dir) = &mut config.server.cache_dir {
            anyhow::ensure!(
                !cache_dir.as_os_str().is_empty(),
                "server.cache_dir must not be empty"
            );
            *cache_dir = base.join(&*cache_dir);
        }
        if let Some(readme) = &mut config.site.readme {
            *readme = base.join(&*readme);
        }
        if let Some(head_include) = &mut config.site.head_include {
            *head_include = base.join(&*head_include);
        }
        Ok(config)
    }

    pub fn title(&self) -> &str {
        self.site.title.as_deref().unwrap_or("projects")
    }

    pub(crate) fn site_description(&self) -> &str {
        self.site.description.trim()
    }

    /// Local Markdown file shown below the repository list; re-read per request.
    pub(crate) fn readme(&self) -> Option<&Path> {
        self.site.readme.as_deref()
    }

    /// Raw HTML injected before `</head>` on every page; loaded at startup and reload.
    pub(crate) fn head_include(&self) -> &str {
        &self.head_include_html
    }

    pub(crate) fn links(&self) -> &[Link] {
        &self.site.links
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
            .unwrap_or_default()
    }

    /// Full name of the configured ref; the recorded HEAD and further fallbacks
    /// are up to `view_query::head_ref`.
    pub fn default_ref(&self, repo: &str) -> Option<&str> {
        let name = self.repos.get(repo)?.default_ref.as_ref()?;
        Some(&name.0)
    }

    pub(crate) fn repo_links(&self, repo: &str) -> &[Link] {
        self.repos
            .get(repo)
            .map_or(&[], |table| table.links.as_slice())
    }

    pub(crate) fn tracker(&self, repo: &str) -> Option<&Tracker> {
        self.repos.get(repo)?.tracker.as_ref()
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
    let config = state.config.load_full();
    CURRENT.scope(config, next.run(request)).await
}

/// The request's snapshot, or the built-in defaults outside a request.
pub(crate) fn current() -> Arc<AppConfig> {
    CURRENT.try_with(Arc::clone).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> SiteConfig {
        SiteConfig::parse(text, "gitview.lua", Path::new("/etc/gitview")).unwrap()
    }

    fn parse_error(text: &str) -> String {
        let error = SiteConfig::parse(text, "gitview.lua", Path::new("")).unwrap_err();
        format!("{error:#}")
    }

    fn load(text: &str, mut cli: Cli) -> anyhow::Result<AppConfig> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("gitview.lua");
        std::fs::write(&path, text).unwrap();
        cli.config = Some(path);
        AppConfig::load(&cli)
    }

    #[test]
    fn empty_file_means_builtin_defaults() {
        let site = parse("");
        assert_eq!(site.title(), "projects");
        assert_eq!(site.readme(), None);
        assert_eq!(site.description("x", || None), "");
        assert_eq!(site.default_ref("x"), None);
        assert!(site.links().is_empty());
        assert!(site.repo_links("x").is_empty());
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
        let file = r#"server { database = "/file.db", bind = "127.0.0.1:1" }"#;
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
    fn relative_paths_start_at_the_file() {
        let config = parse(
            r#"
            server { database = "view.db" }
            site { readme = "README.md" }
        "#,
        );
        assert_eq!(
            config.server.database.as_deref(),
            Some("/etc/gitview/view.db")
        );
        assert_eq!(config.readme(), Some(Path::new("/etc/gitview/README.md")));
    }

    #[test]
    fn errors_name_the_line() {
        for text in [
            "-- line 1\nsite { titel = \"x\" }",
            "-- line 1\nsite { title = 1 }",
            "-- line 1\nrepo \"x\" { homepage = \"https://example.org\" }",
            "-- line 1\nrepo \"x\" { clone_url = \"https://example.org/x.git\" }",
            "-- line 1\nrepo \"x\" { links = { { url = \"javascript:alert(1)\", label = \"x\" } } }",
            "-- line 1\nrepo \"x\" { default_ref = \"refs/notes/x\" }",
            "-- line 1\nrepo \"x\" { default_ref = \"\" }",
            "-- line 1\nrepo \"x\" { default_ref = \"refs/tags/\" }",
            "-- line 1\nserver { readme = \"README.md\" }",
            "repo \"x\" {}\nrepo \"x\" {}",
            "-- line 1\nsite { links = { { url = \"javascript:alert(1)\", label = \"x\" } } }",
            "-- line 1\nsite { links = { { label = \"\", url = \"/\" } } }",
            "-- line 1\nsite { links = { { href = \"/y\" } } }",
        ] {
            let error = parse_error(text);
            assert!(error.contains("gitview.lua:2:"), "{text}: {error}");
        }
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
            let config = parse(&format!(
                "site {{ links = {{ {{ label = \"x\", url = {url:?} }} }} }}"
            ));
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
            let text = format!("site {{ links = {{ {{ label = \"x\", url = {url:?} }} }} }}");
            assert!(parse_error(&text).contains("invalid URL"), "{url}");
        }
        let error = parse_error(r#"site { links = { { label = " ", url = "/" } } }"#);
        assert!(error.contains("label is empty"), "{error}");
    }

    #[test]
    fn description_order() {
        let own = || Some("own".to_string());
        let config = parse(
            r#"
            repo "x" { description = "repo" }
            repo "blank" { description = "" }
        "#,
        );
        assert_eq!(config.description("x", own), "repo");
        assert_eq!(config.description("blank", own), "");
        assert_eq!(config.description("y", own), "own");
        assert_eq!(config.description("y", || None), "");
    }

    #[test]
    fn default_ref_is_a_full_name() {
        let config = parse(
            r#"
            repo "branch" { default_ref = "feature/x" }
            repo "full" { default_ref = "refs/heads/main" }
            repo "tag" { default_ref = "refs/tags/v1.0" }
        "#,
        );
        assert_eq!(config.default_ref("branch"), Some("refs/heads/feature/x"));
        assert_eq!(config.default_ref("full"), Some("refs/heads/main"));
        assert_eq!(config.default_ref("tag"), Some("refs/tags/v1.0"));
        assert_eq!(config.default_ref("other"), None);
    }

    #[test]
    fn repo_links_and_quoted_names() {
        let config = parse(
            r#"
            site {
                links = {
                    { label = "Site", url = "https://site.example.org" },
                },
            }

            repo "我的 笔记" {
                links = {
                    { label = "Homepage", url = "https://example.org" },
                    { label = "Issues", url = "/issues" },
                },
            }
        "#,
        );
        assert_eq!(config.links().len(), 1);
        assert_eq!(config.repo_links("我的 笔记").len(), 2);
        assert_eq!(config.repo_links("我的 笔记")[0].label, "Homepage");
        assert_eq!(config.repo_links("我的 笔记")[0].url, "https://example.org");
        assert_eq!(config.repo_links("我的 笔记")[1].label, "Issues");
        assert_eq!(config.repo_links("我的 笔记")[1].url, "/issues");
        assert!(config.repo_links("a.b").is_empty());
    }

    #[test]
    fn tracker_custom_rules_and_require_module() {
        let dir = tempfile::tempdir().unwrap();
        let trackers = dir.path().join("trackers");
        std::fs::create_dir(&trackers).unwrap();
        std::fs::write(
            trackers.join("bar.lua"),
            r#"
            return {
                {
                    span = [[(?i)closes:[ \t]*#[0-9]+]],
                    token = [[#(?P<id>[0-9]+)]],
                    url = "https://bugs.example.org/${id}",
                },
            }
            "#,
        )
        .unwrap();
        let cfg = SiteConfig::parse(
            r#"
            repo "bar" { tracker = require("trackers.bar") }
            "#,
            "gitview.lua",
            dir.path(),
        )
        .unwrap();
        assert_eq!(cfg.tracker("bar").unwrap().len(), 1);
        assert!(cfg.tracker("other").is_none());
    }

    #[test]
    fn tracker_config_errors_and_per_repo_rule_limit() {
        let cases = [
            (
                r#"repo "x" { tracker = 123 }"#,
                r#"repo "x".tracker: expected a list of tracker rules, got number"#,
            ),
            (
                r#"repo "x" { tracker = { [2] = { token = "a", url = "https://example.org/$0" } } }"#,
                "sparse list, missing index 1",
            ),
            (
                r#"repo "x" { tracker = { { token = "a", url = "https://example.org/$0", extra = 1 } } }"#,
                "tracker[1]:",
            ),
            (
                r#"repo "x" { tracker = { { token = "[", url = "https://example.org/$0" } } }"#,
                "tracker[1].token:",
            ),
            (
                r#"repo "x" { tracker = { { token = "a", url = "https://example.org/$1" } } }"#,
                "tracker[1].url: capture group $1 does not exist",
            ),
        ];
        for (src, needle) in cases {
            let err = parse_error(&format!("\n{src}"));
            assert!(err.contains("gitview.lua:2:"), "{src} -> {err}");
            assert!(err.contains(needle), "{src} -> {err}");
        }

        let eight = r#"
            local rules = {}
            for i = 1, 8 do
                rules[i] = { token = "T" .. i .. "-([0-9]+)", url = "https://example.org/$1" }
            end
            repo "ok" { tracker = rules }
        "#;
        assert_eq!(parse(eight).tracker("ok").unwrap().len(), 8);

        let nine = r#"
            local rules = {}
            for i = 1, 9 do
                rules[i] = { token = "T" .. i .. "-([0-9]+)", url = "https://example.org/$1" }
            end
            repo "too-many" { tracker = rules }
        "#;
        let err = parse_error(nine);
        assert!(err.contains("too many rules (limit 8)"), "{err}");
    }

    #[test]
    fn builtin_tracker_presets_match_and_reject_expected_inputs() {
        let cfg = parse(
            r#"
            repo "gh" { tracker = github("qaqland/gitview") }
            repo "gl" { tracker = gitlab("https://gitlab.alpinelinux.org/alpine/aports/") }
            repo "gitea" { tracker = gitea("https://codeberg.org/owner/repo/") }
            repo "srht" { tracker = sourcehut("https://todo.sr.ht/~user/proj") }
            repo "bz" { tracker = bugzilla("https://bugzilla.kernel.org/") }
            repo "deb" { tracker = debian() }
            repo "lp" { tracker = launchpad() }
            repo "jira" { tracker = jira("https://issues.example.org", "FOO") }
            repo "redmine" { tracker = redmine("https://bugs.ruby-lang.org") }
            repo "trac" { tracker = trac("https://trac.ffmpeg.org") }
            repo "gerrit" { tracker = gerrit("https://review.example.org") }
            "#,
        );
        let run = |repo: &str, text: &str| -> Vec<(String, String)> {
            let mut budget = crate::linkify::Budget::new();
            crate::linkify::linkify(text, cfg.tracker(repo), &mut budget)
                .into_iter()
                .filter_map(|f| match f {
                    crate::linkify::Fragment::Link { text, href } => Some((text.to_owned(), href)),
                    crate::linkify::Fragment::Text(_) => None,
                })
                .collect()
        };

        assert_eq!(
            run("gh", "Fix #12 and GH-34; skip other/repo#56"),
            vec![
                (
                    "#12".into(),
                    "https://github.com/qaqland/gitview/issues/12".into(),
                ),
                (
                    "GH-34".into(),
                    "https://github.com/qaqland/gitview/issues/34".into(),
                ),
            ]
        );
        assert_eq!(
            run("gl", "Merge !45 and #12"),
            vec![
                (
                    "!45".into(),
                    "https://gitlab.alpinelinux.org/alpine/aports/-/merge_requests/45".into(),
                ),
                (
                    "#12".into(),
                    "https://gitlab.alpinelinux.org/alpine/aports/-/issues/12".into(),
                ),
            ]
        );
        assert_eq!(
            run("gitea", "See #7"),
            vec![(
                "#7".into(),
                "https://codeberg.org/owner/repo/issues/7".into()
            )]
        );
        assert_eq!(
            run("srht", "See #8"),
            vec![("#8".into(), "https://todo.sr.ht/~user/proj/8".into())]
        );
        assert_eq!(
            run("bz", "bug 20, Bug #30, debug 40"),
            vec![
                (
                    "bug 20".into(),
                    "https://bugzilla.kernel.org/show_bug.cgi?id=20".into(),
                ),
                (
                    "Bug #30".into(),
                    "https://bugzilla.kernel.org/show_bug.cgi?id=30".into(),
                ),
            ]
        );
        assert_eq!(
            run("deb", "Closes: #1, #2 and #3; Discloses: #4; stray #5"),
            vec![
                ("#1".into(), "https://bugs.debian.org/1".into()),
                ("#2".into(), "https://bugs.debian.org/2".into()),
                ("#3".into(), "https://bugs.debian.org/3".into()),
            ]
        );
        assert_eq!(
            run("lp", "LP: #1, #2; help: #3"),
            vec![
                ("#1".into(), "https://bugs.launchpad.net/bugs/1".into()),
                ("#2".into(), "https://bugs.launchpad.net/bugs/2".into()),
            ]
        );
        assert_eq!(
            run("jira", "FOO-40 XFOO-41"),
            vec![(
                "FOO-40".into(),
                "https://issues.example.org/browse/FOO-40".into(),
            )]
        );
        assert_eq!(
            run("redmine", "See #9"),
            vec![("#9".into(), "https://bugs.ruby-lang.org/issues/9".into())]
        );
        assert_eq!(
            run("trac", "Fix #5 and ticket:6, noticket:7"),
            vec![
                ("#5".into(), "https://trac.ffmpeg.org/ticket/5".into()),
                ("ticket:6".into(), "https://trac.ffmpeg.org/ticket/6".into()),
            ]
        );
        let id = "I0123456789abcdef0123456789abcdef01234567";
        assert_eq!(
            run(
                "gerrit",
                &format!("Change-Id: {id}\nXChange-Id: {id}\nChange-Id: Ideadbeef")
            ),
            vec![(id.into(), format!("https://review.example.org/q/{id}"))]
        );
    }

    #[test]
    fn builtin_tracker_presets_validate_arguments_and_allow_local_shadowing() {
        for bad in [
            r#"repo "x" { tracker = github("bad") }"#,
            r#"repo "x" { tracker = github("a/b", 1) }"#,
            r#"repo "x" { tracker = gitlab("https://example.org") }"#,
            r#"repo "x" { tracker = gitlab("https://u@example.org/a/b") }"#,
            r#"repo "x" { tracker = gitea("https://example.org") }"#,
            r#"repo "x" { tracker = sourcehut("https://todo.sr.ht") }"#,
            r#"repo "x" { tracker = debian(1) }"#,
            r#"repo "x" { tracker = launchpad(1) }"#,
            r#"repo "x" { tracker = jira("https://issues.example.org", "foo") }"#,
            r#"repo "x" { tracker = jira("https://issues.example.org", "FOO", 1) }"#,
            r#"repo "x" { tracker = gerrit("https://example.org/?q=1") }"#,
            r#"repo "x" { tracker = redmine("https://example.org/$1") }"#,
        ] {
            let err = parse_error(&format!("\n{bad}"));
            assert!(err.contains("gitview.lua:2:"), "{bad} -> {err}");
        }

        let shadowed = parse(
            r#"
            local function github(x)
                return { { token = x, url = "https://custom.example.org/$0" } }
            end
            repo "x" { tracker = github("CUSTOM-[0-9]+") }
            "#,
        );
        assert_eq!(shadowed.tracker("x").unwrap().len(), 1);
    }

    #[test]
    fn cache_options_resolve_relative_dir_and_validate_max_mb() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("gitview.lua");
        std::fs::write(
            &file,
            r#"
            server {
                database = "view.db",
                cache_dir = "cache",
                cache_max_mb = 128,
            }
            "#,
        )
        .unwrap();
        let cfg = AppConfig::load(&Cli {
            config: Some(file.clone()),
            ..Cli::default()
        })
        .unwrap();
        assert_eq!(cfg.cache_dir, Some(dir.path().join("cache")));
        assert_eq!(cfg.cache_max_bytes, 128 * 1024 * 1024);

        for bad in [
            r#"server { database = "view.db", cache_dir = "" }"#,
            r#"server { database = "view.db", cache_dir = "cache", cache_max_mb = 0 }"#,
        ] {
            std::fs::write(&file, bad).unwrap();
            assert!(
                AppConfig::load(&Cli {
                    config: Some(file.clone()),
                    ..Cli::default()
                })
                .is_err(),
                "{bad}"
            );
        }
    }
}
