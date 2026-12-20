# syncer

Sync helper for GitView repositories.

```console
$ syncer -h
Sync every repository registered in a GitView index.

Usage of syncer:
  -H         queue the pushed repository (run from a post-receive hook)
  -i HOURS   repeat every HOURS hours (positive integer; default: run once)
  -j N       N concurrent fetch workers when -u is set (default 1)
  -t DB      SQLite database DB (or VIEW_DATABASE)
  -u         run git remote update --prune before syncing each repository
```

## Usage

```sh
# One-shot sync (manual, cron, or systemd timer)
syncer -t /srv/gv/view.db -u

# Loop every N hours
syncer -t /srv/gv/view.db -u -i 1
```

The database can also be given via `VIEW_DATABASE`. `view-index` is looked
up in `PATH`. One-shot passes and the first `-i` pass have no index timeout,
so an initial import can finish. Later `-i` passes kill each `view-index` run
after an hour, which counts as a failure of that repository. Remote updates
still time out after 15 minutes.

## Push hooks

Call `syncer -H` from a `post-receive` hook:

```sh
#!/bin/sh
exec syncer -H -t /srv/gv/view.db
```

The database path must be absolute: git runs hooks inside the repository's
git directory, where a relative path would point.

The hook only queues the pushed repository and returns, so a push never waits
for `view-index`. A background worker indexes the queue and logs to
`<db>.hook.log`. Repositories not registered in the database are ignored.

To cover many repositories at once, put the script in a directory of its own
and point `core.hooksPath` at it:

```ini
# /etc/gitconfig: every repository under /srv/git/
[includeIf "gitdir:/srv/git/"]
    path = /etc/gitview.gitconfig

# /etc/gitview.gitconfig
[core]
    hooksPath = /usr/share/gitview/hooks
```

`core.hooksPath` replaces each repository's own `hooks/` directory.

## Permissions

Hooks run as whoever receives the push; sync passes may run as another user.
Both need write access to the database and to the lock, log, and queue files
next to it. Run them as a single dedicated user (or otherwise ensure consistent
ownership and permissions in your setup).
