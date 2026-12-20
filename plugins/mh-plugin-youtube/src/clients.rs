//! InnerTube client profile definitions, locale (`hl`/`gl`) configuration,
//! the 2026 JS-less fallback matrix, and hot-updatable remote/local [`ClientMatrix`] support.

use mh_types::{classify_io_error, HostServices, HttpRequest, PluginError, PluginResult};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::borrow::Cow;
use std::path::{Path, PathBuf};
use tracing::warn;

/// Base InnerTube API origin.
pub const INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";

/// Default remote URL used by `mh update --clients-only` / `--sync-clients` to refresh
/// the InnerTube client matrix without recompiling Rust.
pub const DEFAULT_CLIENT_MATRIX_URL: &str =
    "https://raw.githubusercontent.com/MarwanMohsenAhmed/mediahub-rs/main/clients_matrix.json";

/// Filename stored inside the MediaHub cache directory for a synced client matrix.
pub const CLIENT_MATRIX_FILENAME: &str = "yt_clients_matrix.json";

/// Supported schema version for external `clients_matrix.json` files.
pub const CLIENT_MATRIX_SCHEMA_VERSION: u32 = 1;

/// Maximum number of client profiles allowed in a single matrix file (defends against abuse).
const MAX_MATRIX_CLIENTS: usize = 16;

/// InnerTube UI language (`hl`) and optional country/region (`gl`) configuration.
///
/// Defaults to `hl = "en"` and `gl = None` (omitting `gl` so YouTube infers country
/// from the caller's IP unless explicitly requested, e.g. `--hl ar --gl EG`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocaleConfig {
    /// Interface language sent in `context.client.hl` (e.g. `"en"`, `"ar"`, `"ar-EG"`).
    pub hl: String,
    /// Optional ISO-3166-1 alpha-2 country code sent in `context.client.gl` (e.g. `"EG"`, `"SA"`).
    pub gl: Option<String>,
}

impl Default for LocaleConfig {
    fn default() -> Self {
        Self {
            hl: "en".to_string(),
            gl: None,
        }
    }
}

impl LocaleConfig {
    /// Builds a normalized [`LocaleConfig`] from optional CLI inputs.
    pub fn new(hl: Option<&str>, gl: Option<&str>) -> Self {
        let normalized_hl = hl
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| "en".to_string());
        let normalized_gl = gl
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_uppercase());
        Self {
            hl: normalized_hl,
            gl: normalized_gl,
        }
    }

    /// Computes a coherent HTTP `Accept-Language` header matching `hl` (and optional `gl`).
    pub fn accept_language_header(&self) -> String {
        let hl = self.hl.trim();
        if hl.eq_ignore_ascii_case("en") {
            return "en-US,en;q=0.9".to_string();
        }
        let base = hl.split(['-', '_']).next().unwrap_or(hl);
        if let Some(gl) = self.gl.as_deref().filter(|g| !g.is_empty()) {
            if !hl.contains('-') && !hl.contains('_') {
                return format!("{base}-{gl},{base};q=0.9,en;q=0.8");
            }
        }
        if base.eq_ignore_ascii_case(hl) {
            format!("{hl},en;q=0.9")
        } else {
            format!("{hl},{base};q=0.9,en;q=0.8")
        }
    }
}

/// Configuration for a single InnerTube client profile.
///
/// Uses [`Cow<'static, str>`] so compiled-in profiles remain zero-allocation `const`
/// values while hot-updated profiles loaded from JSON deserialize cleanly into owned strings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InnerTubeClient {
    /// Client name sent in `context.client.clientName` (e.g. `"VISIONOS"`).
    pub name: Cow<'static, str>,
    /// Client version sent in `context.client.clientVersion`.
    pub version: Cow<'static, str>,
    /// Numeric `X-YouTube-Client-Name` header ID.
    pub header_id: Cow<'static, str>,
    /// HTTP `User-Agent` header associated with this client.
    pub user_agent: Cow<'static, str>,
    /// Optional device make (mobile/VR/TV profiles).
    #[serde(default)]
    pub device_make: Option<Cow<'static, str>>,
    /// Optional device model (mobile/VR/TV profiles).
    #[serde(default)]
    pub device_model: Option<Cow<'static, str>>,
    /// Optional OS name (e.g. `"visionOS"`, `"iPhone"`, `"Android"`, `"Tizen"`).
    #[serde(default)]
    pub os_name: Option<Cow<'static, str>>,
    /// Optional OS version.
    #[serde(default)]
    pub os_version: Option<Cow<'static, str>>,
    /// Optional Android SDK version.
    #[serde(default)]
    pub android_sdk_version: Option<u32>,
    /// Whether this client is web/TV-originated and should send `Origin` + `Referer`.
    #[serde(default)]
    pub send_web_headers: bool,
    /// Whether this client accepts browser/session cookies (`false` for cookie-free native clients).
    #[serde(default)]
    pub supports_cookies: bool,
}

