use rusqlite::{OptionalExtension, params};

use crate::{Connection, QueryError, Result};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryRecord {
    pub id: i64,
    pub name: String,
    pub path: String,
    pub head: Option<String>,
    /// `None` until the first sync publishes: registered, but nothing to show yet.
    pub published_commit_id: Option<i64>,
}

/// A revision as `view-query` understands it: no short-name guessing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rev<'a> {
    /// Full ref name, e.g. `refs/heads/main` or `refs/tags/v1`.
    Ref(&'a str),
    /// Commit hash prefix of at least 8 hex digits.
    Commit(&'a str),
}

impl<'a> Rev<'a> {
    /// Parse a textual revision: `refs/...` is a ref, anything else a hash prefix.
    pub fn parse(rev: &'a str) -> Self {
        if rev.starts_with("refs/") {
            Self::Ref(rev)
        } else {
            Self::Commit(rev)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum RefKind {
    Branch = 0,
    Tag = 1,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefRecord {
    pub full_name: String,
    pub show_name: String,
    pub commit_hash: String,
    pub time: i64,
}

fn list_repositories(conn: &Connection) -> Result<Vec<RepositoryRecord>> {
    let mut stmt = conn.prepare_cached(
        "SELECT repository_id
              , repository_name
              , repository_path
              , repository_head
              , published_commit_id
           FROM repositories
          ORDER BY repository_name;",
    )?;
    let repositories = stmt
        .query_map([], read_repository)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(repositories)
}

pub fn get_repository(conn: &Connection, name: &str) -> Result<Option<RepositoryRecord>> {
    let mut stmt = conn.prepare_cached(
        "SELECT repository_id
              , repository_name
              , repository_path
              , repository_head
              , published_commit_id
           FROM repositories
          WHERE repository_name = ?1;",
    )?;
    let repository = stmt.query_row([name], read_repository).optional()?;
    Ok(repository)
}

/// The repository's default ref: `preferred` (a caller-supplied full ref name
/// such as `refs/heads/...` or `refs/tags/...`), then the recorded HEAD branch,
/// then `main`/`master`, then the newest branch, then the newest tag. A
/// `preferred` that does not exist is skipped silently; compare `full_name` to
/// detect that.
pub fn head_ref(
    conn: &Connection,
    repo: &RepositoryRecord,
    preferred: Option<&str>,
) -> Result<Option<RefRecord>> {
    // `repository_head` always stores a short branch name (without `refs/heads/`).
    let head = repo
        .head
        .as_deref()
        .map(|name| format!("refs/heads/{name}"));
    // Pick and read the ref in one snapshot. Rank only the four exact-name
    // candidates; COALESCE consults the newest-ref fallback only on a miss.
    let mut stmt = conn.prepare_cached(
        "WITH candidates(priority, name) AS (
             VALUES (1, ?2)
                  , (2, ?3)
                  , (3, 'refs/heads/main')
                  , (4, 'refs/heads/master')
         )
         SELECT r.full_name
              , r.show_name
              , c.commit_hash
              , r.ref_time
           FROM refs AS r
           JOIN commits AS c
             ON c.commit_id = r.commit_id
            AND c.repository_id = r.repository_id
          WHERE r.repository_id = ?1
            AND r.full_name = COALESCE(
                  (SELECT n.name
                     FROM candidates AS n
                     JOIN refs AS f
                       ON f.repository_id = ?1
                      AND f.full_name = n.name
                    ORDER BY n.priority
                    LIMIT 1)
                , (SELECT full_name
                     FROM refs
                    WHERE repository_id = ?1
                    ORDER BY ref_type
                           , ref_time DESC
                           , show_name
                    LIMIT 1)
                );",
    )?;
    let chosen = stmt
        .query_row(params![repo.id, preferred, head], read_ref)
        .optional()?;
    Ok(chosen)
}

/// Every repository with the time of its [`head_ref`], in one query session.
pub fn list_repositories_with_head_time<'a>(
    conn: &Connection,
    mut preferred: impl FnMut(&str) -> Option<&'a str>,
) -> Result<Vec<(RepositoryRecord, Option<i64>)>> {
    let repos = list_repositories(conn)?;
    let mut rows = Vec::with_capacity(repos.len());
    for repo in repos {
        let time = head_ref(conn, &repo, preferred(&repo.name))?.map(|r| r.time);
        rows.push((repo, time));
    }
    Ok(rows)
}

/// Position in a ref list: the last returned ref's time and show name.
/// Text form is `TIME.NAME`; `TIME` never contains `.`, so `NAME` may.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefCursor {
    pub time: i64,
    pub show_name: String,
}

impl std::fmt::Display for RefCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}", self.time, self.show_name)
    }
}

impl std::str::FromStr for RefCursor {
    type Err = QueryError;

