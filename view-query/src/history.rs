use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::{Connection, QueryError, Result, repository::commit_by_prefix};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HistoryPage {
    pub hashes: Vec<String>,
    /// Full hash of the last returned commit when another page exists.
    pub next_after: Option<String>,
}

/// Walk the first-parent chain, newest first. `after` is exclusive.
pub fn root_log(
    conn: &Connection,
    repo_id: i64,
    start_hash: &str,
    after: Option<&str>,
    limit: usize,
) -> Result<HistoryPage> {
    let fetch_limit = fetch_limit(limit)?;
    if limit == 0 {
        return Ok(HistoryPage::default());
    }
    let (input_id, _) = commit_by_prefix(conn, repo_id, start_hash)?;
    let start_id = match after {
        Some(cursor) => {
            let cursor_id = checked_cursor(conn, repo_id, input_id, cursor)?;
            first_parent(conn, cursor_id)?
        }
        None => Some(input_id),
    };
    let Some(start_id) = start_id else {
        return Ok(HistoryPage::default());
    };
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE history(commit_id, seq) AS (
             SELECT ?1
                  , 0
             UNION ALL
             SELECT a.ancestor_id
                  , h.seq + 1
               FROM history AS h
               JOIN ancestors AS a
                 ON a.commit_id = h.commit_id
                AND a.exponent = 0
              ORDER BY 2
              LIMIT ?2
          )
          SELECT c.commit_hash
               , c.parent_hash
               , a.ancestor_id
            FROM history AS h
            JOIN commits AS c
              ON c.commit_id = h.commit_id
          LEFT JOIN ancestors AS a
              ON a.commit_id = c.commit_id
             AND a.exponent = 0
           ORDER BY h.seq;",
    )?;
    let mut rows = stmt.query(params![start_id, fetch_limit])?;
    let mut hashes = Vec::new();
    while let Some(row) = rows.next()? {
        let parent: Option<String> = row.get(1)?;
        let ancestor: Option<i64> = row.get(2)?;
        if parent.is_some() && ancestor.is_none() {
            return Err(QueryError::IncompleteIndex("missing first parent"));
        }
        hashes.push(row.get(0)?);
    }
    Ok(page(hashes, limit))
}

/// Select indexed changes to a repository-relative name (without a trailing slash).
/// A change includes deletion: the entry need not exist at the resulting commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogPath<'a> {
    /// Changes to either kind, including transitions, as in `git log -- name`.
    ByName(&'a str),
    /// Changes to the file entry only.
    Blob(&'a str),
    /// Changes to the directory or its contents only.
    Tree(&'a str),
}

/// Walk the selected changes on the first-parent chain, newest first.
/// `after` is exclusive and must belong to the selected history. Use
/// [`root_log`] for an unfiltered history, not an empty path.
pub fn path_log(
    conn: &Connection,
    repo_id: i64,
    start_hash: &str,
    target: LogPath<'_>,
    after: Option<&str>,
    limit: usize,
) -> Result<HistoryPage> {
    let (path, blob, tree) = match target {
        LogPath::ByName(path) => (path, true, true),
        LogPath::Blob(path) => (path, true, false),
        LogPath::Tree(path) => (path, false, true),
    };
    if path.is_empty() || path.ends_with('/') {
        return Err(QueryError::InvalidLogPath);
    }
    let fetch_limit = fetch_limit(limit)?;
    if limit == 0 {
        return Ok(HistoryPage::default());
    }
    let (input_id, _) = commit_by_prefix(conn, repo_id, start_hash)?;
    let mut path_ids = Vec::with_capacity(2);
    if blob {
        path_ids.extend(path_id(conn, path)?);
    }
    if tree {
        path_ids.extend(path_id(conn, &format!("{path}/"))?);
    }

    let cursor = match after {
        Some(cursor) => {
            let cursor_id = checked_cursor(conn, repo_id, input_id, cursor)?;
            let mut on_chain = false;
            for &path_id in &path_ids {
                on_chain |= change_last(conn, cursor_id, path_id)?.is_some();
            }
            if !on_chain {
                return Err(QueryError::InvalidCursor);
            }
            Some(cursor_id)
        }
        None => None,
    };

    let mut commits = Vec::new();
    for &path_id in &path_ids {
        let start_id = match cursor {
            // On this chain: continue from the recorded previous change.
            Some(cursor_id) => match change_last(conn, cursor_id, path_id)? {
                Some(last) => (last != cursor_id).then_some(last),
                None => match first_parent(conn, cursor_id)? {
                    Some(parent) => find_path_start(conn, repo_id, path_id, parent)?,
                    None => None,
                },
            },
            None => find_path_start(conn, repo_id, path_id, input_id)?,
        };
        if let Some(start_id) = start_id {
            commits.extend(walk_path_chain(conn, start_id, path_id, fetch_limit)?);
        }
    }
    // Every chain is newest first along one first-parent line, so depth orders
    // them; a commit touching both the file and the directory appears twice.
    if path_ids.len() > 1 {
        commits.sort_by_key(|a| std::cmp::Reverse(a.0));
        commits.dedup_by(|a, b| a.1 == b.1);
    }
    let hashes = commits.into_iter().map(|(_, hash)| hash).collect();
    Ok(page(hashes, limit))
}

fn path_id(conn: &Connection, path: &str) -> Result<Option<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT path_id
           FROM paths
          WHERE hash = ?1;",
    )?;
    let digest = Sha256::digest(path.as_bytes());
    let id = stmt
        .query_row([&digest[..16]], |row| row.get(0))
        .optional()?;
    Ok(id)
}

/// `None` when `commit_id` did not touch `path_id`.
fn change_last(conn: &Connection, commit_id: i64, path_id: i64) -> Result<Option<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT last_commit_id
           FROM changes
          WHERE commit_id = ?1
            AND path_id = ?2;",
    )?;
    let last: Option<Option<i64>> = stmt
        .query_row(params![commit_id, path_id], |row| row.get(0))
        .optional()?;
    match last {
        Some(Some(last)) => Ok(Some(last)),
        Some(None) => Err(QueryError::IncompleteIndex("path chain not backfilled")),
        None => Ok(None),
    }
}

/// Up to `fetch_limit` `(first_depth, hash)` pairs starting at `start_id`.
fn walk_path_chain(
    conn: &Connection,
    start_id: i64,
    path_id: i64,
    fetch_limit: i64,
) -> Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare_cached(
        "WITH RECURSIVE history(commit_id, seq) AS (
             SELECT ?1
                  , 0
             UNION ALL
             SELECT cg.last_commit_id
                  , h.seq + 1
               FROM history AS h
               JOIN changes AS cg
                 ON cg.commit_id = h.commit_id
                AND cg.path_id = ?2
              WHERE cg.last_commit_id != h.commit_id
              ORDER BY 2
              LIMIT ?3
          )
          SELECT c.first_depth
               , c.commit_hash
               , cg.last_commit_id
            FROM history AS h
            JOIN commits AS c
              ON c.commit_id = h.commit_id
          LEFT JOIN changes AS cg
              ON cg.commit_id = h.commit_id
             AND cg.path_id = ?2
           ORDER BY h.seq;",
    )?;
    let mut rows = stmt.query(params![start_id, path_id, fetch_limit])?;
    let mut commits = Vec::new();
    while let Some(row) = rows.next()? {
        let depth: Option<i64> = row.get(0)?;
        let last: Option<i64> = row.get(2)?;
        let (Some(depth), Some(_)) = (depth, last) else {
            return Err(QueryError::IncompleteIndex("path chain not backfilled"));
        };
        commits.push((depth, row.get(1)?));
    }
    Ok(commits)
}

fn fetch_limit(limit: usize) -> Result<i64> {
    i64::try_from(limit)
        .ok()
        .and_then(|n| n.checked_add(1))
        .ok_or(QueryError::InvalidLimit)
}

fn page(mut hashes: Vec<String>, limit: usize) -> HistoryPage {
    let next_after = (hashes.len() > limit).then(|| hashes[limit - 1].clone());
    hashes.truncate(limit);
    HistoryPage { hashes, next_after }
}

fn first_parent(conn: &Connection, commit_id: i64) -> Result<Option<i64>> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.parent_hash
              , a.ancestor_id
           FROM commits AS c
          LEFT JOIN ancestors AS a
             ON a.commit_id = c.commit_id
            AND a.exponent = 0
          WHERE c.commit_id = ?1;",
    )?;
    let (hash, id): (Option<String>, Option<i64>) =
        stmt.query_row([commit_id], |row| Ok((row.get(0)?, row.get(1)?)))?;
    if hash.is_some() && id.is_none() {
        return Err(QueryError::IncompleteIndex("missing first parent"));
    }
    Ok(id)
}

fn depth(conn: &Connection, commit_id: i64) -> Result<i64> {
    let mut stmt = conn.prepare_cached(
        "SELECT first_depth
           FROM commits
          WHERE commit_id = ?1;",
    )?;
    let depth: Option<i64> = stmt.query_row([commit_id], |row| row.get(0))?;
    depth
        .filter(|n| *n >= 0)
        .ok_or(QueryError::IncompleteIndex("missing first-parent depth"))
}

/// Jump from `current` (at `current_depth`) up the first-parent chain to
/// `target_depth` using depth-aligned jumps stored in `ancestors`
/// (commit at depth `d` stores exponents `0..=d.trailing_zeros()`).
fn jump_to_depth<'conn>(
    conn: &'conn Connection,
    stmt: &mut Option<rusqlite::CachedStatement<'conn>>,
    mut current: i64,
    mut current_depth: i64,
    target_depth: i64,
) -> Result<i64> {
    if target_depth < 0 || current_depth < target_depth {
        return Err(QueryError::IncompleteIndex("invalid first-parent depth"));
    }
    if current_depth == target_depth {
        return Ok(current);
    }
    let stmt = match stmt {
        Some(stmt) => stmt,
        None => stmt.insert(conn.prepare_cached(
            "SELECT ancestor_id
               FROM ancestors
              WHERE commit_id = ?1
                AND exponent = ?2;",
        )?),
    };
    while current_depth > target_depth {
        let delta = (current_depth - target_depth) as u64;
        let max_stored = (current_depth as u64).trailing_zeros();
        let max_step = 63 - delta.leading_zeros();
        let exponent = max_stored.min(max_step);
        current = stmt
            .query_row(params![current, i64::from(exponent)], |row| row.get(0))
            .optional()?
            .ok_or(QueryError::IncompleteIndex("missing ancestor jump"))?;
        current_depth -= 1i64 << exponent;
    }
    Ok(current)
}

fn is_first_parent_ancestor(conn: &Connection, candidate: i64, input: i64) -> Result<bool> {
    if candidate == input {
        return Ok(true);
    }
    let da = depth(conn, candidate)?;
    let db = depth(conn, input)?;
    if da > db {
        return Ok(false);
    }
    let current = jump_to_depth(conn, &mut None, input, db, da)?;
    Ok(current == candidate)
}

fn checked_cursor(conn: &Connection, repo_id: i64, input: i64, cursor: &str) -> Result<i64> {
    let (id, _) = commit_by_prefix(conn, repo_id, cursor)?;
    if !is_first_parent_ancestor(conn, id, input)? {
        return Err(QueryError::InvalidCursor);
    }
    Ok(id)
}

/// The newest commit at or below `input` on its first-parent chain that touched
/// `path_id`. Candidates come deepest first, so the first one on the chain is the
/// answer; since candidate depths are non-increasing, we walk `input` monotonically
/// downward through `ancestors`.
fn find_path_start(
    conn: &Connection,
    repo_id: i64,
    path_id: i64,
    input: i64,
) -> Result<Option<i64>> {
    let input_depth = depth(conn, input)?;
    // `changes.first_depth` is copied from `commits` by the backfill; NULL rows
    // (not backfilled) are excluded by the comparison.
    let mut candidates = conn.prepare_cached(
        "SELECT commit_id
              , first_depth
           FROM changes
          WHERE path_id = ?1
            AND repository_id = ?2
            AND first_depth <= ?3
          ORDER BY first_depth DESC;",
    )?;
    let mut jump = None;
    let mut walk_id = input;
    let mut walk_depth = input_depth;
    let mut rows = candidates.query(params![path_id, repo_id, input_depth])?;
    while let Some(row) = rows.next()? {
        let candidate: i64 = row.get(0)?;
        let candidate_depth: i64 = row.get(1)?;
        // The first-parent commit at `candidate_depth` is unique, so `candidate`
        // is on the chain iff jumping down to `candidate_depth` lands on it.
        walk_id = jump_to_depth(conn, &mut jump, walk_id, walk_depth, candidate_depth)?;
        walk_depth = candidate_depth;
        if walk_id == candidate {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}
