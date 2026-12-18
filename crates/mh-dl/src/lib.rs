//! Async HTTP downloader for MediaHub with `.part` resume, progress channel,
//! concurrent range/fragment downloading, and `ffmpeg` stream muxing.
pub mod downloader;

pub mod mux;
pub mod progress;
pub use downloader::{DownloadOptions, Downloader};
pub use mux::{choose_mux_extension, mux_video_audio};
pub use progress::{DownloadPhase, DownloadProgress};
