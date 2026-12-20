//! O(1) domain router mapping normalized hostnames to [`mh_types::SitePlugin`] instances,
//! plus fast URL normalization for bare YouTube IDs and schemeless URLs.

use mh_types::{PluginError, PluginResult, SitePlugin};
use std::collections::HashMap;
use std::sync::Arc;
use url::Url;

/// Normalizes user-supplied media URLs and bare YouTube video IDs before routing.
///
/// - Bare 11-character YouTube IDs (e.g. `dQw4w9WgXcQ`) become `https://www.youtube.com/watch?v=<id>`.
/// - Schemeless URLs with a domain/path (e.g. `youtube.com/watch?v=...`, `youtu.be/...`) get `https://`.
/// - Already-schemed URLs must use `http://` or `https://`; other schemes are rejected.
/// - Empty strings, whitespace-containing text, and path traversal strings fail immediately.
pub fn normalize_input_url(raw: &str) -> PluginResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(PluginError::InvalidUrl(
            ": relative URL without a base".to_string(),
        ));
    }
    if trimmed.chars().any(char::is_whitespace) {
        return Err(PluginError::InvalidUrl(format!(
            "{trimmed}: relative URL without a base"
        )));
    }
    if trimmed.contains("://") {
        let parsed = Url::parse(trimmed)
            .map_err(|err| PluginError::InvalidUrl(format!("{trimmed}: {err}")))?;
        let scheme = parsed.scheme();
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(PluginError::InvalidUrl(format!(
                "{trimmed}: unsupported URL scheme '{scheme}'"
            )));
        }
        return Ok(trimmed.to_string());
    }
    if is_bare_youtube_video_id(trimmed) {
        return Ok(format!("https://www.youtube.com/watch?v={trimmed}"));
    }
    if looks_like_schemeless_url(trimmed) {
        let candidate = format!("https://{trimmed}");
        let parsed = Url::parse(&candidate)
            .map_err(|err| PluginError::InvalidUrl(format!("{trimmed}: {err}")))?;
        if parsed.host_str().is_some_and(|h| h.contains('.')) {
            return Ok(candidate);
        }
    }
    Err(PluginError::InvalidUrl(format!(
        "{trimmed}: relative URL without a base"
    )))
}

/// Normalizes channel/playlist browse targets (including bare `UC...`, `PL...`, `VL...`, `UU...`, `OL...` IDs).
pub fn normalize_browse_url(raw: &str) -> PluginResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_whitespace) {
        return Err(PluginError::InvalidUrl(format!(
            "{trimmed}: invalid browse target"
        )));
    }
    if !trimmed.contains('/') && !trimmed.contains(':') && !trimmed.contains('.') {
        let is_id_chars = |s: &str| {
            s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        };
        if trimmed.starts_with("UC") && trimmed.len() >= 10 && is_id_chars(trimmed) {
            return Ok(format!("https://www.youtube.com/channel/{trimmed}"));
        }
        if let Some(pl) = trimmed.strip_prefix("VL") {
            if pl.len() >= 10 && is_id_chars(pl) {
                return Ok(format!("https://www.youtube.com/playlist?list={pl}"));
            }
        }
        if (trimmed.starts_with("PL") || trimmed.starts_with("UU") || trimmed.starts_with("OL"))
            && trimmed.len() >= 10
            && is_id_chars(trimmed)
        {
            return Ok(format!("https://www.youtube.com/playlist?list={trimmed}"));
        }
    }
    normalize_input_url(trimmed)
}

fn is_bare_youtube_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn looks_like_schemeless_url(s: &str) -> bool {
    if s.starts_with('.') || s.starts_with('/') || s.starts_with('\\') || s.contains("..") {
        return false;
    }
    let host_part = s.split(['/', '?', '#']).next().unwrap_or("");
    if host_part.is_empty() || !host_part.contains('.') {
        return false;
    }
    host_part
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b':')
}

/// Fast hash-table domain router.
///
/// Lookup normalizes the URL's host to lowercase and probes exact host matches
/// first, then walks parent domain suffixes (e.g. `m.youtube.com` -> `youtube.com`).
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

    /// Resolves an `http`/`https` URL to its handling plugin in O(1) time.
    pub fn resolve(&self, raw_url: &str) -> PluginResult<Arc<dyn SitePlugin>> {
        let parsed = Url::parse(raw_url)
            .map_err(|err| PluginError::InvalidUrl(format!("{raw_url}: {err}")))?;
        let scheme = parsed.scheme();
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return Err(PluginError::InvalidUrl(format!(
                "{raw_url}: unsupported URL scheme '{scheme}'"
            )));
        }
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
        // 2. Walk parent domain suffixes (e.g. "www.youtube.com" -> "youtube.com").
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
#[allow(clippy::unwrap_used, clippy::expect_used)]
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
                    description: String::new(),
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
            Err(PluginError::Other("dummy".to_string()))
        }
        async fn search(
            &self,
            _query: &str,
            _continuation: Option<&str>,
            _host: &dyn HostServices,
        ) -> PluginResult<FeedPage> {
            Err(PluginError::Other("dummy".to_string()))
        }
        async fn browse(
            &self,
            _url_or_id: &str,
            _continuation: Option<&str>,
            _host: &dyn HostServices,
        ) -> PluginResult<FeedPage> {
            Err(PluginError::Other("dummy".to_string()))
        }
    }

    #[test]
    fn resolves_exact_and_subdomain_routes() -> Result<(), Box<dyn std::error::Error>> {
        let mut router = DomainRouter::new();
        router.register(Arc::new(DummyPlugin::new(
            "youtube",
            &["youtube.com", "youtu.be"],
        )));

        let p1 = router.resolve("https://www.youtube.com/watch?v=dQw4w9WgXcQ")?;
        assert_eq!(p1.manifest().id, "youtube");
        let p2 = router.resolve("https://music.youtube.com/watch?v=dQw4w9WgXcQ")?;
        assert_eq!(p2.manifest().id, "youtube");
        let p3 = router.resolve("https://youtu.be/dQw4w9WgXcQ")?;
        assert_eq!(p3.manifest().id, "youtube");

        assert!(matches!(
            router.resolve("https://vimeo.com/12345"),
            Err(PluginError::UnsupportedDomain(_))
        ));
        Ok(())
    }

    #[test]
    fn rejects_non_http_schemes_in_normalize_and_resolve() {
        let mut router = DomainRouter::new();
        router.register(Arc::new(DummyPlugin::new("youtube", &["youtube.com"])));

        assert!(matches!(
            normalize_input_url("file:///etc/passwd"),
            Err(PluginError::InvalidUrl(_))
        ));
        assert!(matches!(
            normalize_input_url("ftp://youtube.com/video"),
            Err(PluginError::InvalidUrl(_))
        ));
        assert!(matches!(
            router.resolve("file:///etc/passwd"),
            Err(PluginError::InvalidUrl(_))
        ));
        assert!(matches!(
            router.resolve("javascript://youtube.com/%0aalert(1)"),
            Err(PluginError::InvalidUrl(_))
        ));
    }

    #[test]
    fn normalizes_bare_ids_and_schemeless_urls() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            normalize_input_url("dQw4w9WgXcQ")?,
            "https://www.youtube.com/watch?v=dQw4w9WgXcQ"
        );
        assert_eq!(
            normalize_input_url("youtu.be/dQw4w9WgXcQ")?,
            "https://youtu.be/dQw4w9WgXcQ"
        );
        assert!(normalize_input_url("../secret").is_err());
        assert!(normalize_input_url("   ").is_err());
        Ok(())
    }
}
