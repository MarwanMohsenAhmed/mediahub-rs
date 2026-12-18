//! O(1) domain router mapping normalized hostnames to [`mh_types::SitePlugin`] in
use mh_types::{PluginError, PluginResult, SitePlugin};
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;
/// Fast hash-table domain router.
///
/// Lookup normalizes the URL's host to lowercase and probes exact host matches
/// first, then walks parent domain suffixes (e.g. `m.youtube.com` -> `youtube.com
/// Because DNS label depth is bounded by a small constant, routing is O(1).
#[derive(Default)]
pub struct DomainRouter {
    routes: HashMap<String, Arc<dyn SitePlugin>>,
}
impl DomainRouter {
    /// Creates an empty router.
    pub fn new() -> Self {
        Self {
            routes: HashMap::new(),
        }
    }
    /// Registers all domains declared in `plugin.manifest().domains`.
    pub fn register(&mut self, plugin: Arc<dyn SitePlugin>) {
        for domain in &plugin.manifest().domains {
            let normalized = normalize_domain(domain);
            if !normalized.is_empty() {
                self.routes.insert(normalized, Arc::clone(&plugin));
            }
        }
    }
    /// Resolves a URL to its handling plugin in O(1) time.
    pub fn resolve(&self, raw_url: &str) -> PluginResult<Arc<dyn SitePlugin>> {
        let parsed = Url::parse(raw_url)
            .map_err(|err| PluginError::InvalidUrl(format!("{raw_url}: {err}")))?;
        let host = parsed
            .host_str()
            .ok_or_else(|| PluginError::InvalidUrl(format!("URL has no host: {raw_url}")))?;
        let normalized = normalize_domain(host);
        // 1. Exact host match (e.g. "music.youtube.com" or "youtu.be").
        if let Some(plugin) = self.routes.get(&normalized) {
            if plugin.can_handle(raw_url) {
                return Ok(Arc::clone(plugin));
            }
        }
        // 2. Walk parent domain suffixes (e.g. "www.youtube.com" -> "youtube.com"
        let mut slice = normalized.as_str();
        while let Some(dot_idx) = slice.find('.') {
            slice = &slice[dot_idx + 1..];
            if slice.is_empty() {
                break;
            }
            if let Some(plugin) = self.routes.get(slice) {
                if plugin.can_handle(raw_url) {
                    return Ok(Arc::clone(plugin));
                }
            }
        }
        Err(PluginError::UnsupportedDomain(normalized))
    }
    /// Returns the number of domain routes currently indexed.
    pub fn route_count(&self) -> usize {
        self.routes.len()
    }
}
fn normalize_domain(domain: &str) -> String {
    domain
        .trim()
        .trim_start_matches('.')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}
#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use mh_types::{Capabilities, ExtractResult, FeedPage, HostServices, PluginManifest};

    use super::*;
    struct DummyPlugin {
        manifest: PluginManifest,
    }
    impl DummyPlugin {
        fn new(id: &str, domains: &[&str]) -> Self {
            Self {
                manifest: PluginManifest {
                    id: id.to_string(),
                    name: id.to_string(),
                    version: "0.1.0".to_string(),
                    description: "dummy".to_string(),
                    domains: domains.iter().map(|d| (*d).to_string()).collect(),
                    capabilities: Capabilities::default(),
                },
            }
        }
    }
    #[async_trait]
    impl SitePlugin for DummyPlugin {
        fn manifest(&self) -> &PluginManifest {
            &self.manifest
        }
        fn can_handle(&self, _url: &str) -> bool {
            true
        }
        async fn extract(
            &self,
            _url: &str,
            _host: &dyn HostServices,
        ) -> PluginResult<ExtractResult> {
            Err(PluginError::Other("not implemented".to_string()))
        }
        async fn search(
            &self,
            _query: &str,
            _continuation: Option<&str>,
            _host: &dyn HostServices,
        ) -> PluginResult<FeedPage> {
            Err(PluginError::Other("not implemented".to_string()))
        }
        async fn browse(
            &self,
            _url_or_id: &str,
            _continuation: Option<&str>,
            _host: &dyn HostServices,
        ) -> PluginResult<FeedPage> {
            Err(PluginError::Other("not implemented".to_string()))
        }
    }
    #[test]
    fn resolves_exact_and_subdomain_routes() -> Result<(), Box<dyn std::error::Error>> {
        let mut router = DomainRouter::new();
        router.register(Arc::new(DummyPlugin::new(
            "youtube",
            &["youtube.com", "youtu.be"],
        )));
        router.register(Arc::new(DummyPlugin::new("vimeo", &["vimeo.com"])));
        let p1 = router.resolve("https://www.youtube.com/watch?v=dQw4w9WgXcQ")?;
        assert_eq!(p1.manifest().id, "youtube");
        let p2 = router.resolve("https://m.youtube.com/watch?v=dQw4w9WgXcQ")?;
        assert_eq!(p2.manifest().id, "youtube");
        let p3 = router.resolve("https://youtu.be/dQw4w9WgXcQ")?;
        assert_eq!(p3.manifest().id, "youtube");
        let p4 = router.resolve("https://VIMEO.COM/123456")?;
        assert_eq!(p4.manifest().id, "vimeo");
        let err = router.resolve("https://unknown.example.org/video/1");
        assert!(matches!(err, Err(PluginError::UnsupportedDomain(_))));
        let bad = router.resolve("not-a-valid-url");
        assert!(matches!(bad, Err(PluginError::InvalidUrl(_))));
        Ok(())
    }
}
