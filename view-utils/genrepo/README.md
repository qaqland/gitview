# genrepo

Generate Git repositories for GitView tests.

```sh
go build -o ./genrepo .
./genrepo --help
```

`-out` must point to a new directory under an existing parent. Do not create
it beforehand: even an empty directory is rejected.

See [GIT-FAST-IMPORT.md](GIT-FAST-IMPORT.md) for how the fixtures are built.