/// Primary 2026 JS-less direct-URL client: Apple Vision Pro (`VISIONOS`).
///
/// Cookie-free native client. Note: Made-for-Kids videos return `UNPLAYABLE` on
/// `VISIONOS`; the fallback cascade hands those off to [`IOS_PRODUCER`].
pub const VISIONOS: InnerTubeClient = InnerTubeClient {
    name: Cow::Borrowed("VISIONOS"),
    version: Cow::Borrowed("1.02"),
    header_id: Cow::Borrowed("101"),
    user_agent: Cow::Borrowed("Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15"),
    device_make: Some(Cow::Borrowed("Apple")),
    device_model: Some(Cow::Borrowed("RealityDevice17,1")),
    os_name: Some(Cow::Borrowed("visionOS")),
    os_version: Some(Cow::Borrowed("26.5.23O471")),
    android_sdk_version: None,
    send_web_headers: false,
    supports_cookies: false,
};

/// Secondary JS-less direct-URL client: `IOS_PRODUCER` (handles Made-for-Kids & Shorts).
pub const IOS_PRODUCER: InnerTubeClient = InnerTubeClient {
    name: Cow::Borrowed("IOS_PRODUCER"),
    version: Cow::Borrowed("0.147.945"),
    header_id: Cow::Borrowed("92"),
    user_agent: Cow::Borrowed(
        "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    ),
    device_make: Some(Cow::Borrowed("Apple")),
    device_model: Some(Cow::Borrowed("iPhone16,2")),
    os_name: Some(Cow::Borrowed("iPhone")),
    os_version: Some(Cow::Borrowed("18.3.2.22D82")),
    android_sdk_version: None,
    send_web_headers: false,
    supports_cookies: false,
};

/// Living-room Samsung Tizen TVHTML5 client (`tv_samsung`).
pub const TV_SAMSUNG: InnerTubeClient = InnerTubeClient {
    name: Cow::Borrowed("TVHTML5"),
    version: Cow::Borrowed("5.20260707"),
    header_id: Cow::Borrowed("7"),
    user_agent: Cow::Borrowed("Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1"),
    device_make: Some(Cow::Borrowed("Samsung")),
    device_model: Some(Cow::Borrowed("UKS9800")),
    os_name: Some(Cow::Borrowed("Tizen")),
    os_version: Some(Cow::Borrowed("2.4.0")),
    android_sdk_version: None,
    send_web_headers: true,
    supports_cookies: true,
};

/// Android VR (Meta Quest 3) client (removed from default matrix in alpha.4:
/// YouTube returns HTTP 403 on all formats for version 1.65.10 since 2026-08-17).
pub const ANDROID_VR: InnerTubeClient = InnerTubeClient {
    name: Cow::Borrowed("ANDROID_VR"),
    version: Cow::Borrowed("1.65.10"),
    header_id: Cow::Borrowed("28"),
    user_agent: Cow::Borrowed("com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip"),
    device_make: Some(Cow::Borrowed("Oculus")),
    device_model: Some(Cow::Borrowed("Quest 3")),
    os_name: Some(Cow::Borrowed("Android")),
    os_version: Some(Cow::Borrowed("12L")),
    android_sdk_version: Some(32),
    send_web_headers: false,
    supports_cookies: false,
};

/// iOS YouTube app client (kept for compatibility and optional explicit selection).
pub const IOS: InnerTubeClient = InnerTubeClient {
    name: Cow::Borrowed("IOS"),
    version: Cow::Borrowed("21.26.4"),
    header_id: Cow::Borrowed("5"),
    user_agent: Cow::Borrowed(
        "com.google.ios.youtube/21.26.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    ),
    device_make: Some(Cow::Borrowed("Apple")),
    device_model: Some(Cow::Borrowed("iPhone16,2")),
    os_name: Some(Cow::Borrowed("iPhone")),
    os_version: Some(Cow::Borrowed("18.3.2.22D82")),
    android_sdk_version: None,
    send_web_headers: false,
    supports_cookies: false,
};

/// Cobalt TVHTML5 client (kept for compatibility).
pub const TV: InnerTubeClient = InnerTubeClient {
    name: Cow::Borrowed("TVHTML5"),
    version: Cow::Borrowed("7.20260707.07.00"),
    header_id: Cow::Borrowed("7"),
    user_agent: Cow::Borrowed("Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)"),
    device_make: None,
    device_model: None,
    os_name: None,
    os_version: None,
    android_sdk_version: None,
    send_web_headers: true,
    supports_cookies: true,
};

/// Web client used for search, browse, visitorData bootstrap, and last-resort player fallback.
pub const WEB: InnerTubeClient = InnerTubeClient {
    name: Cow::Borrowed("WEB"),
    version: Cow::Borrowed("2.20260708.00.00"),
    header_id: Cow::Borrowed("1"),
    user_agent: Cow::Borrowed("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"),
    device_make: None,
    device_model: None,
    os_name: Some(Cow::Borrowed("Windows")),
    os_version: Some(Cow::Borrowed("10.0")),
    android_sdk_version: None,
    send_web_headers: true,
    supports_cookies: true,
};

/// Ordered 2026 player extraction fallback matrix.
///
/// JS-less direct-URL clients (`VISIONOS`, `IOS_PRODUCER`) run first, followed
/// by `TV_SAMSUNG` and `WEB` as last-resort fallbacks. Stale `ANDROID_VR`
/// (`1.65.10`, 403'd since 2026-08-17) is excluded from the default matrix.
pub const PLAYER_CLIENT_MATRIX: &[InnerTubeClient] = &[VISIONOS, IOS_PRODUCER, TV_SAMSUNG, WEB];

/// Secondary clients probed lazily ONLY when `progressive` or an unfound explicit
/// format ID (such as `18`) is requested after the primary client (`VISIONOS`) returns
/// adaptive-only streams.
pub const PROGRESSIVE_PROBE_CLIENTS: &[InnerTubeClient] = &[IOS_PRODUCER, TV_SAMSUNG, WEB];

fn default_schema_version() -> u32 {
    CLIENT_MATRIX_SCHEMA_VERSION
}

/// Hot-updatable InnerTube client fallback matrix.
///
/// Loaded from an explicit `--client-matrix <PATH>` JSON file, from the synced cache
/// file (`<cache_dir>/yt_clients_matrix.json`), or from compiled-in defaults via
/// [`ClientMatrix::builtin`]. This lets YouTube client version bumps roll out without
/// recompiling Rust binaries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientMatrix {
    /// Schema version (must equal [`CLIENT_MATRIX_SCHEMA_VERSION`]).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Optional human-readable revision or ISO-8601 timestamp for diagnostics.
    #[serde(default)]
    pub updated_at: Option<String>,
    /// Ordered primary + fallback player extraction clients.
    pub player_clients: Vec<InnerTubeClient>,
    /// Secondary clients probed lazily for progressive / explicit format recovery.
    #[serde(default)]
    pub progressive_probe_clients: Vec<InnerTubeClient>,
}

impl Default for ClientMatrix {
    fn default() -> Self {
        Self::builtin()
    }
}

impl ClientMatrix {
    /// Constructs the compiled-in default 2026 JS-less client matrix.
    pub fn builtin() -> Self {
        Self {
            schema_version: CLIENT_MATRIX_SCHEMA_VERSION,
            updated_at: None,
            player_clients: PLAYER_CLIENT_MATRIX.to_vec(),
            progressive_probe_clients: PROGRESSIVE_PROBE_CLIENTS.to_vec(),
        }
    }

    /// Parses and validates a JSON client matrix payload.
    ///
    /// Rejects unsupported schema versions, empty/oversized client lists, or profiles
    /// missing mandatory InnerTube identity fields (`name`, `version`, `header_id`,
    /// `user_agent`). If `progressive_probe_clients` is omitted, derives it from
    /// `player_clients[1..]` (falling back to all `player_clients` when only one exists).
    pub fn parse_and_validate(raw: &str) -> PluginResult<Self> {
        let trimmed = raw.trim().trim_start_matches('\u{feff}');
        let mut matrix: Self = serde_json::from_str(trimmed).map_err(|err| PluginError::Parse {
            context: "youtube client matrix".to_string(),
            message: err.to_string(),
        })?;
        matrix.validate()?;
        if matrix.progressive_probe_clients.is_empty() {
            matrix.progressive_probe_clients = if matrix.player_clients.len() > 1 {
                matrix.player_clients[1..].to_vec()
            } else {
                matrix.player_clients.clone()
            };
        }
        Ok(matrix)
    }

    /// Validates invariants on all contained client profiles.
    pub fn validate(&self) -> PluginResult<()> {
        if self.schema_version != CLIENT_MATRIX_SCHEMA_VERSION {
            return Err(PluginError::Parse {
                context: "youtube client matrix".to_string(),
                message: format!(
                    "unsupported schema_version {} (expected {CLIENT_MATRIX_SCHEMA_VERSION})",
                    self.schema_version
                ),
            });
        }
        if self.player_clients.is_empty() {
            return Err(PluginError::Parse {
                context: "youtube client matrix".to_string(),
                message: "player_clients must contain at least one client profile".to_string(),
            });
        }
        if self.player_clients.len() > MAX_MATRIX_CLIENTS
            || self.progressive_probe_clients.len() > MAX_MATRIX_CLIENTS
        {
            return Err(PluginError::Parse {
                context: "youtube client matrix".to_string(),
                message: format!("client list exceeds maximum of {MAX_MATRIX_CLIENTS} profiles"),
            });
        }
        for (idx, client) in self.player_clients.iter().enumerate() {
            validate_client_profile(client, "player_clients", idx)?;
        }
        for (idx, client) in self.progressive_probe_clients.iter().enumerate() {
            validate_client_profile(client, "progressive_probe_clients", idx)?;
        }
        Ok(())
    }

    /// Loads and validates a client matrix from an explicit JSON file path.
    pub fn load_from_path(path: &Path) -> PluginResult<Self> {
        let raw = std::fs::read_to_string(path).map_err(classify_io_error)?;
        Self::parse_and_validate(&raw)
    }

    /// Returns the default cache file path for a synced client matrix inside `cache_dir`.
    pub fn cache_path(cache_dir: &Path) -> PathBuf {
        cache_dir.join(CLIENT_MATRIX_FILENAME)
    }

    /// Loads a previously synced client matrix from `cache_dir` if present and valid,
    /// otherwise falls back cleanly to [`ClientMatrix::builtin`].
    pub fn load_from_cache_or_builtin(cache_dir: &Path) -> (Self, Option<PathBuf>) {
        let path = Self::cache_path(cache_dir);
        if !path.exists() {
            return (Self::builtin(), None);
        }
        match Self::load_from_path(&path) {
            Ok(matrix) => (matrix, Some(path)),
            Err(err) => {
                warn!(
                    path = %path.display(),
                    error = %err,
                    "ignoring invalid cached client matrix; falling back to built-in matrix"
                );
                (Self::builtin(), None)
            }
        }
    }

    /// Atomically writes this validated client matrix as pretty JSON to `path`.
    pub async fn save_to_path(&self, path: &Path) -> PluginResult<()> {
        self.validate()?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(classify_io_error)?;
        }
        let encoded = serde_json::to_vec_pretty(self).map_err(|err| {
            PluginError::Other(format!("failed to serialize client matrix: {err}"))
        })?;
        let tmp_path = PathBuf::from(format!("{}.{}.tmp", path.display(), std::process::id()));
        if let Err(err) = tokio::fs::write(&tmp_path, &encoded).await {
            let _ = tokio::fs::remove_file(&tmp_path).await;
            return Err(classify_io_error(err));
        }
        if tokio::fs::rename(&tmp_path, path).await.is_err() {
            let _ = tokio::fs::remove_file(path).await;
            if let Err(err) = tokio::fs::rename(&tmp_path, path).await {
                let _ = tokio::fs::remove_file(&tmp_path).await;
                return Err(classify_io_error(err));
            }
        }
        Ok(())
    }

    /// Returns comma-separated player client names for display and diagnostics.
    pub fn summary_names(&self) -> String {
        self.player_clients
            .iter()
            .map(|c| c.name.as_ref())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn validate_client_profile(
    client: &InnerTubeClient,
    section: &str,
    idx: usize,
) -> PluginResult<()> {
    if client.name.trim().is_empty()
        || client.version.trim().is_empty()
        || client.header_id.trim().is_empty()
        || client.user_agent.trim().is_empty()
    {
        return Err(PluginError::Parse {
            context: "youtube client matrix".to_string(),
            message: format!(
                "{section}[{idx}] must specify non-empty name, version, header_id, and user_agent"
            ),
        });
    }
    Ok(())
}

fn validate_client_matrix_url(url: &str) -> PluginResult<&str> {
    let trimmed = url.trim();
    let parsed = url::Url::parse(trimmed)
        .map_err(|_| PluginError::InvalidUrl(format!("invalid client matrix URL: '{trimmed}'")))?;
    let valid = match parsed.scheme() {
        "https" => parsed.host().is_some(),
        "http" => match parsed.host() {
            Some(url::Host::Domain(domain)) => domain
                .trim_end_matches('.')
                .eq_ignore_ascii_case("localhost"),
            Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
            Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
            None => false,
        },
        _ => false,
    };
    if !valid {
        return Err(PluginError::InvalidUrl(
            "client matrix URL must use https:// (plaintext http:// is only allowed for loopback hosts)".to_string(),
        ));
    }
    Ok(trimmed)
}

/// Downloads the raw bytes of a remote client matrix JSON document over HTTP(S)
/// without parsing or verifying it, so callers can verify a detached signature first.
pub async fn fetch_remote_client_matrix_body(
    url: &str,
    host: &dyn HostServices,
) -> PluginResult<String> {
    let trimmed = validate_client_matrix_url(url)?;
    let req = HttpRequest::get(trimmed)
        .with_cookies(false)
        .with_header(
            "user-agent",
            format!("mediahub-rs/{}", env!("CARGO_PKG_VERSION")),
        )
        .with_header("accept", "application/json");
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!(
                "remote client matrix returned HTTP {} from {trimmed}",
                resp.status
            ),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    resp.text()
}

/// Fetches the detached base64 Ed25519 signature (`<matrix-url>.sig`) for a remote
/// client matrix. Returns `Ok(None)` when the signature file does not exist (HTTP 404).
pub async fn fetch_remote_client_matrix_signature(
    url: &str,
    host: &dyn HostServices,
) -> PluginResult<Option<String>> {
    let trimmed = validate_client_matrix_url(url)?;
    let sig_url = format!("{}.sig", trimmed.trim_end_matches('/'));
    let req = HttpRequest::get(&sig_url)
        .with_cookies(false)
        .with_header(
            "user-agent",
            format!("mediahub-rs/{}", env!("CARGO_PKG_VERSION")),
        )
        .with_header("accept", "text/plain");
    let resp = host.http(req).await?;
    if resp.status == 404 {
        return Ok(None);
    }
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!(
                "remote client matrix signature returned HTTP {} from {sig_url}",
                resp.status
            ),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let text = resp.text()?;
    let trimmed_sig = text.trim();
    if trimmed_sig.is_empty() {
        return Ok(None);
    }
    Ok(Some(trimmed_sig.to_string()))
}

/// Downloads and validates a remote [`ClientMatrix`] JSON document over HTTP(S).
///
/// This helper does **not** verify a signature; use
/// [`fetch_remote_client_matrix_body`] + [`fetch_remote_client_matrix_signature`]
/// with Ed25519 verification (as `mh update` does) before trusting a remote matrix.
pub async fn fetch_remote_client_matrix(
    url: &str,
    host: &dyn HostServices,
) -> PluginResult<ClientMatrix> {
    let body = fetch_remote_client_matrix_body(url, host).await?;
    ClientMatrix::parse_and_validate(&body)
}

impl InnerTubeClient {
    /// Builds the `context` JSON object required by InnerTube endpoints without `visitorData`.
    pub fn build_context(&self) -> Value {
        self.build_context_with_locale(None, &LocaleConfig::default())
    }

    /// Builds the `context` JSON object with an optional `visitorData` session token
    /// using the default locale (`hl = "en"`, `gl = None`).
    pub fn build_context_with_visitor(&self, visitor_data: Option<&str>) -> Value {
        self.build_context_with_locale(visitor_data, &LocaleConfig::default())
    }

    /// Builds the `context` JSON object with an optional `visitorData` token and explicit
    /// [`LocaleConfig`] (`hl` and optional `gl`).
    ///
    /// When `locale.gl` is `None`, `gl` is omitted so YouTube infers country from the caller's IP
    /// instead of flagging geo-mismatched requests.
    pub fn build_context_with_locale(
        &self,
        visitor_data: Option<&str>,
        locale: &LocaleConfig,
    ) -> Value {
        let mut client = serde_json::Map::new();
        client.insert("clientName".to_string(), json!(self.name.as_ref()));
        client.insert("clientVersion".to_string(), json!(self.version.as_ref()));
        client.insert("hl".to_string(), json!(locale.hl));

        if let Some(gl) = locale.gl.as_deref().filter(|s| !s.is_empty()) {
            client.insert("gl".to_string(), json!(gl));
        }
        if let Some(vd) = visitor_data.filter(|s| !s.is_empty()) {
            client.insert("visitorData".to_string(), json!(vd));
        }
        if let Some(make) = self.device_make.as_deref() {
            client.insert("deviceMake".to_string(), json!(make));
        }
        if let Some(model) = self.device_model.as_deref() {
            client.insert("deviceModel".to_string(), json!(model));
        }
        if let Some(os) = self.os_name.as_deref() {
            client.insert("osName".to_string(), json!(os));
        }
        if let Some(os_ver) = self.os_version.as_deref() {
            client.insert("osVersion".to_string(), json!(os_ver));
        }
        if let Some(sdk) = self.android_sdk_version {
            client.insert("androidSdkVersion".to_string(), json!(sdk));
        }
        json!({
            "client": Value::Object(client)
        })
    }

    /// Constructs a client-coherent InnerTube `POST` request without `visitorData`.
    pub fn post_request(&self, endpoint: &str, payload: &Value) -> PluginResult<HttpRequest> {
        self.post_request_with_locale(endpoint, payload, None, &LocaleConfig::default())
    }

    /// Constructs a client-coherent InnerTube `POST` request with default locale.
    pub fn post_request_with_visitor(
        &self,
        endpoint: &str,
        payload: &Value,
        visitor_data: Option<&str>,
    ) -> PluginResult<HttpRequest> {
        self.post_request_with_locale(endpoint, payload, visitor_data, &LocaleConfig::default())
    }

    /// Constructs a client-coherent InnerTube `POST` request for `endpoint`
    /// (e.g. `"player"`, `"search"`, `"browse"`, `"visitor_id"`) honoring [`LocaleConfig`].
    ///
    /// Only web/TV clients send `Origin`, `Referer`, and cookies; native clients
    /// omit them to match real mobile/VR/visionOS traffic.
    pub fn post_request_with_locale(
        &self,
        endpoint: &str,
        payload: &Value,
        visitor_data: Option<&str>,
        locale: &LocaleConfig,
    ) -> PluginResult<HttpRequest> {
        let url = format!("{INNERTUBE_BASE}/{endpoint}?prettyPrint=false");
        let mut req = HttpRequest::post_json(url, payload)?
            .with_cookies(self.supports_cookies)
            .with_header("user-agent", self.user_agent.as_ref())
            .with_header("x-youtube-client-name", self.header_id.as_ref())
            .with_header("x-youtube-client-version", self.version.as_ref())
            .with_header("accept-language", locale.accept_language_header());
        if self.send_web_headers {
            req = req
                .with_header("origin", "https://www.youtube.com")
                .with_header("referer", "https://www.youtube.com/");
        }
        if let Some(vd) = visitor_data.filter(|s| !s.is_empty()) {
            req = req.with_header("x-goog-visitor-id", vd);
        }
        Ok(req)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn client_matrix_roundtrips_json_and_derives_progressive_probes(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let builtin = ClientMatrix::builtin();
        let json_str = serde_json::to_string_pretty(&builtin)?;
        let parsed = ClientMatrix::parse_and_validate(&json_str)?;
        assert_eq!(parsed.player_clients.len(), PLAYER_CLIENT_MATRIX.len());
        assert_eq!(parsed.player_clients[0].name, "VISIONOS");
        assert_eq!(
            parsed.progressive_probe_clients.len(),
            PROGRESSIVE_PROBE_CLIENTS.len()
        );

        // Omitting progressive_probe_clients derives from player_clients[1..].
        let minimal = r#"{
            "schema_version": 1,
            "updated_at": "2026-12-18",
            "player_clients": [
                {
                    "name": "VISIONOS",
                    "version": "1.05",
                    "header_id": "101",
                    "user_agent": "Mozilla/5.0 Test"
                },
                {
                    "name": "IOS_PRODUCER",
                    "version": "0.150.0",
                    "header_id": "92",
                    "user_agent": "com.google.ios.youtubeproducer/0.150.0"
                }
            ]
        }"#;
        let derived = ClientMatrix::parse_and_validate(minimal)?;
        assert_eq!(derived.player_clients[0].version, "1.05");
        assert_eq!(derived.progressive_probe_clients.len(), 1);
        assert_eq!(derived.progressive_probe_clients[0].name, "IOS_PRODUCER");
        Ok(())
    }

    #[test]
    fn client_matrix_rejects_invalid_schema_or_empty_profiles() {
        let bad_schema = r#"{"schema_version": 99, "player_clients": []}"#;
        assert!(ClientMatrix::parse_and_validate(bad_schema).is_err());

        let empty_clients = r#"{"schema_version": 1, "player_clients": []}"#;
        assert!(ClientMatrix::parse_and_validate(empty_clients).is_err());

        let missing_ua = r#"{
            "schema_version": 1,
            "player_clients": [
                {"name": "WEB", "version": "2.0", "header_id": "1", "user_agent": "   "}
            ]
        }"#;
        assert!(ClientMatrix::parse_and_validate(missing_ua).is_err());
    }

    #[tokio::test]
    async fn client_matrix_save_and_cache_fallback() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("mh-yt-matrix-{}", std::process::id()));
        let _ = tokio::fs::remove_dir_all(&dir).await;

        // Missing cache file falls back cleanly to built-in matrix.
        let (fallback, src) = ClientMatrix::load_from_cache_or_builtin(&dir);
        assert!(src.is_none());
        assert_eq!(fallback.player_clients.len(), PLAYER_CLIENT_MATRIX.len());

        // Saving a valid matrix makes it loadable from cache.
        let mut custom = ClientMatrix::builtin();
        custom.updated_at = Some("2026-12-18".to_string());
        let cache_path = ClientMatrix::cache_path(&dir);
        custom.save_to_path(&cache_path).await?;

        let (loaded, loaded_src) = ClientMatrix::load_from_cache_or_builtin(&dir);
        assert_eq!(loaded_src, Some(cache_path.clone()));
        assert_eq!(loaded.updated_at.as_deref(), Some("2026-12-18"));

        // Corrupt cache file falls back cleanly to built-in matrix without erroring.
        tokio::fs::write(&cache_path, b"{not valid json").await?;
        let (recovered, recovered_src) = ClientMatrix::load_from_cache_or_builtin(&dir);
        assert!(recovered_src.is_none());
        assert_eq!(recovered.player_clients.len(), PLAYER_CLIENT_MATRIX.len());

        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }

    #[test]
    fn validate_client_matrix_url_blocks_prefix_bypasses() {
        assert!(validate_client_matrix_url("https://example.com/matrix.json").is_ok());
        assert!(validate_client_matrix_url("http://127.0.0.1:8080/matrix.json").is_ok());
        assert!(validate_client_matrix_url("http://localhost:8080/matrix.json").is_ok());
        assert!(validate_client_matrix_url("http://[::1]:8080/matrix.json").is_ok());
        assert!(validate_client_matrix_url("http://localhost.evil.com/matrix.json").is_err());
        assert!(validate_client_matrix_url("http://127.0.0.1.nip.io/matrix.json").is_err());
        assert!(validate_client_matrix_url("http://localhost@evil.com/matrix.json").is_err());
        assert!(validate_client_matrix_url("http://example.com/matrix.json").is_err());
    }
}
