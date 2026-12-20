//! Core `SitePlugin` and `HostServices` traits defining the plugin boundary.

use crate::error::{PluginError, PluginResult};
use crate::manifest::PluginManifest;
use crate::media::{ExtractResult, FeedPage};
use async_trait::async_trait;
use serde::de::DeserializeOwned;
use std::collections::BTreeMap;

/// Supported HTTP methods for plugin requests via [`HostServices`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpMethod {
    Get,
    Post,
    Head,
}

/// Transport-agnostic HTTP request issued by a plugin to [`HostServices`].
#[derive(Debug, Clone)]
pub struct HttpRequest {
    pub method: HttpMethod,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body: Option<Vec<u8>>,
    pub timeout_secs: Option<u64>,
    /// Whether the host should attach session/Netscape cookies to this request.
    ///
    /// Cookie-free native client profiles (e.g. `VISIONOS`, `IOS_PRODUCER`,
    /// `ANDROID_VR`) set this to `false` to avoid leaking browser auth cookies.
    pub send_cookies: bool,
    /// Whether this request is safe to retry automatically on transient 5xx / transport errors.
    ///
    /// Defaults to `true` for `GET`/`HEAD` and `false` for `POST`. Callers issuing
    /// idempotent `POST` queries (e.g., read-only InnerTube API calls) may opt in
    /// explicitly via [`HttpRequest::with_idempotent`].
    pub idempotent: bool,
    /// Permits connecting to an explicit local loopback host (`127.0.0.1`, `::1`, `localhost`)
    /// even when `NetConfig::block_private_ips` is `true` (e.g. user-configured local `MH_PO_TOKEN_URL`).
    /// Never exempts non-loopback domains such as `127.0.0.1.nip.io` or private LAN IPs.
    pub allow_loopback: bool,
}

impl HttpRequest {
    /// Creates a `GET` request with default headers and no body.
    pub fn get(url: impl Into<String>) -> Self {
        Self {
            method: HttpMethod::Get,
            url: url.into(),
            headers: BTreeMap::new(),
            body: None,
            timeout_secs: None,
            send_cookies: true,
            idempotent: true,
            allow_loopback: false,
        }
    }

    /// Creates a `POST` request with a JSON payload and `Content-Type: application/json`.
    pub fn post_json(url: impl Into<String>, json_body: &serde_json::Value) -> PluginResult<Self> {
        let bytes = serde_json::to_vec(json_body).map_err(|err| PluginError::Parse {
            context: "serialize request JSON".to_string(),
            message: err.to_string(),
        })?;
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_string(), "application/json".to_string());
        Ok(Self {
            method: HttpMethod::Post,
            url: url.into(),
            headers,
            body: Some(bytes),
            timeout_secs: None,
            send_cookies: true,
            idempotent: false,
            allow_loopback: false,
        })
    }

    /// Inserts or replaces an HTTP header on this request (case-insensitive key replacement).
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let key = name.into().to_ascii_lowercase();
        self.headers.retain(|k, _| !k.eq_ignore_ascii_case(&key));
        self.headers.insert(key, value.into());
        self
    }

    /// Overrides the per-request timeout in seconds.
    pub fn with_timeout_secs(mut self, secs: u64) -> Self {
        self.timeout_secs = Some(secs);
        self
    }

    /// Controls whether the host attaches cookies to this request.
    pub fn with_cookies(mut self, send_cookies: bool) -> Self {
        self.send_cookies = send_cookies;
        self
    }

    /// Explicitly marks whether this request is idempotent for automatic retries.
    pub fn with_idempotent(mut self, idempotent: bool) -> Self {
        self.idempotent = idempotent;
        self
    }

    /// Explicitly allows targeting a literal loopback host (`127.0.0.1`, `::1`, `localhost`)
    /// under default SSRF-blocking `NetClient` settings.
    pub fn with_allow_loopback(mut self, allow_loopback: bool) -> Self {
        self.allow_loopback = allow_loopback;
        self
    }
}

/// Transport-agnostic HTTP response returned by [`HostServices::http`].
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    /// Single-value view of response headers (lowercase keys; last value wins).
    pub headers: BTreeMap<String, String>,
    /// Multi-value view of response headers (preserves duplicate headers such as `set-cookie`).
    pub multi_headers: BTreeMap<String, Vec<String>>,
    pub body: Vec<u8>,
    pub final_url: String,
}

