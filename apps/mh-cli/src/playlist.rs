//! Playlist/channel URL detection, `--playlist-items` range parsing,
//! `--batch-file` input loading (file or `-` stdin), and download archive persistence.

use mh_types::{PluginError, PluginResult};
use std::collections::HashSet;
use std::io::Read;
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

/// Parses newline-delimited URLs or bare YouTube video/playlist IDs from a batch text buffer.
///
/// Strips any leading UTF-8 BOM (`\u{feff}`), trims whitespace, ignores empty lines and
/// full-line `#` comments, and preserves `#` fragments inside URLs (such as `#t=10`).
pub fn parse_batch_entries(raw: &str) -> Vec<String> {
    let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    cleaned
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

/// Loads batch download targets from `path`, or from standard input when `path == "-"`.
pub async fn load_batch_file(path: &Path) -> PluginResult<Vec<String>> {
    let raw = if path == Path::new("-") {
        tokio::task::spawn_blocking(|| {
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .map_err(mh_types::classify_io_error)?;
            Ok::<String, PluginError>(buf)
        })
        .await
        .map_err(|err| PluginError::Other(format!("failed reading batch stdin: {err}")))??
    } else {
        tokio::fs::read_to_string(path)
            .await
            .map_err(mh_types::classify_io_error)?
    };
    Ok(parse_batch_entries(&raw))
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
            .trim_start_matches('\u{feff}')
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
    let needs_leading_newline = match tokio::fs::read(path).await {
        Ok(bytes) => !bytes.is_empty() && !bytes.ends_with(b"\n"),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
        Err(err) => return Err(mh_types::classify_io_error(err)),
    };
    use tokio::io::AsyncWriteExt;
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .await
        .map_err(mh_types::classify_io_error)?;
    let line = if needs_leading_newline {
        format!("\n{entry}\n")
    } else {
        format!("{entry}\n")
    };
    file.write_all(line.as_bytes())
        .await
        .map_err(mh_types::classify_io_error)?;
    file.sync_data()
        .await
        .map_err(mh_types::classify_io_error)?;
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

    #[test]
    fn parses_batch_file_entries_stripping_bom_comments_and_blanks() {
        let input = "\u{feff}# My download queue\n\n  dQw4w9WgXcQ  \r\n# skipped\nhttps://www.youtube.com/watch?v=-H0R6mmfA80#t=10\n   \nPL1234567890abcdef\n";
        let entries = parse_batch_entries(input);
        assert_eq!(
            entries,
            vec![
                "dQw4w9WgXcQ",
                "https://www.youtube.com/watch?v=-H0R6mmfA80#t=10",
                "PL1234567890abcdef",
            ]
        );
    }

    #[tokio::test]
    async fn download_archive_and_batch_file_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("mh-cli-archive-{}", std::process::id()));
        let archive_path = dir.join("archive.txt");
        let batch_path = dir.join("urls.txt");
        let _ = tokio::fs::remove_dir_all(&dir).await;
        tokio::fs::create_dir_all(&dir).await?;

        let empty = load_download_archive(&archive_path).await?;
        assert!(empty.is_empty());

        let key = archive_entry_key("youtube", "dQw4w9WgXcQ");
        append_download_archive(&archive_path, &key).await?;
        let loaded = load_download_archive(&archive_path).await?;
        assert!(loaded.contains("youtube dQw4w9WgXcQ"));

        tokio::fs::write(&batch_path, "# header\ndQw4w9WgXcQ\n\n-H0R6mmfA80\n").await?;
        let batch = load_batch_file(&batch_path).await?;
        assert_eq!(batch, vec!["dQw4w9WgXcQ", "-H0R6mmfA80"]);

        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }
}
