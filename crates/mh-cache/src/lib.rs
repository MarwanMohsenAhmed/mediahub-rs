//! Bounded disk key-value cache with per-entry TTL expiration, 16-byte header
//! scanning, per-key sharded locking, and oldest-mtime eviction.
//!
//! Entries are stored in a single directory using SHA-256 hex filenames so arbitrary
//! keys (such as URLs or continuation tokens) are always filesystem-safe on both
//! Windows and Linux.
//!
//! Binary on-disk layout:
//! `[0..16] big-endian u128 Unix expiration timestamp in milliseconds`
//! `[16..] raw payload bytes`

use mh_types::{PluginError, PluginResult};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;
use tracing::{debug, warn};

/// Header size in bytes (`u128` big-endian expiration timestamp).
const HEADER_LEN: usize = 16;

/// Maximum atomic rename retry attempts under multi-process contention.
const RENAME_RETRIES: u32 = 3;

/// Default maximum total cache size on disk (64 MiB).
pub const DEFAULT_MAX_CACHE_BYTES: u64 = 64 * 1024 * 1024;

/// Default maximum number of cached entries on disk.
pub const DEFAULT_MAX_CACHE_ENTRIES: usize = 1024;

/// Number of per-key lock shards to prevent read/delete/replace races.
const LOCK_SHARDS: usize = 64;

/// Monotonic per-process counter preventing temp filename collisions within the same millisecond.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persistent disk-backed key-value cache with TTL and size/entry bounds.
#[derive(Debug, Clone)]
pub struct DiskCache {
    root_dir: PathBuf,
    max_bytes: u64,
    max_entries: usize,
    shards: Arc<Vec<Mutex<()>>>,
    write_counter: Arc<AtomicU64>,
}

impl DiskCache {
    /// Creates a new `DiskCache` rooted at `root_dir`, creating the directory if needed.
    pub fn new(root_dir: impl Into<PathBuf>) -> PluginResult<Self> {
        Self::with_limits(root_dir, DEFAULT_MAX_CACHE_BYTES, DEFAULT_MAX_CACHE_ENTRIES)
    }

    /// Creates a new `DiskCache` with explicit disk byte and entry count budgets.
    pub fn with_limits(
        root_dir: impl Into<PathBuf>,
        max_bytes: u64,
        max_entries: usize,
    ) -> PluginResult<Self> {
        let root_dir = root_dir.into();
        std::fs::create_dir_all(&root_dir)?;
        let shards = (0..LOCK_SHARDS).map(|_| Mutex::new(())).collect();
        Ok(Self {
            root_dir,
            max_bytes: max_bytes.max(HEADER_LEN as u64 + 1),
            max_entries: max_entries.max(1),
            shards: Arc::new(shards),
            write_counter: Arc::new(AtomicU64::new(0)),
        })
    }

    /// Returns the directory where cache entries are stored.
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    fn shard_for(&self, key_hash: &str) -> &Mutex<()> {
        let h = key_hash.bytes().take(4).fold(0usize, |acc, b| {
            acc.wrapping_mul(31).wrapping_add(usize::from(b))
        });
        &self.shards[h % LOCK_SHARDS]
    }

