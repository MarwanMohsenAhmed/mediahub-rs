//! Atomic file writes, `.part`/`.part.meta` paths, container magic-byte integrity
//! verification, and cross-platform filename sanitization hardened for Windows,
//! Linux, Android/Termux FUSE, FAT32, and exFAT filesystems.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use mh_types::{classify_io_error, PluginError, PluginResult};
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::META_TMP_SEQ;

/// Maximum Unicode scalar characters in a sanitized base filename.
const MAX_FILENAME_CHARS: usize = 120;

/// Maximum UTF-8 byte length for a sanitized base filename.
///
/// Linux, Android FUSE/Termux, ext4, F2FS, and exFAT enforce a 255-byte `NAME_MAX`.
/// Capping the sanitized base stem at 180 UTF-8 bytes guarantees safe headroom for
/// ` [11-char-id].video.mp4.part.meta` and `.sub-lang.auto.vtt` suffixes even for
/// multibyte Arabic, CJK, or emoji titles.
const MAX_FILENAME_UTF8_BYTES: usize = 180;

pub(crate) async fn replace_file_atomic(src: &Path, dst: &Path) -> std::io::Result<()> {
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

pub(crate) async fn atomic_write_file(dest_path: &Path, bytes: &[u8]) -> PluginResult<()> {
    let seq = META_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_path = PathBuf::from(format!(
        "{}.{}.{}.tmp",
        dest_path.display(),
        std::process::id(),
        seq
    ));
    let write_res = async {
        let mut f = fs::File::create(&tmp_path).await?;
        f.write_all(bytes).await?;
        f.sync_all().await
    }
    .await;
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path).await;
        return Err(classify_io_error(err));
    }
    if let Err(err) = replace_file_atomic(&tmp_path, dest_path).await {
        let _ = fs::remove_file(&tmp_path).await;
        return Err(classify_io_error(err));
    }
    Ok(())
}

