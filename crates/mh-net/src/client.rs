//! `reqwest` (rustls) HTTP client with client-scoped cookie isolation, SSRF &
//! redirect validation, bounded response buffering, idempotent retry discipline,
//! `Retry-After` cap, offline fast-fail, and [`HostServices`] integration.

use crate::cookies::CookieJar;
use async_trait::async_trait;
use mh_cache::DiskCache;
use mh_types::{HostServices, HttpMethod, HttpRequest, HttpResponse, PluginError, PluginResult};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE, RETRY_AFTER};
use reqwest::redirect::Policy;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, warn};
use url::{Host, Url};

/// Maximum retry attempts for immediate TCP/TLS connect failures (offline/dead proxy).
const MAX_CONNECT_RETRIES: u32 = 1;

/// Maximum sleep duration honored from an upstream `Retry-After` header (30 seconds).
const MAX_RETRY_AFTER_SECS: u64 = 30;

/// Default hard cap on buffered HTTP responses in [`NetClient::execute`] (16 MiB).
pub const DEFAULT_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

/// Maximum redirect hops allowed per request.
const MAX_REDIRECT_HOPS: usize = 10;

/// Configuration for [`NetClient`].
#[derive(Debug, Clone)]
pub struct NetConfig {
    /// Default per-request total timeout for [`NetClient::execute`].
    pub timeout: Duration,
    /// Per-read stall timeout (detects hung streams without cutting off large downloads).
    pub read_timeout: Duration,
    /// TCP/TLS connect timeout.
    pub connect_timeout: Duration,
    /// Maximum retry attempts on transient 429/5xx/timeout errors (for idempotent requests).
    pub max_retries: u32,
    /// Initial backoff delay before the first retry.
    pub base_backoff: Duration,
    /// Optional default User-Agent header when a request does not specify one.
    pub user_agent: String,
    /// Optional Netscape cookie jar.
    pub cookies: CookieJar,
    /// Optional HTTP/HTTPS proxy URL (e.g. `http://127.0.0.1:8080`).
    pub proxy: Option<String>,
    /// Maximum response body size in bytes buffered by [`NetClient::execute`].
    pub max_response_bytes: usize,
    /// When `true`, blocks requests directly targeting private/loopback/link-local IPs.
    ///
    /// Note: Cloud metadata / link-local IPs (`169.254.0.0/16`, `fe80::/10`) and
    /// cross-zone redirects from public hosts to private/loopback IPs are ALWAYS blocked.
    pub block_private_ips: bool,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            read_timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            max_retries: 3,
            base_backoff: Duration::from_millis(400),
            user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string(),
            cookies: CookieJar::empty(),
            proxy: None,
            max_response_bytes: DEFAULT_MAX_RESPONSE_BYTES,
            block_private_ips: true,
        }
    }
}

/// Returns `raw` with query, fragment, and userinfo removed for safe log output.
///
/// Signed media URLs carry credentials in the query string (`expire`, `sig`, `ip`,
/// `pot`, `tamper`, …); logging them verbatim leaks usable URLs and client IPs.
pub fn redact_url(raw: &str) -> String {
    match Url::parse(raw) {
        Ok(mut parsed) => {
            parsed.set_query(None);
            parsed.set_fragment(None);
            let _ = parsed.set_password(None);
            let _ = parsed.set_username("");
            parsed.to_string()
        }
        Err(_) => "<invalid-url>".to_string(),
    }
}

/// `Display` wrapper rendering a URL without query/fragment/userinfo for logs.
pub struct RedactedUrl<'a>(pub &'a str);

impl std::fmt::Display for RedactedUrl<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&redact_url(self.0))
    }
}

/// Validates that a URL uses `http` or `https` and does not target forbidden IP ranges.
pub fn validate_request_url(url: &Url, block_private_ips: bool) -> PluginResult<()> {
    let scheme = url.scheme();
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return Err(PluginError::InvalidUrl(format!(
            "unsupported URL scheme '{scheme}': only http and https are allowed"
        )));
    }
    if let Some(host) = url.host() {
        if is_always_blocked_host(&host) {
            return Err(PluginError::InvalidUrl(format!(
                "blocked link-local/metadata host in URL: {}",
                RedactedUrl(url.as_str())
            )));
        }
        if block_private_ips && is_private_or_loopback_host(&host) {
            return Err(PluginError::InvalidUrl(format!(
                "blocked private/loopback host in URL: {}",
                RedactedUrl(url.as_str())
            )));
        }
    } else {
        return Err(PluginError::InvalidUrl(format!(
            "URL is missing host: {}",
            RedactedUrl(url.as_str())
        )));
    }
    Ok(())
}

