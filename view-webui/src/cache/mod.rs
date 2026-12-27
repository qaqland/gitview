//! Bounded on-disk cache for immutable, CPU- or I/O-heavy git/render artifacts.
//!
//! Entries live directly under `<cache_dir>/`, sharded by the first two hex
//! characters of the SHA-256 key. Keys include a hash of the running executable,
//! so a new build never reads entries written by an old one; those stop being
//! touched and age out through normal LRU eviction. Restarts of the same binary
//! keep the cache warm, and the startup scan runs as a background eviction pass.
//!
//! A 512 KiB two-generation Bloom DoorKeeper writes an entry only on its second
//! miss, so one-hit crawler scans cost no serialization or disk I/O. Every entry
//! carries a magic header, length, key digest, and XXH64 checksum so torn or
//! zero-filled crash debris is rejected as a miss.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::Context;
use axum::body::Bytes;
use bincode::Options as _;
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

mod admission;
mod entry;
mod store;

use admission::DoorKeeper;
use entry::{HEADER_LEN, bincode_options, build_header};
use store::{read_entry, read_raw_entry, remove_stale_tmp, spawn_eviction, write_entry_parts};

/// Bump when the on-disk envelope or bincode layout changes incompatibly.
const FORMAT_VERSION: u32 = 1;
const LOCK_FILE: &str = ".lock";

pub const DEFAULT_MAX_MB: u64 = 512;
const MAX_ENTRY_BYTES: usize = 4 * 1024 * 1024;
const MAX_CONCURRENT_WRITES: usize = 4;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheKey {
    digest: [u8; 32],
    hex: String,
}

impl CacheKey {
    /// Length-prefixed SHA-256 key so component boundaries can never collide.
    fn new(tag: &str, kind: &str, parts: &[&str]) -> Self {
        let mut hasher = Sha256::new();
        for part in [tag, kind].iter().chain(parts) {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part.as_bytes());
        }
        let digest: [u8; 32] = hasher.finalize().into();
        let mut hex = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(hex, "{b:02x}");
        }
        Self { digest, hex }
    }

    fn shard(&self) -> &str {
        &self.hex[..2]
    }

    fn file(&self) -> &str {
        &self.hex[2..]
    }
}

struct CacheState {
    filter: Option<DoorKeeper>, // None only in tests
    in_flight: HashSet<[u8; 32]>,
}

struct Inner {
    dir: PathBuf,
    tag: String, // build fingerprint mixed into every key
    _lock_file: File,
    max_bytes: u64,
    max_entry_bytes: usize,
    total_bytes: AtomicU64,
    evicting: AtomicBool,
    state: Mutex<CacheState>,
    write_sem: Arc<Semaphore>,
    tmp_seq: AtomicU64,
}

struct InFlightGuard {
    inner: Arc<Inner>,
    digest: [u8; 32],
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut st = self.inner.state.lock().unwrap_or_else(|e| e.into_inner());
        st.in_flight.remove(&self.digest);
    }
}

#[derive(Clone, Default)]
pub struct DiskCache {
    inner: Option<Arc<Inner>>,
}

impl DiskCache {
    pub fn disabled() -> Self {
        Self { inner: None }
    }

    pub fn is_enabled(&self) -> bool {
        self.inner.is_some()
    }

    pub fn open(dir: impl AsRef<Path>, max_bytes: u64) -> anyhow::Result<Self> {
        Self::open_impl(dir.as_ref(), max_bytes, true, default_tag)
    }

    /// Writes on the first miss so tests need not warm the DoorKeeper.
    #[cfg(test)]
    fn open_unfiltered(base_dir: &Path, max_bytes: u64, tag: &str) -> anyhow::Result<Self> {
        Self::open_impl(base_dir, max_bytes, false, || Some(tag))
    }

