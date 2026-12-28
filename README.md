# GitView

Blazing fast, read-only Git web interface powered by SQLite and Rust.

- `view-index`: registers local repositories and syncs their history into SQLite.
- `view-query`: the index query library, and a CLI for testing.
- `view-webui`: serves that database as server-rendered HTML with no JavaScript.

Try it at <https://view.qaq.land>, serving mirrors including `linux`, `gcc`,
`aports`, `emacs` and `git` (`view-webui` sits at ~25 MiB steady-state RSS).
See [`COMPARISON.md`](COMPARISON.md) for how GitView compares with cgit.

## Features

- Fast path history for files and directories via pre-indexed SQLite pointers
- Low resource footprint: Rust and SQLite, two binaries and one database file
- Server-rendered HTML with no JavaScript -- light and fast in any browser
- Agent-friendly: `/llms.txt`, `Accept: text/plain` TSV, raw and patch URLs
- Crawler-resilient: 2-hit disk cache, CPU concurrency caps and render budgets
- Tree, blob, log and diff views with syntax highlighting and Markdown preview

## Quick start

Build the two binaries, then:

```sh
view-index -t /srv/gv/view.db -a /srv/git/x.git  # register once; repo name is x
view-index -t /srv/gv/view.db -- x               # sync
view-webui -t /srv/gv/view.db -b 127.0.0.1:3000  # serve
```

## Benchmark

`aports`: 24,319 files, 303,155 indexed commits across branches and tags
(264,674 first-parent on `master`), 1.8 files changed per commit on average.
Indexing takes 125 s and produces a 126 MiB database, peaking at 884 MiB RSS.
A single query peaks at 3.1 MiB. `(N)` is the number of first-parent commits
that touched the path: the smaller it is, the further `git log` must walk to
collect `-n 10`, which is why the speedup grows down the table.

| path                              | `git log` | `view-query` | speedup |
| --------------------------------- | --------- | ------------ | ------- |
| `main/dpkg/` (109)                | 0.05 s    | 0.19 ms      | 260x    |
| `community/xmake/APKBUILD` (20)   | 0.30 s    | 0.18 ms      | 1,600x  |
| `community/wmenu/APKBUILD` (7)    | 0.43 s    | 0.17 ms      | 2,500x  |
| `community/cargo-flamegraph/` (6) | 1.94 s    | 0.17 ms      | 11,300x |
| `main/bats-file/APKBUILD` (1)     | 0.28 s    | 0.15 ms      | 1,900x  |

```
$ git log --first-parent -n 10 --format=%H -- PATH   # best of 5, with bloom filters
$ view-query -t view.db -T -R 200 -n 10 aports -- PATH   # p50
```

## Why it's fast

A path log normally walks history and diffs trees on every request. GitView
does that once, at index time: each `changes` row stores `last_commit_id`, a
pointer to the previous commit on the first-parent chain that touched the same
path. A log request follows those pointers -- one indexed lookup per commit.
Nothing is diffed and no Git objects are read. The trade-off is a larger
database and a sync after every push.

## Limitations

- Logs and diffs are first-parent only.
- No authentication: put it behind a reverse proxy.
- No smart HTTP, search, blame, issues or ref filtering.
- No scheduler: trigger syncs from `post-receive` or a timer.
- Only `refs/heads/*` and `refs/tags/*` are indexed.
- Repository names are flat (no `/`), capped at 32 Unicode code points.

## License

`view-index` is GPL-2.0-only because it statically links Git's `libgit.a`.
`view-webui` is AGPL-3.0-or-later. Everything else is MIT-licensed.
