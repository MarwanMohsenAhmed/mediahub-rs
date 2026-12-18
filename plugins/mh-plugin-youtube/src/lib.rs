//! YouTube extractor plugin powered by the InnerTube API.
//!
//! Features:
//! - Multi-client fallback matrix (`ANDROID_VR`, `IOS`, `TV`, `WEB`)
//! - Direct-URL format extraction with full [`mh_types::FormatProvenance`]
//! - Typed errors for signature decipher, PO token, and SABR requirements
//! - Search and channel/playlist browsing with continuation pagination
//! - Defensive JSON walking with zero `unwrap()` calls
pub mod browse;
pub mod clients;
pub mod json_walk;
pub mod player;
pub mod search;
use async_trait::async_trait;
use mh_types::{
    Capabilities, ExtractResult, FeedPage, HostServices, PluginManifest, PluginResult, SitePlugin,
};
use url::Url;
/// First-party YouTube site plugin for MediaHub.
pub struct YouTubePlugin {
    manifest: PluginManifest,
}
impl YouTubePlugin {
    /// Creates a new `YouTubePlugin` instance.
    pub fn new() -> Self {
        Self {
            manifest: PluginManifest {
                id: "youtube".to_string(),
                name: "YouTube".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: "YouTube InnerTube extractor (ANDROID_VR, IOS, TV, WEB)".to_string(),
                domains: vec![
                    "youtube.com".to_string(),
                    "youtu.be".to_string(),
                    "music.youtube.com".to_string(),
                    "youtube-nocookie.com".to_string(),
                ],
                capabilities: Capabilities {
                    extract_item: true,
                    search: true,
                    browse_channel: true,
                    browse_playlist: true,
                    live_streams: true,
                    requires_cookies: false,
                },
            },
        }
    }
}
impl Default for YouTubePlugin {
    fn default() -> Self {
        Self::new()
    }
}
#[async_trait]
impl SitePlugin for YouTubePlugin {
    fn manifest(&self) -> &PluginManifest {
        &self.manifest
    }
    fn can_handle(&self, raw_url: &str) -> bool {
        let Ok(parsed) = Url::parse(raw_url) else {
            return false;
        };
        let Some(host) = parsed.host_str() else {
            return false;
        };
        let host = host.to_ascii_lowercase();
        host == "youtu.be"
            || host == "youtube.com"
            || host.ends_with(".youtube.com")
            || host == "youtube-nocookie.com"
            || host.ends_with(".youtube-nocookie.com")
    }
    async fn extract(&self, url: &str, host: &dyn HostServices) -> PluginResult<ExtractResult> {
        player::extract_video(url, host).await
    }
    async fn search(
        &self,
        query: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        search::search_youtube(query, continuation, host).await
    }
    async fn browse(
        &self,
        url_or_id: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        browse::browse_youtube(url_or_id, continuation, host).await
    }
}
