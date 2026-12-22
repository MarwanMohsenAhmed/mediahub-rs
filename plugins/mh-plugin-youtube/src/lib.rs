//! YouTube extractor plugin powered by the InnerTube API.
//!
//! Features:
//! - Hot-updatable multi-client fallback matrix (`VISIONOS`, `IOS_PRODUCER`, `TV_SAMSUNG`, `WEB`)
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
use clients::{ClientMatrix, LocaleConfig};
use mh_types::{
    Capabilities, ExtractResult, FeedPage, HostServices, PluginManifest, PluginResult,
    SearchQueryOptions, SitePlugin,
};
use po_token::{EnvPoTokenProvider, PoTokenProvider};
use std::sync::Arc;
use url::Url;

/// First-party YouTube site plugin for MediaHub.
pub struct YouTubePlugin {
    manifest: PluginManifest,
    po_token_provider: Arc<dyn PoTokenProvider>,
    locale: LocaleConfig,
    client_matrix: Arc<ClientMatrix>,
}

impl YouTubePlugin {
    /// Creates a new `YouTubePlugin` instance using the default environment PO-token provider
    /// (`MH_PO_TOKEN` / `MH_PO_TOKEN_URL`), default locale (`hl = "en"`, `gl = None`),
    /// and the compiled-in default [`ClientMatrix`].
    pub fn new() -> Self {
        Self::with_full_config(
            Arc::new(EnvPoTokenProvider),
            LocaleConfig::default(),
            Arc::new(ClientMatrix::builtin()),
        )
    }

    /// Creates a new `YouTubePlugin` instance with an explicit [`PoTokenProvider`].
    pub fn with_po_token_provider(po_token_provider: Arc<dyn PoTokenProvider>) -> Self {
        Self::with_full_config(
            po_token_provider,
            LocaleConfig::default(),
            Arc::new(ClientMatrix::builtin()),
        )
    }

    /// Creates a new `YouTubePlugin` instance with explicit [`PoTokenProvider`] and [`LocaleConfig`].
    pub fn with_config(po_token_provider: Arc<dyn PoTokenProvider>, locale: LocaleConfig) -> Self {
        Self::with_full_config(po_token_provider, locale, Arc::new(ClientMatrix::builtin()))
    }

    /// Creates a new `YouTubePlugin` instance with explicit [`PoTokenProvider`],
    /// [`LocaleConfig`], and hot-updatable [`ClientMatrix`].
    pub fn with_full_config(
        po_token_provider: Arc<dyn PoTokenProvider>,
        locale: LocaleConfig,
        client_matrix: Arc<ClientMatrix>,
    ) -> Self {
        let matrix_summary = client_matrix.summary_names();
        Self {
            manifest: PluginManifest {
                id: "youtube".to_string(),
                name: "YouTube".to_string(),
                version: env!("CARGO_PKG_VERSION").to_string(),
                description: format!("YouTube InnerTube extractor ({matrix_summary})"),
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
            client_matrix,
        }
    }

    /// Returns a shared handle to the active [`ClientMatrix`].
    pub fn client_matrix(&self) -> &Arc<ClientMatrix> {
        &self.client_matrix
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
        player::extract_video_with_matrix(
            url,
            host,
            Some(self.po_token_provider.as_ref()),
            &self.locale,
            &self.client_matrix,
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

    async fn search_with_options(
        &self,
        query: &str,
        options: &SearchQueryOptions,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        let features_csv = options.features.join(",");
        let yt_options = search::SearchOptions {
            sort: match options.sort.as_deref() {
                Some(s) => search::SearchSort::parse(s)?,
                None => search::SearchSort::default(),
            },
            filters: search::SearchFilters {
                upload_date: match options.upload_date.as_deref() {
                    Some(u) => search::UploadDateFilter::parse(u)?,
                    None => search::UploadDateFilter::default(),
                },
                duration: match options.duration.as_deref() {
                    Some(d) => search::DurationFilter::parse(d)?,
                    None => search::DurationFilter::default(),
                },
                kind: match options.kind.as_deref() {
                    Some(k) => search::KindFilter::parse(k)?,
                    None => search::KindFilter::default(),
                },
                features: search::SearchFeature::parse_list(&features_csv)?,
            },
            limit: options.limit,
            continuation: options.continuation.clone(),
        };
        search::search_youtube_with_options(query, &yt_options, &self.locale, host).await
    }

    async fn probe_secondary_formats(
        &self,
        result: &mut ExtractResult,
        host: &dyn HostServices,
    ) -> PluginResult<usize> {
        let tried: Vec<String> = result
            .item
            .formats
            .iter()
            .map(|f| f.provenance.client_name.clone())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        let (extra_formats, mut probe_warnings) = player::probe_secondary_formats_with_matrix(
            &result.item.id,
            &tried,
            host,
            Some(self.po_token_provider.as_ref()),
            &self.locale,
            &self.client_matrix,
        )
        .await;
        result.warnings.append(&mut probe_warnings);
        let added = extra_formats.len();
        if added > 0 {
            result.item.formats.extend(extra_formats);
            player::disambiguate_format_ids(&mut result.item.formats);
        }
        Ok(added)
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
