//! Pure-Rust container helpers for MediaHub (no ffmpeg dependency).
//!
//! Provides streaming WebM/Matroska and non-fragmented MP4 copy-merge for
//! combining a video track and an audio track without re-encoding.

pub mod mp4;
pub mod webm;

pub use mp4::merge_mp4;
pub use webm::{merge_webm, MuxError};
