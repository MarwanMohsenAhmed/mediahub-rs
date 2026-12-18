//! Progress reporting types emitted over a `tokio::sync::mpsc` channel.
/// Lifecycle phase of an active download job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadPhase {
    Starting,
    Downloading,
    Muxing,
    Finished,
}
/// Snapshot of download progress sent to CLI or GUI subscribers.
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    /// Human-readable label for the current file or track (e.g. `"video"`, `"audi
    pub label: String,
    /// Current lifecycle phase.
    pub phase: DownloadPhase,
    /// Total bytes written so far (including resumed bytes).
    pub downloaded_bytes: u64,
    /// Total expected bytes if known from `Content-Length` or format metadata.
    pub total_bytes: Option<u64>,
    /// Smoothed transfer speed in bytes per second.
    pub speed_bps: f64,
}
impl DownloadProgress {
    /// Returns completion percentage in `0.0..=100.0` if `total_bytes` is known a
    pub fn percent(&self) -> Option<f64> {
        let total = self.total_bytes?;
        if total == 0 {
            return None;
        }
        Some(((self.downloaded_bytes as f64 / total as f64) * 100.0).min(100.0))
    }
}