    /// Retrieves a cached value if it exists and has not expired.
    ///
    /// Uses per-key sharded locking so an expired-entry deletion can never race
    /// with a concurrent writer replacing the same key with fresh data.
    pub async fn get(&self, key: &str) -> PluginResult<Option<Vec<u8>>> {
        let key_hash = hash_key(key);
        let _guard = self.shard_for(&key_hash).lock().await;
        let path = self.root_dir.join(format!("{key_hash}.cache"));
        let raw = match fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(err) => {
                return Err(PluginError::Cache(format!(
                    "failed reading cache entry {}: {err}",
                    path.display()
                )));
            }
        };
        if raw.len() < HEADER_LEN {
            warn!(path = %path.display(), "removing truncated cache entry");
            let _ = fs::remove_file(&path).await;
            return Ok(None);
        }
        let mut ts_bytes = [0u8; HEADER_LEN];
        ts_bytes.copy_from_slice(&raw[..HEADER_LEN]);
        let expires_at_ms = u128::from_be_bytes(ts_bytes);
        let now_ms = current_unix_ms();
        if now_ms >= expires_at_ms {
            debug!(key, "cache entry expired");
            let _ = fs::remove_file(&path).await;
            return Ok(None);
        }
        Ok(Some(raw[HEADER_LEN..].to_vec()))
    }

    /// Stores `value` under `key` with a TTL specified in seconds.
    ///
    /// A `ttl_secs` of `0` removes any existing entry instead of writing an
    /// immediately expired file.
    pub async fn set(&self, key: &str, value: &[u8], ttl_secs: u64) -> PluginResult<()> {
        self.set_with_ttl(key, value, Duration::from_secs(ttl_secs))
            .await
    }

    /// Stores `value` under `key` with an arbitrary [`Duration`] TTL using atomic
    /// temp-file write + fsync + rename with bounded retry under contention,
    /// followed by periodic eviction when disk budgets are exceeded.
    pub async fn set_with_ttl(&self, key: &str, value: &[u8], ttl: Duration) -> PluginResult<()> {
        let key_hash = hash_key(key);
        let path = self.root_dir.join(format!("{key_hash}.cache"));
        if ttl.is_zero() {
            let _guard = self.shard_for(&key_hash).lock().await;
            let _ = fs::remove_file(&path).await;
            return Ok(());
        }

        let expires_at_ms = current_unix_ms().saturating_add(ttl.as_millis());
        let mut buf = Vec::with_capacity(HEADER_LEN + value.len());
        buf.extend_from_slice(&expires_at_ms.to_be_bytes());
        buf.extend_from_slice(value);

        {
            let _guard = self.shard_for(&key_hash).lock().await;
            // Write to a unique temporary file first, fsync, then atomically replace target.
            let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let tmp_name = format!(
                "{}.{}.{}.{}.tmp",
                key_hash,
                std::process::id(),
                current_unix_ms(),
                seq
            );
            let tmp_path = self.root_dir.join(tmp_name);
            let write_res = async {
                let mut f = fs::File::create(&tmp_path).await?;
                f.write_all(&buf).await?;
                f.sync_all().await
            }
            .await;
            if let Err(err) = write_res {
                let _ = fs::remove_file(&tmp_path).await;
                return Err(PluginError::Cache(format!(
                    "failed writing temp cache file {}: {err}",
                    tmp_path.display()
                )));
            }

            let mut committed = false;
            let mut last_err = None;
            for attempt in 0..RENAME_RETRIES {
                match replace_file_atomic(&tmp_path, &path).await {
                    Ok(()) => {
                        committed = true;
                        break;
                    }
                    Err(err) => {
                        last_err = Some(err.to_string());
                        if attempt + 1 < RENAME_RETRIES {
                            let backoff_ms = 10u64
                                .saturating_mul(1u64 << attempt)
                                .saturating_add((seq + u64::from(attempt)) % 11);
                            tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                        }
                    }
                }
            }
            if !committed {
                let _ = fs::remove_file(&tmp_path).await;
                return Err(PluginError::Cache(format!(
                    "failed committing cache file {} ({})",
                    path.display(),
                    last_err.unwrap_or_else(|| "unknown error".to_string())
                )));
            }
        }

        // Enforce disk/entry caps periodically (or on every write when limits are tight).
        let writes = self.write_counter.fetch_add(1, Ordering::Relaxed) + 1;
        if self.max_entries <= 32 || writes % 16 == 0 {
            let _ = self.enforce_limits().await;
        }
        Ok(())
    }

    /// Removes a specific key from the cache if present.
    pub async fn delete(&self, key: &str) -> PluginResult<()> {
        let key_hash = hash_key(key);
        let _guard = self.shard_for(&key_hash).lock().await;
        let path = self.root_dir.join(format!("{key_hash}.cache"));
        match fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(PluginError::Cache(format!(
                "failed deleting cache entry {}: {err}",
                path.display()
            ))),
        }
    }

    /// Scans the cache directory and deletes all expired entries (reading only the
    /// 16-byte header per file instead of buffering entire files) and stale orphan `.tmp` files.
    /// Returns the number of entries removed.
    pub async fn purge_expired(&self) -> PluginResult<usize> {
        let mut removed = 0usize;
        let mut entries = fs::read_dir(&self.root_dir).await?;
        let now_ms = current_unix_ms();
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            if ext == Some("tmp") {
                if let Ok(meta) = entry.metadata().await {
                    if let Ok(modified) = meta.modified() {
                        if modified
                            .elapsed()
                            .is_ok_and(|age| age > Duration::from_secs(60))
                        {
                            let _ = fs::remove_file(&path).await;
                        }
                    }
                }
                continue;
            }
            if ext != Some("cache") {
                continue;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let _guard = self.shard_for(stem).lock().await;
                if is_entry_expired(&path, now_ms).await && fs::remove_file(&path).await.is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    /// Evicts expired entries first, then oldest-mtime entries until both
    /// `max_bytes` and `max_entries` budgets are satisfied.
    pub async fn enforce_limits(&self) -> PluginResult<usize> {
        let mut evicted = self.purge_expired().await?;
        let mut live: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
        let mut total_bytes: u64 = 0;

        let mut entries = fs::read_dir(&self.root_dir).await?;
        while let Some(entry) = entries.next_entry().await? {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("cache") {
                continue;
            }
            if let Ok(meta) = entry.metadata().await {
                let len = meta.len();
                let modified = meta.modified().unwrap_or(UNIX_EPOCH);
                total_bytes = total_bytes.saturating_add(len);
                live.push((path, len, modified));
            }
        }

        if live.len() <= self.max_entries && total_bytes <= self.max_bytes {
            return Ok(evicted);
        }

        // Oldest modified first.
        live.sort_by_key(|(_, _, modified)| *modified);
        let mut remaining_entries = live.len();
        for (path, len, _) in live {
            if remaining_entries <= self.max_entries && total_bytes <= self.max_bytes {
                break;
            }
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                let _guard = self.shard_for(stem).lock().await;
                if fs::remove_file(&path).await.is_ok() {
                    evicted += 1;
                    remaining_entries = remaining_entries.saturating_sub(1);
                    total_bytes = total_bytes.saturating_sub(len);
                }
            }
        }
        Ok(evicted)
    }

    #[cfg(test)]
    fn entry_path(&self, key: &str) -> PathBuf {
        self.root_dir.join(format!("{}.cache", hash_key(key)))
    }
}

