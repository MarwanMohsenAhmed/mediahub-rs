//! Async HTTP downloader for MediaHub with `.part` resume, progress channel,
//! dynamic concurrent range/fragment downloading, HTTP 403 URL refresh,
//! hardened subtitle downloading, and `ffmpeg` stream muxing/clipping/embedding.

pub mod downloader;
pub mod mux;
pub mod progress;

pub use downloader::{
    json3_to_vtt, vtt_to_srt, DownloadOptions, Downloader, RefreshedStream, SubtitleDownloadResult,
    UrlRefresher,
};
pub use mux::{
    audio_output_extension, build_ffmetadata_chapters, choose_mux_extension,
    choose_mux_extension_with_pref, format_ffmpeg_time, mux_video_audio,
    mux_video_audio_with_extras, parse_download_section, remux_single_with_extras,
    AudioCodecChoice, EmbedSubtitle, MergeFormat, MuxExtras, TimeSection,
};
pub use progress::{DownloadPhase, DownloadProgress};
