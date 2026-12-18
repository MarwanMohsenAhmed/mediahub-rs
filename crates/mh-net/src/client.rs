//! `reqwest` (rustls) HTTP client with client-scoped cookie isolation, bounded
//! retries, `Retry-After` cap, offline fast-fail, and [`HostServices`] integration.

use crate::cookies::CookieJar;
use async_trait::async_trait;
use mh_cache::DiskCache;
use mh_types::{HostServices, HttpMethod, HttpRequest, HttpResponse, PluginError, PluginResult};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, COOKIE, RETRY_AFTER};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tracing::{debug, warn};
use url::Url;

/// Maximum retry attempts for immediate TCP/TLS connect failures (offline/dead proxy).
const MAX_CONNECT_RETRIES: u32 = 1;

/// Maximum sleep duration honored from an upstream `Retry-After` header (30 seconds).
const MAX_RETRY_AFTER_SECS: u64 = 30;

/// Configuration for [`NetClient`].
#[derive(Debug, Clone)]
pub struct NetConfig {
    /// Default per-request timeout.
    pub timeout: Duration,
    /// TCP/TLS connect timeout.
    pub connect_timeout: Duration,
    /// Maximum retry attempts on transient 429/5xx/timeout errors.
    pub max_retries: u32,
    /// Initial backoff delay before the first retry.
    pub base_backoff: Duration,
    /// Optional default User-Agent header when a request does not specify one.
    pub user_agent: String,
    /// Optional Netscape cookie jar.
    pub cookies: CookieJar,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(30),
            connect_timeout: Duration::from_secs(10),
            max_retries: 3,
            base_backoff: Duration::from_millis(400),
            user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36".to_string(),
            cookies: CookieJar::empty(),
        }
    }
}

/// Reusable rustls HTTP client with separate cookie-enabled and cookieless pools,
/// Netscape cookie injection, and bounded exponential backoff.
#[derive(Debug, Clone)]
pub struct NetClient {
    inner: reqwest::Client,
    inner_cookieless: reqwest::Client,
    config: Arc<NetConfig>,
}

impl NetClient {
    /// Builds a new `NetClient` using `rustls-tls` (no OpenSSL dependency).
    ///
    /// Maintains both a cookie-store client (for web/TV profiles) and a cookieless
    /// client (for native profiles like `VISIONOS` and `IOS_PRODUCER`).
    pub fn new(config: NetConfig) -> PluginResult<Self> {
        let build_client = |with_cookies: bool| {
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
            builder
                .cookie_store(with_cookies)
                .connect_timeout(config.connect_timeout)
                .timeout(config.timeout)
                .user_agent(&config.user_agent)
                .pool_idle_timeout(Duration::from_secs(60))
                .build()
                .map_err(|err| PluginError::Network {
                    message: format!("failed to build HTTP client: {err}"),
                    status: None,
                    retryable: false,
                })
        };
        let inner = build_client(true)?;
        let inner_cookieless = build_client(false)?;
        Ok(Self {
            inner,
            inner_cookieless,
            config: Arc::new(config),
        })
    }

    /// Returns a reference to the underlying cookie-enabled `reqwest::Client` for streaming downloads.
    pub fn reqwest_client(&self) -> &reqwest::Client {
        &self.inner
    }

    /// Returns a reference to the cookieless `reqwest::Client`.
    pub fn cookieless_client(&self) -> &reqwest::Client {
        &self.inner_cookieless
    }

    /// Computes the `Cookie` header value for a URL string using the configured Netscape jar.
    pub fn cookie_header_for(&self, raw_url: &str) -> Option<String> {
        let parsed = Url::parse(raw_url).ok()?;
        self.config.cookies.header_for_url(&parsed)
    }

    /// Executes an [`HttpRequest`] with automatic retry and backoff on transient errors.
    pub async fn execute(&self, req: HttpRequest) -> PluginResult<HttpResponse> {
        let parsed_url = Url::parse(&req.url)
            .map_err(|err| PluginError::InvalidUrl(format!("invalid URL {}: {err}", req.url)))?;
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

        let client = if req.send_cookies {
            &self.inner
        } else {
            &self.inner_cookieless
        };

        let mut attempt: u32 = 0;
        loop {
            let method = match req.method {
                HttpMethod::Get => reqwest::Method::GET,
                HttpMethod::Post => reqwest::Method::POST,
                HttpMethod::Head => reqwest::Method::HEAD,
            };
            let mut builder = client
                .request(method, parsed_url.clone())
                .headers(headers.clone());
            if let Some(secs) = req.timeout_secs {
                builder = builder.timeout(Duration::from_secs(secs));
            }
            if let Some(body) = &req.body {
                builder = builder.body(body.clone());
            }

            debug!(
                url = %req.url,
                attempt,
                send_cookies = req.send_cookies,
                "sending HTTP request"
            );
            match builder.send().await {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    let final_url = resp.url().to_string();
                    let retry_after = parse_capped_retry_after(resp.headers());

                    if is_retryable_status(status) && attempt < self.config.max_retries {
                        let delay = retry_after
                            .map(Duration::from_secs)
                            .unwrap_or_else(|| backoff_delay(self.config.base_backoff, attempt));
                        warn!(
                            url = %req.url,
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

                    let body = resp.bytes().await.map_err(|err| PluginError::Network {
                        message: format!("failed reading response body: {err}"),
                        status: Some(status),
                        retryable: true,
                    })?;

                    return Ok(HttpResponse {
                        status,
                        headers: resp_headers,
                        multi_headers,
                        body: body.to_vec(),
                        final_url,
                    });
                }
                Err(err) => {
                    let is_connect = err.is_connect();
                    let retryable = err.is_timeout() || is_connect || err.is_body();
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
                            url = %req.url,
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
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};
    use std::net::TcpListener;
    use std::thread;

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
}
