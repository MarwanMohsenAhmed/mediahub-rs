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
    match err.raw_os_error() {
        // POSIX EFBIG (27), ENOSPC (28), EDQUOT (122 Linux / 69 macOS/BSD),
        // Windows ERROR_DISK_FULL (112) / ERROR_HANDLE_DISK_FULL (39).
        Some(27 | 28 | 39 | 69 | 112 | 122) => true,
        _ => {
            let msg = err.to_string().to_ascii_lowercase();
            msg.contains("file too large")
                || msg.contains("no space left")
                || msg.contains("disk quota")
                || msg.contains("not enough space")
        }
    }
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
    fn classifies_efbig_and_enospc_as_disk_limit() {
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

        let not_found = std::io::Error::new(std::io::ErrorKind::NotFound, "missing");
        assert!(matches!(classify_io_error(not_found), PluginError::Io(_)));
    }
}
