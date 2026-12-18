//! Plugin capability declarations and launcher application manifests.
use serde::{Deserialize, Serialize};
/// Feature flags advertised by a [`crate::SitePlugin`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capabilities {
    /// Can extract full media metadata and downloadable formats from a URL.
    pub extract_item: bool,
    /// Supports keyword search returning paginated [`crate::FeedPage`] results.
    pub search: bool,
    /// Supports browsing channel/creator pages with continuation tokens.
    pub browse_channel: bool,
    /// Supports browsing playlist pages with continuation tokens.
    pub browse_playlist: bool,
    /// Can surface live stream manifests (e.g. HLS).
    pub live_streams: bool,
    /// Indicates whether cookies are typically required for full access.
    pub requires_cookies: bool,
}
/// Static metadata describing a registered site plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginManifest {
    /// Stable lowercase identifier (e.g. `"youtube"`).
    pub id: String,
    /// Human-readable display name (e.g. `"YouTube"`).
    pub name: String,
    /// Semantic version string (e.g. `"0.1.0"`).
    pub version: String,
    /// Short description of what the plugin supports.
    pub description: String,
    /// Normalized hostnames handled by this plugin (e.g. `["youtube.com", "youtu
    pub domains: Vec<String>,
    /// Supported operations advertised to the dispatcher and UI.
    pub capabilities: Capabilities,
}

/// Classification for entries managed by the MediaHub launcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AppKind {
    /// A dedicated site frontend or desktop companion app.
    SiteApp,
    /// An external plugin binary or helper service.
    Plugin,
    /// A utility tool (e.g. muxer, transcoder, CLI wrapper).
    Tool,
}
/// On-disk TOML manifest (`mediahub-app.toml`) discovered by `mh-launcher`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LauncherAppManifest {
    /// Unique identifier used with `mh-launcher launch <id>`.
    pub id: String,
    /// Display name shown in the launcher list and future GUI cards.
    pub name: String,
    /// Version string.
    pub version: String,
    /// Category of the launchable entry.
    pub kind: AppKind,
    /// Path or command name of the executable to spawn.
    pub executable: String,
    /// Default arguments passed before any user-supplied arguments.
    #[serde(default)]
    pub args: Vec<String>,
    /// Optional working directory for the spawned process.
    #[serde(default)]
    pub working_dir: Option<String>,
    /// Optional associated domains (useful for linking site apps to plugins).
    #[serde(default)]
    pub domains: Vec<String>,
    /// Short user-facing summary.
    #[serde(default)]
    pub description: String,
}
