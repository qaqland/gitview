# Tests

End-to-end tests for `view-index` and `view-query`, checked against Git.

```sh
make -C maketmpbin check        # fast suite
make -C maketmpbin check-slow   # slow suite
make -C maketmpbin lint-tests   # shfmt and ShellCheck
```

Needs Bats with `bats-support`, `bats-assert` and `bats-file`, Python 3,
the SQLite CLI, `shfmt` and ShellCheck. After changing the tools run
`make -C maketmpbin bins`; after changing the schema or `genrepo`, run
`make -C maketmpbin repo`.

To rerun one test: `bats -f 'name' view-utils/tests/FILE.bats`. Add
`--no-tempdir-cleanup` to keep its databases and logs.

Rules for writing tests: [AGENTS.md](AGENTS.md).
