//! Sidecar `.part.meta` bitmap tracking completed byte-range chunks and a stable,
//! URL-independent content resume key for safe, corruption-free resume.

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
    /// Stable content identity from [`mh_types::MediaFormat::resume_key`]. It is derived
    /// from upstream content fields (never from signed URLs), so resume survives URL
    /// refreshes and CDN host rotation.
    pub(crate) resume_key: Option<String>,
    /// Legacy v2 URL-derived fingerprint, parsed for backward compatibility only.
    /// Never written back to disk and never compared against URL-derived values.
    pub(crate) legacy_fingerprint: Option<String>,
}

impl PartMeta {
    #[allow(dead_code)]
    pub(crate) fn new(total_len: u64, chunk_size: u64) -> Self {
        Self::with_resume_key(total_len, chunk_size, None)
    }

    pub(crate) fn with_resume_key(
        total_len: u64,
        chunk_size: u64,
        resume_key: Option<String>,
    ) -> Self {
        let safe_chunk = chunk_size.max(1);
        let count = total_len.div_ceil(safe_chunk) as usize;
        Self {
            total_len,
            chunk_size: safe_chunk,
            completed: vec![false; count],
            resume_key,
            legacy_fingerprint: None,
        }
    }

    /// Returns `true` when on-disk chunk progress can be reused for a download with the
    /// given total length and stable content resume key.
    ///
    /// Identity is content-based (`resume_key`), never URL-based: a refreshed or
    /// host-rotated signed URL resumes instead of restarting. Legacy v1/v2 sidecars
    /// remain readable; a v2 URL fingerprint is accepted only when the caller has no
    /// content key (one-time migration).
    pub(crate) fn matches_resume(&self, total_len: u64, resume_key: Option<&str>) -> bool {
        if self.total_len != total_len {
            return false;
        }
        match (self.resume_key.as_deref(), resume_key) {
            (Some(saved), Some(current)) => saved == current,
            // One side lacks a content key (format without identity, or legacy v1 meta):
            // fall back to the length check.
            (Some(_), None) | (None, None) => true,
            // Legacy v2 sidecar carries only a URL-derived fingerprint; trust it only
            // when the caller also has no content key.
            (None, Some(_)) => self.legacy_fingerprint.is_none(),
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
        match self.resume_key.as_deref() {
            Some(key) => {
                let clean_key = key.replace(['\r', '\n'], " ");
                format!(
                    "v3\n{}\n{}\n{}\n{}\n",
                    self.total_len, self.chunk_size, clean_key, bits
                )
            }
            None => format!("v1\n{}\n{}\n{}\n", self.total_len, self.chunk_size, bits),
        }
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let mut lines = raw.lines();
        let version = lines.next()?;
        let (total_len, chunk_size, resume_key, legacy_fingerprint, bits) = match version {
            "v1" => {
                let total_len: u64 = lines.next()?.trim().parse().ok()?;
                let chunk_size: u64 = lines.next()?.trim().parse().ok()?;
                let bits = lines.next()?.trim();
                (total_len, chunk_size, None, None, bits)
            }
            "v2" => {
                // Legacy URL-derived fingerprint: retained only so an already in-flight
                // download can still be recognized; new writes never emit v2.
                let total_len: u64 = lines.next()?.trim().parse().ok()?;
                let chunk_size: u64 = lines.next()?.trim().parse().ok()?;
                let fp = lines.next()?.trim();
                let legacy_fingerprint = if fp.is_empty() {
                    None
                } else {
                    Some(fp.to_string())
                };
                let bits = lines.next()?.trim();
                (total_len, chunk_size, None, legacy_fingerprint, bits)
            }
            "v3" => {
                let total_len: u64 = lines.next()?.trim().parse().ok()?;
                let chunk_size: u64 = lines.next()?.trim().parse().ok()?;
                let key = lines.next()?.trim();
                let resume_key = if key.is_empty() {
                    None
                } else {
                    Some(key.to_string())
                };
                let bits = lines.next()?.trim();
                (total_len, chunk_size, resume_key, None, bits)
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
            resume_key,
            legacy_fingerprint,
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
    fn v3_resume_key_roundtrip_and_mismatch_rejection() {
        let key = "yt:dQw4w9WgXcQ:itag=251:drc=false:track=en.4:mime=audio/webm";
        let m = PartMeta::with_resume_key(2048, 1024, Some(key.to_string()));
        let raw = m.serialize();
        assert!(
            raw.starts_with("v3\n"),
            "expected v3 serialization, got: {raw}"
        );
        let parsed = PartMeta::parse(&raw).expect("valid v3 meta");
        assert_eq!(parsed.resume_key.as_deref(), Some(key));
        assert_eq!(parsed.legacy_fingerprint, None);
        assert!(parsed.matches_resume(2048, Some(key)));
        assert!(!parsed.matches_resume(2048, Some("yt:other:itag=251")));
        assert!(!parsed.matches_resume(4096, Some(key)));
        // A format without a content key can still resume by length.
        assert!(parsed.matches_resume(2048, None));
    }

    #[test]
    fn v3_serialization_strips_line_breaks_from_resume_key() {
        let m = PartMeta::with_resume_key(1024, 1024, Some("bad\r\nkey".to_string()));
        let raw = m.serialize();
        let parsed = PartMeta::parse(&raw).expect("valid v3 meta");
        assert_eq!(parsed.resume_key.as_deref(), Some("bad  key"));
    }

    #[test]
    fn legacy_v2_fingerprint_parses_but_only_resumes_without_content_key() {
        let legacy = "v2\n2048\n1024\n127.0.0.1:/videoplayback\n10\n";
        let parsed = PartMeta::parse(legacy).expect("valid v2 meta");
        assert_eq!(parsed.resume_key, None);
        assert_eq!(
            parsed.legacy_fingerprint.as_deref(),
            Some("127.0.0.1:/videoplayback")
        );
        assert!(parsed.completed[0]);
        assert!(!parsed.completed[1]);
        assert!(
            parsed.matches_resume(2048, None),
            "legacy v2 meta must remain usable when the caller has no resume key"
        );
        assert!(
            !parsed.matches_resume(2048, Some("yt:vid:itag=18")),
            "a v2 URL fingerprint must not be mixed with a v3 content key"
        );
        assert!(!parsed.matches_resume(4096, None));
    }

    #[test]
    fn legacy_v1_meta_still_parses_and_matches_by_length() {
        let legacy = "v1\n2048\n1024\n01\n";
        let parsed = PartMeta::parse(legacy).expect("valid v1 meta");
        assert_eq!(parsed.resume_key, None);
        assert!(parsed.matches_resume(2048, Some("yt:vid:itag=18")));
        assert!(parsed.matches_resume(2048, None));
        assert!(!parsed.matches_resume(2049, None));
    }

    #[test]
    fn rejects_malformed_v3_bitmaps_and_headers() {
        assert!(PartMeta::parse("v3\n2048\n1024\nkey\n0\n").is_none());
        assert!(PartMeta::parse("v3\n0\n1024\nkey\n0\n").is_none());
        assert!(PartMeta::parse("v3\n2048\n1024\nkey\n0x\n").is_none());
        assert!(PartMeta::parse("v4\n2048\n1024\n").is_none());
    }
}
