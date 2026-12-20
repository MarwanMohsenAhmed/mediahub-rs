//! Core plugin registry, O(1) domain router, URL normalizer, unified format selector,
//! and RFC 8216 HLS M3U8 parser for MediaHub.

pub mod hls;
pub mod registry;
pub mod router;
pub mod selector;

pub use hls::{
    parse_m3u8, HlsKey, HlsMediaTrack, HlsPlaylist, HlsSegment, HlsVariant, MasterPlaylist,
    MediaPlaylist,
};
pub use registry::{Dispatcher, PluginRegistry};
pub use router::{normalize_browse_url, normalize_input_url, DomainRouter};
pub use selector::{
    default_selector, select_formats, select_formats_with_lang, select_formats_with_options,
    select_formats_with_prefs, select_with_expression, validate_selector, AudioCodecPref,
    FormatPreset, FormatSelection, SelectedStream, SelectorError, SortKey, SortKeySpec, SortSpec,
    VideoCodecPref, DEFAULT_SELECTOR,
};
