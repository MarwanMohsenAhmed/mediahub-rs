//! Pluggable Proof-of-Origin (PO) token provider seam for YouTube InnerTube.
//!
//! Supports:
//! - Static token override (`--po-token` / `MH_PO_TOKEN`)
//! - `bgutil-ytdlp-pot-provider`-compatible HTTP endpoint (`--po-token-url` / `MH_PO_TOKEN_URL`)
//!   with TTL disk caching via [`HostServices`] and graceful fallback when unreachable.

use async_trait::async_trait;
use mh_types::{HostServices, HttpRequest};
use serde_json::{json, Value};
use std::sync::Arc;
use tracing::{debug, warn};
use url::Url;

/// Default TTL for cached PO tokens fetched from an external provider (6 hours).
const PO_TOKEN_CACHE_TTL_SECS: u64 = 6 * 60 * 60;

/// The two PO-token bindings YouTube expects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PoTokenContext {
    /// Player request token (`serviceIntegrityDimensions.poToken`), bound to `visitorData` when available.
    Player,
    /// GVS playback URL token (`pot` query parameter), bound to the video ID.
    Gvs,
}

/// Async provider for YouTube Proof-of-Origin (`poToken`) values.
#[async_trait]
pub trait PoTokenProvider: Send + Sync {
    /// Returns a PO token bound to `video_id` (or `visitor_data`), or `None` if unavailable.
    async fn get_po_token(
        &self,
        video_id: &str,
        visitor_data: Option<&str>,
        host: &dyn HostServices,
    ) -> Option<String>;

    /// Returns a PO token for a specific context (`Player` vs `Gvs`).
    ///
    /// The default falls back to [`Self::get_po_token`] so simple providers keep working.
    async fn get_po_token_for(
        &self,
        context: PoTokenContext,
        video_id: &str,
        visitor_data: Option<&str>,
        host: &dyn HostServices,
    ) -> Option<String> {
        let _ = context;
        self.get_po_token(video_id, visitor_data, host).await
    }
}

/// Returns a pre-configured static PO token (from `--po-token` or `MH_PO_TOKEN`).
#[derive(Debug, Clone)]
pub struct StaticPoTokenProvider {
    token: String,
}

impl StaticPoTokenProvider {
    pub fn new(token: impl Into<String>) -> Self {
        Self {
            token: token.into().trim().to_string(),
        }
    }
}

#[async_trait]
impl PoTokenProvider for StaticPoTokenProvider {
    async fn get_po_token(
        &self,
        _video_id: &str,
        _visitor_data: Option<&str>,
        _host: &dyn HostServices,
    ) -> Option<String> {
        if self.token.is_empty() {
            None
        } else {
            Some(self.token.clone())
        }
    }
}

/// HTTP PO-token provider compatible with `bgutil-ytdlp-pot-provider` (`POST /get_pot`).
#[derive(Debug, Clone)]
pub struct BgutilHttpProvider {
    base_url: String,
    ttl_secs: u64,
}

impl BgutilHttpProvider {
    pub fn new(base_url: impl Into<String>) -> Self {
        let base = base_url.into().trim().trim_end_matches('/').to_string();
        Self {
            base_url: base,
            ttl_secs: PO_TOKEN_CACHE_TTL_SECS,
        }
    }

    fn endpoint_url(&self) -> String {
        if self.base_url.ends_with("/get_pot") {
            self.base_url.clone()
        } else {
            format!("{}/get_pot", self.base_url)
        }
    }
}

#[async_trait]
impl PoTokenProvider for BgutilHttpProvider {
    async fn get_po_token(
        &self,
        video_id: &str,
        visitor_data: Option<&str>,
        host: &dyn HostServices,
    ) -> Option<String> {
        self.get_po_token_for(PoTokenContext::Gvs, video_id, visitor_data, host)
            .await
    }