    fn open_impl<'a>(
        dir: &Path,
        max_bytes: u64,
        filtered: bool,
        tag: impl FnOnce() -> Option<&'a str>,
    ) -> anyhow::Result<Self> {
        // A version-only tag could share a directory with a build whose entry layout differs.
        let Some(tag) = tag() else {
            tracing::warn!(
                "cannot hash current executable for cache tag; running without disk cache"
            );
            return Ok(Self::disabled());
        };

        fs::create_dir_all(dir)
            .with_context(|| format!("cannot create cache directory {}", dir.display()))?;

        let lock_path = dir.join(LOCK_FILE);
        let lock_file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .with_context(|| format!("cache directory is not writable: {}", dir.display()))?;
        match lock_file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                tracing::warn!(
                    dir = %dir.display(),
                    "cache directory is already in use by another process; running without disk cache"
                );
                return Ok(Self::disabled());
            }
            Err(TryLockError::Error(err)) => {
                return Err(err)
                    .with_context(|| format!("cannot lock cache directory {}", dir.display()));
            }
        }

        remove_stale_tmp(dir);
        let max_entry_bytes = usize::try_from(max_bytes / 4)
            .unwrap_or(MAX_ENTRY_BYTES)
            .clamp(1, MAX_ENTRY_BYTES);

        let inner = Arc::new(Inner {
            dir: dir.to_owned(),
            tag: tag.to_owned(),
            _lock_file: lock_file,
            max_bytes,
            max_entry_bytes,
            total_bytes: AtomicU64::new(0),
            evicting: AtomicBool::new(false),
            state: Mutex::new(CacheState {
                filter: filtered.then(DoorKeeper::new),
                in_flight: HashSet::new(),
            }),
            write_sem: Arc::new(Semaphore::new(MAX_CONCURRENT_WRITES)),
            tmp_seq: AtomicU64::new(0),
        });

        // The eviction pass also measures what earlier runs left; until it finishes
        // the counter only sees this run's writes.
        spawn_eviction(&inner);

        Ok(Self { inner: Some(inner) })
    }

    /// `None` when disabled, so callers can skip both lookup and store.
    pub fn key(&self, kind: &str, parts: &[&str]) -> Option<CacheKey> {
        let inner = self.inner.as_ref()?;
        Some(CacheKey::new(&inner.tag, kind, parts))
    }

    pub async fn get<'k, T: DeserializeOwned + Send + 'static>(
        &self,
        key: impl Into<Option<&'k CacheKey>>,
    ) -> Option<T> {
        let inner = Arc::clone(self.inner.as_ref()?);
        let key = key.into()?.clone();
        crate::runtime::spawn_blocking_io("cache.read", move || read_entry::<T>(&inner, &key))
            .await
            .ok()
            .flatten()
    }

    pub async fn get_bytes<'k>(&self, key: impl Into<Option<&'k CacheKey>>) -> Option<Bytes> {
        let inner = Arc::clone(self.inner.as_ref()?);
        let key = key.into()?.clone();
        crate::runtime::spawn_blocking_io("cache.read", move || read_raw_entry(&inner, &key))
            .await
            .ok()
            .flatten()
    }

    /// Serializes `value` and writes it to disk on a blocking thread.
    /// Blocked before admission by DoorKeeper; silently skipped when disabled,
    /// already in flight, oversized, or when background writes are saturated.
    pub fn put<T: Serialize + Send + 'static>(&self, key: CacheKey, value: T) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        let Some((permit, in_flight)) = try_reserve_write(inner, &key.digest) else {
            return;
        };
        let inner = Arc::clone(inner);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _in_flight = in_flight;
            let opts = bincode_options(inner.max_entry_bytes);
            let payload_size = match opts.serialized_size(&value) {
                Ok(size) => size,
                Err(err) => {
                    tracing::debug!(%err, "cache serialized_size failed");
                    return;
                }
            };
            if payload_size > inner.max_entry_bytes as u64 {
                return;
            }
            let Ok(payload_len) = u32::try_from(payload_size) else {
                return;
            };
            let mut buf = Vec::with_capacity(HEADER_LEN + payload_len as usize);
            buf.resize(HEADER_LEN, 0);
            if let Err(err) = opts.serialize_into(&mut buf, &value) {
                tracing::debug!(%err, "cache serialize failed");
                return;
            }
            let payload = &buf[HEADER_LEN..];
            if payload.len() > inner.max_entry_bytes {
                return;
            }
            let Ok(actual_len) = u32::try_from(payload.len()) else {
                return;
            };
            let header = build_header(&key.digest, actual_len, payload);
            buf[..HEADER_LEN].copy_from_slice(&header);
            write_entry_parts(&inner, &key, &buf, &[]);
        });
    }

    /// Writes pre-serialized bytes (such as raw diffs/patches) to disk without
    /// allocating an extra copy or touching the DoorKeeper when oversized.
    pub fn put_bytes(&self, key: CacheKey, bytes: Bytes) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        if bytes.len() > inner.max_entry_bytes {
            return;
        }
        let Ok(payload_len) = u32::try_from(bytes.len()) else {
            return;
        };
        let Some((permit, in_flight)) = try_reserve_write(inner, &key.digest) else {
            return;
        };
        let inner = Arc::clone(inner);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _in_flight = in_flight;
            let header = build_header(&key.digest, payload_len, &bytes);
            write_entry_parts(&inner, &key, &header, &bytes);
        });
    }

    /// Waits for all in-flight background writes and any active eviction sweep to finish.
    pub async fn flush(&self) {
        let Some(inner) = self.inner.as_ref() else {
            return;
        };
        let _permits = inner
            .write_sem
            .acquire_many(MAX_CONCURRENT_WRITES as u32)
            .await;
        while inner.evicting.load(Ordering::Acquire) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    pub fn dir(&self) -> Option<&Path> {
        self.inner.as_deref().map(|i| i.dir.as_path())
    }
}

