use std::io::Write as _;
use std::path::Path;
use std::sync::Once;

use async_trait::async_trait;
use git2::{
    Delta, DiffFormat, DiffLineType, DiffOptions, DiffStatsFormat, ObjectType, Oid, Patch,
    Repository,
};

use crate::data::{
    BlobContent, BlobLookup, ChangedFile, CommitDiffView, CommitInfo, DiffLineKind, DiffLineStats,
    DiffTruncation, EntryKind, FileDiffNotice, GitPort, LineStats, PatchLine, PreviewLookup,
    RawBlobLookup, ReadmeView, ResolvedRev, TreeData, TreeEntryView, short_hash,
};
use crate::error::DomainError;
use crate::format::utc_time_without_zone;
use crate::markdown::{PREVIEW_LIMIT, can_preview, is_preview_path, render_preview};

pub const BLOB_DISPLAY_LIMIT: usize = 1024 * 1024;
pub const DIFF_MAX_FILES: usize = 100;
pub const DIFF_MAX_LINES: usize = 3000;
pub const DIFF_MAX_FILE_LINES: usize = 800;
pub const DIFF_MAX_LINE_CHARS: usize = 5000;
pub const DIFF_MAX_FILE_BYTES: usize = 1024 * 1024;
pub const DIFF_MAX_STATS_BYTES: usize = 32 * 1024 * 1024;
pub const DIFF_MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug)]
struct DiffLimits {
    max_files: usize,
    max_lines: usize,
    max_file_lines: usize,
    max_line_chars: usize,
    max_file_bytes: usize,
    max_stats_bytes: usize,
}

impl DiffLimits {
    const DEFAULT: Self = Self {
        max_files: DIFF_MAX_FILES,
        max_lines: DIFF_MAX_LINES,
        max_file_lines: DIFF_MAX_FILE_LINES,
        max_line_chars: DIFF_MAX_LINE_CHARS,
        max_file_bytes: DIFF_MAX_FILE_BYTES,
        max_stats_bytes: DIFF_MAX_STATS_BYTES,
    };
}

