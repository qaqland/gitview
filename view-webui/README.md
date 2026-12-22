# view-webui

A read-only web interface for Git repositories indexed by
[view-index](../view-index).

## Usage

Point the server at an existing index:

```sh
view-webui -t /path/to/view.db
```

Then open <http://127.0.0.1:3000>. Run `view-webui -h` for command-line
options. No configuration file is required; see
[gitview.example.toml](gitview.example.toml) to customize the site.

## Diff limits

Commit pages render at most 100 changed files and 3000 patch lines. In
multi-file commits, files over 800 patch lines are omitted. Single-file diffs
are truncated at a hunk boundary when possible. Diffs for files over 1 MiB
are not rendered, and long lines are shortened.

Line statistics are computed independently of the displayed lines where
possible. They are marked partial when file or input limits prevent complete
statistics. The complete `.diff` and `.patch` downloads remain available.

## Tests

Run `cargo test --locked` from `view-webui/`. If the shared fixtures are
missing, prepare them once with `just fixtures` at the repository root.
