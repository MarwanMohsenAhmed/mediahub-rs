//! Lightweight disk key-value cache with per-entry TTL expiration.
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
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs;
use tracing::{debug, warn};

/// Header size in bytes (`u128` big-endian expiration timestamp).
const HEADER_LEN: usize = 16;

/// Maximum atomic rename retry attempts under multi-process contention.
const RENAME_RETRIES: u32 = 3;

/// Monotonic per-process counter preventing temp filename collisions within the same millisecond.
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Persistent disk-backed key-value cache with TTL support.
#[derive(Debug, Clone)]
pub struct DiskCache {
    root_dir: PathBuf,
}

impl DiskCache {
    /// Creates a new `DiskCache` rooted at `root_dir`, creating the directory if needed.
    pub fn new(root_dir: impl Into<PathBuf>) -> PluginResult<Self> {
        let root_dir = root_dir.into();
        std::fs::create_dir_all(&root_dir)?;
        Ok(Self { root_dir })
    }

    /// Returns the directory where cache entries are stored.
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    /// Retrieves a cached value if it exists and has not expired.
    ///
    /// Expired or corrupted files are lazily deleted and treated as cache misses.
    pub async fn get(&self, key: &str) -> PluginResult<Option<Vec<u8>>> {
        let path = self.entry_path(key);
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
    /// temp-file write + rename with bounded retry under multi-process contention.
    pub async fn set_with_ttl(&self, key: &str, value: &[u8], ttl: Duration) -> PluginResult<()> {
        let path = self.entry_path(key);
        if ttl.is_zero() {
            let _ = fs::remove_file(&path).await;
            return Ok(());
        }

        let expires_at_ms = current_unix_ms().saturating_add(ttl.as_millis());
        let mut buf = Vec::with_capacity(HEADER_LEN + value.len());
        buf.extend_from_slice(&expires_at_ms.to_be_bytes());
        buf.extend_from_slice(value);

        // Write to a unique temporary file first, then atomically replace the target.
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let tmp_name = format!(
            "{}.{}.{}.{}.tmp",
            hash_key(key),
            std::process::id(),
            current_unix_ms(),
            seq
        );
        let tmp_path = self.root_dir.join(tmp_name);
        if let Err(err) = fs::write(&tmp_path, &buf).await {
            let _ = fs::remove_file(&tmp_path).await;
            return Err(PluginError::Cache(format!(
                "failed writing temp cache file {}: {err}",
                tmp_path.display()
            )));
        }

        let mut last_err = None;
        for attempt in 0..RENAME_RETRIES {
            match fs::rename(&tmp_path, &path).await {
                Ok(()) => return Ok(()),
                Err(first_err) => {
                    // On Windows, `rename` fails if the destination already exists.
                    let _ = fs::remove_file(&path).await;
                    match fs::rename(&tmp_path, &path).await {
                        Ok(()) => return Ok(()),
                        Err(second_err) => {
                            last_err = Some(format!("{first_err}; retry: {second_err}"));
                            if attempt + 1 < RENAME_RETRIES {
                                let backoff_ms = 10u64
                                    .saturating_mul(1u64 << attempt)
                                    .saturating_add((seq + u64::from(attempt)) % 11);
                                tokio::time::sleep(Duration::from_millis(backoff_ms)).await;
                            }
                        }
                    }
                }
            }
        }
        let _ = fs::remove_file(&tmp_path).await;
        Err(PluginError::Cache(format!(
            "failed committing cache file {} ({})",
            path.display(),
            last_err.unwrap_or_else(|| "unknown error".to_string())
        )))
    }

    /// Removes a specific key from the cache if present.
    pub async fn delete(&self, key: &str) -> PluginResult<()> {
        let path = self.entry_path(key);
        match fs::remove_file(&path).await {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(PluginError::Cache(format!(
                "failed deleting cache entry {}: {err}",
                path.display()
            ))),
        }
    }

    /// Scans the cache directory and deletes all expired entries and stale orphan `.tmp` files.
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
            if let Ok(raw) = fs::read(&path).await {
                let is_expired = if raw.len() < HEADER_LEN {
                    true
                } else {
                    let mut ts_bytes = [0u8; HEADER_LEN];
                    ts_bytes.copy_from_slice(&raw[..HEADER_LEN]);
                    now_ms >= u128::from_be_bytes(ts_bytes)
                };
                if is_expired && fs::remove_file(&path).await.is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    }

    fn entry_path(&self, key: &str) -> PathBuf {
        self.root_dir.join(format!("{}.cache", hash_key(key)))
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
            .set_with_ttl("short-lived", b"ephemeral", Duration::from_millis(60))
            .await?;
        cache
            .set_with_ttl("long-lived", b"persistent", Duration::from_secs(60))
            .await?;
        assert_eq!(cache.get("short-lived").await?, Some(b"ephemeral".to_vec()));
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(cache.get("short-lived").await?, None);
        assert_eq!(cache.get("long-lived").await?, Some(b"persistent".to_vec()));
        cache
            .set_with_ttl("to-purge", b"bye", Duration::from_millis(20))
            .await?;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let removed = cache.purge_expired().await?;
        assert_eq!(removed, 1);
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