fn init_git2_opts() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        // Skip recomputing object hashes on every read; repositories are trusted local mirrors.
        // SAFETY: Every libgit2 call in this crate goes through `init_git2_opts()` first;
        // `Once` runs this once before any ODB read and serializes concurrent callers.
        unsafe { git2::opts::strict_hash_verification(false) };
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
        let commit_hash = rev.commit_hash;
        let (entries, readme_source) = run("git.read_tree", repo_path, move |repo| {
            let commit = find_commit(repo, &commit_hash)?;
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

            let readme_source = if let Some((_, name, oid)) = readme_candidate {
                let readme_path = if path.is_empty() {
                    name
                } else {
                    format!("{path}/{name}")
                };
                let (size, _) = odb.read_header(oid)?;
                let bytes = if size <= PREVIEW_LIMIT {
                    let blob = repo.find_blob(oid)?;
                    let content = blob.content();
                    can_preview(content, &readme_path).then(|| content.to_vec())
                } else {
                    None
                };
                Some((readme_path, bytes))
            } else {
                None
            };

            Ok((entries, readme_source))
        })
        .await?;

        let readme = match readme_source {
            Some((readme_path, Some(bytes))) => {
                let path_for_render = readme_path.clone();
                let rev_input = rev.rev.to_string();
                let html = crate::runtime::spawn_cpu("render.markdown", move || {
                    render_preview(&bytes, &repo_name, &rev_input, &path_for_render)
                })
                .await?;
                Some(ReadmeView {
                    path: readme_path,
                    html,
                })
            }
            Some((readme_path, None)) => Some(ReadmeView {
                path: readme_path,
                html: None,
            }),
            None => None,
        };

        Ok(TreeData { entries, readme })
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
        enum PreviewSource {
            Tree,
            Submodule,
            NotPreviewable,
            Bytes(Vec<u8>),
        }

        let commit_hash = rev.commit_hash;
        let path_for_git = path.clone();
        let source = run("git.read_preview", repo_path, move |repo| {
            let commit = find_commit(repo, &commit_hash)?;
            let tree = commit.tree()?;
            if path_for_git.is_empty() {
                return Ok(PreviewSource::Tree);
            }
            let entry = tree
                .get_path(Path::new(&path_for_git))
                .map_err(|_| DomainError::PathNotFound)?;
            match entry.kind() {
                Some(ObjectType::Tree) => Ok(PreviewSource::Tree),
                Some(ObjectType::Commit) => Ok(PreviewSource::Submodule),
                Some(ObjectType::Blob) => {
                    if !is_preview_path(&path_for_git) {
                        return Ok(PreviewSource::NotPreviewable);
                    }
                    let (size, _) = repo.odb()?.read_header(entry.id())?;
                    if size > PREVIEW_LIMIT {
                        return Ok(PreviewSource::NotPreviewable);
                    }
                    let blob = repo.find_blob(entry.id())?;
                    let content = blob.content();
                    if can_preview(content, &path_for_git) {
                        Ok(PreviewSource::Bytes(content.to_vec()))
                    } else {
                        Ok(PreviewSource::NotPreviewable)
                    }
                }
                _ => Err(DomainError::PathNotFound),
            }
        })
        .await?;

        match source {
            PreviewSource::Tree => Ok(PreviewLookup::Tree),
            PreviewSource::Submodule => Ok(PreviewLookup::Submodule),
            PreviewSource::NotPreviewable => Ok(PreviewLookup::NotPreviewable),
            PreviewSource::Bytes(bytes) => {
                let size = bytes.len();
                let rev_input = rev.rev.to_string();
                let html = crate::runtime::spawn_cpu("render.markdown", move || {
                    render_preview(&bytes, &repo_name, &rev_input, &path)
                })
                .await?;
                match html {
                    Some(html) => Ok(PreviewLookup::Html { size, html }),
                    None => Ok(PreviewLookup::NotPreviewable),
                }
            }
        }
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
        run_cpu("git.commit_diff", repo_path, move |repo| {
            build_commit_diff(repo, &hash, DiffLimits::DEFAULT)
        })
        .await
    }

    async fn commit_diff_raw(
        &self,
        repo_path: String,
        hash: String,
    ) -> Result<Vec<u8>, DomainError> {
        run_cpu("git.commit_diff_raw", repo_path, move |repo| {
            build_commit_diff_raw(repo, &hash)
        })
        .await
    }

    async fn commit_format_patch(
        &self,
        repo_path: String,
        hash: String,
    ) -> Result<Vec<u8>, DomainError> {
        run_cpu("git.commit_format_patch", repo_path, move |repo| {
            build_commit_format_patch(repo, &hash)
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

fn open_repository(repo_path: &str) -> Result<Repository, git2::Error> {
    let _timer = crate::timing::start("git.open");
    Repository::open_bare(repo_path)
}

async fn run<T, F>(operation: &'static str, repo_path: String, f: F) -> Result<T, DomainError>
where
    T: Send + 'static,
    F: FnOnce(&Repository) -> Result<T, DomainError> + Send + 'static,
{
    init_git2_opts();
    crate::runtime::spawn_blocking_io(operation, move || {
        let repo = open_repository(&repo_path)?;
        f(&repo)
    })
    .await?
}

async fn run_cpu<T, F>(operation: &'static str, repo_path: String, f: F) -> Result<T, DomainError>
where
    T: Send + 'static,
    F: FnOnce(&Repository) -> Result<T, DomainError> + Send + 'static,
{
    init_git2_opts();
    crate::runtime::spawn_cpu(operation, move || {
        let repo = open_repository(&repo_path)?;
        f(&repo)
    })
    .await?
}

fn find_commit<'repo>(
    repo: &'repo Repository,
    hash: &str,
) -> Result<git2::Commit<'repo>, DomainError> {
    let oid =
        Oid::from_str_ext(hash, repo.object_format()).map_err(|_| DomainError::RevNotFound)?;
    repo.find_commit(oid).map_err(|_| DomainError::RevNotFound)
}

fn read_commit_info(commit: &git2::Commit<'_>) -> Result<CommitInfo, DomainError> {
    let hash = commit.id().to_string();
    let author = commit.author();
    let time = commit.time().seconds();
    Ok(CommitInfo {
        short_hash: short_hash(&hash),
        hash,
        subject: commit
            .summary()
            .ok()
            .flatten()
            .unwrap_or("(no subject)")
            .to_string(),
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

fn build_commit_diff(
    repo: &Repository,
    hash: &str,
    limits: DiffLimits,
) -> Result<CommitDiffView, DomainError> {
    let commit = find_commit(repo, hash)?;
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
        b"",
        Some(limits.max_files),
        &mut changed_paths,
        &mut files_truncated,
    )?;

    if changed_paths.is_empty() && !files_truncated {
        return Ok(CommitDiffView {
            commit: commit_info,
            files_changed: 0,
            line_stats: DiffLineStats::Complete(LineStats {
                additions: 0,
                deletions: 0,
            }),
            files: Vec::new(),
            truncations: Vec::new(),
        });
    }

    let mut diff = diff_for_paths(repo, parent_tree.as_ref(), &tree, Some(&changed_paths))?;
    if !files_truncated && diff.deltas().len() <= limits.max_files && has_add_and_delete(&diff) {
        diff.find_similar(None)?;
    }

    let odb = repo.odb()?;
    let delta_count = diff.deltas().len();
    let single_file_commit = delta_count == 1 && !files_truncated;
    let mut files = Vec::with_capacity(delta_count);
    let mut remaining = limits.max_lines;
    let mut page_budget_exhausted = false;
    let mut rendered_lines = 0;
    let mut omitted_by_page_limit = 0;
    let mut omitted_by_file_limit = 0;
    let mut stats_bytes = 0usize;
    let mut insertions = 0;
    let mut deletions = 0;
    let mut has_line_stats = false;
    let mut stats_incomplete = files_truncated;
    let mut lines_truncated = false;
    let mut has_too_large = false;
    let mut stats_limit_hit = false;
    let mut lines_shortened = false;

    for idx in 0..delta_count {
        let Some(delta) = diff.get_delta(idx) else {
            continue;
        };
        let new_bytes = delta.new_file().path_bytes();
        let old_bytes = delta.old_file().path_bytes();
        let path_bytes = new_bytes.or(old_bytes).unwrap_or_default();
        let path = String::from_utf8_lossy(path_bytes).into_owned();
        let old_path = old_bytes
            .filter(|old| *old != path_bytes)
            .map(|old| String::from_utf8_lossy(old).into_owned());
        let target_bytes = if delta.status() == Delta::Deleted {
            old_bytes.unwrap_or(path_bytes)
        } else {
            path_bytes
        };
        let path_utf8 = std::str::from_utf8(target_bytes).is_ok();
        let is_submodule = delta.new_file().mode() == git2::FileMode::Commit
            || delta.old_file().mode() == git2::FileMode::Commit;
        let status = delta_status(delta.status()).to_string();

        let mut is_binary = delta.flags().is_binary();
        let mut notice = (!is_submodule && is_binary).then_some(FileDiffNotice::Binary);
        let mut line_stats = None;
        let mut patch_lines = Vec::new();

        if !is_submodule && !is_binary {
            let old_size = blob_header_size(&odb, delta.old_file().id());
            let new_size = blob_header_size(&odb, delta.new_file().id());
            let file_bytes = old_size.saturating_add(new_size);
            if old_size > limits.max_file_bytes || new_size > limits.max_file_bytes {
                notice = Some(FileDiffNotice::TooLarge(limits.max_file_bytes));
                has_too_large = true;
            } else if stats_bytes.saturating_add(file_bytes) > limits.max_stats_bytes {
                notice = Some(FileDiffNotice::StatsSize(limits.max_stats_bytes));
                stats_limit_hit = true;
            } else {
                stats_bytes = stats_bytes.saturating_add(file_bytes);
                if let Some(mut patch) = Patch::from_diff(&diff, idx)? {
                    if patch.delta().flags().is_binary() {
                        is_binary = true;
                        notice = Some(FileDiffNotice::Binary);
                    } else {
                        let (_, adds, dels) = patch.line_stats()?;
                        line_stats = Some(LineStats {
                            additions: adds,
                            deletions: dels,
                        });
                        let (header_lines, total_lines) = patch_total_lines(&mut patch)?;
                        if !single_file_commit && total_lines > limits.max_file_lines {
                            notice = Some(FileDiffNotice::TooManyLines {
                                lines: total_lines,
                                limit: limits.max_file_lines,
                            });
                            omitted_by_file_limit += 1;
                        } else if page_budget_exhausted {
                            notice = Some(FileDiffNotice::Omitted);
                            omitted_by_page_limit += 1;
                        } else if total_lines <= remaining {
                            let (lines, cut) = collect_patch_lines(
                                &mut patch,
                                total_lines,
                                limits.max_line_chars,
                            )?;
                            remaining -= lines.len();
                            rendered_lines += lines.len();
                            patch_lines = lines;
                            if cut {
                                notice = Some(FileDiffNotice::LineShortened);
                                lines_shortened = true;
                            }
                        } else if single_file_commit {
                            let budget = hunk_boundary_budget(&patch, header_lines, remaining)?;
                            let (lines, cut) =
                                collect_patch_lines(&mut patch, budget, limits.max_line_chars)?;
                            let shown = lines.len();
                            remaining = remaining.saturating_sub(shown);
                            rendered_lines += shown;
                            patch_lines = lines;
                            lines_truncated = true;
                            if cut {
                                lines_shortened = true;
                            }
                            notice = Some(FileDiffNotice::Truncated {
                                shown,
                                total: total_lines,
                            });
                        } else {
                            page_budget_exhausted = true;
                            lines_truncated = true;
                            omitted_by_page_limit += 1;
                            notice = Some(FileDiffNotice::Omitted);
                        }
                    }
                }
            }
        }

        if let Some(stats) = line_stats {
            has_line_stats = true;
            insertions += stats.additions;
            deletions += stats.deletions;
        } else if !is_submodule && !is_binary {
            stats_incomplete = true;
        }

        files.push(ChangedFile {
            path,
            old_path,
            path_utf8,
            status,
            line_stats,
            is_submodule,
            patch_lines,
            notice,
        });
    }

    let totals = LineStats {
        additions: insertions,
        deletions,
    };
    let line_stats = if !stats_incomplete {
        DiffLineStats::Complete(totals)
    } else if has_line_stats {
        DiffLineStats::Partial(totals)
    } else {
        DiffLineStats::Unknown
    };
    let mut truncations = Vec::new();
    if files_truncated {
        truncations.push(DiffTruncation::Files {
            limit: limits.max_files,
        });
    }
    if lines_truncated {
        if omitted_by_page_limit > 0 {
            truncations.push(DiffTruncation::PageLines {
                shown: rendered_lines,
                limit: limits.max_lines,
                omitted_files: omitted_by_page_limit,
            });
        } else {
            truncations.push(DiffTruncation::SingleFileLines {
                shown: rendered_lines,
                limit: limits.max_lines,
            });
        }
    }
    if omitted_by_file_limit > 0 {
        truncations.push(DiffTruncation::FileLines {
            omitted_files: omitted_by_file_limit,
            limit: limits.max_file_lines,
        });
    }
    if has_too_large {
        truncations.push(DiffTruncation::FileSize {
            limit: limits.max_file_bytes,
        });
    }
    if stats_limit_hit {
        truncations.push(DiffTruncation::StatsSize {
            limit: limits.max_stats_bytes,
        });
    }
    if lines_shortened {
        truncations.push(DiffTruncation::LineLength {
            limit: limits.max_line_chars,
        });
    }
    Ok(CommitDiffView {
        commit: commit_info,
        files_changed: files.len(),
        line_stats,
        files,
        truncations,
    })
}

fn count_patch_header_lines(patch: &mut Patch<'_>) -> Result<usize, git2::Error> {
    let mut header_lines = 0;
    let res = patch.print(&mut |_delta, _hunk, line| {
        if line.origin() != 'F' {
            return false;
        }
        let text = String::from_utf8_lossy(line.content());
        header_lines += text.lines().count();
        true
    });
    match res {
        Ok(()) => Ok(header_lines),
        Err(err) if err.code() == git2::ErrorCode::User => Ok(header_lines),
        Err(err) => Err(err),
    }
}

fn patch_total_lines(patch: &mut Patch<'_>) -> Result<(usize, usize), git2::Error> {
    let header_lines = count_patch_header_lines(patch)?;
    let mut total = header_lines;
    for hunk_idx in 0..patch.num_hunks() {
        total += 1 + patch.num_lines_in_hunk(hunk_idx)?;
    }
    Ok((header_lines, total))
}

fn hunk_boundary_budget(
    patch: &Patch<'_>,
    header_lines: usize,
    limit: usize,
) -> Result<usize, git2::Error> {
    let mut used = header_lines;
    let mut full_hunks = 0;
    for hunk_idx in 0..patch.num_hunks() {
        let hunk_lines = 1 + patch.num_lines_in_hunk(hunk_idx)?;
        if used + hunk_lines <= limit {
            used += hunk_lines;
            full_hunks += 1;
        } else {
            break;
        }
    }
    if full_hunks > 0 { Ok(used) } else { Ok(limit) }
}

fn collect_patch_lines(
    patch: &mut Patch<'_>,
    max_lines: usize,
    max_line_chars: usize,
) -> Result<(Vec<PatchLine>, bool), git2::Error> {
    let mut lines = Vec::new();
    let mut shortened = false;

    let res = patch.print(&mut |_delta, _hunk, line| {
        if lines.len() >= max_lines {
            return false;
        }
        let raw = String::from_utf8_lossy(line.content());
        match line.origin() {
            'F' => {
                for header_line in raw.lines() {
                    if lines.len() >= max_lines {
                        return false;
                    }
                    let (text, cut) = truncate_diff_line(header_line, max_line_chars);
                    shortened |= cut;
                    lines.push(PatchLine {
                        kind: DiffLineKind::Header,
                        text,
                    });
                }
            }
            'H' => {
                let hunk = raw.trim_end_matches(['\r', '\n']);
                let (text, cut) = truncate_diff_line(hunk, max_line_chars);
                shortened |= cut;
                lines.push(PatchLine {
                    kind: DiffLineKind::Hunk,
                    text,
                });
            }
            origin @ (' ' | '+' | '-') => {
                let body = raw.strip_suffix('\n').unwrap_or(&raw);
                let body = body.strip_suffix('\r').unwrap_or(body);
                let mut prefixed = String::with_capacity(1 + body.len());
                prefixed.push(origin);
                prefixed.push_str(body);
                let (text, cut) = truncate_diff_line(&prefixed, max_line_chars);
                shortened |= cut;
                let kind = match origin {
                    '+' => DiffLineKind::Add,
                    '-' => DiffLineKind::Del,
                    _ => DiffLineKind::Context,
                };
                lines.push(PatchLine { kind, text });
            }
            '=' | '>' | '<' => {
                let note = raw.trim_matches(['\r', '\n']);
                let (text, cut) = truncate_diff_line(note, max_line_chars);
                shortened |= cut;
                lines.push(PatchLine {
                    kind: DiffLineKind::Context,
                    text,
                });
            }
            _ => {
                let body = raw.trim_end_matches(['\r', '\n']);
                if !body.is_empty() {
                    let (text, cut) = truncate_diff_line(body, max_line_chars);
                    shortened |= cut;
                    lines.push(PatchLine {
                        kind: DiffLineKind::Header,
                        text,
                    });
                }
            }
        }
        lines.len() < max_lines
    });

    match res {
        Ok(()) => Ok((lines, shortened)),
        Err(err) if err.code() == git2::ErrorCode::User => Ok((lines, shortened)),
        Err(err) => Err(err),
    }
}

fn truncate_diff_line(line: &str, max_chars: usize) -> (String, bool) {
    if line.len() <= max_chars {
        return (line.to_string(), false);
    }
    let mut chars = line.char_indices();
    if let Some((byte_idx, _)) = chars.nth(max_chars) {
        let mut out = String::with_capacity(byte_idx + 24);
        out.push_str(&line[..byte_idx]);
        out.push_str(" ... (line truncated)");
        (out, true)
    } else {
        (line.to_string(), false)
    }
}

fn join_path_bytes(prefix: &[u8], name: &[u8]) -> Vec<u8> {
    if prefix.is_empty() {
        name.to_vec()
    } else {
        let mut path = Vec::with_capacity(prefix.len() + 1 + name.len());
        path.extend_from_slice(prefix);
        path.push(b'/');
        path.extend_from_slice(name);
        path
    }
}

/// Walks two trees recursively while pruning identical subtrees by OID in O(1),
/// avoiding libgit2's O(total files) tree-iterator auto-expansion on huge repos.
fn collect_changed_paths(
    repo: &Repository,
    old_tree: Option<&git2::Tree<'_>>,
    new_tree: Option<&git2::Tree<'_>>,
    prefix: &[u8],
    max_paths: Option<usize>,
    out: &mut Vec<Vec<u8>>,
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

    let push_path = |path: Vec<u8>, out: &mut Vec<Vec<u8>>, truncated: &mut bool| -> bool {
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
            let child_path = join_path_bytes(prefix, name_bytes);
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
            let child_path = join_path_bytes(prefix, name_bytes);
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
    paths: Option<&[Vec<u8>]>,
) -> Result<git2::Diff<'repo>, DomainError> {
    let mut opts = DiffOptions::new();
    if let Some(paths) = paths {
        opts.disable_pathspec_match(true);
        for path in paths {
            opts.pathspec(path.as_slice())?;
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
        b"",
        Some(FAST_PATH_MAX_FILES),
        &mut paths,
        &mut overflow,
    )?;
    if paths.is_empty() && !overflow {
        return Ok(None);
    }
    let mut diff = if overflow {
        diff_for_paths(repo, parent_tree.as_ref(), &tree, None)?
    } else {
        diff_for_paths(repo, parent_tree.as_ref(), &tree, Some(&paths))?
    };
    if diff.deltas().len() <= DIFF_MAX_FILES && has_add_and_delete(&diff) {
        diff.find_similar(None)?;
    }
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

fn split_commit_message(raw: &[u8]) -> (Vec<u8>, &[u8]) {
    let mut rest = raw;
    let mut subject = Vec::new();
    while !rest.is_empty() {
        let (line, tail) = match rest.iter().position(|&b| b == b'\n') {
            Some(idx) => (&rest[..idx], &rest[idx + 1..]),
            None => (rest, &[][..]),
        };
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line.is_empty() {
            if !subject.is_empty() {
                rest = tail;
                break;
            }
            rest = tail;
            continue;
        }
        if !subject.is_empty() {
            subject.push(b' ');
        }
        subject.extend_from_slice(line);
        rest = tail;
    }
    let start = rest
        .iter()
        .position(|b| !matches!(b, b'\r' | b'\n'))
        .unwrap_or(rest.len());
    (subject, rest[start..].trim_ascii_end())
}

fn build_commit_diff_raw(repo: &Repository, hash: &str) -> Result<Vec<u8>, DomainError> {
    let commit = find_commit(repo, hash)?;
    let Some(diff) = full_diff_for_commit(repo, &commit)? else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    write_patch_bytes(&diff, &mut out)?;
    Ok(out)
}

fn build_commit_format_patch(repo: &Repository, hash: &str) -> Result<Vec<u8>, DomainError> {
    let commit = find_commit(repo, hash)?;
    let author = commit.author();
    let author_name = match author.name_bytes() {
        b"" => b"unknown".as_slice(),
        name => name,
    };
    let author_email = author.email_bytes();
    let date = rfc2822_time(author.when());
    let (subject, body) = split_commit_message(commit.message_bytes());

    let mut out = Vec::new();
    let _ = write!(out, "From {} Mon Sep 17 00:00:00 2001\nFrom: ", commit.id());
    out.extend_from_slice(author_name);
    out.extend_from_slice(b" <");
    out.extend_from_slice(author_email);
    out.extend_from_slice(b">\nDate: ");
    out.extend_from_slice(date.as_bytes());
    out.extend_from_slice(b"\nSubject: [PATCH] ");
    out.extend_from_slice(&subject);
    out.extend_from_slice(b"\n\n");
    if !body.is_empty() {
        out.extend_from_slice(body);
        out.push(b'\n');
    }
    out.extend_from_slice(b"---\n");

    if let Some(diff) = full_diff_for_commit(repo, &commit)? {
        let stats = diff.stats()?;
        let stat_buf =
            stats.to_buf(DiffStatsFormat::FULL | DiffStatsFormat::INCLUDE_SUMMARY, 80)?;
        out.extend_from_slice(&stat_buf);
        out.push(b'\n');
        write_patch_bytes(&diff, &mut out)?;
    }

    let _ = writeln!(out, "-- \nGitView {}\n", crate::VERSION);
    Ok(out)
}

fn write_patch_bytes(diff: &git2::Diff<'_>, out: &mut Vec<u8>) -> Result<(), DomainError> {
    let mut too_large = false;
    let res = diff.print(DiffFormat::Patch, |_delta, _hunk, line| {
        let prefix = match line.origin_value() {
            DiffLineType::Context => Some(b' '),
            DiffLineType::Addition => Some(b'+'),
            DiffLineType::Deletion => Some(b'-'),
            _ => None,
        };
        let add_len = usize::from(prefix.is_some()) + line.content().len();
        if out.len().saturating_add(add_len) > DIFF_MAX_EXPORT_BYTES {
            too_large = true;
            return false;
        }
        if let Some(ch) = prefix {
            out.push(ch);
        }
        out.extend_from_slice(line.content());
        true
    });
    match res {
        Ok(()) => Ok(()),
        Err(err) if too_large && err.code() == git2::ErrorCode::User => {
            Err(DomainError::PayloadTooLarge)
        }
        Err(err) => Err(err.into()),
    }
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
    use super::*;
    use git2::Signature;
    use std::fmt::Write as _;
    use tempfile::TempDir;

    fn make_commit(
        repo: &Repository,
        parent: Option<&git2::Commit<'_>>,
        files: &[(&str, &[u8])],
    ) -> String {
        let mut tree = match parent {
            Some(commit) => repo.treebuilder(Some(&commit.tree().unwrap())).unwrap(),
            None => repo.treebuilder(None).unwrap(),
        };
        for (name, content) in files {
            let oid = repo.blob(content).unwrap();
            tree.insert(name, oid, 0o100644).unwrap();
        }
        let tree_oid = tree.write().unwrap();
        let tree_obj = repo.find_tree(tree_oid).unwrap();
        let sig = Signature::now("Test", "test@example.com").unwrap();
        let parents: Vec<&git2::Commit<'_>> = parent.into_iter().collect();
        let oid = repo
            .commit(None, &sig, &sig, "test commit", &tree_obj, &parents)
            .unwrap();
        oid.to_string()
    }

    fn numbered_lines(prefix: &str, count: usize) -> Vec<u8> {
        let mut out = String::new();
        for i in 1..=count {
            let _ = writeln!(out, "{prefix} line {i}");
        }
        out.into_bytes()
    }

    #[test]
    fn multi_file_page_budget_stops_at_file_boundary_with_complete_stats() {
        let dir = TempDir::new().unwrap();
        let repo = Repository::init_bare(dir.path()).unwrap();
        let c1 = make_commit(&repo, None, &[]);
        let parent = repo.find_commit(Oid::from_str(&c1).unwrap()).unwrap();
        let c2 = make_commit(
            &repo,
            Some(&parent),
            &[
                ("a.txt", &numbered_lines("a", 5)),
                ("b.txt", &numbered_lines("b", 5)),
                ("c.txt", &numbered_lines("c", 5)),
                ("d.bin", b"\x00\x01\x02\x03binary"),
            ],
        );

        // Each 5-line added file has ~11 rendered lines (5 headers + 1 hunk + 5 adds).
        // With max_lines = 25, a.txt and b.txt fit completely, c.txt is omitted at file boundary,
        // and d.bin is still detected as binary.
        let limits = DiffLimits {
            max_lines: 25,
            max_file_lines: 20,
            ..DiffLimits::DEFAULT
        };
        let diff = build_commit_diff(&repo, &c2, limits).unwrap();

        assert_eq!(
            diff.line_stats,
            DiffLineStats::Complete(LineStats {
                additions: 15,
                deletions: 0,
            })
        );
        assert_eq!(diff.files.len(), 4);

        let a = &diff.files[0];
        let b = &diff.files[1];
        let c = &diff.files[2];
        let d = &diff.files[3];

        assert!(!a.patch_lines.is_empty());
        assert_eq!(a.notice, None);
        assert!(!b.patch_lines.is_empty());
        assert_eq!(b.notice, None);

        assert!(c.patch_lines.is_empty());
        assert_eq!(
            c.line_stats,
            Some(LineStats {
                additions: 5,
                deletions: 0,
            })
        );
        assert_eq!(c.notice, Some(FileDiffNotice::Omitted));

        assert!(d.patch_lines.is_empty());
        assert_eq!(d.line_stats, None);
        assert_eq!(d.notice, Some(FileDiffNotice::Binary));

        assert_eq!(
            diff.truncations,
            vec![DiffTruncation::PageLines {
                shown: a.patch_lines.len() + b.patch_lines.len(),
                limit: 25,
                omitted_files: 1,
            }]
        );
    }

    #[test]
    fn large_file_omitted_without_blocking_smaller_files() {
        let dir = TempDir::new().unwrap();
        let repo = Repository::init_bare(dir.path()).unwrap();
        let c1 = make_commit(&repo, None, &[]);
        let parent = repo.find_commit(Oid::from_str(&c1).unwrap()).unwrap();
        let c2 = make_commit(
            &repo,
            Some(&parent),
            &[
                ("Cargo.lock", &numbered_lines("pkg", 30)),
                ("main.rs", &numbered_lines("fn", 3)),
            ],
        );

        let limits = DiffLimits {
            max_lines: 100,
            max_file_lines: 20,
            ..DiffLimits::DEFAULT
        };
        let diff = build_commit_diff(&repo, &c2, limits).unwrap();

        assert_eq!(
            diff.line_stats,
            DiffLineStats::Complete(LineStats {
                additions: 33,
                deletions: 0,
            })
        );

        let lock = &diff.files[0];
        let code = &diff.files[1];

        assert!(lock.patch_lines.is_empty());
        assert_eq!(
            lock.line_stats,
            Some(LineStats {
                additions: 30,
                deletions: 0,
            })
        );
        assert!(matches!(
            lock.notice,
            Some(FileDiffNotice::TooManyLines { lines, limit: 20 }) if lines > 30
        ));

        assert!(!code.patch_lines.is_empty());
        assert_eq!(code.notice, None);

        assert_eq!(
            diff.truncations,
            vec![DiffTruncation::FileLines {
                omitted_files: 1,
                limit: 20,
            }]
        );
    }

    #[test]
    fn single_file_commit_truncates_on_hunk_boundary_and_falls_back_for_giant_hunk() {
        let dir = TempDir::new().unwrap();
        let repo = Repository::init_bare(dir.path()).unwrap();

        // Two separated hunks in a single file.
        let mut base: Vec<String> = (1..=40).map(|i| format!("line {i}")).collect();
        let base_bytes = format!("{}\n", base.join("\n")).into_bytes();
        base[0] = "line 1 updated".to_string();
        base[39] = "line 40 updated".to_string();
        let updated_bytes = format!("{}\n", base.join("\n")).into_bytes();

        let c1 = make_commit(&repo, None, &[("big.txt", &base_bytes)]);
        let p1 = repo.find_commit(Oid::from_str(&c1).unwrap()).unwrap();
        let c2 = make_commit(&repo, Some(&p1), &[("big.txt", &updated_bytes)]);

        // 4 headers + 6 lines in hunk 1 = 10 lines; hunk 2 adds 6 more (= 16 total).
        // With max_lines = 13, truncation must stop cleanly at the end of hunk 1 (10 lines).
        let limits = DiffLimits {
            max_lines: 13,
            max_file_lines: 8,
            ..DiffLimits::DEFAULT
        };
        let diff = build_commit_diff(&repo, &c2, limits).unwrap();
        assert_eq!(
            diff.line_stats,
            DiffLineStats::Complete(LineStats {
                additions: 2,
                deletions: 2,
            })
        );
        let file = &diff.files[0];
        let hunk_count = file
            .patch_lines
            .iter()
            .filter(|l| l.kind == DiffLineKind::Hunk)
            .count();
        assert_eq!(hunk_count, 1);
        assert!(file.patch_lines.len() < 13);
        assert!(matches!(
            file.notice,
            Some(FileDiffNotice::Truncated { shown, total })
                if shown == file.patch_lines.len() && total > 13
        ));
        assert_eq!(
            diff.truncations,
            vec![DiffTruncation::SingleFileLines {
                shown: file.patch_lines.len(),
                limit: 13,
            }]
        );

        // Single giant hunk (brand-new 30-line file) falls back to max_lines.
        let c3 = make_commit(&repo, None, &[("huge.txt", &numbered_lines("row", 30))]);
        let diff_giant = build_commit_diff(&repo, &c3, limits).unwrap();
        assert_eq!(
            diff_giant.line_stats,
            DiffLineStats::Complete(LineStats {
                additions: 30,
                deletions: 0,
            })
        );
        let giant = &diff_giant.files[0];
        assert_eq!(giant.patch_lines.len(), 13);
        assert!(matches!(
            giant.notice,
            Some(FileDiffNotice::Truncated { shown: 13, total }) if total > 30
        ));
    }

    #[test]
    fn line_origin_distinguishes_body_lines_from_headers_and_handles_eofnl() {
        let dir = TempDir::new().unwrap();
        let repo = Repository::init_bare(dir.path()).unwrap();
        let c1 = make_commit(&repo, None, &[("notes.txt", b"-- old heading\nkeep")]);
        let p1 = repo.find_commit(Oid::from_str(&c1).unwrap()).unwrap();
        let c2 = make_commit(&repo, Some(&p1), &[("notes.txt", b"++ new heading\nkeep")]);

        let diff = build_commit_diff(&repo, &c2, DiffLimits::DEFAULT).unwrap();
        let lines = &diff.files[0].patch_lines;

        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Header && l.text.starts_with("--- a/"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Header && l.text.starts_with("+++ b/"))
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Del && l.text == "--- old heading")
        );
        assert!(
            lines
                .iter()
                .any(|l| l.kind == DiffLineKind::Add && l.text == "+++ new heading")
        );
        assert!(
            lines.iter().any(
                |l| l.kind == DiffLineKind::Context && l.text == "\\ No newline at end of file"
            )
        );
    }

    #[test]
    fn long_lines_and_stats_byte_limit_report_accurately() {
        let dir = TempDir::new().unwrap();
        let repo = Repository::init_bare(dir.path()).unwrap();
        let c1 = make_commit(&repo, None, &[]);
        let p1 = repo.find_commit(Oid::from_str(&c1).unwrap()).unwrap();

        let long_line = format!("{}\n", "x".repeat(60));
        let c2 = make_commit(&repo, Some(&p1), &[("long.txt", long_line.as_bytes())]);
        let diff_long = build_commit_diff(
            &repo,
            &c2,
            DiffLimits {
                max_line_chars: 20,
                ..DiffLimits::DEFAULT
            },
        )
        .unwrap();
        assert_eq!(
            diff_long.line_stats,
            DiffLineStats::Complete(LineStats {
                additions: 1,
                deletions: 0,
            })
        );
        assert_eq!(
            diff_long.files[0].notice,
            Some(FileDiffNotice::LineShortened)
        );
        assert_eq!(
            diff_long.truncations,
            vec![DiffTruncation::LineLength { limit: 20 }]
        );

        // Stats byte limit triggers partial stats for remaining files.
        let c3 = make_commit(
            &repo,
            Some(&p1),
            &[
                ("a.txt", b"1234567890\n"),
                ("b.txt", b"12345678901234567890\n"),
            ],
        );
        let diff_bytes = build_commit_diff(
            &repo,
            &c3,
            DiffLimits {
                max_stats_bytes: 15,
                ..DiffLimits::DEFAULT
            },
        )
        .unwrap();
        assert_eq!(
            diff_bytes.line_stats,
            DiffLineStats::Partial(LineStats {
                additions: 1,
                deletions: 0,
            })
        );
        assert_eq!(
            diff_bytes.files[1].notice,
            Some(FileDiffNotice::StatsSize(15))
        );
        assert_eq!(
            diff_bytes.truncations,
            vec![DiffTruncation::StatsSize { limit: 15 }]
        );
    }
}
