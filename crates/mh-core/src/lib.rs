//! Core orchestration crate for MediaHub:
//! - O(1) domain router + bare ID / schemeless URL normalization
//! - Plugin registry and request dispatcher
//! - Format selection engine (best video+audio, progressive, audio-only, max-height, explicit IDs, HLS fallback)
//! - Reusable RFC 8216 HLS (M3U8) master & media playlist parser

pub mod hls;
pub mod registry;
pub mod router;
pub mod selector;

pub use hls::{
    parse_m3u8, HlsMediaTrack, HlsPlaylist, HlsSegment, HlsVariant, MasterPlaylist, MediaPlaylist,
};
pub use registry::{Dispatcher, PluginRegistry};
pub use router::{normalize_browse_url, normalize_input_url, DomainRouter};
pub use selector::{select_formats, FormatPreset, SelectedStream};