pub(crate) fn make_part_path(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

pub(crate) fn make_meta_path(part_path: &Path) -> PathBuf {
    let mut os = part_path.as_os_str().to_os_string();
    os.push(".meta");
    PathBuf::from(os)
}

/// Hard download integrity gate: checks non-zero size, expected length, and
/// container magic bytes before renaming `.part` to `dest_path`.
pub(crate) async fn validate_and_commit_part(
    part_path: &Path,
    meta_path: &Path,
    dest_path: &Path,
    expected_len: Option<u64>,
    container: &str,
) -> PluginResult<()> {
    if let Err(err) = verify_file_integrity(part_path, expected_len, container).await {
        // Only remove .part on confirmed integrity corruption; preserve on transient I/O errors.
        if matches!(err, PluginError::CorruptDownload { .. }) {
            let _ = fs::remove_file(part_path).await;
            let _ = fs::remove_file(meta_path).await;
        }
        return Err(err);
    }
    if let Err(err) = replace_file_atomic(part_path, dest_path).await {
        return Err(PluginError::Other(format!(
            "failed moving {} to {}: {err}",
            part_path.display(),
            dest_path.display()
        )));
    }
    let _ = fs::remove_file(meta_path).await;
    Ok(())
}

fn is_isobmff_magic(head: &[u8]) -> bool {
    head.len() >= 8
        && matches!(
            &head[4..8],
            b"ftyp" | b"styp" | b"moov" | b"mdat" | b"free" | b"wide"
        )
}

fn is_adts_or_id3_magic(head: &[u8]) -> bool {
    (head.len() >= 2 && head[0] == 0xFF && (head[1] & 0xF0) == 0xF0)
        || (head.len() >= 3 && &head[0..3] == b"ID3")
}

/// Verifies a media file is non-empty, matches `expected_len` (when known),
/// and begins with valid container magic bytes for known container types.
pub(crate) async fn verify_file_integrity(
    path: &Path,
    expected_len: Option<u64>,
    container: &str,
) -> PluginResult<()> {
    let meta = fs::metadata(path)
        .await
        .map_err(|err| PluginError::CorruptDownload {
            reason: format!("output file missing ({}): {err}", path.display()),
        })?;
    let actual_len = meta.len();
    if actual_len == 0 {
        return Err(PluginError::CorruptDownload {
            reason: format!("downloaded file is 0 bytes ({})", path.display()),
        });
    }
    if let Some(exp) = expected_len.filter(|&n| n > 0) {
        if actual_len != exp {
            return Err(PluginError::CorruptDownload {
                reason: format!(
                    "size mismatch for {}: got {actual_len} bytes, expected {exp} bytes",
                    path.display()
                ),
            });
        }
    }

    let mut file = fs::File::open(path).await?;
    let mut header = [0u8; 16];
    let n = file.read(&mut header).await?;
    let head = &header[..n];

    let ext = container.to_ascii_lowercase();
    let valid_magic = match ext.as_str() {
        "mp4" | "m4a" | "m4v" | "mov" | "3gp" => is_isobmff_magic(head),
        "webm" | "mkv" => head.len() >= 4 && head[0..4] == [0x1A, 0x45, 0xDF, 0xA3],
        "ts" | "m2ts" => is_mpeg_ts_magic(&mut file, head, actual_len).await,
        "hls" => {
            (!head.is_empty() && head[0] == 0x47)
                || is_isobmff_magic(head)
                || is_adts_or_id3_magic(head)
        }
        _ => true,
    };

    if !valid_magic {
        return Err(PluginError::CorruptDownload {
            reason: format!("container magic-byte check failed for '{ext}' ({actual_len} bytes)"),
        });
    }
    Ok(())
}

fn is_windows_reserved_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end();
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "CONIN$"
            | "CONOUT$"
            | "CLOCK$"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

async fn is_mpeg_ts_magic(file: &mut fs::File, head: &[u8], actual_len: u64) -> bool {
    if head.is_empty() || head[0] != 0x47 {
        return false;
    }
    if actual_len <= 188 {
        return true;
    }
    use tokio::io::AsyncSeekExt;
    if file.seek(std::io::SeekFrom::Start(188)).await.is_err() {
        return false;
    }
    let mut b = [0u8; 1];
    matches!(file.read_exact(&mut b).await, Ok(1) if b[0] == 0x47)
}

/// Sanitizes an arbitrary media title into a safe cross-platform filename.
///
/// Enforces Windows/FAT32/exFAT/Android-FUSE safety:
/// - Replaces filesystem-forbidden punctuation (`< > : " / \ | ? *`) and control chars with `_`
/// - Strips Unicode bidirectional override/isolate characters to prevent RTL filename spoofing
/// - Caps output at both 120 characters and 180 UTF-8 bytes so `.part.meta` suffixes never hit
///   the 255-byte `NAME_MAX` limit on Linux/Termux/Android/exFAT
/// - Strips leading/trailing dots and spaces and guards Windows reserved device names (`CON`, `NUL`, etc.)
pub fn sanitize_filename(input: &str) -> String {
    let mut out = String::new();
    let mut char_count = 0usize;
    for ch in input.chars() {
        if is_bidi_control(ch) {
            continue;
        }
        let mapped = if matches!(
            ch,
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\u{007F}'
        ) || ch.is_control()
        {
            '_'
        } else {
            ch
        };
        let next_len = out.len() + mapped.len_utf8();
        if char_count >= MAX_FILENAME_CHARS || next_len > MAX_FILENAME_UTF8_BYTES {
            break;
        }
        out.push(mapped);
        char_count += 1;
    }
    let mut trimmed = out.as_str();
    loop {
        let next = trimmed.trim().trim_matches('.');
        if next == trimmed {
            break;
        }
        trimmed = next;
    }
    if trimmed.is_empty() {
        "mediahub_download".to_string()
    } else if is_windows_reserved_device_name(trimmed) {
        format!("_{trimmed}")
    } else {
        trimmed.to_string()
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;

    #[test]
    fn sanitize_enforces_utf8_byte_cap_and_strips_bidi_and_dots() {
        // 100 4-byte emoji characters would be 400 UTF-8 bytes without byte capping.
        let long_emoji = "\u{1F3B5}".repeat(100);
        let sanitized = sanitize_filename(&long_emoji);
        assert!(
            sanitized.len() <= MAX_FILENAME_UTF8_BYTES,
            "byte length {} exceeded cap {}",
            sanitized.len(),
            MAX_FILENAME_UTF8_BYTES
        );
        assert!(!sanitized.is_empty());

        // Bidi override characters are stripped cleanly.
        let spoofed = "track\u{202E}gpj.mp4";
        let clean = sanitize_filename(spoofed);
        assert!(!clean.contains('\u{202E}'));
        assert_eq!(clean, "trackgpj.mp4");

        // Leading/trailing dots and control chars are sanitized.
        assert_eq!(sanitize_filename("...hello\x07world..."), "hello_world");
        assert_eq!(sanitize_filename("..."), "mediahub_download");
    }
}
