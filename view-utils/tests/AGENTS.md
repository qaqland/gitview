# Maintaining view-utils/tests

This directory is maintained autonomously by AI agents. Keep it lean,
deterministic, and self-explanatory.

End-to-end tests cover `view-index`, `view-query`, `syncer` and `genrepo`,
checked against Git. Out of scope here: `view-webui`, benchmarks, power loss,
and SQLite query plans. Commands are in [README.md](README.md); test hooks
(`VIEW_INDEX_TEST_*`) are documented in `view-index/view-index.c`.

## Stop and ask

Report to the user instead of working around it when:

- no fixture from `view-utils/genrepo/genrepo -h` can show the behaviour; do
  not change `genrepo` just to write a test.
- a test fails because `view-index`, `view-query`, or `syncer` is wrong;
  report the bug, do not fix the product, and never weaken or delete an
  assertion.
- a test needs a hook or phase that does not exist yet.

## Layout

Put every test and helper in the file that owns its area. Do not create
one-test files or mix unrelated tools in one file.

- `helper.bash` — Bats `setup()`, tool paths (`$index`, `$index_test`,
  `$query`, `$genrepo`, `$syncer`, `$bin`, `$repos`), `use_fixture`, `sql`.
- `lib/invariants.bash` — `assert_clean` (sourced by `helper.bash`).
- `lib/sync.bash` — mutable mirror/DB helpers (`mirror`, `mirror_named`,
  `rewind`, `restore`, `dump`, `full_dump`, `assert_full`, `pause_writer`,
  `release_writer`, `kill_writer`, `await`, `teardown`).
- `lib/syncer.bash` — `syncer` and hook helpers (`run_syncer`, `commit_empty`,
  `init_origin`, `gated_view_index`, `hooks_dir`, `in_dir`, `run_hook`,
  `hook_idle`, `commit_indexed`, `sync_calls`).
- `git-index.py`, `random-queries.py` — stdlib-only Python 3 Git oracles.
- `genrepo.bats` — `genrepo` determinism, `git fsck`, CLI bounds, fixture shapes.
- `index.bats` — stored SQLite index checked against Git (`git-index.py`,
  edge-case repos, ref completeness).
- `index-cli.bats` — `view-index` options, `-a`, `-l`, `-s`, `-r`, add-crash.
- `sync.bats` — incremental/refs-only/empty sync, rewinds, head fallback,
  multi-repo isolation, failed sync, stale lock.
- `concurrency.bats` — paused/killed sync visibility and writer serialization.
- `query.bats` — `view-query` history, paths, `-N`, merges, pagination, `-r`.
- `query-cli.bats` — `view-query` CLI/DB/cursor errors, `-T`, EPIPE,
  incomplete-index diagnostics.
- `syncer.bats` — `syncer` passes, `-u`/`-j`, lock skip, SIGTERM, CLI errors.
- `syncer-hook.bats` — `syncer -H` hook queue, coalescing, worker, validation.
- `slow/` — tests over ~1 s: seeded differential sweeps (`differential.bats`)
  and per-WAL-commit crash sweeps (`crash.bats`).

## Test design and anti-rot

- **One behaviour per `@test`**: name it `area: behaviour` matching the file's
  scope. Never pack unrelated checks into a mega-test; split instead.
- **Assertions live in `@test`**: helpers do setup or one named check; a test
  is never a single wrapper call like `{ check first walk kill; }`.
- **No historical-scar tests**: test the current contract, not removed flags,
  deleted subcommands, or abandoned config keys. When a feature or flag is
  removed from a tool, delete its tests instead of asserting the old name fails.
- **No redundant oracle checks**: do not re-test invariants already covered for
  all fixtures by `index.bats` (`git-index.py`) or `assert_clean`.
- **Loops**: sweep only one behaviour's inputs (phase, kill point, seed, repo)
  and `echo` the case at the top of each iteration.
- **Time budget**: keep each fast test under ~1 s. Longer, exhaustive, or
  seeded tests belong in `slow/` and must print a `VIEW_TEST_SEED=…` replay
  line when seeded.

## Expected values, fixtures and isolation

- Derive every expectation from Git (`git rev-list`, `git rev-parse`,
  `git-index.py`), never from the index under test. Matching a fresh index
  (`assert_full`) alone is not enough; both can share a bug.
- Never hard-code commit hashes, row IDs, or machine-specific paths.
- Show once that a new test fails when its behaviour breaks (e.g., break a
  scratch copy or point `VIEW_TEST_QUERY` at an older build).
- `view-utils/build/repos` and `view-utils/build/fixtures.db` are read-only;
  use the smallest fixture that shows the behaviour.
- All writes go under `$BATS_TEST_TMPDIR` via `mirror`, `mirror_named`, or
  `sqlite3 -readonly SRC ".backup 'DST'"`; never `cp` a WAL-mode database.

## Helpers, concurrency and style

- Load `helper.bash`; add `lib/sync.bash` when writing to a DB, and
  `lib/syncer.bash` for `syncer` tests. Put shared helpers in `helper.bash` or
  `lib/`, never duplicated across `.bats` files.
- Never `sleep` to guess that a process reached a phase. Use `pause_writer`,
  `release_writer`, `kill_writer`, `gated_view_index`, `hook_idle`, and `await`.
- Every background process started in a test must close FD 3 (`3>&-`) so Bats
  does not hang, and be assigned to `$writer`, `$waiter`, or guarded by `$gate`
  so `teardown` cleans it up on failure.
- Use `bats-support`, `bats-assert`, and `bats-file` (`assert_output --partial`,
  `assert_equal`, `assert_file_exists`, `assert_files_equal`, `fail`) instead
  of raw `[[ -f … ]]`, `cmp`, or `diff`.
- Checks awkward in bash belong in a stdlib-only Python 3 script run with
  `python3 -B` that prints expected and actual values on failure. Use
  hyphenated filenames everywhere (no underscores); load sibling Python
  scripts via `runpy.run_path`.
- Format SQL to match `view-index/init.sql`: uppercase keywords, spaces around
  operators, trailing `;`, and for multi-line queries right-aligned clauses
  (`SELECT`, `FROM`, `WHERE`, `ORDER BY`) with leading commas (`, `).
- Keep variables `local`, quote expansions, and write short *why* comments.
  Remove unused helpers immediately.

## Verification gate

Before finishing any change in this directory:

1. Run `just fmt` (or `shfmt -w -ln bats` / `shfmt -w`).
2. Run `just lint` and `just test` — both must pass cleanly.
3. Run `just test-slow` whenever `slow/`, `lib/`, `genrepo`, or `view-index`
   sync/hook behaviour changed.
