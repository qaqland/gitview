-- It's use to initialize the SQLite database. We don't have migration for now.
-- Regenerating the database won't cause any data loss.

-- https://sqlite.org/pragma.html
PRAGMA journal_mode = WAL;
PRAGMA synchronous  = NORMAL;
PRAGMA journal_size_limit = 67108864; -- 64 MiB kept after a WAL reset
PRAGMA cache_size   = -131072; -- 128 MiB, matches the ~1.4M row changes table
PRAGMA temp_store   = MEMORY;  -- COUNT(DISTINCT)/DISTINCT in the backfill queries

CREATE TABLE IF NOT EXISTS repositories
(      repository_id    INTEGER PRIMARY KEY AUTOINCREMENT
     , repository_name  TEXT    UNIQUE NOT NULL -- display on website
     , repository_path  TEXT    UNIQUE NOT NULL -- alias GIT_DIR
     , repository_head  TEXT                    -- default branch
     , published_commit_id INTEGER              -- NULL: never published
     , synced_at        INTEGER                 -- refs snapshot time, Unix
) STRICT;

CREATE TABLE IF NOT EXISTS ancestors
(      commit_id        INTEGER NOT NULL
     , exponent         INTEGER NOT NULL
     , ancestor_id      INTEGER NOT NULL
     , PRIMARY KEY (commit_id, exponent)
) WITHOUT ROWID, STRICT;

CREATE TABLE IF NOT EXISTS commits
(      commit_id        INTEGER PRIMARY KEY AUTOINCREMENT
     , commit_hash      TEXT    NOT NULL
     , parent_hash      TEXT                    -- only first parent
     , first_depth      INTEGER                 -- only first parent
     , repository_id    INTEGER NOT NULL
) STRICT;

CREATE TRIGGER IF NOT EXISTS tgr_commits_first_depth_ancestors
AFTER UPDATE OF first_depth ON commits
WHEN NEW.parent_hash IS NOT NULL
BEGIN
    INSERT OR IGNORE INTO ancestors (commit_id, exponent, ancestor_id)
    WITH RECURSIVE skip_list(commit_id, exponent, ancestor_id) AS (
        SELECT NEW.commit_id,
               0,
               parent.commit_id
          FROM commits AS parent
         WHERE parent.repository_id = NEW.repository_id
           AND parent.commit_hash = NEW.parent_hash

        UNION ALL

        SELECT s.commit_id,
               s.exponent + 1,
               a.ancestor_id
          FROM skip_list AS s
          JOIN ancestors AS a
            ON a.commit_id = s.ancestor_id
           AND a.exponent = s.exponent
    )
    SELECT commit_id, exponent, ancestor_id
      FROM skip_list;
END;

CREATE INDEX IF NOT EXISTS idx_commit_hash
    ON commits (
       repository_id
     , commit_hash
       );

CREATE INDEX IF NOT EXISTS idx_parent_hash
    ON commits (
       repository_id
     , parent_hash
       );

CREATE INDEX IF NOT EXISTS idx_commit_hash_only
    ON commits (
       commit_hash
       );

CREATE TABLE IF NOT EXISTS paths
(      path_id          INTEGER PRIMARY KEY AUTOINCREMENT
     , hash             BLOB    UNIQUE NOT NULL CHECK (length(hash) = 16)
) STRICT;

-- paths.hash is the first 16 bytes of SHA-256 of the path bytes:
--   file paths never end with '/'
--   directory paths always end with '/'
--   root is not stored as a path record
-- last_commit_id semantics:
--   IS NULL         : not backfilled yet (incompleted)
--   = commit_id     : first time this path appears (chain end)
--   otherwise       : previous commit that touched this path
CREATE TABLE IF NOT EXISTS changes
(      commit_id        INTEGER NOT NULL
     , path_id          INTEGER NOT NULL
     , last_commit_id   INTEGER
     , first_depth      INTEGER -- copied from commits by the backfill
     , repository_id    INTEGER NOT NULL
     , PRIMARY KEY (commit_id, path_id)
     , FOREIGN KEY (last_commit_id) REFERENCES commits(commit_id)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS idx_changes_path_depth
    ON changes (
       path_id
     , repository_id
     , first_depth DESC
     , commit_id
       );

CREATE TABLE IF NOT EXISTS refs
(      full_name        TEXT    NOT NULL  -- e.g. refs/heads/fix/issue-1
     , show_name        TEXT    NOT NULL  -- e.g. fix:issue-1
     , commit_id        INTEGER NOT NULL  -- always commit_id
     , ref_time         INTEGER NOT NULL  -- commit timestamp
     , ref_type         INTEGER NOT NULL  -- 0 is branch, 1 is tag
     , is_dirty         INTEGER DEFAULT NULL
     , repository_id    INTEGER NOT NULL
     , PRIMARY KEY (repository_id, full_name)
     , UNIQUE (repository_id, ref_type, show_name)
) WITHOUT ROWID, STRICT;

CREATE INDEX IF NOT EXISTS idx_refs_time
    ON refs (
       repository_id
     , ref_time
       );

CREATE INDEX IF NOT EXISTS idx_refs_dirty
    ON refs (
       repository_id
     , is_dirty
       )
 WHERE is_dirty IS NOT NULL;

-- vim: set expandtab ts=4:
