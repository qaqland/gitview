use std::fmt::Write as _;
use std::path::Path;
use std::sync::{Once, OnceLock};

use async_trait::async_trait;
use git2::{Delta, DiffFormat, DiffOptions, DiffStatsFormat, ObjectType, Oid, Patch, Repository};
use tokio::sync::Semaphore;

use crate::data::{
    BlobContent, BlobLookup, ChangedFile, CommitDiffView, CommitInfo, EntryKind, GitPort,
    PreviewLookup, RawBlobLookup, ReadmeView, ResolvedRev, TreeData, TreeEntryView, short_hash,
};
use crate::error::DomainError;
use crate::format::utc_time_without_zone;
use crate::url::{decode, path_route};

pub const PREVIEW_LIMIT: usize = 256 * 1024;
pub const BLOB_DISPLAY_LIMIT: usize = 1024 * 1024;
pub const DIFF_MAX_FILES: usize = 100;
pub const DIFF_MAX_LINES: usize = 1000;
pub const DIFF_MAX_LINE_CHARS: usize = 5000;
pub const DIFF_MAX_FILE_BYTES: usize = 1024 * 1024;

/// Bounds heavy CPU / IO work (`commit_diff`, syntax highlighting) so concurrent
/// crawlers cannot saturate Tokio's blocking pool and starve fast `log`/`tree` requests.
pub fn heavy_semaphore() -> &'static Semaphore {
    static SEM: OnceLock<Semaphore> = OnceLock::new();
    SEM.get_or_init(|| {
        let permits = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(2)
            .min(4);
        Semaphore::new(permits)
    })
}

fn init_git2_opts() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Skip recomputing SHA-1 on every object read; repositories are trusted local mirrors.
        git2::opts::strict_hash_verification(false);
    });
}

#[derive(Clone, Default)]
pub struct GitRepository;

impl GitRepository {
    pub fn new() -> Self {
        init_git2_opts();
        Self
    }
}

#[async_trait]
impl GitPort for GitRepository {
    async fn read_tree(
        &self,
        repo_path: String,
        rev: ResolvedRev,
        repo_name: String,
        path: String,
        include_readme: bool,
    ) -> Result<TreeData, DomainError> {
        run("git.read_tree", repo_path, move |repo| {
            let commit = find_commit(repo, &rev.commit_hash)?;
            let tree = tree_at_path(repo, &commit, &path)?;
            let odb = repo.odb()?;
            let mut entries = Vec::new();
            let mut readme_candidate: Option<(u8, String, Oid)> = None;

            for entry in &tree {
                let kind = match entry.kind() {
                    Some(ObjectType::Tree) => EntryKind::Tree,
                    Some(ObjectType::Blob) => EntryKind::Blob,
                    Some(ObjectType::Commit) => EntryKind::Commit,
                    _ => EntryKind::Other,
                };
                let name = entry.name().unwrap_or("?").to_string();
                let size = if kind == EntryKind::Blob {
                    odb.read_header(entry.id())
                        .ok()
                        .map(|(size, _)| size as u64)
                } else {
                    None
                };

                if include_readme && kind == EntryKind::Blob && entry.filemode() != 0o120000 {
                    let rank = match name.to_ascii_lowercase().as_str() {
                        "readme.md" => Some(0),
                        "readme.markdown" => Some(1),
                        "readme" => Some(2),
                        _ => None,
                    };
                    if let Some(rank) = rank {
                        let better = match &readme_candidate {
                            None => true,
                            Some((best_rank, best_name, _)) => {
                                (rank, &name) < (*best_rank, best_name)
                            }
                        };
                        if better {
                            readme_candidate = Some((rank, name.clone(), entry.id()));
                        }
                    }
                }

                entries.push(TreeEntryView {
                    name,
                    mode: format!("{:06o}", entry.filemode()),
                    kind,
                    size,
                });
            }

            entries.sort_by(|a, b| {
                let ak = if a.kind == EntryKind::Tree { 0 } else { 1 };
                let bk = if b.kind == EntryKind::Tree { 0 } else { 1 };
                ak.cmp(&bk).then_with(|| a.name.cmp(&b.name))
            });

            let readme = if let Some((_, name, oid)) = readme_candidate {
                let readme_path = if path.is_empty() {
                    name
                } else {
                    format!("{path}/{name}")
                };
                let (size, _) = odb.read_header(oid)?;
                let html = if size <= PREVIEW_LIMIT {
                    let blob = repo.find_blob(oid)?;
                    render_preview(blob.content(), &repo_name, &rev.input, &readme_path)
                } else {
                    None
                };
                Some(ReadmeView {
                    path: readme_path,
                    html,
                })
            } else {
                None
            };

            Ok(TreeData { entries, readme })
        })
        .await
    }

    async fn path_kind(
        &self,
        repo_path: String,
        hash: String,
        path: String,
    ) -> Result<Option<EntryKind>, DomainError> {
        run("git.path_kind", repo_path, move |repo| {
            let commit = find_commit(repo, &hash)?;
            let tree = commit.tree()?;
            if path.is_empty() {
                return Ok(Some(EntryKind::Tree));
            }
            match tree.get_path(Path::new(&path)) {
                Ok(entry) => Ok(Some(match entry.kind() {
                    Some(ObjectType::Tree) => EntryKind::Tree,
                    Some(ObjectType::Blob) => EntryKind::Blob,
                    Some(ObjectType::Commit) => EntryKind::Commit,
                    _ => EntryKind::Other,
                })),
                Err(error) if error.code() == git2::ErrorCode::NotFound => Ok(None),
                Err(error) => Err(error.into()),
            }
        })
        .await
    }

    async fn read_blob_view(
        &self,
        repo_path: String,
        hash: String,
        path: String,
    ) -> Result<BlobLookup, DomainError> {
        run("git.read_blob", repo_path, move |repo| {
            let commit = find_commit(repo, &hash)?;
            let tree = commit.tree()?;
            if path.is_empty() {
                return Ok(BlobLookup::Tree);
            }
            let entry = tree
                .get_path(Path::new(&path))
                .map_err(|_| DomainError::PathNotFound)?;
            match entry.kind() {
                Some(ObjectType::Tree) => Ok(BlobLookup::Tree),
                Some(ObjectType::Commit) => Ok(BlobLookup::Submodule),
                Some(ObjectType::Blob) => {
                    let (size, _) = repo.odb()?.read_header(entry.id())?;
                    if size > BLOB_DISPLAY_LIMIT {
                        return Ok(BlobLookup::Blob(BlobContent::TooLarge { size }));
                    }
                    let blob = repo.find_blob(entry.id())?;
                    let bytes = blob.content();
                    let content = match std::str::from_utf8(bytes) {
                        Ok(text) if !text.contains('\0') => BlobContent::Text {
                            size: bytes.len(),
                            lines: text.lines().map(ToOwned::to_owned).collect(),
                        },
                        _ => BlobContent::Binary { size: bytes.len() },
                    };
                    Ok(BlobLookup::Blob(content))
                }
                _ => Err(DomainError::PathNotFound),
            }
        })
        .await
    }

    async fn read_preview(
        &self,
        repo_path: String,
        rev: ResolvedRev,
        repo_name: String,
        path: String,
    ) -> Result<PreviewLookup, DomainError> {
        run("git.read_preview", repo_path, move |repo| {
            let commit = find_commit(repo, &rev.commit_hash)?;
            let tree = commit.tree()?;
            if path.is_empty() {
                return Ok(PreviewLookup::Tree);
            }
            let entry = tree
                .get_path(Path::new(&path))
                .map_err(|_| DomainError::PathNotFound)?;
            match entry.kind() {
                Some(ObjectType::Tree) => Ok(PreviewLookup::Tree),
                Some(ObjectType::Commit) => Ok(PreviewLookup::Submodule),
                Some(ObjectType::Blob) => {
                    if !is_preview_path(&path) {
                        return Ok(PreviewLookup::NotPreviewable);
                    }
                    let (size, _) = repo.odb()?.read_header(entry.id())?;
                    if size > PREVIEW_LIMIT {
                        return Ok(PreviewLookup::NotPreviewable);
                    }
                    let blob = repo.find_blob(entry.id())?;
                    match render_preview(blob.content(), &repo_name, &rev.input, &path) {
                        Some(html) => Ok(PreviewLookup::Html {
                            size: blob.content().len(),
                            html,
                        }),
                        None => Ok(PreviewLookup::NotPreviewable),
                    }
                }
                _ => Err(DomainError::PathNotFound),
            }
        })
        .await
    }

    async fn read_raw_blob(
        &self,
        repo_path: String,
        hash: String,
        path: String,
    ) -> Result<RawBlobLookup, DomainError> {
        run("git.read_raw_blob", repo_path, move |repo| {
            let commit = find_commit(repo, &hash)?;
            let tree = commit.tree()?;
            if path.is_empty() {
                return Ok(RawBlobLookup::Tree);
            }
            let entry = tree
                .get_path(Path::new(&path))
                .map_err(|_| DomainError::PathNotFound)?;
            match entry.kind() {
                Some(ObjectType::Tree) => Ok(RawBlobLookup::Tree),
                Some(ObjectType::Commit) => Ok(RawBlobLookup::Submodule),
                Some(ObjectType::Blob) => {
                    let blob = repo.find_blob(entry.id())?;
                    let bytes = blob.content().to_vec();
                    let is_text = !bytes.contains(&0) && std::str::from_utf8(&bytes).is_ok();
                    Ok(RawBlobLookup::Blob { bytes, is_text })
                }
                _ => Err(DomainError::PathNotFound),
            }
        })
        .await
    }

    async fn commit_diff(
        &self,
        repo_path: String,
        hash: String,
    ) -> Result<CommitDiffView, DomainError> {
        let _permit = heavy_semaphore()
            .acquire()
            .await
            .map_err(|_| DomainError::Internal("heavy task semaphore closed".to_string()))?;
        run("git.commit_diff", repo_path, move |repo| {
            let commit = find_commit(repo, &hash)?;
            let commit_info = read_commit_info(&commit)?;
            let tree = commit.tree()?;
            let parent_tree = if commit.parent_count() == 0 {
                None
            } else {
                Some(commit.parent(0)?.tree()?)
            };

            let mut changed_paths = Vec::new();
            let mut files_truncated = false;
            collect_changed_paths(
                repo,
                parent_tree.as_ref(),
                Some(&tree),
                "",
                Some(DIFF_MAX_FILES),
                &mut changed_paths,
                &mut files_truncated,
            )?;

            if changed_paths.is_empty() && !files_truncated {
                return Ok(CommitDiffView {
                    commit: commit_info,
                    files_changed: 0,
                    insertions: 0,
                    deletions: 0,
                    files: Vec::new(),
                    files_truncated: false,
                    lines_truncated: false,
                    truncated: false,
                });
            }

            let mut diff = diff_for_paths(repo, parent_tree.as_ref(), &tree, Some(&changed_paths))?;
            if !files_truncated
                && diff.deltas().len() <= DIFF_MAX_FILES
                && has_add_and_delete(&diff)
            {
                diff.find_similar(None)?;
            }

            let odb = repo.odb()?;
            let mut files = Vec::new();
            let mut remaining = DIFF_MAX_LINES;
            let mut insertions = 0;
            let mut deletions = 0;
            let mut lines_truncated = false;

            for idx in 0..diff.deltas().len() {
                let Some(delta) = diff.get_delta(idx) else {
                    continue;
                };
                let path = delta
                    .new_file()
                    .path()
                    .or_else(|| delta.old_file().path())
                    .and_then(Path::to_str)
                    .unwrap_or("")
                    .to_string();
                let old_path = delta
                    .old_file()
                    .path()
                    .and_then(Path::to_str)
                    .filter(|old| *old != path)
                    .map(ToOwned::to_owned);
                let is_submodule = delta.new_file().mode() == git2::FileMode::Commit
                    || delta.old_file().mode() == git2::FileMode::Commit;
                let status = delta_status(delta.status()).to_string();

                let mut is_binary = delta.flags().is_binary();
                let mut too_large = false;
                let mut additions = 0;
                let mut file_deletions = 0;
                let mut patch_lines = Vec::new();
                let mut file_truncated = false;

                if !is_submodule && !is_binary {
                    let old_size = blob_header_size(&odb, delta.old_file().id());
                    let new_size = blob_header_size(&odb, delta.new_file().id());
                    if old_size > DIFF_MAX_FILE_BYTES || new_size > DIFF_MAX_FILE_BYTES {
                        too_large = true;
                        file_truncated = true;
                    } else if remaining == 0 {
                        file_truncated = true;
                        lines_truncated = true;
                    } else if let Some(mut patch) = Patch::from_diff(&diff, idx)? {
                        if patch.delta().flags().is_binary() {
                            is_binary = true;
                        } else {
                            let (_, adds, dels) = patch.line_stats()?;
                            additions = adds;
                            file_deletions = dels;
                            let buffer = patch.to_buf()?;
                            let text = String::from_utf8_lossy(&buffer);
                            for line in text.lines() {
                                if remaining == 0 {
                                    file_truncated = true;
                                    lines_truncated = true;
                                    break;
                                }
                                let (line_str, line_cut) = truncate_diff_line(line);
                                if line_cut {
                                    file_truncated = true;
                                }
                                patch_lines.push(line_str);
                                remaining -= 1;
                            }
                        }
                    }
                }

                insertions += additions;
                deletions += file_deletions;

                files.push(ChangedFile {
                    path,
                    old_path,
                    status,
                    additions,
                    deletions: file_deletions,
                    is_submodule,
                    is_binary,
                    too_large,
                    patch_lines,
                    truncated: file_truncated,
                });
            }

            let truncated =
                files_truncated || lines_truncated || files.iter().any(|file| file.truncated);
            Ok(CommitDiffView {
                commit: commit_info,
                files_changed: files.len(),
                insertions,
                deletions,
                files,
                files_truncated,
                lines_truncated,
                truncated,
            })
        })
        .await
    }

    async fn commit_diff_raw(
        &self,
        repo_path: String,
        hash: String,
    ) -> Result<String, DomainError> {
        let _permit = heavy_semaphore()
            .acquire()
            .await
            .map_err(|_| DomainError::Internal("heavy task semaphore closed".to_string()))?;
        run("git.commit_diff_raw", repo_path, move |repo| {
            let commit = find_commit(repo, &hash)?;
            let Some(mut diff) = full_diff_for_commit(repo, &commit)? else {
                return Ok(String::new());
            };
            if diff.deltas().len() <= DIFF_MAX_FILES && has_add_and_delete(&diff) {
                diff.find_similar(None)?;
            }
            patch_text(&diff)
        })
        .await
    }

    async fn commit_format_patch(
        &self,
        repo_path: String,
        hash: String,
    ) -> Result<String, DomainError> {
        let _permit = heavy_semaphore()
            .acquire()
            .await
            .map_err(|_| DomainError::Internal("heavy task semaphore closed".to_string()))?;
        run("git.commit_format_patch", repo_path, move |repo| {
            let commit = find_commit(repo, &hash)?;
            let author = commit.author();
            let author_name = author.name().unwrap_or("unknown");
            let author_email = author.email().unwrap_or("");
            let date = rfc2822_time(author.when());
            let raw_message = commit.message().unwrap_or("");
            let (subject, body) = match raw_message.split_once('\n') {
                Some((s, rest)) => (
                    s.trim_end_matches('\r'),
                    rest.trim_start_matches(['\r', '\n']),
                ),
                None => (raw_message.trim_end_matches('\r'), ""),
            };

            let mut out = String::new();
            let _ = writeln!(out, "From {} Mon Sep 17 00:00:00 2001", commit.id());
            let _ = writeln!(out, "From: {author_name} <{author_email}>");
            let _ = writeln!(out, "Date: {date}");
            let _ = writeln!(out, "Subject: [PATCH] {subject}");
            out.push('\n');
            if !body.is_empty() {
                out.push_str(body.trim_end());
                out.push('\n');
            }
            out.push_str("---\n");

            if let Some(mut diff) = full_diff_for_commit(repo, &commit)? {
                if diff.deltas().len() <= DIFF_MAX_FILES && has_add_and_delete(&diff) {
                    diff.find_similar(None)?;
                }
                let stats = diff.stats()?;
                let stat_buf = stats.to_buf(DiffStatsFormat::FULL, 80)?;
                if let Some(stat_str) = stat_buf.as_str() {
                    out.push_str(stat_str);
                }
                out.push('\n');
                out.push_str(&patch_text(&diff)?);
            }

            let _ = writeln!(out, "-- \nGitView {}\n", crate::VERSION);
            Ok(out)
        })
        .await
    }

    async fn read_commits(
        &self,
        repo_path: String,
        hashes: Vec<String>,
    ) -> Result<Vec<CommitInfo>, DomainError> {
        run("git.read_commits", repo_path, move |repo| {
            let mut infos = Vec::new();
            for hash in hashes {
                let commit = find_commit(repo, &hash)?;
                infos.push(read_commit_info(&commit)?);
            }
            Ok(infos)
        })
        .await
    }
}

async fn run<T, F>(operation: &'static str, repo_path: String, f: F) -> Result<T, DomainError>
where
    T: Send + 'static,
    F: FnOnce(&Repository) -> Result<T, DomainError> + Send + 'static,
{
    let _timer = crate::debug_timing::start(operation);
    init_git2_opts();
    tokio::task::spawn_blocking(crate::debug_timing::bind_context(move || {
        let repo = Repository::open(&repo_path).or_else(|_| Repository::open_bare(&repo_path))?;
        f(&repo)
    }))
    .await?
}

fn find_commit<'repo>(
    repo: &'repo Repository,
    hash: &str,
) -> Result<git2::Commit<'repo>, DomainError> {
    let oid = Oid::from_str(hash).map_err(|_| DomainError::RevNotFound)?;
    repo.find_commit(oid).map_err(|_| DomainError::RevNotFound)
}

fn read_commit_info(commit: &git2::Commit<'_>) -> Result<CommitInfo, DomainError> {
    let hash = commit.id().to_string();
    let author = commit.author();
    let time = commit.time().seconds();
    Ok(CommitInfo {
        short_hash: short_hash(&hash),
        hash,
        subject: commit.summary().unwrap_or("(no subject)").to_string(),
        message: commit.message().unwrap_or("").trim_end().to_string(),
        author: author.name().unwrap_or("unknown").to_string(),
        author_email: author.email().unwrap_or("").to_string(),
        time_label: utc_time_without_zone(time),
        authored_at: absolute_time(author.when()),
        parent_hashes: commit.parent_ids().map(|oid| oid.to_string()).collect(),
    })
}

fn tree_at_path<'repo>(
    repo: &'repo Repository,
    commit: &git2::Commit<'repo>,
    path: &str,
) -> Result<git2::Tree<'repo>, DomainError> {
    let tree = commit.tree()?;
    if path.is_empty() {
        return Ok(tree);
    }
    let entry = tree
        .get_path(Path::new(path))
        .map_err(|_| DomainError::PathNotFound)?;
    let object = entry.to_object(repo)?;
    object.peel_to_tree().map_err(|_| DomainError::PathNotFound)
}

fn absolute_time(value: git2::Time) -> String {
    let offset = time::UtcOffset::from_whole_seconds(value.offset_minutes() * 60)
        .unwrap_or(time::UtcOffset::UTC);
    time::OffsetDateTime::from_unix_timestamp(value.seconds())
        .ok()
        .and_then(|date| {
            date.to_offset(offset)
                .format(
                    &time::format_description::parse_borrowed::<2>(
                        "[year]-[month]-[day] [hour]:[minute]:[second] [offset_hour sign:mandatory]:[offset_minute]",
                    )
                    .ok()?,
                )
                .ok()
        })
        .unwrap_or_else(|| "Unknown date".to_string())
}

fn rfc2822_time(value: git2::Time) -> String {
    let offset = time::UtcOffset::from_whole_seconds(value.offset_minutes() * 60)
        .unwrap_or(time::UtcOffset::UTC);
    time::OffsetDateTime::from_unix_timestamp(value.seconds())
        .ok()
        .and_then(|date| {
            date.to_offset(offset)
                .format(&time::format_description::well_known::Rfc2822)
                .ok()
        })
        .unwrap_or_else(|| "Thu, 01 Jan 1970 00:00:00 +0000".to_string())
}

fn blob_header_size(odb: &git2::Odb<'_>, oid: Oid) -> usize {
    if oid.is_zero() {
        return 0;
    }
    odb.read_header(oid).map(|(size, _)| size).unwrap_or(0)
}

fn truncate_diff_line(line: &str) -> (String, bool) {
    if line.len() <= DIFF_MAX_LINE_CHARS {
        return (line.to_string(), false);
    }
    let mut chars = line.char_indices();
    if let Some((byte_idx, _)) = chars.nth(DIFF_MAX_LINE_CHARS) {
        let mut out = String::with_capacity(byte_idx + 24);
        out.push_str(&line[..byte_idx]);
        out.push_str(" ... (line truncated)");
        (out, true)
    } else {
        (line.to_string(), false)
    }
}

/// Walks two trees recursively while pruning identical subtrees by OID in O(1),
/// avoiding libgit2's O(total files) tree-iterator auto-expansion on huge repos.
fn collect_changed_paths(
    repo: &Repository,
    old_tree: Option<&git2::Tree<'_>>,
    new_tree: Option<&git2::Tree<'_>>,
    prefix: &str,
    max_paths: Option<usize>,
    out: &mut Vec<String>,
    truncated: &mut bool,
) -> Result<(), DomainError> {
    if *truncated {
        return Ok(());
    }
    if let (Some(old), Some(new)) = (old_tree, new_tree)
        && old.id() == new.id()
    {
        return Ok(());
    }

    let push_path = |path: String, out: &mut Vec<String>, truncated: &mut bool| -> bool {
        if max_paths.is_some_and(|max| out.len() >= max) {
            *truncated = true;
            return false;
        }
        out.push(path);
        true
    };

    if let Some(new) = new_tree {
        for new_entry in new {
            if *truncated {
                return Ok(());
            }
            let name_bytes = new_entry.name_bytes();
            let Some(name) = new_entry.name() else {
                continue;
            };
            let child_path = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            match old_tree.and_then(|t| t.get_name_bytes(name_bytes)) {
                Some(old_entry) => {
                    if old_entry.id() == new_entry.id()
                        && old_entry.filemode() == new_entry.filemode()
                    {
                        continue;
                    }
                    match (old_entry.kind(), new_entry.kind()) {
                        (Some(ObjectType::Tree), Some(ObjectType::Tree)) => {
                            let old_sub = repo.find_tree(old_entry.id())?;
                            let new_sub = repo.find_tree(new_entry.id())?;
                            collect_changed_paths(
                                repo,
                                Some(&old_sub),
                                Some(&new_sub),
                                &child_path,
                                max_paths,
                                out,
                                truncated,
                            )?;
                        }
                        (Some(ObjectType::Tree), _) => {
                            if !push_path(child_path.clone(), out, truncated) {
                                return Ok(());
                            }
                            let old_sub = repo.find_tree(old_entry.id())?;
                            collect_changed_paths(
                                repo,
                                Some(&old_sub),
                                None,
                                &child_path,
                                max_paths,
                                out,
                                truncated,
                            )?;
                        }
                        (_, Some(ObjectType::Tree)) => {
                            if !push_path(child_path.clone(), out, truncated) {
                                return Ok(());
                            }
                            let new_sub = repo.find_tree(new_entry.id())?;
                            collect_changed_paths(
                                repo,
                                None,
                                Some(&new_sub),
                                &child_path,
                                max_paths,
                                out,
                                truncated,
                            )?;
                        }
                        _ => {
                            if !push_path(child_path, out, truncated) {
                                return Ok(());
                            }
                        }
                    }
                }
                None => {
                    if new_entry.kind() == Some(ObjectType::Tree) {
                        let new_sub = repo.find_tree(new_entry.id())?;
                        collect_changed_paths(
                            repo,
                            None,
                            Some(&new_sub),
                            &child_path,
                            max_paths,
                            out,
                            truncated,
                        )?;
                    } else if !push_path(child_path, out, truncated) {
                        return Ok(());
                    }
                }
            }
        }
    }

    if let Some(old) = old_tree {
        for old_entry in old {
            if *truncated {
                return Ok(());
            }
            let name_bytes = old_entry.name_bytes();
            if new_tree
                .and_then(|t| t.get_name_bytes(name_bytes))
                .is_some()
            {
                continue;
            }
            let Some(name) = old_entry.name() else {
                continue;
            };
            let child_path = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}/{name}")
            };
            if old_entry.kind() == Some(ObjectType::Tree) {
                let old_sub = repo.find_tree(old_entry.id())?;
                collect_changed_paths(
                    repo,
                    Some(&old_sub),
                    None,
                    &child_path,
                    max_paths,
                    out,
                    truncated,
                )?;
            } else if !push_path(child_path, out, truncated) {
                return Ok(());
            }
        }
    }

    Ok(())
}

fn diff_for_paths<'repo>(
    repo: &'repo Repository,
    parent_tree: Option<&git2::Tree<'repo>>,
    tree: &git2::Tree<'repo>,
    paths: Option<&[String]>,
) -> Result<git2::Diff<'repo>, DomainError> {
    let mut opts = DiffOptions::new();
    if let Some(paths) = paths {
        opts.disable_pathspec_match(true);
        for path in paths {
            opts.pathspec(path);
        }
    }
    let diff = repo.diff_tree_to_tree(parent_tree, Some(tree), Some(&mut opts))?;
    Ok(diff)
}

fn full_diff_for_commit<'repo>(
    repo: &'repo Repository,
    commit: &git2::Commit<'repo>,
) -> Result<Option<git2::Diff<'repo>>, DomainError> {
    const FAST_PATH_MAX_FILES: usize = 512;
    let tree = commit.tree()?;
    let parent_tree = if commit.parent_count() == 0 {
        None
    } else {
        Some(commit.parent(0)?.tree()?)
    };
    let mut paths = Vec::new();
    let mut overflow = false;
    collect_changed_paths(
        repo,
        parent_tree.as_ref(),
        Some(&tree),
        "",
        Some(FAST_PATH_MAX_FILES),
        &mut paths,
        &mut overflow,
    )?;
    if paths.is_empty() && !overflow {
        return Ok(None);
    }
    let diff = if overflow {
        diff_for_paths(repo, parent_tree.as_ref(), &tree, None)?
    } else {
        diff_for_paths(repo, parent_tree.as_ref(), &tree, Some(&paths))?
    };
    Ok(Some(diff))
}

fn has_add_and_delete(diff: &git2::Diff<'_>) -> bool {
    let mut has_add = false;
    let mut has_del = false;
    for delta in diff.deltas() {
        match delta.status() {
            Delta::Added => has_add = true,
            Delta::Deleted => has_del = true,
            _ => {}
        }
        if has_add && has_del {
            return true;
        }
    }
    false
}

struct HeadingIds(std::sync::Mutex<comrak::Anchorizer>);

impl comrak::adapters::HeadingAdapter for HeadingIds {
    fn enter(
        &self,
        output: &mut dyn std::fmt::Write,
        heading: &comrak::adapters::HeadingMeta,
        _sourcepos: Option<comrak::nodes::Sourcepos>,
    ) -> std::fmt::Result {
        let mut id = self.0.lock().unwrap().anchorize(&heading.content);
        if id.is_empty() {
            id = "section".to_string();
        }
        write!(output, "<h{} id=\"{}\">", heading.level, id)
    }

    fn exit(
        &self,
        output: &mut dyn std::fmt::Write,
        heading: &comrak::adapters::HeadingMeta,
    ) -> std::fmt::Result {
        write!(output, "</h{}>", heading.level)
    }
}

pub fn is_markdown(path: &str) -> bool {
    path.rsplit_once('.').is_some_and(|(_, ext)| {
        ext.eq_ignore_ascii_case("md") || ext.eq_ignore_ascii_case("markdown")
    })
}

pub fn is_preview_path(path: &str) -> bool {
    is_markdown(path)
        || path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.eq_ignore_ascii_case("README"))
}

pub fn can_preview(bytes: &[u8], path: &str) -> bool {
    is_preview_path(path)
        && bytes.len() <= PREVIEW_LIMIT
        && !bytes.contains(&0)
        && std::str::from_utf8(bytes).is_ok()
}

pub fn render_preview(bytes: &[u8], repo: &str, rev: &str, path: &str) -> Option<String> {
    if !can_preview(bytes, path) {
        return None;
    }
    let text = std::str::from_utf8(bytes).ok()?;
    Some(if is_markdown(path) {
        render_markdown(text, repo, rev, path)
    } else {
        format!("<pre>{}</pre>", html_escape::encode_text(text))
    })
}

pub fn render_markdown(markdown: &str, repo: &str, rev: &str, path: &str) -> String {
    let mut options = comrak::Options::default();
    options.extension.strikethrough = true;
    options.extension.table = true;
    options.extension.autolink = true;
    options.extension.tasklist = true;
    options.extension.footnotes = true;
    options.parse.smart = true;
    // Raw HTML passes through and is sanitized by ammonia below.
    options.render.r#unsafe = true;
    let arena = comrak::Arena::new();
    let root = comrak::parse_document(&arena, markdown, &options);
    // Render soft line breaks as spaces so wrapped lines join in the HTML output.
    for node in root.descendants() {
        let mut data = node.data.borrow_mut();
        if matches!(data.value, comrak::nodes::NodeValue::SoftBreak) {
            data.value = comrak::nodes::NodeValue::Text(" ".into());
        }
    }
    let headings = HeadingIds(std::sync::Mutex::new(comrak::Anchorizer::new()));
    let mut plugins = comrak::options::Plugins::default();
    plugins.render.codefence_syntax_highlighter = Some(crate::highlight::comrak_adapter());
    plugins.render.heading_adapter = Some(&headings);
    let mut rendered = String::new();
    comrak::format_html_with_plugins(root, &options, &mut rendered, &plugins)
        .expect("rendering to a String cannot fail");
    let repo = repo.to_string();
    let rev = rev.to_string();
    let mut base = url::Url::parse("https://repository.invalid/").unwrap();
    base.path_segments_mut().unwrap().extend(path.split('/'));
    let mut cleaner = ammonia::Builder::default();
    cleaner.add_generic_attributes(&["id", "class"]);
    cleaner.id_prefix(Some("readme-"));
    cleaner.attribute_filter(move |element, attribute, value| {
        if !matches!((element, attribute), ("a", "href") | ("img", "src")) {
            return Some(value.into());
        }
        if let Some(fragment) = value.strip_prefix('#') {
            return Some(format!("#readme-{fragment}").into());
        }
        if value.starts_with("//") || url::Url::parse(value).is_ok() {
            return Some(value.into());
        }
        let resolved = base.join(value).ok()?;
        let path = decode(resolved.path())?;
        let target_path = path.trim_matches('/');
        let line_fragment = resolved.fragment().is_some_and(|fragment| {
            fragment
                .strip_prefix('L')
                .is_some_and(|line| !line.is_empty() && line.bytes().all(|b| b.is_ascii_digit()))
        });
        let op = if element == "img" {
            "raw"
        } else if is_preview_path(target_path) && !line_fragment {
            "preview"
        } else {
            "blob"
        };
        // Directory links use the blob route; the blob handler redirects them to tree.
        let mut href = path_route(&repo, op, &rev, target_path);
        if resolved.path() == base.path()
            && element == "a"
            && resolved.fragment().is_some()
            && !line_fragment
        {
            href = String::new();
            href.push_str("#readme-");
            href.push_str(resolved.fragment().unwrap());
        } else if let Some(fragment) = resolved.fragment() {
            href.push('#');
            if element == "a" && is_markdown(&path) && !line_fragment {
                href.push_str("readme-");
            }
            href.push_str(fragment);
        }
        Some(href.into())
    });
    add_external_link_targets(&cleaner.clean(&rendered).to_string())
}

fn add_external_link_targets(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(pos) = rest.find("<a ") {
        out.push_str(&rest[..pos]);
        let tag_start = &rest[pos..];
        let Some(end) = find_tag_end(tag_start) else {
            out.push_str(tag_start);
            return out;
        };
        let tag = &tag_start[..end];
        out.push_str(tag);
        if is_external_anchor_tag(tag) {
            out.push_str(" target=\"_blank\"");
        }
        out.push('>');
        rest = &tag_start[end + 1..];
    }
    out.push_str(rest);
    out
}

fn find_tag_end(tag_start: &str) -> Option<usize> {
    let mut in_quotes = false;
    for (idx, b) in tag_start.bytes().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b'>' if !in_quotes => return Some(idx),
            _ => {}
        }
    }
    None
}

fn is_external_anchor_tag(tag: &str) -> bool {
    let Some(pos) = tag.find(" href=\"") else {
        return false;
    };
    let href = &tag[pos + " href=\"".len()..];
    let Some(end) = href.find('"') else {
        return false;
    };
    let url = &href[..end];
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("//")
}

fn patch_text(diff: &git2::Diff<'_>) -> Result<String, DomainError> {
    let mut out = String::new();
    diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        match line.origin() {
            ' ' | '+' | '-' | '=' | '>' | '<' => out.push(line.origin()),
            _ => {}
        }
        out.push_str(std::str::from_utf8(line.content()).unwrap_or(""));
        true
    })?;
    Ok(out)
}

fn delta_status(status: Delta) -> &'static str {
    match status {
        Delta::Added => "added",
        Delta::Deleted => "deleted",
        Delta::Modified => "modified",
        Delta::Renamed => "renamed",
        Delta::Copied => "copied",
        Delta::Typechange => "typechange",
        Delta::Unreadable => "unreadable",
        Delta::Conflicted => "conflicted",
        Delta::Ignored => "ignored",
        Delta::Untracked => "untracked",
        Delta::Unmodified => "unmodified",
    }
}

#[cfg(test)]
mod tests {
    use super::render_markdown;

    #[test]
    fn readme_links_anchors_and_html_stay_in_their_context() {
        let html = render_markdown(
            "# Usage\n\n[Self](README.md#usage) [Doc](guide.md) [Root](/LICENSE) [Directory](../src/)\n\n![Image](../image.png)\n\nText[^note].\n\n[^note]: A note.\n\n## Usage\n\n<span id=\"content\">Safe anchor</span><a href=\"javascript:alert(1)\">Unsafe link</a><script>alert(1)</script>",
            "repo space",
            "feature:login",
            "docs/README.md",
        );
        assert!(html.contains("href=\"#readme-usage\""));
        assert!(html.contains("id=\"readme-usage-1\""));
        assert!(html.contains("href=\"/repo%20space/-/preview/feature:login/docs/guide.md\""));
        assert!(html.contains("href=\"/repo%20space/-/blob/feature:login/LICENSE\""));
        assert!(html.contains("href=\"/repo%20space/-/blob/feature:login/src\""));
        assert!(html.contains("src=\"/repo%20space/-/raw/feature:login/image.png\""));
        assert!(html.contains("href=\"#readme-fn-note\""));
        assert!(html.contains("id=\"readme-fn-note\""));
        assert!(html.contains("id=\"readme-content\""));
        assert!(!html.contains("id=\"content\""));
        assert!(!html.contains("javascript:"));
        assert!(!html.contains("<script>"));
    }
}
