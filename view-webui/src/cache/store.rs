//! File I/O for entries: read, write, eviction, and crash leftover cleanup.

use std::fs::{self, File, Metadata};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use axum::body::Bytes;
use bincode::Options as _;
use serde::de::DeserializeOwned;

use super::entry::{HEADER_LEN, bincode_options, decode_envelope};
use super::{CacheKey, Inner};

pub(super) const BLOCK_SIZE: u64 = 4096;
pub(super) const EVICT_TARGET_NUM: u64 = 80;
pub(super) const EVICT_TARGET_DEN: u64 = 100;
pub(super) const TOUCH_INTERVAL: Duration = Duration::from_secs(300);

pub(super) fn billed_bytes(len: u64) -> u64 {
    len.max(1).div_ceil(BLOCK_SIZE) * BLOCK_SIZE
}

pub(super) fn read_verified_file(
    inner: &Inner,
    key: &CacheKey,
) -> Option<(File, PathBuf, Metadata, Vec<u8>)> {
    let path = inner.dir.join(key.shard()).join(key.file());
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            tracing::debug!(path = %path.display(), %err, "cache read failed");
            return None;
        }
    };
    let meta = match file.metadata() {
        Ok(meta) if meta.is_file() => meta,
        _ => return None,
    };
    let max_file_bytes = (HEADER_LEN + inner.max_entry_bytes) as u64;
    if meta.len() > max_file_bytes {
        tracing::warn!(path = %path.display(), len = meta.len(), "removing oversized cache entry");
        remove_if_same_file(inner, &path, &meta);
        return None;
    }
    let mut raw = Vec::with_capacity(meta.len() as usize);
    if let Err(err) = (&file).take(max_file_bytes + 1).read_to_end(&mut raw) {
        tracing::debug!(path = %path.display(), %err, "cache read failed");
        return None;
    }
    if decode_envelope(&key.digest, &raw).is_none() {
        tracing::warn!(path = %path.display(), "removing corrupt cache entry");
        remove_if_same_file(inner, &path, &meta);
        return None;
    }
    Some((file, path, meta, raw))
}

pub(super) fn read_entry<T: DeserializeOwned>(inner: &Inner, key: &CacheKey) -> Option<T> {
    let value = read_entry_inner::<T>(inner, key);
    inner.metrics.record_read(value.is_some());
    value
}

fn read_entry_inner<T: DeserializeOwned>(inner: &Inner, key: &CacheKey) -> Option<T> {
    let (file, path, meta, raw) = read_verified_file(inner, key)?;
    let payload = &raw[HEADER_LEN..];
    match bincode_options(inner.max_entry_bytes).deserialize::<T>(payload) {
        Ok(value) => {
            touch_if_stale(&file, &path, &meta);
            Some(value)
        }
        Err(err) => {
            tracing::warn!(path = %path.display(), %err, "removing undecodable cache entry");
            remove_if_same_file(inner, &path, &meta);
            None
        }
    }
}

pub(super) fn read_raw_entry(inner: &Inner, key: &CacheKey) -> Option<Bytes> {
    let bytes = read_verified_file(inner, key).map(|(file, path, meta, raw)| {
        touch_if_stale(&file, &path, &meta);
        Bytes::from(raw).slice(HEADER_LEN..)
    });
    inner.metrics.record_read(bytes.is_some());
    bytes
}

#[cfg(unix)]
pub(super) fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    a.dev() == b.dev() && a.ino() == b.ino()
}

#[cfg(not(unix))]
pub(super) fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.len() == b.len() && a.modified().ok() == b.modified().ok()
}

/// Unlinks `path` only if it still refers to the same inode we read, so a
/// concurrent writer's fresh rename is never deleted.
pub(super) fn remove_if_same_file(inner: &Inner, path: &Path, read_meta: &Metadata) {
    let Ok(cur) = fs::symlink_metadata(path) else {
        return;
    };
    if !cur.file_type().is_file() || !same_file(read_meta, &cur) {
        return;
    }
    if fs::remove_file(path).is_ok() {
        sub_counter(&inner.total_bytes, billed_bytes(read_meta.len()));
        sub_counter(&inner.entry_count, 1);
    }
}

pub(super) fn touch_if_stale(file: &File, path: &Path, meta: &Metadata) {
    let Ok(modified) = meta.modified() else {
        return;
    };
    let now = SystemTime::now();
    let stale = now
        .duration_since(modified)
        .is_ok_and(|age| age >= TOUCH_INTERVAL);
    if !stale {
        return;
    }
    if file.set_modified(now).is_err()
        && let Ok(writable) = File::options().write(true).open(path)
    {
        let _ = writable.set_modified(now);
    }
}

