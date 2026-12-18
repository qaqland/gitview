# GitView Compared with cgit

[cgit](https://git.zx2c4.com/cgit/about/) is a long-standing, widely deployed
Git web frontend that hosts many well-known projects. GitView follows the same
spirit: both are lightweight, read-only web interfaces for existing local Git
repositories. Both serve server-rendered HTML without JavaScript and leave push
access, authentication, issues, pull requests, and CI to other tools. If you
need those features, a full forge such as [Gitea](https://gitea.com) or
[Forgejo](https://forgejo.org) is the better fit; GitView is for when you only
want to browse repositories.

## Core trade-off

cgit reads Git repositories on demand, which keeps it simple and always up to
date, and its response cache handles frequently visited pages well. An uncached
path-filtered log, however, has to walk commit history, which takes time on
large or deep repositories when a path changes rarely.

GitView pre-indexes commit, ref, and path-history metadata in SQLite, so log
queries follow indexed pointers instead of walking history. Trees, blobs, and
diffs are still read directly from Git. The cost is indexing time, extra disk
space, and an explicit sync step: run `view-index` from a `post-receive` hook
or a timer, and expect stale pages until it finishes.

## At a glance

|              | cgit             | GitView           |
| ------------ | ---------------- | ----------------- |
| History      | Full             | First-parent only |
| Refs         | Any              | Branches and tags |
| Repo names   | Nested           | Flat              |
| Runtime      | CGI / FastCGI    | Standalone server |
| Highlighting | External filters | Built in          |
| Updates      | Immediate        | After sync        |
| URLs         | Mixed path/query | GitLab-style      |

For scripts and LLM agents, GitView also serves `/llms.txt` and returns
tab-separated plain text when a request sends `Accept: text/plain`.

cgit is also more complete, offering features GitView does not have: Atom
feeds, tar/zip snapshots, dumb-HTTP cloning, statistics, log search, and blame.

## When to choose GitView

GitView fits when fast path history on large repositories matters most and
first-parent history with a sync hook is acceptable. It also suits setups that
would rather run a standalone server than configure CGI, and its pages adapt to
mobile screens. For everything else, cgit remains a mature and dependable
choice.