    async fn get_po_token_for(
        &self,
        context: PoTokenContext,
        video_id: &str,
        visitor_data: Option<&str>,
        host: &dyn HostServices,
    ) -> Option<String> {
        if self.base_url.is_empty() {
            return None;
        }
        let binding = content_binding(context, video_id, visitor_data);
        let context_tag = match context {
            PoTokenContext::Player => "player",
            PoTokenContext::Gvs => "gvs",
        };
        let cache_key = format!("yt:pot:v2:{context_tag}:{}:{binding}", self.base_url);
        if let Ok(Some(bytes)) = host.cache_get(&cache_key).await {
            if let Ok(cached) = String::from_utf8(bytes) {
                let trimmed = cached.trim();
                if !trimmed.is_empty() {
                    debug!(
                        binding,
                        context = context_tag,
                        "using cached PO token from bgutil provider"
                    );
                    return Some(trimmed.to_string());
                }
            }
        }

        let payload = json!({
            "content_binding": binding,
            "bypass_cache": false,
        });
        let req = HttpRequest::post_json(self.endpoint_url(), &payload)
            .ok()?
            .with_cookies(false);

        let resp = match host.http(req).await {
            Ok(r) => r,
            Err(err) => {
                warn!(
                    endpoint = %self.endpoint_url(),
                    error = %err,
                    "bgutil PO token provider request failed; continuing without PO token"
                );
                return None;
            }
        };
        if !(200..300).contains(&resp.status) {
            warn!(
                endpoint = %self.endpoint_url(),
                status = resp.status,
                "bgutil PO token provider returned non-2xx; continuing without PO token"
            );
            return None;
        }
        let root: Value = resp.json().ok()?;
        let token = root
            .get("poToken")
            .or_else(|| root.get("po_token"))
            .or_else(|| root.get("token"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())?
            .to_string();

        let _ = host
            .cache_set(&cache_key, token.as_bytes(), self.ttl_secs)
            .await;
        debug!(
            binding,
            context = context_tag,
            "fetched and cached PO token from bgutil provider"
        );
        Some(token)
    }
}

/// Picks the `content_binding` bgutil-compatible providers expect: player tokens bind to
/// `visitorData` (falling back to the video ID), GVS tokens bind to the video ID.
fn content_binding<'a>(
    context: PoTokenContext,
    video_id: &'a str,
    visitor_data: Option<&'a str>,
) -> &'a str {
    let vid = {
        let trimmed = video_id.trim();
        (!trimmed.is_empty()).then_some(trimmed)
    };
    let visitor = visitor_data.map(str::trim).filter(|s| !s.is_empty());
    match context {
        PoTokenContext::Player => visitor.or(vid).unwrap_or("default"),
        PoTokenContext::Gvs => vid.or(visitor).unwrap_or("default"),
    }
}

/// Resolves PO tokens from `MH_PO_TOKEN` or `MH_PO_TOKEN_URL` environment variables.
#[derive(Debug, Default, Clone)]
pub struct EnvPoTokenProvider;

#[async_trait]
impl PoTokenProvider for EnvPoTokenProvider {
    async fn get_po_token(
        &self,
        video_id: &str,
        visitor_data: Option<&str>,
        host: &dyn HostServices,
    ) -> Option<String> {
        self.get_po_token_for(PoTokenContext::Gvs, video_id, visitor_data, host)
            .await
    }

    async fn get_po_token_for(
        &self,
        context: PoTokenContext,
        video_id: &str,
        visitor_data: Option<&str>,
        host: &dyn HostServices,
    ) -> Option<String> {
        if let Ok(tok) = std::env::var("MH_PO_TOKEN") {
            let trimmed = tok.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Ok(url) = std::env::var("MH_PO_TOKEN_URL") {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return BgutilHttpProvider::new(trimmed)
                    .get_po_token_for(context, video_id, visitor_data, host)
                    .await;
            }
        }
        None
    }
}

/// Builds a [`PoTokenProvider`] from explicit CLI options, falling back to environment variables.
pub fn build_po_token_provider(
    po_token: Option<&str>,
    po_token_url: Option<&str>,
) -> Arc<dyn PoTokenProvider> {
    if let Some(tok) = po_token.map(str::trim).filter(|s| !s.is_empty()) {
        return Arc::new(StaticPoTokenProvider::new(tok));
    }
    if let Some(url) = po_token_url.map(str::trim).filter(|s| !s.is_empty()) {
        return Arc::new(BgutilHttpProvider::new(url));
    }
    Arc::new(EnvPoTokenProvider)
}