fn is_literal_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Domain(d) => d.trim_end_matches('.').eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ip) => ip.is_loopback(),
        Host::Ipv6(ip) => {
            ip.is_loopback() || ip.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
        }
    }
}

fn is_always_blocked_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => is_link_local_or_unspecified_v4(*ip),
        Host::Ipv6(ip) => {
            is_link_local_or_unspecified_v6(*ip)
                || ip
                    .to_ipv4_mapped()
                    .map(is_link_local_or_unspecified_v4)
                    .unwrap_or(false)
                || ip
                    .to_ipv4()
                    .map(is_link_local_or_unspecified_v4)
                    .unwrap_or(false)
        }
        Host::Domain(d) => {
            let lower = d.trim_end_matches('.').to_ascii_lowercase();
            lower == "metadata.google.internal" || lower == "metadata"
        }
    }
}

fn is_private_or_loopback_host(host: &Host<&str>) -> bool {
    match host {
        Host::Ipv4(ip) => is_non_public_ip(IpAddr::V4(*ip)),
        Host::Ipv6(ip) => is_non_public_ip(IpAddr::V6(*ip)),
        Host::Domain(d) => {
            let lower = d.trim_end_matches('.').to_ascii_lowercase();
            lower == "localhost"
                || lower.ends_with(".localhost")
                || lower == "metadata.google.internal"
                || lower == "metadata"
        }
    }
}

fn is_link_local_or_unspecified_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    ip.is_link_local() || ip.is_unspecified() || ip.is_broadcast() || octets[0] == 0
}

fn is_cgnat_v4(ip: Ipv4Addr) -> bool {
    let octets = ip.octets();
    octets[0] == 100 && (octets[1] & 0b1100_0000) == 0b0100_0000
}

fn is_link_local_or_unspecified_v6(ip: Ipv6Addr) -> bool {
    let seg0 = ip.segments()[0];
    ip.is_unspecified() || (seg0 & 0xffc0) == 0xfe80
}

fn is_unique_local_v6(ip: Ipv6Addr) -> bool {
    (ip.segments()[0] & 0xfe00) == 0xfc00
}

/// Checks if an IP address is private, loopback, link-local, multicast, or special-purpose.
pub fn is_non_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let o = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_multicast()
                || is_link_local_or_unspecified_v4(v4)
                || is_cgnat_v4(v4)
                || (o[0] == 198 && (o[1] == 18 || o[1] == 19))
                || o[0] >= 240
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            v6.is_loopback()
                || v6.is_multicast()
                || is_link_local_or_unspecified_v6(v6)
                || is_unique_local_v6(v6)
                || (s[0] & 0xffc0) == 0xfec0 // site-local
                || (s[0] == 0x0064 && s[1] == 0xff9b) // NAT64
                || s[0] == 0x2002 // 6to4
                || (s[0] == 0x2001 && s[1] == 0x0000) // Teredo
                || v6
                    .to_ipv4_mapped()
                    .map(|v4| is_non_public_ip(IpAddr::V4(v4)))
                    .unwrap_or(false)
                || v6
                    .to_ipv4()
                    .map(|v4| is_non_public_ip(IpAddr::V4(v4)))
                    .unwrap_or(false)
        }
    }
}

/// Custom DNS resolver rejecting always-blocked link-local/metadata IPs (and private/loopback IPs
/// when `block_private_ips` is enabled) to defend against DNS rebinding.
struct SafeDnsResolver {
    block_private_ips: bool,
}

