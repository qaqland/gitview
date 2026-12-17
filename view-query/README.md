# view-query

Synchronous Rust queries over a view-index SQLite database.

## Usage

```
Usage: view-query -t DB [-n N] [-r REV] [-a AFTER] [-N] [-T] [-R RUNS] NAME [-- PATH]
```

Prints one full commit hash per line, newest first. With no path, shows the
whole first-parent history. `PATH` selects file changes; `PATH/` always selects
directory changes. With `-N`, a path without a trailing slash includes
both kinds, like `git log --first-parent -n N --format=%H REV -- PATH`.

- `-t` database built by `view-index` (or `VIEW_DATABASE`); `NAME` from `view-index -l`
- `-n` commits to print, default 1
- `-r` full ref name (`refs/heads/...`, `refs/tags/...`) or hash prefix (>= 8),
  default branch if omitted
- `-a` continue after this commit (next page)
- `-T` print timing to stderr as TSV:
  `repo rev path limit rows runs first_ms min_ms p50_ms max_ms`
- `-R` run the query RUNS times on one connection

```sh
view-query -t view.db linux                         # latest commit
view-query -t view.db -n 100 linux -- Makefile      # last 100 commits touching Makefile
view-query -t view.db -N linux -- drivers           # latest change to either kind
view-query -t view.db -r refs/tags/v6.1 linux -- drivers/     # directory, from a tag
view-query -t view.db -n 100 -a 1a2b3c4d linux -- Makefile    # next page
view-query -t view.db -T -R 10 linux -- Makefile >/dev/null   # timing, build with --release
```