pub(super) fn write_entry_parts(inner: &Arc<Inner>, key: &CacheKey, part1: &[u8], part2: &[u8]) {
    let shard_dir = inner.dir.join(key.shard());
    if let Err(err) = fs::create_dir_all(&shard_dir) {
        tracing::debug!(dir = %shard_dir.display(), %err, "cache shard mkdir failed");
        return;
    }
    let target = shard_dir.join(key.file());
    // Keys are immutable; if another request already populated this file, skip.
    if fs::symlink_metadata(&target).is_ok() {
        return;
    }

    let seq = inner.tmp_seq.fetch_add(1, Ordering::Relaxed);
    let tmp = inner.dir.join(format!(".tmp-{}-{seq}", std::process::id()));
    let write_res = File::create(&tmp).and_then(|mut f| {
        f.write_all(part1)?;
        if !part2.is_empty() {
            f.write_all(part2)?;
        }
        Ok(())
    });
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        tracing::debug!(path = %tmp.display(), %err, "cache write failed");
        return;
    }
    if let Err(err) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        tracing::debug!(path = %target.display(), %err, "cache rename failed");
        return;
    }

    let new_billed = billed_bytes((part1.len() + part2.len()) as u64);
    inner.metrics.inc_writes();
    let total = inner.total_bytes.fetch_add(new_billed, Ordering::Relaxed) + new_billed;
    inner.entry_count.fetch_add(1, Ordering::Relaxed);

    if total > inner.max_bytes {
        spawn_eviction(inner);
    }
}

pub(super) fn sub_counter(counter: &AtomicU64, amount: u64) -> u64 {
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let next = cur.saturating_sub(amount);
        match counter.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(actual) => cur = actual,
        }
    }
}

/// Reconciles `counter` against a scan snapshot without discarding increments
/// applied by concurrent writers while the scan ran.
pub(super) fn reconcile_counter(counter: &AtomicU64, before_scan: u64, after_evict: u64) {
    let delta = after_evict as i128 - before_scan as i128;
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let next = (cur as i128 + delta).clamp(0, u64::MAX as i128) as u64;
        match counter.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return,
            Err(actual) => cur = actual,
        }
    }
}

pub(super) struct EvictGuard<'a>(&'a AtomicBool);
impl Drop for EvictGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

pub(super) fn spawn_eviction(inner: &Arc<Inner>) {
    if inner
        .evicting
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let inner = Arc::clone(inner);
    tokio::task::spawn_blocking(move || {
        let _guard = EvictGuard(&inner.evicting);
        evict_blocking(&inner);
    });
}

pub(super) fn is_hex_len(name: &str, expected_len: usize) -> bool {
    name.len() == expected_len && name.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) fn evict_blocking(inner: &Inner) {
    let before_bytes = inner.total_bytes.load(Ordering::Relaxed);
    let before_entries = inner.entry_count.load(Ordering::Relaxed);

    let mut entries: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total: u64 = 0;

    let Ok(shards) = fs::read_dir(&inner.dir) else {
        return;
    };
    for shard in shards.flatten() {
        let Ok(ft) = shard.file_type() else {
            continue;
        };
        if !ft.is_dir() {
            continue;
        }
        let name = shard.file_name();
        if !name.to_str().is_some_and(|s| is_hex_len(s, 2)) {
            continue;
        }
        let Ok(files) = fs::read_dir(shard.path()) else {
            continue;
        };
        for file in files.flatten() {
            let Ok(fft) = file.file_type() else {
                continue;
            };
            if !fft.is_file() {
                continue;
            }
            let fname = file.file_name();
            if !fname.to_str().is_some_and(|s| is_hex_len(s, 62)) {
                continue;
            }
            let Ok(meta) = file.metadata() else {
                continue;
            };
            let billed = billed_bytes(meta.len());
            let mtime = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            total = total.saturating_add(billed);
            entries.push((file.path(), billed, mtime));
        }
    }

    let mut count = entries.len() as u64;
    let target_bytes = (u128::from(inner.max_bytes) * u128::from(EVICT_TARGET_NUM)
        / u128::from(EVICT_TARGET_DEN)) as u64;
    if total > inner.max_bytes {
        entries.sort_by_key(|(_, _, mtime)| *mtime);
        let mut removed = 0usize;
        for (path, billed, _) in entries {
            if total <= target_bytes {
                break;
            }
            if fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(billed);
                count = count.saturating_sub(1);
                removed += 1;
            }
        }
        if removed > 0 {
            inner.metrics.record_eviction(removed as u64);
        }
        tracing::debug!(
            removed,
            remaining_bytes = total,
            remaining_entries = count,
            "evicted old cache entries"
        );
    }
    reconcile_counter(&inner.total_bytes, before_bytes, total);
    reconcile_counter(&inner.entry_count, before_entries, count);
}

/// Deletes write leftovers from a crash; runs before this process writes anything.
pub(super) fn remove_stale_tmp(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let is_tmp = entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.starts_with(".tmp-"));
        if is_tmp && entry.file_type().is_ok_and(|ft| ft.is_file()) {
            let _ = fs::remove_file(entry.path());
        }
    }
}
