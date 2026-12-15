# Agent Instructions

## Do not write tests

Do not add or extend tests unless explicitly asked. Verify changes by reading
code and running the app, not by writing new test code.

Test interface contracts, not rendered pages. For HTML responses, check only
HTTP status and headers. Never assert on page markup, text, or whitespace or
extract URLs from HTML. Use endpoint URLs directly or read non-HTML responses
such as plain-text logs for dynamic values.

## Project layout

- `src/web.rs` — axum router; all user-facing routes live here.
- `src/url.rs` — URL encoding helpers and route builders.
- `src/page/` — one module per page, with matching `templates/*.html`.
- `src/data/` — SQLite and git access behind ports in `src/data.rs`.

## Conventions

- URL shape: `/:repo/-/<op>/<rev>/<path>`. Keep new routes under `/-/`.
- Build links with the helpers in `src/url.rs` and `src/page.rs`; never
  hand-concatenate encoded URLs.
- Keep changes minimal and consistent with the surrounding code.
- SQLite queries live in `view-query`; `src/data/sqlite.rs` only pools
  connections and maps errors.
