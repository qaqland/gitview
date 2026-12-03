# genrepo

Generate local Git repositories for gitview tests using `git fast-import`.
Build the binary from this directory with Go 1.21+. Generating a repository
requires the binary and Git:

```sh
work=$(mktemp -d)
go build -o ./genrepo .
./genrepo linear --out "$work/linear" --commits 100
./genrepo refs   --out "$work/refs" --refs 100
./genrepo merges --out "$work/merges"
```

`--out` must name a **new directory** under an existing parent. Existing
files and directories are never replaced. Fixed identities, timestamps and
contents make the history repeatable.

- `linear`: one linear commit per step; every tenth commit changes `my.txt`.
- `refs`: one commit; in addition to `main`, 10% branches and 40%
  annotated tags (rounded down), the rest lightweight tags.
- `merges`: a small fixed history with two first-parent merges, an unmerged
  branch, file-to-directory transitions, deletion and re-creation, spaces,
  non-ASCII paths and tags. Use `git log --graph --oneline --all` to inspect it.

`--commits` and `--refs` default to 1,024; the accepted range is 1–8,192,
inclusive. On success the binary prints the absolute repository path, commit
count and total refs (including `main`).

