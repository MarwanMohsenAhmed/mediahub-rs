//! Plugin registry and high-level dispatcher coordinating plugins and host services.

use crate::router::{normalize_browse_url, normalize_input_url, DomainRouter};
use mh_types::{
    ExtractResult, FeedPage, HostServices, PluginError, PluginManifest, PluginResult,
    SearchQueryOptions, SitePlugin,
};
use std::collections::HashMap;
use std::sync::Arc;
use tracing::debug;

/// Stores registered plugins by ID and indexes their domains in a [`DomainRouter`].
#[derive(Default)]
pub struct PluginRegistry {
    by_id: HashMap<String, Arc<dyn SitePlugin>>,
    order: Vec<String>,
    router: DomainRouter,
}

impl PluginRegistry {
    /// Creates an empty plugin registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a plugin, indexing both its ID and all declared domains.
    pub fn register(&mut self, plugin: Arc<dyn SitePlugin>) {
        let id = plugin.manifest().id.clone();
        if !self.by_id.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.router.register(Arc::clone(&plugin));
        self.by_id.insert(id, plugin);
    }

    /// Looks up a plugin by its manifest ID (e.g. `"youtube"`).
    pub fn get(&self, plugin_id: &str) -> Option<Arc<dyn SitePlugin>> {
        self.by_id.get(plugin_id).cloned()
    }

    /// Resolves a URL to its handling plugin via the O(1) domain router.
    pub fn resolve_url(&self, url: &str) -> PluginResult<Arc<dyn SitePlugin>> {
        self.router.resolve(url)
    }

    /// Lists manifests of all registered plugins in registration order.
    pub fn list_manifests(&self) -> Vec<&PluginManifest> {
        self.order
            .iter()
            .filter_map(|id| self.by_id.get(id).map(|p| p.manifest()))
            .collect()
    }
}

/// Strips query, fragment, and userinfo before logging a URL.
fn redact_url_for_log(raw: &str) -> String {
    url::Url::parse(raw)
        .map(|mut parsed| {
            parsed.set_query(None);
            parsed.set_fragment(None);
            let _ = parsed.set_password(None);
            let _ = parsed.set_username("");
            parsed.to_string()
        })
        .unwrap_or_else(|_| "<invalid-url>".to_string())
}

/// Top-level facade combining a [`PluginRegistry`] with [`HostServices`].
pub struct Dispatcher {
    registry: PluginRegistry,
    host: Arc<dyn HostServices>,
}

impl Dispatcher {
    /// Creates a new `Dispatcher`.
    pub fn new(registry: PluginRegistry, host: Arc<dyn HostServices>) -> Self {
        Self { registry, host }
    }

    /// Accesses the underlying plugin registry.
    pub fn registry(&self) -> &PluginRegistry {
        &self.registry
    }

    /// Extracts metadata and formats for `url` (or bare YouTube ID / schemeless URL) using the matching plugin.
    pub async fn extract(&self, url: &str) -> PluginResult<ExtractResult> {
        let normalized = normalize_input_url(url)?;
        let plugin = self.registry.resolve_url(&normalized)?;
        debug!(plugin_id = %plugin.manifest().id, url = %redact_url_for_log(&normalized), "dispatching extract");
        plugin.extract(&normalized, self.host.as_ref()).await
    }

    /// Searches a specific plugin by ID (e.g. `"youtube"`).
    pub async fn search(
        &self,
        plugin_id: &str,
        query: &str,
        continuation: Option<&str>,
    ) -> PluginResult<FeedPage> {
        let plugin = self
            .registry
            .get(plugin_id)
            .ok_or_else(|| PluginError::NotFound(format!("plugin '{plugin_id}' not found")))?;
        if !plugin.manifest().capabilities.search {
            return Err(PluginError::Other(format!(
                "plugin '{plugin_id}' does not support search"
            )));
        }
        debug!(plugin_id, query, "dispatching search");
        plugin.search(query, continuation, self.host.as_ref()).await
    }

    /// Searches a specific plugin by ID with structured sort/filter options.
    pub async fn search_with_options(
        &self,
        plugin_id: &str,
        query: &str,
        options: &SearchQueryOptions,
    ) -> PluginResult<FeedPage> {
        let plugin = self
            .registry
            .get(plugin_id)
            .ok_or_else(|| PluginError::NotFound(format!("plugin '{plugin_id}' not found")))?;
        if !plugin.manifest().capabilities.search {
            return Err(PluginError::Other(format!(
                "plugin '{plugin_id}' does not support search"
            )));
        }
        debug!(plugin_id, query, "dispatching search_with_options");
        plugin
            .search_with_options(query, options, self.host.as_ref())
            .await
    }

    /// Lazily probes secondary/fallback format sources via the item's owning plugin.
    pub async fn probe_secondary_formats(&self, result: &mut ExtractResult) -> PluginResult<usize> {
        let Some(plugin) = self.registry.get(&result.item.plugin_id) else {
            return Ok(0);
        };
        plugin
            .probe_secondary_formats(result, self.host.as_ref())
            .await
    }

    /// Browses a channel or playlist URL/ID using the matching plugin.
    pub async fn browse(&self, url: &str, continuation: Option<&str>) -> PluginResult<FeedPage> {
        let normalized = normalize_browse_url(url)?;
        let plugin = self.registry.resolve_url(&normalized)?;
        debug!(plugin_id = %plugin.manifest().id, url = %redact_url_for_log(&normalized), "dispatching browse");
        plugin
            .browse(&normalized, continuation, self.host.as_ref())
            .await
    }
}
