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

## Formatting

- `just fmt` runs Prettier on CSS only. Format Askama templates manually.
- Keep both template sources and rendered HTML readable: two-space indentation,
  no blank lines or trailing spaces, aim for 120 columns.
- Askama control tags do not add an indentation level. Put block tags on their
  own line at the indentation of the elements they wrap, and start them with
  `{%-` so the tag line emits no whitespace; each element's own indentation is
  the HTML indentation.
- Use CSS for decorative separators on list items, outside links. Keep path
  slashes as HTML text and join crumbs with `{%-` and `-%}` so copied paths
  contain no extra whitespace; `<wbr>` after each slash lets long paths wrap there.
- Preserve whitespace in source lines, line numbers, diffs, and `pre`.
- `page.html` is the only layout: `<html>` and `<body>` children are not
  indented. Every page template starts with `{% extends "page.html" %}` and
  writes `{%- block content %}` at its final indentation, two spaces inside
  `<main>`; rendered output is never reindented.
- Indent rendered markup by default. Only unbounded rows, blob source lines and
  tree entries, render one `<tr>` per line: when the source would pass 120
  columns, break it and end each line with `{# -#}`; inside a start tag write
  ` {# -#}` so one space separates the attributes.
- Run `cargo test --locked` from `view-webui/` after changing templates.

## Conventions

- URL shape: `/:repo/-/<op>/<rev>/<path>`. Keep new routes under `/-/`.
- Build links with the helpers in `src/url.rs` and `src/page.rs`; never
  hand-concatenate encoded URLs.
- Keep changes minimal and consistent with the surrounding code.
- SQLite queries live in `view-query`; `src/data/sqlite.rs` only pools
  connections and maps errors.
