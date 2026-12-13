"""Cross-check index contents and paginated queries on a seeded fixture."""

from pathlib import Path
import random
import runpy
import sqlite3
import subprocess
import sys

check = runpy.run_path(str(Path(__file__).with_name("git-index.py")))["check"]


def pages(query, db, repo, start, path, mode, size, expected, seed):
    args = [query, "-t", db, "-r", start, "-n", str(size)]
    if mode == "name":
        args.append("-N")
    arg_path = path + (b"/" if mode == "tree" else b"")
    after = []
    for offset in range(0, len(expected) + size, size):
        cmd = args + after + [repo, "--", arg_path]
        result = subprocess.run(cmd, capture_output=True)
        actual = result.stdout.decode().splitlines()
        want = expected[offset:offset + size]
        if result.returncode or actual != want:
            raise SystemExit(f"seed={seed} {cmd!r}\nexpected={want} actual={actual} stderr={result.stderr!r}")
        if not actual:
            break
        after = ["-a", actual[-1]]


if __name__ == "__main__":
    query, db, repo, seed = sys.argv[1:]
    rng = random.Random(int(seed))
    with sqlite3.connect(Path(db).resolve().as_uri() + "?mode=ro", uri=True) as conn:
        rid, = conn.execute("""
            SELECT repository_id
              FROM repositories
             WHERE repository_name = ?;
        """, (repo,)).fetchone()
        parents, touched = check(conn, rid, repo)
    names = sorted({key.rstrip(b"/") for keys in touched.values() for key in keys})
    starts = sorted(parents)
    for mode in ("blob", "tree", "name"):
        for _ in range(6):
            start = rng.choice(starts)
            path = rng.choice(names)
            keys = {"blob": {path}, "tree": {path + b"/"}, "name": {path, path + b"/"}}[mode]
            expected = []
            c = start
            while c:
                if keys & touched[c]:
                    expected.append(c)
                c = parents[c]
            pages(query, db, repo, start, path, mode, rng.randint(1, 3), expected, seed)
