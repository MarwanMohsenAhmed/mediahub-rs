//! Shared domain types, traits, manifests, and typed errors for MediaHub.
//!
//! All plugins and core crates depend on `mh-types` so that extractors remain
//! decoupled from HTTP transport, caching, downloading, and UI frontends.

pub mod error;
pub mod manifest;
pub mod media;
pub mod plugin;

pub use error::{classify_io_error, is_disk_limit_io_error, PluginError, PluginResult};
pub use manifest::{AppKind, Capabilities, LauncherAppManifest, PluginManifest};
pub use media::{
    Chapter, ExtractResult, FeedPage, FormatProvenance, MediaCard, MediaCardKind, MediaFormat,
    MediaItem, SubtitleTrack, Thumbnail,
};
pub use plugin::{
    HostServices, HttpMethod, HttpRequest, HttpResponse, SearchQueryOptions, SitePlugin,
};
