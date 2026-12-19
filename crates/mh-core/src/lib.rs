//! Core plugin registry, O(1) domain router, URL normalizer, format selector,
//! and RFC 8216 HLS M3U8 parser for MediaHub.

pub mod format_select;
pub mod hls;
pub mod registry;
pub mod router;
pub mod selector;

pub use format_select::{
    default_selector, select_with_expression, validate_selector, FormatSelection, SelectorError,
    SortKey, SortKeySpec, SortSpec, DEFAULT_SELECTOR,
};
pub use hls::{
    parse_m3u8, HlsKey, HlsMediaTrack, HlsPlaylist, HlsSegment, HlsVariant, MasterPlaylist,
    MediaPlaylist,
};
pub use registry::{Dispatcher, PluginRegistry};
pub use router::{normalize_browse_url, normalize_input_url, DomainRouter};
pub use selector::{
    select_formats, select_formats_with_lang, select_formats_with_options,
    select_formats_with_prefs, AudioCodecPref, FormatPreset, SelectedStream, VideoCodecPref,
};
