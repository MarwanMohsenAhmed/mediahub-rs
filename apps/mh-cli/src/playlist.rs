//! Playlist/channel URL detection, `--playlist-items` range parsing, and
//! download archive persistence.

use mh_types::{PluginError, PluginResult};
use std::collections::HashSet;
use std::path::Path;

pub fn is_playlist_or_channel_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("/playlist?")
        || lower.contains("/@")
        || lower.contains("/channel/")
        || lower.contains("/c/")
        || lower.contains("/user/")
    {
        return true;
    }
    if !trimmed.contains('/')
        && !trimmed.contains(' ')
        && (trimmed.starts_with("PL")
            || trimmed.starts_with("UU")
            || trimmed.starts_with("OLAK5uy_")
            || trimmed.starts_with("UC"))
        && trimmed.len() >= 16
    {
        return true;
    }
    false
}

pub fn compute_max_browse_items(
    playlist_items: Option<&str>,
    limit: Option<usize>,
) -> Option<usize> {
    if let Some(spec) = playlist_items {
        let mut max_idx = 0usize;
        for part in spec.split(',') {
            let p = part.trim();
            if p.is_empty() {
                continue;
            }
            if let Some((a, b)) = p.split_once('-') {
                let start: usize = a.trim().parse().unwrap_or(1);
                if b.trim().is_empty() {
                    return limit;
                }
                let end: usize = b.trim().parse().unwrap_or(start);
                max_idx = max_idx.max(start).max(end);
            } else if let Ok(n) = p.parse::<usize>() {
                max_idx = max_idx.max(n);
            }
        }
        if max_idx > 0 {
            return Some(max_idx);
        }
    }
    limit
}

/// Parses a 1-indexed `--playlist-items` spec (e.g. `"1-3,5,7-"`) into deduplicated 0-indexed positions.
pub fn parse_playlist_items(spec: &str, total: usize) -> PluginResult<Vec<usize>> {
    if total == 0 {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for raw_part in spec.split(',') {
        let part = raw_part.trim();
        if part.is_empty() {
            continue;
        }
        if let Some((start_s, end_s)) = part.split_once('-') {
            let start: usize = if start_s.trim().is_empty() {
                1
            } else {
                start_s.trim().parse().map_err(|_| {
                    PluginError::Other(format!("invalid --playlist-items range '{part}'"))
                })?
            };
            let end: usize = if end_s.trim().is_empty() {
                total
            } else {
                end_s.trim().parse().map_err(|_| {
                    PluginError::Other(format!("invalid --playlist-items range '{part}'"))
                })?
            };
            if start == 0 || end < start {
                return Err(PluginError::Other(format!(
                    "invalid --playlist-items range '{part}' (indices are 1-based)"
                )));
            }
            for one_based in start..=end.min(total) {
                let zero = one_based - 1;
                if seen.insert(zero) {
                    out.push(zero);
                }
            }
        } else {
            let one_based: usize = part.parse().map_err(|_| {
                PluginError::Other(format!("invalid --playlist-items index '{part}'"))
            })?;
            if one_based == 0 {
                return Err(PluginError::Other(
                    "invalid --playlist-items index '0' (indices are 1-based)".to_string(),
                ));
            }
            if one_based <= total {
                let zero = one_based - 1;
                if seen.insert(zero) {
                    out.push(zero);
                }
            }
        }
    }
    Ok(out)
}

pub fn archive_entry_key(plugin_id: &str, item_id: &str) -> String {
    format!(
        "{} {}",
        plugin_id.trim().to_ascii_lowercase(),
        item_id.trim()
    )
}

pub async fn load_download_archive(path: &Path) -> PluginResult<HashSet<String>> {
    match tokio::fs::read_to_string(path).await {
        Ok(raw) => Ok(raw
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .map(str::to_string)
            .collect()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(HashSet::new()),
        Err(err) => Err(mh_types::classify_io_error(err)),
    }
}

pub async fn append_download_archive(path: &Path, entry: &str) -> PluginResult<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(mh_types::classify_io_error)?;
    }
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
        .map_err(mh_types::classify_io_error)?;
    file.write_all(format!("{entry}\n").as_bytes())
        .await
        .map_err(mh_types::classify_io_error)?;
    file.flush().await.map_err(mh_types::classify_io_error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_playlist_items_ranges_and_indices() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse_playlist_items("1-3,5", 10)?, vec![0, 1, 2, 4]);
        assert_eq!(parse_playlist_items("8-", 10)?, vec![7, 8, 9]);
        assert_eq!(parse_playlist_items("2,2,1-2", 5)?, vec![1, 0]);
        assert!(parse_playlist_items("0-2", 5).is_err());
        assert!(parse_playlist_items("5-2", 5).is_err());
        Ok(())
    }

    #[test]
    fn detects_playlist_and_channel_batch_urls() {
        assert!(is_playlist_or_channel_url(
            "https://www.youtube.com/playlist?list=PL1234567890abcdef"
        ));
        assert!(is_playlist_or_channel_url(
            "https://www.youtube.com/@BlenderFoundation"
        ));
        assert!(is_playlist_or_channel_url("PL1234567890abcdef"));
        assert!(!is_playlist_or_channel_url(
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        ));
        assert!(!is_playlist_or_channel_url("dQw4w9WgXcQ"));
    }

    #[tokio::test]
    async fn download_archive_roundtrip_and_skip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("mh-cli-archive-{}", std::process::id()));
        let archive_path = dir.join("archive.txt");
        let _ = tokio::fs::remove_dir_all(&dir).await;

        let empty = load_download_archive(&archive_path).await?;
        assert!(empty.is_empty());

        let key = archive_entry_key("youtube", "dQw4w9WgXcQ");
        append_download_archive(&archive_path, &key).await?;
        let loaded = load_download_archive(&archive_path).await?;
        assert!(loaded.contains("youtube dQw4w9WgXcQ"));

        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }
}
