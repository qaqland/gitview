# Writing tests in view-utils/tests

End-to-end tests: Git repository → `view-index` → SQLite → `view-query`,
checked against Git. Not tested here: webui, performance, power loss, SQLite
query plans. Commands are in [README.md](README.md); the test hooks
(`VIEW_INDEX_TEST_*`) are described in the "Test-only hooks" comment in
`view-index/view-index.c`.

## Stop and ask

Tell the user instead of working around it when:

- no fixture from `maketmpbin/bin/genrepo -h` can show the behaviour; do not
  change `genrepo` to write a test.
- a test fails because `view-index` or `view-query` is wrong; report the bug,
  do not fix the product, and never weaken or delete an assertion.
- a test needs a hook or phase that does not exist yet.

## Shape of a test

- Each `@test` checks one small behaviour, named `area: behaviour`, in the
  file whose header line covers that area.
- Assertions go in the `@test` body. Helpers do setup or one named check; a
  test is never a single call such as `{ check first walk kill; }`.
- A loop may only sweep one behaviour's inputs (phase, kill point, seed), and
  `echo`es the case at the top of each iteration.
- Keep a test under about 1 s; seeded or longer tests go in `slow/` and print
  a `VIEW_TEST_SEED=…` replay line.
- Checks too awkward for bash go in a standard-library Python 3 script, run
  with `python3 -B`, that prints expected and actual values on failure.

## Expected values and fixtures

- Derive every expectation from Git (`git rev-list`, `git rev-parse`,
  `git_index.py`), never from the index under test. Matching a fresh index
  (`assert_full`) alone is not enough; both can share a bug.
- Never hard-code hashes or IDs; use `git rev-parse` or commit subjects.
- Show once that a new test fails when its behaviour breaks: break a scratch
  copy, or point `VIEW_TEST_QUERY` at an older build.
- `maketmpbin/repos` and `maketmpbin/fixtures.db` are read-only; use the
  smallest fixture that shows the behaviour.
- Writes happen under `$BATS_TEST_TMPDIR`, via `mirror` or
  `sqlite3 SRC ".backup 'DST'"`; never `cp` a database in WAL mode.

## Helpers

- Load `helper.bash`, plus `lib/sync.bash` when the test writes. Together
  they provide tool paths (`$index`, `$query`, `$genrepo`, and `$index_test`
  for hooks), `use_fixture`, `sql`, `mirror`, `assert_clean` and
  `assert_full`.
- For concurrency use `pause_writer`, `release_writer`, `kill_writer` and
  `await`; never `sleep` to guess that a writer reached a phase.
- Use bats-support, bats-assert and bats-file (`assert_output --partial`,
  `assert_equal`, `assert_file_exists`, `assert_files_equal`, `fail`) instead
  of your own checks or `[[ -f … ]]`, `cmp`, `diff`.
- A new shared helper goes in `helper.bash` or `lib/`, never in a `.bats`
  file.

## Before you finish

- Variables are `local`, expansions quoted, comments short and about why.
- Format with `shfmt -w -ln bats` (`.bats`) or `shfmt -w` (`.bash`).
- `make -C maketmpbin check` and `make -C maketmpbin lint-tests` pass.
- `make -C maketmpbin check-slow` passes if `slow/` or `genrepo` changed.