impl reqwest::dns::Resolve for SafeDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        let block_private = self.block_private_ips;
        Box::pin(async move {
            let addrs = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|err| Box::new(err) as Box<dyn std::error::Error + Send + Sync>)?;
            let mut allowed = Vec::new();
            for addr in addrs {
                let ip = addr.ip();
                let always_blocked = match ip {
                    IpAddr::V4(v4) => is_link_local_or_unspecified_v4(v4),
                    IpAddr::V6(v6) => {
                        is_link_local_or_unspecified_v6(v6)
                            || v6
                                .to_ipv4_mapped()
                                .map(is_link_local_or_unspecified_v4)
                                .unwrap_or(false)
                            || v6
                                .to_ipv4()
                                .map(is_link_local_or_unspecified_v4)
                                .unwrap_or(false)
                    }
                };
                if always_blocked {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "blocked link-local/unspecified DNS resolution result",
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
                if block_private && is_non_public_ip(ip) {
                    return Err(Box::new(std::io::Error::new(
                        std::io::ErrorKind::PermissionDenied,
                        "blocked private/loopback DNS resolution result",
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
                allowed.push(addr);
            }
            if allowed.is_empty() {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::NotFound,
                    "DNS lookup returned no addresses",
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(allowed.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

fn safe_redirect_policy(block_private_ips: bool) -> Policy {
    Policy::custom(move |attempt| {
        if attempt.previous().len() >= MAX_REDIRECT_HOPS {
            return attempt.error("too many redirects");
        }
        let next = attempt.url();
        if let Err(err) = validate_request_url(next, block_private_ips) {
            return attempt.error(err.to_string());
        }
        if let Some(prev) = attempt.previous().last() {
            // Block HTTPS -> HTTP downgrade redirects.
            if prev.scheme().eq_ignore_ascii_case("https")
                && next.scheme().eq_ignore_ascii_case("http")
            {
                let msg = format!(
                    "blocked insecure HTTPS-to-HTTP redirect from {} to {}",
                    RedactedUrl(prev.as_str()),
                    RedactedUrl(next.as_str())
                );
                return attempt.error(msg);
            }
            // Prevent cross-zone SSRF on every hop (blocks private -> public -> private too).
            let prev_private = prev
                .host()
                .map(|h| is_private_or_loopback_host(&h))
                .unwrap_or(false);
            let next_private = next
                .host()
                .map(|h| is_private_or_loopback_host(&h))
                .unwrap_or(false);
            if !prev_private && next_private {
                let msg = format!(
                    "blocked cross-zone redirect from {} to private/loopback host {}",
                    RedactedUrl(prev.as_str()),
                    RedactedUrl(next.as_str())
                );
                return attempt.error(msg);
            }
        }
        attempt.follow()
    })
}

/// Reusable rustls HTTP client with isolated cookie handling (explicit Netscape jar
/// injection only, no shared mutable `Set-Cookie` store), SSRF-safe redirects,
/// bounded response buffering, and idempotent exponential backoff.
#[derive(Debug, Clone)]
pub struct NetClient {
    inner: reqwest::Client,
    inner_cookieless: reqwest::Client,
    inner_loopback_cookieless: reqwest::Client,
    config: Arc<NetConfig>,
}

impl NetClient {
    /// Builds a new `NetClient` using `rustls-tls` (no OpenSSL dependency).
    ///
    /// Maintains both a cookie-enabled client pool and a cookieless client pool.
    /// Neither pool enables `reqwest`'s ambient mutable cookie store so `Set-Cookie`
    /// headers from one site/plugin can never leak into unrelated requests; cookies
    /// are attached strictly per-request from the configured Netscape [`CookieJar`].
    pub fn new(config: NetConfig) -> PluginResult<Self> {
        let build_client = |block_private_dns: bool| {
            let mut builder = reqwest::Client::builder().use_rustls_tls();
            // Roots are Mozilla's bundled store (webpki-roots), identical on
            // every OS including Termux. Additionally honor SSL_CERT_FILE
            // when set, so users behind a corporate/sandbox proxy with a
            // custom CA can add their roots without a rebuild.
            if let Ok(cert_path) = std::env::var("SSL_CERT_FILE") {
                if let Ok(pem) = std::fs::read(&cert_path) {
                    match reqwest::Certificate::from_pem_bundle(&pem) {
                        Ok(certs) => {
                            for cert in certs {
                                builder = builder.add_root_certificate(cert);
                            }
                        }
                        Err(err) => {
                            warn!(path = %cert_path, error = %err, "ignoring unparsable SSL_CERT_FILE");
                        }
                    }
                }
            }
            if let Some(proxy_url) = config
                .proxy
                .as_deref()
                .map(str::trim)
                .filter(|p| !p.is_empty())
            {
                let no_proxy = reqwest::NoProxy::from_string("localhost,127.0.0.1,::1");
                let proxy = reqwest::Proxy::all(proxy_url)
                    .map(|p| p.no_proxy(no_proxy))
                    .map_err(|_| {
                        PluginError::InvalidUrl(format!(
                            "invalid proxy URL '{}' (HTTP/HTTPS proxies are supported)",
                            RedactedUrl(proxy_url)
                        ))
                    })?;
                builder = builder.proxy(proxy);
            }
            builder
                .dns_resolver(Arc::new(SafeDnsResolver {
                    block_private_ips: block_private_dns,
                }))
                .cookie_store(false)
                .connect_timeout(config.connect_timeout)
                .read_timeout(config.read_timeout)
                .redirect(safe_redirect_policy(config.block_private_ips))
                .user_agent(&config.user_agent)
                .pool_idle_timeout(Duration::from_secs(60))
                .build()
                .map_err(|err| PluginError::Network {
                    message: format!("failed to build HTTP client: {err}"),
                    status: None,
                    retryable: false,
                })
        };
        let inner = build_client(config.block_private_ips)?;
        let inner_cookieless = build_client(config.block_private_ips)?;
        let inner_loopback_cookieless = build_client(false)?;
        Ok(Self {
            inner,
            inner_cookieless,
            inner_loopback_cookieless,
            config: Arc::new(config),
        })
    }

    /// Maximum buffered response body size configured for this client.
    pub fn max_response_bytes(&self) -> usize {
        self.config.max_response_bytes.max(1024)
    }

    /// Parses `raw_url` and applies this client's scheme/SSRF validation policy.
    pub fn validate_url(&self, raw_url: &str) -> PluginResult<Url> {
        let parsed = Url::parse(raw_url)
            .map_err(|err| PluginError::InvalidUrl(format!("invalid URL {raw_url}: {err}")))?;
        validate_request_url(&parsed, self.config.block_private_ips)?;
        Ok(parsed)
    }

    /// Builds a validated streaming `GET` request.
    ///
    /// This is the single entry point for streaming downloads (ranges, single-stream,
    /// HLS playlists/fragments, subtitles). It always validates the initial URL with
    /// the same SSRF policy as [`Self::execute`], selects the cookie-enabled or
    /// cookie-free client based on `send_cookies`, strips caller-supplied `Cookie`
    /// headers when `send_cookies` is `false`, and otherwise attaches cookies from
    /// the configured Netscape jar. Redirects remain guarded by `safe_redirect_policy`.
    pub fn stream_get(
        &self,
        raw_url: &str,
        headers: &HeaderMap,
        send_cookies: bool,
    ) -> PluginResult<reqwest::RequestBuilder> {
        self.stream_request(reqwest::Method::GET, raw_url, headers, send_cookies)
    }

    /// Builds a validated streaming `HEAD` request (see [`Self::stream_get`]).
    pub fn stream_head(
        &self,
        raw_url: &str,
        headers: &HeaderMap,
        send_cookies: bool,
    ) -> PluginResult<reqwest::RequestBuilder> {
        self.stream_request(reqwest::Method::HEAD, raw_url, headers, send_cookies)
    }

    fn stream_request(
        &self,
        method: reqwest::Method,
        raw_url: &str,
        headers: &HeaderMap,
        send_cookies: bool,
    ) -> PluginResult<reqwest::RequestBuilder> {
        let parsed = self.validate_url(raw_url)?;
        let mut sanitized = HeaderMap::new();
        for (name, value) in headers {
            if !send_cookies && name == COOKIE {
                continue;
            }
            sanitized.append(name.clone(), value.clone());
        }
        if send_cookies && !sanitized.contains_key(COOKIE) {
            if let Some(cookie_val) = self.config.cookies.header_for_url(&parsed) {
                if let Ok(header_val) = HeaderValue::from_str(&cookie_val) {
                    sanitized.insert(COOKIE, header_val);
                }
            }
        }
        let client = if send_cookies {
            &self.inner
        } else {
            &self.inner_cookieless
        };
        Ok(client.request(method, parsed).headers(sanitized))
    }

    /// Executes an [`HttpRequest`] with SSRF validation, bounded body buffering,
    /// and automatic retry/backoff on transient errors for idempotent requests.
    pub async fn execute(&self, req: HttpRequest) -> PluginResult<HttpResponse> {
        let parsed_url = Url::parse(&req.url)
            .map_err(|err| PluginError::InvalidUrl(format!("invalid URL {}: {err}", req.url)))?;
        let allow_literal_loopback = req.allow_loopback
            && parsed_url
                .host()
                .is_some_and(|h| is_literal_loopback_host(&h));
        let effective_block_private = self.config.block_private_ips && !allow_literal_loopback;
        validate_request_url(&parsed_url, effective_block_private)?;

        let mut headers = HeaderMap::new();
        for (name, value) in &req.headers {
            let header_name = HeaderName::from_bytes(name.as_bytes()).map_err(|err| {
                PluginError::Other(format!("invalid header name '{name}': {err}"))
            })?;
            // Never allow a caller-supplied Cookie header to slip through when send_cookies is false.
            if !req.send_cookies && header_name == COOKIE {
                continue;
            }
            let header_value = HeaderValue::from_str(value).map_err(|err| {
                PluginError::Other(format!("invalid header value for '{name}': {err}"))
            })?;
            headers.insert(header_name, header_value);
        }
        // Inject Netscape cookies only when this request permits cookies and none were supplied.
        if req.send_cookies && !headers.contains_key(COOKIE) {
            if let Some(cookie_val) = self.config.cookies.header_for_url(&parsed_url) {
                if let Ok(header_val) = HeaderValue::from_str(&cookie_val) {
                    headers.insert(COOKIE, header_val);
                }
            }
        }

        let client = if allow_literal_loopback && self.config.block_private_ips {
            &self.inner_loopback_cookieless
        } else if req.send_cookies {
            &self.inner
        } else {
            &self.inner_cookieless
        };
        let can_retry = req.idempotent || matches!(req.method, HttpMethod::Get | HttpMethod::Head);
        let req_timeout = req
            .timeout_secs
            .map(Duration::from_secs)
            .unwrap_or(self.config.timeout);
        let max_bytes = self.config.max_response_bytes.max(1024);

        let mut attempt: u32 = 0;
        loop {
            let method = match req.method {
                HttpMethod::Get => reqwest::Method::GET,
                HttpMethod::Post => reqwest::Method::POST,
                HttpMethod::Head => reqwest::Method::HEAD,
            };
            let mut builder = client
                .request(method, parsed_url.clone())
                .headers(headers.clone())
                .timeout(req_timeout);
            if let Some(body) = &req.body {
                builder = builder.body(body.clone());
            }

            debug!(
                url = %RedactedUrl(&req.url),
                attempt,
                send_cookies = req.send_cookies,
                "sending HTTP request"
            );
            match builder.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let final_url = resp.url().to_string();
                    let retry_after = parse_capped_retry_after(resp.headers());

                    if can_retry && is_retryable_status(status) && attempt < self.config.max_retries
                    {
                        let delay = retry_after
                            .map(Duration::from_secs)
                            .unwrap_or_else(|| backoff_delay(self.config.base_backoff, attempt));
                        warn!(
                            url = %RedactedUrl(&req.url),
                            status,
                            attempt,
                            delay_ms = delay.as_millis() as u64,
                            "retryable HTTP status, backing off"
                        );
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    if status == 429 {
                        return Err(PluginError::RateLimited {
                            retry_after_secs: retry_after,
                        });
                    }

                    if let Some(cl) = resp.content_length() {
                        if cl as usize > max_bytes {
                            return Err(PluginError::Network {
                                message: format!(
                                    "response body too large ({cl} bytes exceeds limit of {max_bytes} bytes)"
                                ),
                                status: Some(status),
                                retryable: false,
                            });
                        }
                    }

                    let mut resp_headers = BTreeMap::new();
                    let mut multi_headers: BTreeMap<String, Vec<String>> = BTreeMap::new();
                    for (k, v) in resp.headers() {
                        if let Ok(val_str) = v.to_str() {
                            let key = k.as_str().to_ascii_lowercase();
                            let val = val_str.to_string();
                            resp_headers.insert(key.clone(), val.clone());
                            multi_headers.entry(key).or_default().push(val);
                        }
                    }

                    let body = read_body_bounded(resp, max_bytes).await?;

                    return Ok(HttpResponse {
                        status,
                        headers: resp_headers,
                        multi_headers,
                        body,
                        final_url,
                    });
                }
                Err(err) => {
                    let is_connect = err.is_connect();
                    let retryable = can_retry && (err.is_timeout() || is_connect || err.is_body());
                    // Fast-fail offline/dead-proxy connect errors after 1 quick retry.
                    let retry_limit = if is_connect {
                        self.config.max_retries.min(MAX_CONNECT_RETRIES)
                    } else {
                        self.config.max_retries
                    };
                    if retryable && attempt < retry_limit {
                        let delay = if is_connect {
                            Duration::from_millis(200)
                        } else {
                            backoff_delay(self.config.base_backoff, attempt)
                        };
                        warn!(
                            url = %RedactedUrl(&req.url),
                            attempt,
                            delay_ms = delay.as_millis() as u64,
                            error = %err,
                            "transient transport error, retrying"
                        );
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(PluginError::Network {
                        message: err.to_string(),
                        status: err.status().map(|s| s.as_u16()),
                        retryable,
                    });
                }
            }
        }
    }
}

/// Reads a streaming HTTP response body into memory with a hard byte cap.
///
/// Used by buffered streaming callers (e.g. subtitle fetches) so they cannot
/// exceed [`NetConfig::max_response_bytes`].
pub async fn read_body_bounded(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> PluginResult<Vec<u8>> {
    let status = resp.status().as_u16();
    let max_bytes = max_bytes.max(1024);
    if let Some(cl) = resp.content_length() {
        if cl as usize > max_bytes {
            return Err(PluginError::Network {
                message: format!(
                    "response body too large ({cl} bytes exceeds limit of {max_bytes} bytes)"
                ),
                status: Some(status),
                retryable: false,
            });
        }
    }
    let prealloc = resp
        .content_length()
        .map(|n| (n as usize).min(max_bytes))
        .unwrap_or(0);
    let mut body = Vec::with_capacity(prealloc);
    while let Some(chunk) = resp.chunk().await.map_err(|err| PluginError::Network {
        message: format!("failed reading response body: {err}"),
        status: Some(status),
        retryable: true,
    })? {
        if body.len().saturating_add(chunk.len()) > max_bytes {
            return Err(PluginError::Network {
                message: format!(
                    "response body exceeded maximum allowed size of {max_bytes} bytes"
                ),
                status: Some(status),
                retryable: false,
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn parse_capped_retry_after(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|secs| secs.min(MAX_RETRY_AFTER_SECS))
}

fn is_retryable_status(status: u16) -> bool {
    matches!(status, 429 | 500 | 502 | 503 | 504)
}

fn backoff_delay(base: Duration, attempt: u32) -> Duration {
    let shift = attempt.min(6);
    let factor = 1u32 << shift;
    // Small deterministic jitter based on attempt index to avoid thundering herds.
    let jitter_ms = u64::from((attempt.wrapping_mul(73)) % 150);
    base.saturating_mul(factor) + Duration::from_millis(jitter_ms)
}

/// Default [`HostServices`] implementation combining [`NetClient`] with an optional [`DiskCache`].
#[derive(Debug, Clone)]
pub struct NetHost {
    net: NetClient,
    cache: Option<Arc<DiskCache>>,
}

impl NetHost {
    /// Creates a new `NetHost` with the given HTTP client and optional disk cache.
    pub fn new(net: NetClient, cache: Option<Arc<DiskCache>>) -> Self {
        Self { net, cache }
    }

    /// Returns a reference to the underlying [`NetClient`].
    pub fn net(&self) -> &NetClient {
        &self.net
    }
}

#[async_trait]
impl HostServices for NetHost {
    async fn http(&self, req: HttpRequest) -> PluginResult<HttpResponse> {
        self.net.execute(req).await
    }

    async fn cache_get(&self, key: &str) -> PluginResult<Option<Vec<u8>>> {
        match &self.cache {
            Some(cache) => cache.get(key).await,
            None => Ok(None),
        }
    }

    async fn cache_set(&self, key: &str, value: &[u8], ttl_secs: u64) -> PluginResult<()> {
        match &self.cache {
            Some(cache) => cache.set(key, value, ttl_secs).await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::thread;

    #[test]
    fn redacts_query_fragment_and_userinfo_for_logs() {
        let raw = "https://user:pass@rr1---sn-abc.googlevideo.com/videoplayback?id=abc&expire=999&sig=SECRETSIG&ip=45.100.225.119&pot=POTTOKEN&tamper=T1#frag";
        let rendered = format!("{}", RedactedUrl(raw));
        assert_eq!(
            rendered,
            "https://rr1---sn-abc.googlevideo.com/videoplayback"
        );
        for secret in [
            "user",
            "pass",
            "expire",
            "SECRETSIG",
            "ip=",
            "POTTOKEN",
            "tamper",
            "frag",
        ] {
            assert!(
                !rendered.contains(secret),
                "redacted URL leaked '{secret}': {rendered}"
            );
        }
        assert_eq!(format!("{}", RedactedUrl("not a url")), "<invalid-url>");
        assert_eq!(
            redact_url("https://example.com/a?x=1#frag"),
            "https://example.com/a"
        );
    }

    #[test]
    fn caps_retry_after_at_30_seconds() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("86400"));
        assert_eq!(parse_capped_retry_after(&headers), Some(30));

        headers.insert(RETRY_AFTER, HeaderValue::from_static("5"));
        assert_eq!(parse_capped_retry_after(&headers), Some(5));

        headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-number"));
        assert_eq!(parse_capped_retry_after(&headers), None);
    }

    #[test]
    fn blocks_non_http_schemes_and_metadata_ip() {
        let file_url = Url::parse("file:///etc/passwd").unwrap();
        assert!(validate_request_url(&file_url, false).is_err());

        let meta_url = Url::parse("http://169.254.169.254/latest/meta-data/").unwrap();
        assert!(validate_request_url(&meta_url, false).is_err());

        let priv_url = Url::parse("http://127.0.0.1:8080/test").unwrap();
        assert!(validate_request_url(&priv_url, false).is_ok());
        assert!(validate_request_url(&priv_url, true).is_err());
    }

    #[tokio::test]
    async fn suppresses_cookies_when_send_cookies_is_false(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || {
            let mut saw_cookies = Vec::new();
            for _ in 0..2 {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 2048];
                    let n = stream.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let has_cookie = req
                        .lines()
                        .any(|l| l.to_ascii_lowercase().starts_with("cookie:"));
                    saw_cookies.push(has_cookie);
                    let resp = "HTTP/1.1 200 OK\r\nSet-Cookie: SID=abc; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                    let _ = stream.write_all(resp.as_bytes());
                }
            }
            saw_cookies
        });

        let cookies = CookieJar::from_netscape_str("127.0.0.1\tFALSE\t/\tFALSE\t0\tAUTH\tsecret\n");
        let client = NetClient::new(NetConfig {
            cookies,
            block_private_ips: false,
            ..NetConfig::default()
        })?;
        let url = format!("http://{addr}/test");

        // Request 1: send_cookies = true -> Netscape cookie attached.
        let _ = client.execute(HttpRequest::get(&url)).await?;
        // Request 2: send_cookies = false -> no Cookie header sent.
        let _ = client
            .execute(HttpRequest::get(&url).with_cookies(false))
            .await?;

        let saw = server
            .join()
            .map_err(|_| "server thread panicked".to_string())?;
        assert_eq!(saw, vec![true, false]);
        Ok(())
    }

    #[tokio::test]
    async fn enforces_max_response_bytes_cap() -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let body = vec![b'A'; 4096];
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });

        let client = NetClient::new(NetConfig {
            max_response_bytes: 1024,
            block_private_ips: false,
            ..NetConfig::default()
        })?;
        let url = format!("http://{addr}/big");
        let err = client.execute(HttpRequest::get(&url)).await.unwrap_err();
        assert!(err.to_string().contains("too large") || err.to_string().contains("exceeded"));
        let _ = server.join();
        Ok(())
    }

    #[tokio::test]
    async fn does_not_retry_non_idempotent_post_on_500() -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_bg = Arc::clone(&hits);
        let server = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                hits_bg.fetch_add(1, Ordering::SeqCst);
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let resp = "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 3\r\nConnection: close\r\n\r\nerr";
                let _ = stream.write_all(resp.as_bytes());
            }
        });

        let client = NetClient::new(NetConfig {
            max_retries: 3,
            base_backoff: Duration::from_millis(10),
            block_private_ips: false,
            ..NetConfig::default()
        })?;
        let url = format!("http://{addr}/mutate");
        let mut req = HttpRequest::get(&url);
        req.method = HttpMethod::Post;
        req.idempotent = false;
        req.body = Some(b"{}".to_vec());
        let resp = client.execute(req).await?;
        assert_eq!(resp.status, 500);
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        let _ = server.join();
        Ok(())
    }

    #[test]
    fn blocks_ipv4_mapped_ipv6_and_trailing_dot_ssrf_variants() {
        let cases = [
            "http://[::ffff:169.254.169.254]/latest/meta-data/",
            "http://[::ffff:0.0.0.0]/",
            "http://metadata.google.internal./computeMetadata/v1/",
            "http://metadata./",
            "http://0.1.2.3/",
        ];
        for raw in cases {
            let url = Url::parse(raw).unwrap();
            assert!(
                validate_request_url(&url, false).is_err(),
                "expected SSRF block for {raw}"
            );
        }
        let priv_trailing = Url::parse("http://localhost./api").unwrap();
        assert!(validate_request_url(&priv_trailing, true).is_err());
    }

    #[test]
    fn redacts_proxy_credentials_in_error_message() {
        let err = NetClient::new(NetConfig {
            proxy: Some("http://alice:supersecret@bad proxy host/".to_string()),
            block_private_ips: false,
            ..NetConfig::default()
        })
        .unwrap_err();
        let msg = err.to_string();
        assert!(!msg.contains("supersecret"), "leaked password: {msg}");
        assert!(!msg.contains("alice"), "leaked username: {msg}");
    }

    #[tokio::test]
    async fn default_net_config_blocks_private_and_loopback_ips() {
        assert!(NetConfig::default().block_private_ips);
        let client = NetClient::new(NetConfig::default()).expect("default client");
        for blocked in [
            "http://127.0.0.1:8080/",
            "http://[::1]:8080/",
            "http://10.0.0.1/",
            "http://192.168.1.1/",
            "http://169.254.169.254/latest/meta-data/",
            "http://[::ffff:169.254.169.254]/",
        ] {
            let err = client
                .execute(HttpRequest::get(blocked))
                .await
                .expect_err("default NetClient must block private/loopback/metadata IP");
            assert!(
                matches!(err, PluginError::InvalidUrl(_)),
                "expected InvalidUrl for {blocked}, got {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn explicit_allow_loopback_permits_literal_localhost_only() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let srv = tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut b = [0u8; 1024];
                let _ = sock.read(&mut b).await;
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                    )
                    .await;
            }
        });

        let client = NetClient::new(NetConfig::default()).expect("default client");
        let url = format!("http://127.0.0.1:{port}/get_pot");
        // Default request without allow_loopback is blocked.
        assert!(client.execute(HttpRequest::get(&url)).await.is_err());
        // Explicit allow_loopback to literal 127.0.0.1 succeeds.
        let resp = client
            .execute(
                HttpRequest::get(&url)
                    .with_cookies(false)
                    .with_allow_loopback(true),
            )
            .await
            .expect("literal loopback with allow_loopback=true should succeed");
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body, b"ok");
        // Non-literal private LAN IP is still blocked even with allow_loopback=true.
        assert!(client
            .execute(HttpRequest::get("http://10.0.0.1/").with_allow_loopback(true))
            .await
            .is_err());
        srv.abort();
    }
}
