//! Async HTTP downloader for MediaHub with `.part` resume, progress channel,
//! concurrent range/fragment downloading, and `ffmpeg` stream muxing/embedding.
pub mod downloader;

pub mod mux;
pub mod progress;
pub use downloader::{DownloadOptions, Downloader, SubtitleDownloadResult};
pub use mux::{
    build_ffmetadata_chapters, choose_mux_extension, mux_video_audio, mux_video_audio_with_extras,
    remux_single_with_extras, EmbedSubtitle, MuxExtras,
};
pub use progress::{DownloadPhase, DownloadProgress};
