# How genrepo builds a repository

A fixture describes commits, not shell commands. For example,
`s.commit("main", "initial")` followed by `s.write("note.txt", "hello")`
describes one commit containing one file. The `stream` helpers in
[main.go](main.go) translate those calls into instructions for
`git fast-import`. Git creates the objects and updates the branch refs directly:
no `git add`, checkout, or `git commit` is needed for each step.

`genrepo` initializes a new repository, feeds this stream to Git on stdin, then
checks out the imported `main` tip. Fixed identities and timestamps keep commit
IDs repeatable.

## Try one commit

```sh
repo=$(mktemp -d)
git -C "$repo" init -q --template= -b main
git -C "$repo" fast-import --quiet --done <<'EOF'
commit refs/heads/main
committer qaqland <test@qaq.land> 1800000060 +0000
data 7
initial
M 100644 inline note.txt
data 5
hello
done
EOF
git -C "$repo" reset --hard --quiet HEAD
git -C "$repo" show HEAD:note.txt
```

`commit` starts a commit on `main`. The first `data N` supplies its message;
`M 100644 inline` sets a regular file's contents from the following `data N`.
**N counts bytes**: `hello` is five bytes, so the newline after it is a
separator, not part of `note.txt`.

`done` ends the entire import. To run the stream fragments below together, put
them in order just before `done`.

## Fork: `commit` + `from`

```text
commit refs/heads/side
committer qaqland <test@qaq.land> 1800000120 +0000
data 2
s1
from refs/heads/main
M 100644 inline side.txt
data 4
side
```

`from` follows the commit message and precedes the file changes. The new `side`
commit takes the current `main` tip as its first parent: it inherits `note.txt`
and adds `side.txt`. The `main` ref does not move.

## Change paths: `R`, `D`, `M`

A new commit on `main` needs no `from`: Git starts with the tree at the
previous `main` tip, not the last commit written to the stream.

```text
commit refs/heads/main
committer qaqland <test@qaq.land> 1800000180 +0000
data 2
m2
R note.txt old.txt
D old.txt
M 100644 inline old.txt/inner.txt
data 5
hello
```

`R` renames `note.txt` to `old.txt`. `D` removes that file; `M` then writes
`old.txt/inner.txt`. Git applies the instructions in order but records one
snapshot, not three commits.

## Merge: `merge` adds a parent, not its files

```text
commit refs/heads/main
committer qaqland <test@qaq.land> 1800000240 +0000
data 10
merge side
merge refs/heads/side
M 100644 inline side.txt
data 4
side
```

The first `merge side` is the ten-byte commit message. The **instruction**
`merge refs/heads/side` records `s1` as the second parent; `m2` is still the
first parent. Without the `M` instruction, the merge tree would equal `m2`'s
tree.

## Branch refs and lightweight tags: `reset` + `from`

```text
reset refs/heads/branch-00001
from refs/heads/main
reset refs/tags/tag-00001
from refs/heads/main
```

Here `from` supplies the **target of a ref**, not the parent of a new commit.
Neither reset creates an object. Both refs point directly at the current `main`
commit.

## Annotated tags: `tag`, `from`, `tagger`, `data`

Unlike a lightweight tag, an annotated tag has its own object:

```text
tag annotated-00001
from refs/heads/main
tagger qaqland <test@qaq.land> 1800000300 +0000
data 19
annotated tag 00001
```

`tag` takes the short name rather than `refs/tags/...`. The object records its
target, tagger, timestamp and message. After importing,
`git -C "$repo" cat-file -t tag-00001` prints `commit`, while
`git -C "$repo" cat-file -t annotated-00001` prints `tag`.

For the complete stream syntax, see `git help fast-import`.
