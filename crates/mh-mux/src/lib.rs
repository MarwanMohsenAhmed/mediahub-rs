//! Pure-Rust container helpers for MediaHub (no ffmpeg dependency).
//!
//! Currently provides streaming WebM/Matroska copy-merge for combining a
//! video-only WebM and an Opus/audio WebM into a single WebM without
//! re-encoding.

pub mod webm;

pub use webm::{merge_webm, MuxError};
