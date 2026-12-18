//! YouTube extractor plugin powered by the InnerTube API.
//!
//! Features:
//! - Multi-client fallback matrix (`VISIONOS`, `IOS_PRODUCER`, `TV_SAMSUNG`, `WEB`)
//! - Configurable `hl`/`gl` locale support (e.g. `--hl ar --gl EG`)
//! - Direct-URL format extraction with full [`mh_types::FormatProvenance`]
//! - Pluggable Proof-of-Origin (`PoTokenProvider`: static token + `bgutil` HTTP)
//! - Typed errors for signature decipher, PO token, and SABR requirements
//! - Search and channel/playlist browsing with continuation pagination
//! - Defensive JSON walking with zero `unwrap()` calls

pub mod browse;
pub mod clients;
pub mod json_walk;
pub mod player;
pub mod po_token;
pub mod search;

use async_trait::async_trait;
use clients::LocaleConfig;
use mh_types::{
    Capabilities, ExtractResult, FeedPage, HostServices, PluginManifest, PluginResult, SitePlugin,
};
use po_token::{EnvPoTokenProvider, PoTokenProvider};
use std::sync::Arc;
use url::Url;

/// First-party YouTube site plugin for MediaHub.
pub struct YouTubePlugin {
    manifest: PluginManifest,
    po_token_provider: Arc<dyn PoTokenProvider>,
    locale: LocaleConfig,
}

impl YouTubePlugin {
    /// Creates a new `YouTubePlugin` instance using the default environment PO-token provider
    /// (`MH_PO_TOKEN` / `MH_PO_TOKEN_URL`) and default locale (`hl = "en"`, `gl = None`).
    pub fn new() -> Self {
        Self::with_config(Arc::new(EnvPoTokenProvider), LocaleConfig::default())
    }

    /// Creates a new `YouTubePlugin` instance with an explicit [`PoTokenProvider`].
    pub fn with_po_token_provider(po_token_provider: Arc<dyn PoTokenProvider>) -> Self {
        Self::with_config(po_token_provider, LocaleConfig::default())
    }

    /// Creates a new `YouTubePlugin` instance with explicit [`PoTokenProvider`] and [`LocaleConfig`].
    pub fn with_config(po_token_provider: Arc<dyn PoTokenProvider>, locale: LocaleConfig) -> Self {
        Self {
            manifest: PluginManifest {
                id: "youtube".to_string(),
                name: "YouTube".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description:
                    "YouTube InnerTube extractor (VISIONOS, IOS_PRODUCER, TV_SAMSUNG, WEB)"
                        .to_string(),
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
            po_token_provider,
            locale,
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
        player::extract_video_with_options(
            url,
            host,
            Some(self.po_token_provider.as_ref()),
            &self.locale,
        )
        .await
    }

    async fn search(
        &self,
        query: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        search::search_youtube_with_locale(query, continuation, host, &self.locale).await
    }

    async fn browse(
        &self,
        url_or_id: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        browse::browse_youtube_with_locale(url_or_id, continuation, host, &self.locale).await
    }
}