    fn from_str(s: &str) -> Result<Self> {
        let (time, name) = s.split_once('.').ok_or(QueryError::InvalidRefCursor)?;
        let time = time.parse().map_err(|_| QueryError::InvalidRefCursor)?;
        if name.is_empty() {
            return Err(QueryError::InvalidRefCursor);
        }
        Ok(Self {
            time,
            show_name: name.to_owned(),
        })
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RefPage {
    pub refs: Vec<RefRecord>,
    /// Cursor of the last returned ref when another page exists.
    pub next_after: Option<RefCursor>,
}

/// Newest first, then by name. `after` is exclusive and need not name an
/// existing ref, so pages stay stable while refs move or disappear.
pub fn list_refs(
    conn: &Connection,
    repo_id: i64,
    kind: RefKind,
    after: Option<&RefCursor>,
    limit: usize,
) -> Result<RefPage> {
    let fetch = i64::try_from(limit)
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or(QueryError::InvalidLimit)?;
    // The first page starts after (MAX, ''), so one statement keeps the
    // ref_time range seek on idx_refs_list.
    let (time, name) = after.map_or((i64::MAX, ""), |c| (c.time, c.show_name.as_str()));
    let mut stmt = conn.prepare_cached(
        "SELECT r.full_name
              , r.show_name
              , c.commit_hash
              , r.ref_time
           FROM refs AS r
           JOIN commits AS c
             ON c.commit_id = r.commit_id
            AND c.repository_id = r.repository_id
          WHERE r.repository_id = ?1
            AND r.ref_type = ?2
            AND r.ref_time <= ?3
            AND (r.ref_time < ?3 OR r.show_name > ?4)
          ORDER BY r.ref_time DESC
                 , r.show_name
          LIMIT ?5;",
    )?;
    let mut refs = stmt
        .query_map(params![repo_id, kind as i64, time, name, fetch], read_ref)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_after = (refs.len() > limit && limit > 0).then(|| {
        let last = &refs[limit - 1];
        RefCursor {
            time: last.time,
            show_name: last.show_name.clone(),
        }
    });
    refs.truncate(limit);
    Ok(RefPage { refs, next_after })
}

pub fn get_ref(conn: &Connection, repo_id: i64, full_name: &str) -> Result<Option<RefRecord>> {
    let mut stmt = conn.prepare_cached(
        "SELECT r.full_name
              , r.show_name
              , c.commit_hash
              , r.ref_time
           FROM refs AS r
           JOIN commits AS c
             ON c.commit_id = r.commit_id
            AND c.repository_id = r.repository_id
          WHERE r.repository_id = ?1
            AND r.full_name = ?2;",
    )?;
    let record = stmt
        .query_row(params![repo_id, full_name], read_ref)
        .optional()?;
    Ok(record)
}

/// Resolve a full ref name or a commit hash prefix of at least 8 digits.
pub fn resolve_rev(conn: &Connection, repo_id: i64, rev: Rev<'_>) -> Result<String> {
    match rev {
        Rev::Ref(full_name) => get_ref(conn, repo_id, full_name)?
            .map(|r| r.commit_hash)
            .ok_or(QueryError::RevNotFound),
        Rev::Commit(prefix) => match commit_by_prefix(conn, repo_id, prefix) {
            Ok((_, hash)) => Ok(hash),
            Err(QueryError::InvalidHash) => Err(QueryError::RevNotFound),
            Err(err) => Err(err),
        },
    }
}

/// Only published commits: a sync writes commits before it publishes them,
/// and those above `published_commit_id` may still lack their history.
pub(crate) fn commit_by_prefix(
    conn: &Connection,
    repo_id: i64,
    prefix: &str,
) -> Result<(i64, String)> {
    if prefix.len() < 8 || !prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(QueryError::InvalidHash);
    }
    let mut stmt = conn.prepare_cached(
        "SELECT commit_id
              , commit_hash
           FROM commits
          WHERE repository_id = ?1
            AND commit_hash GLOB ?2
            AND commit_id <= (
                SELECT published_commit_id
                  FROM repositories
                 WHERE repository_id = ?1
                )
          LIMIT 2;",
    )?;
    // GLOB uses the BINARY hash index; Git stores hashes in lowercase.
    let mut rows = stmt.query(params![
        repo_id,
        format!("{}*", prefix.to_ascii_lowercase())
    ])?;
    let row = rows.next()?.ok_or(QueryError::RevNotFound)?;
    let commit = (row.get(0)?, row.get(1)?);
    if rows.next()?.is_some() {
        return Err(QueryError::AmbiguousHash);
    }
    Ok(commit)
}

fn read_repository(row: &rusqlite::Row<'_>) -> rusqlite::Result<RepositoryRecord> {
    let head: Option<String> = row.get(3)?;
    let repository = RepositoryRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        path: row.get(2)?,
        head: head.map(|h| h.trim().to_owned()).filter(|h| !h.is_empty()),
        published_commit_id: row.get(4)?,
    };
    Ok(repository)
}

fn read_ref(row: &rusqlite::Row<'_>) -> rusqlite::Result<RefRecord> {
    Ok(RefRecord {
        full_name: row.get(0)?,
        show_name: row.get(1)?,
        commit_hash: row.get(2)?,
        time: row.get(3)?,
    })
}