/// Appends `&pot=<po_token>` to a GVS playback URL unless `pot` is already present.
pub fn append_pot_param(raw_url: &str, po_token: &str) -> String {
    let tok = po_token.trim();
    if raw_url.is_empty() || tok.is_empty() {
        return raw_url.to_string();
    }
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    let already_has_pot = parsed.query_pairs().any(|(k, _)| k == "pot");
    if already_has_pot {
        return raw_url.to_string();
    }
    parsed.query_pairs_mut().append_pair("pot", tok);
    parsed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mh_types::{HttpResponse, PluginError, PluginResult};
    use std::collections::{BTreeMap, HashMap};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::sync::Mutex;

    struct MockHost {
        cache: Mutex<HashMap<String, Vec<u8>>>,
        bodies: Mutex<Vec<String>>,
        http_calls: AtomicUsize,
        fail_http: bool,
    }

    impl MockHost {
        fn new(fail_http: bool) -> Self {
            Self {
                cache: Mutex::new(HashMap::new()),
                bodies: Mutex::new(Vec::new()),
                http_calls: AtomicUsize::new(0),
                fail_http,
            }
        }
    }

    #[async_trait]
    impl HostServices for MockHost {
        async fn http(&self, req: HttpRequest) -> PluginResult<HttpResponse> {
            if let Some(body) = req.body.as_deref() {
                self.bodies
                    .lock()
                    .await
                    .push(String::from_utf8_lossy(body).into_owned());
            }
            self.http_calls.fetch_add(1, Ordering::Relaxed);
            if self.fail_http {
                return Err(PluginError::Network {
                    message: "connection refused".to_string(),
                    status: None,
                    retryable: false,
                });
            }
            Ok(HttpResponse {
                status: 200,
                headers: BTreeMap::new(),
                multi_headers: BTreeMap::new(),
                body: br#"{"poToken":"MnR_bgutil_test_token_123"}"#.to_vec(),
                final_url: "http://127.0.0.1:4416/get_pot".to_string(),
            })
        }

        async fn cache_get(&self, key: &str) -> PluginResult<Option<Vec<u8>>> {
            Ok(self.cache.lock().await.get(key).cloned())
        }

        async fn cache_set(&self, key: &str, value: &[u8], _ttl_secs: u64) -> PluginResult<()> {
            self.cache
                .lock()
                .await
                .insert(key.to_string(), value.to_vec());
            Ok(())
        }
    }

    #[tokio::test]
    async fn static_provider_returns_configured_token() {
        let host = MockHost::new(true);
        let provider = StaticPoTokenProvider::new("  static_pot_abc  ");
        let tok = provider.get_po_token("dQw4w9WgXcQ", None, &host).await;
        assert_eq!(tok.as_deref(), Some("static_pot_abc"));
        assert_eq!(host.http_calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn bgutil_http_provider_fetches_and_caches_po_token() {
        let host = MockHost::new(false);
        let provider = BgutilHttpProvider::new("http://127.0.0.1:4416");
        let tok1 = provider.get_po_token("dQw4w9WgXcQ", None, &host).await;
        let tok2 = provider.get_po_token("dQw4w9WgXcQ", None, &host).await;
        assert_eq!(tok1.as_deref(), Some("MnR_bgutil_test_token_123"));
        assert_eq!(tok2.as_deref(), Some("MnR_bgutil_test_token_123"));
        assert_eq!(
            host.http_calls.load(Ordering::Relaxed),
            1,
            "second lookup must hit cache"
        );
    }

    #[tokio::test]
    async fn bgutil_http_provider_returns_none_gracefully_on_unreachable_server() {
        let host = MockHost::new(true);
        let provider = BgutilHttpProvider::new("http://127.0.0.1:1");
        let tok = provider.get_po_token("dQw4w9WgXcQ", None, &host).await;
        assert_eq!(tok, None);
    }

    #[tokio::test]
    async fn bgutil_provider_binds_player_to_visitor_data_and_gvs_to_video_id() {
        let host = MockHost::new(false);
        let provider = BgutilHttpProvider::new("http://127.0.0.1:4416");
        let player1 = provider
            .get_po_token_for(
                PoTokenContext::Player,
                "dQw4w9WgXcQ",
                Some("visitor_123"),
                &host,
            )
            .await;
        let player2 = provider
            .get_po_token_for(
                PoTokenContext::Player,
                "dQw4w9WgXcQ",
                Some("visitor_123"),
                &host,
            )
            .await;
        let gvs1 = provider
            .get_po_token_for(
                PoTokenContext::Gvs,
                "dQw4w9WgXcQ",
                Some("visitor_123"),
                &host,
            )
            .await;
        let gvs2 = provider
            .get_po_token_for(
                PoTokenContext::Gvs,
                "dQw4w9WgXcQ",
                Some("visitor_123"),
                &host,
            )
            .await;
        assert!(player1.is_some());
        assert_eq!(player1, player2, "player token must be cached");
        assert!(gvs1.is_some());
        assert_eq!(gvs1, gvs2, "gvs token must be cached");
        assert_eq!(
            host.http_calls.load(Ordering::Relaxed),
            2,
            "player and gvs contexts must use distinct cache entries"
        );
        let bodies = host.bodies.lock().await.clone();
        assert_eq!(bodies.len(), 2);
        assert!(
            bodies[0].contains("\"content_binding\":\"visitor_123\""),
            "player request should bind visitorData: {}",
            bodies[0]
        );
        assert!(
            bodies[1].contains("\"content_binding\":\"dQw4w9WgXcQ\""),
            "gvs request should bind video id: {}",
            bodies[1]
        );
    }

    #[test]
    fn content_binding_selects_context_specific_identifiers() {
        assert_eq!(
            content_binding(PoTokenContext::Player, "vid", Some("visitor")),
            "visitor"
        );
        assert_eq!(content_binding(PoTokenContext::Player, "vid", None), "vid");
        assert_eq!(
            content_binding(PoTokenContext::Gvs, "vid", Some("visitor")),
            "vid"
        );
        assert_eq!(
            content_binding(PoTokenContext::Gvs, "", Some("visitor")),
            "visitor"
        );
    }

    #[test]
    fn appends_pot_query_param_without_duplicating() {
        let base = "https://rr1---sn-abc.googlevideo.com/videoplayback?itag=137&expire=999";
        let with_pot = append_pot_param(base, "abc+123/=");
        assert!(with_pot.contains("pot=abc%2B123%2F%3D"), "got: {with_pot}");
        // Second call must not duplicate `pot`.
        let second = append_pot_param(&with_pot, "other_token");
        assert_eq!(second, with_pot);
    }
}
