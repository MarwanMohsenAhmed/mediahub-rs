//! Sidecar `.part.meta` bitmap tracking completed 1 MiB byte-range chunks for safe resume.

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
}

impl PartMeta {
    pub(crate) fn new(total_len: u64, chunk_size: u64) -> Self {
        let count = total_len.div_ceil(chunk_size) as usize;
        Self {
            total_len,
            chunk_size,
            completed: vec![false; count],
        }
    }

    pub(crate) fn completed_bytes(&self) -> u64 {
        let mut bytes = 0u64;
        for (idx, done) in self.completed.iter().enumerate() {
            if *done {
                let start = (idx as u64) * self.chunk_size;
                let end = (start + self.chunk_size).min(self.total_len);
                bytes += end.saturating_sub(start);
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
        format!("v1\n{}\n{}\n{}\n", self.total_len, self.chunk_size, bits)
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        let mut lines = raw.lines();
        if lines.next()? != "v1" {
            return None;
        }
        let total_len: u64 = lines.next()?.trim().parse().ok()?;
        let chunk_size: u64 = lines.next()?.trim().parse().ok()?;
        let bits = lines.next()?.trim();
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