/// Reads strictly the first 16 bytes of a cache file to check expiration without
/// loading the payload into RAM.
async fn is_entry_expired(path: &Path, now_ms: u128) -> bool {
    let Ok(mut file) = fs::File::open(path).await else {
        return false;
    };
    let mut ts_bytes = [0u8; HEADER_LEN];
    match file.read_exact(&mut ts_bytes).await {
        Ok(_) => now_ms >= u128::from_be_bytes(ts_bytes),
        // Truncated/corrupt file (< 16 bytes) -> treat as expired so it gets cleaned up.
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => true,
        Err(_) => false,
    }
}

/// Atomically replaces `dst` with `src`, avoiding the delete-then-rename race window on Windows.
async fn replace_file_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let src_owned = src.to_path_buf();
        let dst_owned = dst.to_path_buf();
        tokio::task::spawn_blocking(move || replace_file_windows(&src_owned, &dst_owned))
            .await
            .map_err(|err| std::io::Error::other(err.to_string()))?
    }
    #[cfg(not(windows))]
    {
        fs::rename(src, dst).await
    }
}

#[cfg(windows)]
fn replace_file_windows(src: &Path, dst: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    #[link(name = "kernel32")]
    extern "system" {
        fn MoveFileExW(
            lp_existing_file_name: *const u16,
            lp_new_file_name: *const u16,
            dw_flags: u32,
        ) -> i32;
    }

    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `src_w` and `dst_w` are valid NUL-terminated UTF-16 buffers live for the call.
    let ok = unsafe {
        MoveFileExW(
            src_w.as_ptr(),
            dst_w.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok != 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

fn hash_key(key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn current_unix_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn temp_cache_dir(label: &str) -> PathBuf {
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let unique = format!(
            "mh-cache-test-{}-{}-{}-{}",
            label,
            std::process::id(),
            current_unix_ms(),
            seq
        );
        std::env::temp_dir().join(unique)
    }

    #[tokio::test]
    async fn cache_roundtrip_and_overwrite() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_cache_dir("roundtrip");
        let cache = DiskCache::new(&dir)?;
        assert_eq!(cache.get("missing-key").await?, None);
        cache.set("video:abc", b"payload-v1", 60).await?;
        assert_eq!(cache.get("video:abc").await?, Some(b"payload-v1".to_vec()));
        cache.set("video:abc", b"payload-v2", 60).await?;
        assert_eq!(cache.get("video:abc").await?, Some(b"payload-v2".to_vec()));
        cache.delete("video:abc").await?;
        assert_eq!(cache.get("video:abc").await?, None);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn cache_ttl_expiration_and_purge() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_cache_dir("ttl");
        let cache = DiskCache::new(&dir)?;
        cache
            .set_with_ttl("short-lived", b"ephemeral", Duration::from_millis(500))
            .await?;
        cache
            .set_with_ttl("long-lived", b"persistent", Duration::from_secs(60))
            .await?;
        assert_eq!(cache.get("short-lived").await?, Some(b"ephemeral".to_vec()));
        tokio::time::sleep(Duration::from_millis(700)).await;
        assert_eq!(cache.get("short-lived").await?, None);
        assert_eq!(cache.get("long-lived").await?, Some(b"persistent".to_vec()));
        cache
            .set_with_ttl("to-purge", b"bye", Duration::from_millis(100))
            .await?;
        tokio::time::sleep(Duration::from_millis(250)).await;
        let removed = cache.purge_expired().await?;
        assert_eq!(removed, 1);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn cache_enforces_max_entries_eviction() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_cache_dir("evict");
        let cache = DiskCache::with_limits(&dir, 1024 * 1024, 3)?;
        for i in 0..6u32 {
            cache
                .set(&format!("k-{i}"), format!("val-{i}").as_bytes(), 300)
                .await?;
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        let mut count = 0usize;
        let mut rd = fs::read_dir(&dir).await?;
        while let Some(e) = rd.next_entry().await? {
            if e.path().extension().and_then(|x| x.to_str()) == Some("cache") {
                count += 1;
            }
        }
        assert!(count <= 3, "expected <= 3 cache files, found {count}");
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn cache_recovers_from_corrupted_file() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_cache_dir("corrupt");
        let cache = DiskCache::new(&dir)?;
        let corrupt_path = cache.entry_path("broken");
        fs::write(&corrupt_path, b"tiny").await?;
        assert_eq!(cache.get("broken").await?, None);
        assert!(!corrupt_path.exists());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_cache_writers_never_corrupt_entry() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = temp_cache_dir("concurrent");
        let cache = DiskCache::new(&dir)?;
        let mut handles = Vec::new();
        for idx in 0..16u32 {
            let c = cache.clone();
            handles.push(tokio::spawn(async move {
                let payload = format!("visitor-token-{idx:02}");
                c.set("yt:visitor_data:v1", payload.as_bytes(), 60).await?;
                if let Some(bytes) = c.get("yt:visitor_data:v1").await? {
                    let s = String::from_utf8_lossy(&bytes);
                    assert!(
                        s.starts_with("visitor-token-") && s.len() == "visitor-token-00".len(),
                        "corrupted concurrent cache read: {s}"
                    );
                }
                Ok::<(), PluginError>(())
            }));
        }
        for h in handles {
            h.await??;
        }
        let final_val = cache.get("yt:visitor_data:v1").await?;
        assert!(final_val.is_some());
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
