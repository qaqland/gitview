# Tests

End-to-end tests for `view-index`, `view-query`, `syncer` and `genrepo`,
checked against Git.

```sh
just test        # fast suite and view-webui's tests
just test-slow   # slow suite
just lint        # shfmt, ShellCheck and py_compile
just fmt         # format all sources including tests
```

Needs `just`, Bats with `bats-support`, `bats-assert` and `bats-file`,
Python 3, the SQLite CLI, `shfmt` and ShellCheck. Each run rebuilds the
tools and regenerates the fixtures in `view-utils/build/`.

To rerun one test: `bats -f 'name' view-utils/tests/FILE.bats`. Add
`--no-tempdir-cleanup` to keep its databases and logs.

Rules for maintaining tests: [AGENTS.md](AGENTS.md).
