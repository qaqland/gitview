# view-webui

A read-only web interface for Git repositories indexed by
[view-index](../view-index).

## Usage

Point the server at an existing index:

```sh
view-webui -t /path/to/view.db
```

Then open <http://127.0.0.1:3000>. No configuration file is required.
The server loads a Lua file only when you pass `-c FILE`. Use a trusted file:
its contents run at startup and on `SIGHUP`. See
[`dogfooding/config.lua`](../dogfooding/config.lua) for all supported options.
Blocks are calls such as `server { ... }` and `repo "name" { ... }`; helper
variables and functions must be `local`, and `require "a.b"` loads `a/b.lua`
or `a/b/init.lua` next to the file.

The database path comes from `-t`, then `server.database` in the configuration
file, then `VIEW_DATABASE`, in that order.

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
