# Tech Stack

`view-webui` is the web hosting service for GitView. It serves repository
content from the SQLite index produced by `view-index`, with browser-friendly
HTML and curl/AI-friendly textual representations.

## Runtime

Use `tokio` as the async runtime.

Responsibilities:

```text
network IO
request concurrency
graceful shutdown
```

## HTTP Server

Use `axum` for HTTP routing and request handling.

Responsibilities:

```text
route definitions
path and query extraction
shared application state
error mapping to HTTP responses
content negotiation or explicit format suffix handling
```

URL structure is documented in `docs/url-design.md`.

## HTML Rendering

Use `askama` for server-side HTML templates.

Responsibilities:

```text
compile-time checked templates
layout and partial reuse
HTML escaping
no-JS browser pages
```

HTML pages should expose alternate text-oriented links where useful:

```html
<link rel="alternate" type="text/markdown" href="...md">
<link rel="alternate" type="text/plain" href="...txt">
```

## SQLite Access

Use `deadpool` for SQLite connection pooling.

Responsibilities:

```text
bounded database concurrency
read-only pooled connections
busy timeout handling
keeping blocking SQLite work off async request flow where appropriate
```

All SQL lives in `view-query`; this crate only owns the pool and the async
boundary. Add missing read queries there instead of writing new SQL here.
`view-query::configure_connection` applies the read-only pragmas below to every
pooled connection.

The server should treat the database as read-only:

```sql
PRAGMA query_only = ON;
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
```

`view-webui` does not trigger, schedule, or orchestrate `view-index`. Indexing
is handled by other services outside this server.

## Cache

Do not cache database contents in the process. Every request reads the latest
published snapshot, so a sync is visible without a restart.

## Configuration

At startup `view-webui` selects `-c FILE`, then `VIEW_CONFIG`, then
`./gitview.toml`. Only the last path may be missing at startup. `serde` + `toml`
parse the file; on Unix, SIGHUP reloads the same path via `arc-swap`, even if
`gitview.toml` was created after startup. Each request uses one
snapshot (`config::current()`), which also serves error pages.

```text
[server]    database, bind              startup only; -t / -b override
[site]      title, css, highlight-size-limit
[defaults]  description, hide, clone-url
[repos.X]   description, default-ref, hide, homepage, clone-url
```

Unknown keys are errors, and a key in a table that does not define it is an
error too. Relative `database` and `css` paths start at the file's directory.
There is no built-in database path: `-t`, `server.database`, or
`VIEW_DATABASE` must provide one. A failed reload keeps the old file's
settings; changes to `database` and `bind` need a restart.

See [gitview.example.toml](../gitview.example.toml) for an example with all supported fields.

## Boundaries

`view-webui` only serves web pages and related textual representations.

```text
view-index   -> sync Git repository metadata into SQLite
other service -> invoke or schedule view-index
view-webui   -> read SQLite and host web pages
```

It should not perform indexing work, expose indexing controls, or own background
sync jobs.

Request handlers should avoid direct SQL. Prefer this shape:

```text
handler -> service -> db query functions -> SQLite
```

Templates should receive already-shaped view models, not raw database rows.