fn default_tag() -> Option<&'static str> {
    static TAG: OnceLock<Option<String>> = OnceLock::new();
    TAG.get_or_init(|| {
        current_exe_fingerprint().map(|fp| format!("v{}-{FORMAT_VERSION}-{fp}", crate::VERSION))
    })
    .as_deref()
}

fn open_current_exe() -> Option<File> {
    #[cfg(target_os = "linux")]
    if let Ok(file) = File::open("/proc/self/exe") {
        return Some(file);
    }
    let exe = std::env::current_exe().ok()?;
    File::open(exe).ok()
}

fn current_exe_fingerprint() -> Option<String> {
    let mut file = open_current_exe()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for b in &digest[..6] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    Some(hex)
}

fn try_reserve_write(
    inner: &Arc<Inner>,
    digest: &[u8; 32],
) -> Option<(OwnedSemaphorePermit, InFlightGuard)> {
    let mut st = inner.state.lock().unwrap_or_else(|e| e.into_inner());
    if st.in_flight.contains(digest) {
        return None;
    }
    if let Some(filter) = &mut st.filter
        && !filter.admit(digest)
    {
        return None;
    }
    let permit = Arc::clone(&inner.write_sem).try_acquire_owned().ok()?;
    st.in_flight.insert(*digest);
    drop(st);
    Some((
        permit,
        InFlightGuard {
            inner: Arc::clone(inner),
            digest: *digest,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use std::time::SystemTime;

    #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
    struct Sample {
        title: String,
        lines: Vec<String>,
    }

    #[tokio::test]
    async fn roundtrip_corrupt_and_zero_filled_entry_recovery() {
        let temp = tempfile::tempdir().unwrap();
        let cache = DiskCache::open_unfiltered(temp.path(), 1024 * 1024, "v0.0.0-1-test").unwrap();
        let key = cache
            .key("blob", &["repo", "deadbeef", "src/main.rs"])
            .unwrap();
        let val = Sample {
            title: "ok".into(),
            lines: vec!["<span>fn main()</span>".into()],
        };

        assert_eq!(cache.get::<Sample>(&key).await, None);
        cache.put(key.clone(), val.clone());
        cache.flush().await;
        assert_eq!(cache.get::<Sample>(&key).await, Some(val));

        let file_path = cache.dir().unwrap().join(key.shard()).join(key.file());

        // Corrupt bytes must be treated as a miss and unlinked.
        fs::write(&file_path, b"corrupt-bytes").unwrap();
        assert_eq!(cache.get::<Sample>(&key).await, None);
        assert!(!file_path.exists());

        // Zero-filled crash debris must also fail integrity checks instead of decoding empty data.
        fs::write(&file_path, vec![0u8; 4096]).unwrap();
        assert_eq!(cache.get::<Sample>(&key).await, None);
        assert!(!file_path.exists());
        fs::write(&file_path, vec![0u8; 4096]).unwrap();
        assert_eq!(cache.get_bytes(&key).await, None);
        assert!(!file_path.exists());
    }

    #[tokio::test]
    async fn doorkeeper_admits_on_second_miss() {
        let temp = tempfile::tempdir().unwrap();
        let cache = DiskCache::open(temp.path(), 1024 * 1024).unwrap();
        let key = cache.key("commit", &["repo", "abcdef01"]).unwrap();

        cache.put(key.clone(), "payload".to_string());
        cache.flush().await;
        assert_eq!(cache.get::<String>(&key).await, None);

        cache.put(key.clone(), "payload".to_string());
        cache.flush().await;
        assert_eq!(cache.get::<String>(&key).await, Some("payload".to_string()));
    }

    #[tokio::test]
    async fn new_build_misses_old_entries_and_lock_excludes_second_process() {
        let temp = tempfile::tempdir().unwrap();
        let sibling = temp.path().join("vim.git");
        fs::create_dir_all(&sibling).unwrap();

        let old = DiskCache::open_unfiltered(temp.path(), 1024 * 1024, "v0.1.0-1-aaaa").unwrap();
        assert_eq!(old.dir(), Some(temp.path()));
        old.put(
            old.key("tree", &["repo", "abc", ""]).unwrap(),
            "old-data".to_string(),
        );
        old.flush().await;

        // While `old` holds the lock, a second opener backs off.
        let second = DiskCache::open_unfiltered(temp.path(), 1024 * 1024, "v0.2.0-1-bbbb").unwrap();
        assert!(!second.is_enabled());
        drop(old);

        let current =
            DiskCache::open_unfiltered(temp.path(), 1024 * 1024, "v0.2.0-1-bbbb").unwrap();
        assert!(current.is_enabled());
        let key = current.key("tree", &["repo", "abc", ""]).unwrap();
        assert_eq!(current.get::<String>(&key).await, None);
        assert!(sibling.is_dir());
    }

    #[tokio::test]
    async fn enforces_max_entry_and_evicts_oldest_entries() {
        let temp = tempfile::tempdir().unwrap();
        // Max total = 32 KiB (8 blocks of 4 KiB), max single entry = 8 KiB.
        let cache = DiskCache::open_unfiltered(temp.path(), 32 * 1024, "v0.0.0-1-test").unwrap();

        // Oversized entry (> 8 KiB) is skipped for both put() and put_bytes().
        let huge_key = cache.key("blob", &["repo", "abc", "huge"]).unwrap();
        cache.put(huge_key.clone(), "x".repeat(9000));
        cache.flush().await;
        assert_eq!(cache.get::<String>(&huge_key).await, None);

        let huge_bytes_key = cache.key("commit.diff", &["repo", "abc"]).unwrap();
        cache.put_bytes(huge_bytes_key.clone(), Bytes::from(vec![b'x'; 9000]));
        cache.flush().await;
        assert_eq!(cache.get_bytes(&huge_bytes_key).await, None);

        // Insert 12 entries (each billed as 4 KiB = 48 KiB > 32 KiB) with distinct mtimes.
        let mut keys = Vec::new();
        for i in 0..12u64 {
            let k = cache
                .key("blob", &["repo", "abc", &format!("f{i}")])
                .unwrap();
            cache.put(k.clone(), "a".repeat(1000));
            cache.flush().await;
            let path = cache.dir().unwrap().join(k.shard()).join(k.file());
            if let Ok(file) = File::options().write(true).open(&path) {
                let ts = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + i * 60);
                let _ = file.set_modified(ts);
            }
            keys.push(k);
        }

        cache.flush().await;
        let remaining = cache
            .inner
            .as_ref()
            .unwrap()
            .total_bytes
            .load(Ordering::Relaxed);
        assert!(remaining <= 32 * 1024, "remaining={remaining}");
        assert!(cache.get::<String>(&keys[11]).await.is_some());
        assert!(cache.get::<String>(&keys[0]).await.is_none());
    }

    #[test]
    fn key_boundaries_do_not_collide() {
        let a = CacheKey::new("t", "blob", &["a/b", "c"]);
        let b = CacheKey::new("t", "blob", &["a", "b/c"]);
        assert_ne!(a, b);
    }
}
