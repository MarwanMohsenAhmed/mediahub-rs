//! Sidecar `.part.meta` bitmap tracking completed byte-range chunks and remote
//! resource fingerprint for safe, corruption-free resume.

use std::path::Path;

use mh_types::PluginResult;
use tokio::fs;

use super::io::atomic_write_file;

/// Sidecar metadata tracking completed byte-range chunks inside a `.part` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PartMeta {
    pub(crate) total_len: u64,
    pub(crate) chunk_size: u64,
    pub(crate) completed: Vec<bool>,
    /// Optional remote resource fingerprint (ETag / Last-Modified / canonical URL)
    /// to prevent mixing chunks across different upstream files of identical length.
    pub(crate) fingerprint: Option<String>,
}

impl PartMeta {
    #[allow(dead_code)]
    pub(crate) fn new(total_len: u64, chunk_size: u64) -> Self {
        Self::with_fingerprint(total_len, chunk_size, None)
    }

    pub(crate) fn with_fingerprint(
        total_len: u64,
        chunk_size: u64,
        fingerprint: Option<String>,
    ) -> Self {
        let safe_chunk = chunk_size.max(1);
        let count = total_len.div_ceil(safe_chunk) as usize;
        Self {
            total_len,
            chunk_size: safe_chunk,
            completed: vec![false; count],
            fingerprint,
        }
    }

    pub(crate) fn matches_resume(&self, total_len: u64, fingerprint: Option<&str>) -> bool {
        if self.total_len != total_len {
            return false;
        }
        match (self.fingerprint.as_deref(), fingerprint) {
            (Some(saved), Some(current)) => saved == current,
            // If either side has no fingerprint (e.g. legacy v1 meta or server omitted headers),
            // allow resume when total_len matches.
            _ => true,
        }
    }

    pub(crate) fn completed_bytes(&self) -> u64 {
        let mut bytes = 0u64;
        for (idx, done) in self.completed.iter().enumerate() {
            if *done {
                let start = (idx as u64).saturating_mul(self.chunk_size);
                let end = start.saturating_add(self.chunk_size).min(self.total_len);
                bytes = bytes.saturating_add(end.saturating_sub(start));
            }
        }
        bytes
    }

    pub(crate) fn serialize(&self) -> String {
        let bits: String = self
            .completed
            .iter()
            .map(|&b| if b { '1' } else { '0' })
            .collect();
        match self.fingerprint.as_deref() {
            Some(fp) => {
                let clean_fp = fp.replace(['\r', '\n'], "");
                format!(
                    "v2\n{}\n{}\n{}\n{}\n",
                    self.total_len, self.chunk_size, clean_fp, bits
                )
            }
            None => format!("v1\n{}\n{}\n{}\n", self.total_len, self.chunk_size, bits),
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let mut lines = raw.lines();
        let version = lines.next()?;
        let (total_len, chunk_size, fingerprint, bits) = match version {
            "v1" => {
                let total_len: u64 = lines.next()?.trim().parse().ok()?;
                let chunk_size: u64 = lines.next()?.trim().parse().ok()?;
                let bits = lines.next()?.trim();
                (total_len, chunk_size, None, bits)
            }
            "v2" => {
                let total_len: u64 = lines.next()?.trim().parse().ok()?;
                let chunk_size: u64 = lines.next()?.trim().parse().ok()?;
                let fp = lines.next()?.trim();
                let fingerprint = if fp.is_empty() {
                    None
                } else {
                    Some(fp.to_string())
                };
                let bits = lines.next()?.trim();
                (total_len, chunk_size, fingerprint, bits)
            }
            _ => return None,
        };
        if total_len == 0 || chunk_size == 0 {
            return None;
        }
        let expected_count = total_len.div_ceil(chunk_size) as usize;
        if bits.len() != expected_count {
            return None;
        }
        let mut completed = Vec::with_capacity(expected_count);
        for b in bits.bytes() {
            match b {
                b'0' => completed.push(false),
                b'1' => completed.push(true),
                _ => return None,
            }
        }
        Some(Self {
            total_len,
            chunk_size,
            completed,
            fingerprint,
        })
    }

    pub(crate) async fn load(meta_path: &Path) -> Option<Self> {
        let raw = fs::read_to_string(meta_path).await.ok()?;
        Self::parse(&raw)
    }

    pub(crate) async fn save(&self, meta_path: &Path) -> PluginResult<()> {
        atomic_write_file(meta_path, self.serialize().as_bytes()).await
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn clamps_zero_chunk_size_without_panicking() {
        let m = PartMeta::new(100, 0);
        assert_eq!(m.chunk_size, 1);
        assert_eq!(m.completed.len(), 100);
    }

    #[test]
    fn v2_fingerprint_roundtrip_and_mismatch_rejection() {
        let m = PartMeta::with_fingerprint(2048, 1024, Some("etag:abc123".to_string()));
        let parsed = PartMeta::parse(&m.serialize()).expect("valid v2 meta");
        assert_eq!(parsed.fingerprint.as_deref(), Some("etag:abc123"));
        assert!(parsed.matches_resume(2048, Some("etag:abc123")));
        assert!(!parsed.matches_resume(2048, Some("etag:different")));
    }
}
