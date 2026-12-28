"""Compare one clean fixture in SQLite with Git. GIT_DIR is set by use_fixture."""

from collections import Counter
from hashlib import sha256
from pathlib import Path
import sqlite3
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args])


def change_keys(commit, parent):
    revs = (parent, commit) if parent else ("--root", commit)
    paths = git("diff-tree", "-r", "--no-renames", "--no-commit-id",
                "--name-only", "-z", *revs, "--")
    keys = set()
    for path in paths.split(b"\0"):
        if path:
            keys.add(path)
            keys.update(path[:i + 1] for i, byte in enumerate(path) if byte == ord("/"))
    return keys


def compare(label, expected, actual):
    # Use multisets: a duplicate commit hash must not mask a bad index.
    expected, actual = Counter(expected), Counter(actual)
    if expected != actual:
        raise SystemExit(f"{label}\n  missing: {(expected - actual).most_common(3)}"
                         f"\n  extra:   {(actual - expected).most_common(3)}")


def check(db, repo_id, name):
    commits, jumps, changes = [], [], []
    # Parents before children, including commits reachable only via a merge.
    history = git("rev-list", "--parents", "--topo-order", "--reverse", "--branches", "--tags")
    parents, touched = {}, {}
    path_names = {}
    for line in history.decode("ascii").splitlines():
        commit, *all_parents = line.split()
        parent = parents[commit] = all_parents[0] if all_parents else None
        touched[commit] = change_keys(commit, parent)

        # Small fixtures: walk the actual first-parent line rather than
        # reimplementing the indexer's backfill or binary lifting algorithm.
        chain = []
        ancestor = parent
        while ancestor:
            chain.append(ancestor)
            ancestor = parents[ancestor]
        commits.append((commit, parent, len(chain)))
        d = len(chain)
        for e in range((d & -d).bit_length()):
            jumps.append((commit, e, chain[(1 << e) - 1]))
        for key in touched[commit]:
            previous = next((a for a in chain if key in touched[a]), commit)
            path_names[sha256(key).digest()[:16]] = key
            changes.append((commit, key, previous, len(chain)))

    def rows(query):
        return db.execute(query, (repo_id,))

    compare(f"{name}: commits (hash, parent, depth)", commits, rows("""
        SELECT commit_hash
             , parent_hash
             , first_depth
          FROM commits
         WHERE repository_id = ?;
    """))
    compare(f"{name}: ancestors (hash, exponent, ancestor)", jumps, rows("""
        SELECT c.commit_hash
             , j.exponent
             , a.commit_hash
          FROM ancestors AS j
          JOIN commits AS c
         USING (commit_id)
          LEFT JOIN commits AS a
            ON a.commit_id = j.ancestor_id
           AND a.repository_id = c.repository_id
         WHERE c.repository_id = ?;
    """))
    actual = rows("""
        SELECT c.commit_hash
             , p.hash
             , prev.commit_hash
             , x.first_depth
          FROM changes AS x
          LEFT JOIN commits AS c
         USING (commit_id, repository_id)
          LEFT JOIN paths AS p
         USING (path_id)
          LEFT JOIN commits AS prev
            ON prev.commit_id = x.last_commit_id
           AND prev.repository_id = x.repository_id
         WHERE x.repository_id = ?;
    """)
    compare(f"{name}: changes (hash, path, previous touch, depth)", changes,
            ((c, path_names.get(digest, f"unknown path hash {digest!r}"), prev, depth)
             for c, digest, prev, depth in actual))
    return parents, touched


if __name__ == "__main__":
    database, repo_id, fixture = sys.argv[1:]
    uri = Path(database).resolve().as_uri() + "?mode=ro"
    with sqlite3.connect(uri, uri=True) as db:
        check(db, int(repo_id), fixture)
