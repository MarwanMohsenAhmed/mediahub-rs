//! Strongly typed errors shared across plugins, networking, caching, and core routing.

use thiserror::Error;

/// Convenience result alias used across all MediaHub library crates.
pub type PluginResult<T> = Result<T, PluginError>;

/// Exhaustive, structured error type for extraction, networking, and plugin execution.
#[derive(Debug, Error)]
pub enum PluginError {
    /// The input URL could not be parsed or is missing required identifiers.
    #[error("invalid URL: {0}")]
    InvalidUrl(String),

    /// No registered plugin handles the host in the given URL.
    #[error("unsupported domain: {0}")]
    UnsupportedDomain(String),

    /// An HTTP or transport-level failure occurred.
    #[error("network error (status {status:?}): {message}")]
    Network {
        message: String,
        status: Option<u16>,
        retryable: bool,
    },

    /// The upstream site rejected requests due to rate limiting (e.g. HTTP 429).
    #[error("rate limited by upstream (retry after {retry_after_secs:?}s)")]
    RateLimited { retry_after_secs: Option<u64> },

    /// Failed to parse an upstream payload or extract an expected field.
    #[error("parse error in {context}: {message}")]
    Parse { context: String, message: String },

    /// The requested video, channel, playlist, or resource does not exist.
    #[error("not found: {0}")]
    NotFound(String),

    /// Content is blocked in the caller's region.
    #[error("geo-restricted: {0}")]
    GeoRestricted(String),

    /// Content requires an authenticated session or cookies.
    #[error("authentication required: {0}")]
    AuthRequired(String),

    /// Content is age-gated and requires verification or signed-in cookies.
    #[error("age-restricted: {0}")]
    AgeRestricted(String),

    /// A live stream has not started yet or has already ended without a VOD.
    #[error("live stream offline: {0}")]
    LiveStreamOffline(String),

    /// Upstream marked the media item as unplayable or unavailable for a client.
    #[error("media unavailable: {reason}")]
    Unavailable { reason: String },

    /// The stream URL is obfuscated via signature cipher (deferred behind seam).
    #[error("decipher required for client '{client}': {detail}")]
    DecipherRequired { client: String, detail: String },

    /// Upstream requires a Proof-of-Origin (PO) token (deferred behind seam).
    #[error("PO token required for client '{client}': {detail}")]
    PoTokenRequired { client: String, detail: String },

    /// Upstream only returned SABR streaming endpoints (deferred behind seam).
    #[error("SABR streaming required for client '{client}': {detail}")]
    SabrRequired { client: String, detail: String },

    /// Every client profile in a fallback matrix failed to extract playable formats.
    #[error("all client profiles failed: {0:?}")]
    AllClientsFailed(Vec<String>),

    /// Downloaded payload failed size or container integrity validation.
    #[error("corrupt or incomplete download: {reason}")]
    CorruptDownload { reason: String },

    /// Filesystem file-size limit (`EFBIG` / `RLIMIT_FSIZE`), disk full (`ENOSPC`),
    /// or disk quota (`EDQUOT`) exceeded during write.
    #[error("disk or file-size limit exceeded: {reason}")]
    DiskLimit { reason: String },

    /// Cache read/write failure.
    #[error("cache error: {0}")]
    Cache(String),

    /// Filesystem or OS I/O error.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    /// Catch-all for unexpected plugin or runtime errors.
    #[error("{0}")]
    Other(String),
}

/// Classifies an OS I/O error, promoting `EFBIG` (file-size limit / `RLIMIT_FSIZE`),
/// `ENOSPC` (no space left on device), and `EDQUOT` (disk quota) into [`PluginError::DiskLimit`].
pub fn classify_io_error(err: std::io::Error) -> PluginError {
    if is_disk_limit_io_error(&err) {
        PluginError::DiskLimit {
            reason: err.to_string(),
        }
    } else {
        PluginError::Io(err)
    }
}

/// Returns `true` when `err` represents a file-size limit, full disk, or quota exhaustion.
pub fn is_disk_limit_io_error(err: &std::io::Error) -> bool {
    let raw_match = match err.raw_os_error() {
        Some(code) => is_disk_limit_os_code(code),
        None => false,
    };
    if raw_match {
        return true;
    }
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("file too large")
        || msg.contains("no space left")
        || msg.contains("disk quota")
        || msg.contains("not enough space")
}

#[cfg(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
fn is_disk_limit_os_code(code: i32) -> bool {
    // BSD/macOS: EFBIG (27), ENOSPC (28), EDQUOT (69)
    matches!(code, 27 | 28 | 69)
}

#[cfg(all(
    unix,
    not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))
))]
fn is_disk_limit_os_code(code: i32) -> bool {
    // Linux/Android: EFBIG (27), ENOSPC (28), EDQUOT (122)
    matches!(code, 27 | 28 | 122)
}

#[cfg(windows)]
fn is_disk_limit_os_code(code: i32) -> bool {
    // Windows: ERROR_HANDLE_DISK_FULL (39), ERROR_DISK_FULL (112)
    matches!(code, 39 | 112)
}

#[cfg(not(any(unix, windows)))]
fn is_disk_limit_os_code(_code: i32) -> bool {
    false
}

impl PluginError {
    /// Returns `true` if a caller (such as a client-matrix fallback loop) should
    /// try an alternative client profile instead of aborting immediately.
    ///
    /// Transport-level failures (`Network { status: None, .. }`, e.g. offline,
    /// DNS failure, or dead proxy) and disk limits abort immediately rather than
    /// burning time across every client in the matrix.
    pub fn should_try_next_client(&self) -> bool {
        matches!(
            self,
            Self::DecipherRequired { .. }
                | Self::PoTokenRequired { .. }
                | Self::SabrRequired { .. }
                | Self::AuthRequired(_)
                | Self::AgeRestricted(_)
                | Self::Unavailable { .. }
                | Self::Network {
                    status: Some(_),
                    ..
                }
                | Self::RateLimited { .. }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_platform_disk_limit_codes_without_cross_os_collisions() {
        #[cfg(unix)]
        {
            let efbig = std::io::Error::from_raw_os_error(27);
            assert!(matches!(
                classify_io_error(efbig),
                PluginError::DiskLimit { .. }
            ));
            let enospc = std::io::Error::from_raw_os_error(28);
            assert!(matches!(
                classify_io_error(enospc),
                PluginError::DiskLimit { .. }
            ));
            #[cfg(target_os = "linux")]
            {
                let enotempty = std::io::Error::from_raw_os_error(39);
                assert!(matches!(classify_io_error(enotempty), PluginError::Io(_)));
            }
        }
        #[cfg(windows)]
        {
            let disk_full = std::io::Error::from_raw_os_error(112);
            assert!(matches!(
                classify_io_error(disk_full),
                PluginError::DiskLimit { .. }
            ));
            let handle_disk_full = std::io::Error::from_raw_os_error(39);
            assert!(matches!(
                classify_io_error(handle_disk_full),
                PluginError::DiskLimit { .. }
            ));
            // Windows code 27 is ERROR_SECTOR_NOT_FOUND, not EFBIG.
            let sector_not_found = std::io::Error::from_raw_os_error(27);
            assert!(matches!(
                classify_io_error(sector_not_found),
                PluginError::Io(_)
            ));
        }

        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        assert!(matches!(classify_io_error(not_found), PluginError::Io(_)));
    }
}