impl HttpResponse {
    /// Returns the first (or canonical) value for a case-insensitive header name.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    /// Returns all values for a case-insensitive header name (e.g. `"set-cookie"`).
    pub fn header_values(&self, name: &str) -> &[String] {
        self.multi_headers
            .get(&name.to_ascii_lowercase())
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Convenience accessor for all `Set-Cookie` header values returned by upstream.
    pub fn set_cookies(&self) -> &[String] {
        self.header_values("set-cookie")
    }

    /// Decodes the response body as UTF-8 text.
    pub fn text(&self) -> PluginResult<String> {
        String::from_utf8(self.body.clone()).map_err(|err| PluginError::Parse {
            context: format!("UTF-8 decode from {}", self.final_url),
            message: err.to_string(),
        })
    }

    /// Deserializes the response body as JSON.
    pub fn json<T: DeserializeOwned>(&self) -> PluginResult<T> {
        serde_json::from_slice(&self.body).map_err(|err| PluginError::Parse {
            context: format!("JSON decode from {}", self.final_url),
            message: err.to_string(),
        })
    }
}

/// Capabilities injected by the host runtime into every plugin call.
///
/// Plugins never construct raw `reqwest::Client` instances or touch the filesystem
/// directly; instead they call `HostServices` so cookies, retries, proxies, and
/// disk caching are managed uniformly.
#[async_trait]
pub trait HostServices: Send + Sync {
    /// Executes an HTTP request with host-configured TLS, cookies, and retry policy.
    async fn http(&self, req: HttpRequest) -> PluginResult<HttpResponse>;
    /// Looks up a cached binary value by key, returning `None` on miss or expiry.
    async fn cache_get(&self, key: &str) -> PluginResult<Option<Vec<u8>>>;
    /// Stores a binary value in the host cache with a time-to-live in seconds.
    async fn cache_set(&self, key: &str, value: &[u8], ttl_secs: u64) -> PluginResult<()>;
}

/// Plugin-agnostic search options passed through [`SitePlugin::search_with_options`].
#[derive(Debug, Clone, Default)]
pub struct SearchQueryOptions {
    pub sort: Option<String>,
    pub upload_date: Option<String>,
    pub duration: Option<String>,
    pub kind: Option<String>,
    pub features: Vec<String>,
    pub limit: Option<usize>,
    pub continuation: Option<String>,
}

/// Trait implemented by every site extractor plugin in MediaHub.
#[async_trait]
pub trait SitePlugin: Send + Sync {
    /// Returns static manifest metadata and capability flags for this plugin.
    fn manifest(&self) -> &PluginManifest;
    /// Fast synchronous check for whether this plugin can handle a given URL.
    fn can_handle(&self, url: &str) -> bool;
    /// Extracts metadata and playable/downloadable formats for a media URL.
    async fn extract(&self, url: &str, host: &dyn HostServices) -> PluginResult<ExtractResult>;

    /// Searches the site and returns a page of [`MediaCard`] entries.
    async fn search(
        &self,
        query: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage>;

    /// Searches the site with structured sort/filter options.
    ///
    /// Plugins that do not support structured filters inherit the default
    /// implementation which delegates to [`SitePlugin::search`].
    async fn search_with_options(
        &self,
        query: &str,
        options: &SearchQueryOptions,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage> {
        let mut page = self
            .search(query, options.continuation.as_deref(), host)
            .await?;
        if let Some(limit) = options.limit {
            page.items.truncate(limit);
        }
        Ok(page)
    }

    /// Lazily probes secondary/fallback extraction sources for an already-extracted
    /// item (e.g. progressive formats from secondary clients) and merges any new
    /// formats/warnings into `result`. Returns the number of newly added formats.
    async fn probe_secondary_formats(
        &self,
        _result: &mut ExtractResult,
        _host: &dyn HostServices,
    ) -> PluginResult<usize> {
        Ok(0)
    }

    /// Browses a channel, playlist, or feed URL/identifier with optional pagination.
    async fn browse(
        &self,
        url_or_id: &str,
        continuation: Option<&str>,
        host: &dyn HostServices,
    ) -> PluginResult<FeedPage>;
}
