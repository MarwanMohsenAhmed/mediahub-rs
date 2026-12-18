//! InnerTube client profile definitions, locale (`hl`/`gl`) configuration,
//! and the 2026 JS-less fallback matrix.

use mh_types::{HttpRequest, PluginResult};
use serde_json::{json, Value};

/// Base InnerTube API origin.
pub const INNERTUBE_BASE: &str = "https://www.youtube.com/youtubei/v1";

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

/// Static configuration for a single InnerTube client profile.
#[derive(Debug, Clone, Copy)]
pub struct InnerTubeClient {
    /// Client name sent in `context.client.clientName` (e.g. `"VISIONOS"`).
    pub name: &'static str,
    /// Client version sent in `context.client.clientVersion`.
    pub version: &'static str,
    /// Numeric `X-YouTube-Client-Name` header ID.
    pub header_id: &'static str,
    /// HTTP `User-Agent` header associated with this client.
    pub user_agent: &'static str,
    /// Optional device make (mobile/VR/TV profiles).
    pub device_make: Option<&'static str>,
    /// Optional device model (mobile/VR/TV profiles).
    pub device_model: Option<&'static str>,
    /// Optional OS name (e.g. `"visionOS"`, `"iPhone"`, `"Android"`, `"Tizen"`).
    pub os_name: Option<&'static str>,
    /// Optional OS version.
    pub os_version: Option<&'static str>,
    /// Optional Android SDK version.
    pub android_sdk_version: Option<u32>,
    /// Whether this client is web/TV-originated and should send `Origin` + `Referer`.
    pub send_web_headers: bool,
    /// Whether this client accepts browser/session cookies (`false` for cookie-free native clients).
    pub supports_cookies: bool,
}

/// Primary 2026 JS-less direct-URL client: Apple Vision Pro (`VISIONOS`).
///
/// Cookie-free native client. Note: Made-for-Kids videos return `UNPLAYABLE` on
/// `VISIONOS`; the fallback cascade hands those off to [`IOS_PRODUCER`].
pub const VISIONOS: InnerTubeClient = InnerTubeClient {
    name: "VISIONOS",
    version: "1.02",
    header_id: "101",
    user_agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
    device_make: Some("Apple"),
    device_model: Some("RealityDevice17,1"),
    os_name: Some("visionOS"),
    os_version: Some("26.5.23O471"),
    android_sdk_version: None,
    send_web_headers: false,
    supports_cookies: false,
};

/// Secondary JS-less direct-URL client: `IOS_PRODUCER` (handles Made-for-Kids & Shorts).
pub const IOS_PRODUCER: InnerTubeClient = InnerTubeClient {
    name: "IOS_PRODUCER",
    version: "0.147.945",
    header_id: "92",
    user_agent:
        "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    device_make: Some("Apple"),
    device_model: Some("iPhone16,2"),
    os_name: Some("iPhone"),
    os_version: Some("18.3.2.22D82"),
    android_sdk_version: None,
    send_web_headers: false,
    supports_cookies: false,
};

/// Living-room Samsung Tizen TVHTML5 client (`tv_samsung`).
pub const TV_SAMSUNG: InnerTubeClient = InnerTubeClient {
    name: "TVHTML5",
    version: "5.20260707",
    header_id: "7",
    user_agent: "Mozilla/5.0 (SMART-TV; Linux; Tizen 2.4.0) AppleWebKit/538.1 (KHTML, like Gecko) Version/2.4.0 TV Safari/538.1",
    device_make: Some("Samsung"),
    device_model: Some("UKS9800"),
    os_name: Some("Tizen"),
    os_version: Some("2.4.0"),
    android_sdk_version: None,
    send_web_headers: true,
    supports_cookies: true,
};

/// Android VR (Meta Quest 3) client (removed from default matrix in alpha.4:
/// YouTube returns HTTP 403 on all formats for version 1.65.10 since 2026-08-17).
pub const ANDROID_VR: InnerTubeClient = InnerTubeClient {
    name: "ANDROID_VR",
    version: "1.65.10",
    header_id: "28",
    user_agent: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
    device_make: Some("Oculus"),
    device_model: Some("Quest 3"),
    os_name: Some("Android"),
    os_version: Some("12L"),
    android_sdk_version: Some(32),
    send_web_headers: false,
    supports_cookies: false,
};

/// iOS YouTube app client (kept for compatibility and optional explicit selection).
pub const IOS: InnerTubeClient = InnerTubeClient {
    name: "IOS",
    version: "21.26.4",
    header_id: "5",
    user_agent: "com.google.ios.youtube/21.26.4 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
    device_make: Some("Apple"),
    device_model: Some("iPhone16,2"),
    os_name: Some("iPhone"),
    os_version: Some("18.3.2.22D82"),
    android_sdk_version: None,
    send_web_headers: false,
    supports_cookies: false,
};

/// Cobalt TVHTML5 client (kept for compatibility).
pub const TV: InnerTubeClient = InnerTubeClient {
    name: "TVHTML5",
    version: "7.20260707.07.00",
    header_id: "7",
    user_agent: "Mozilla/5.0 (ChromiumStylePlatform) Cobalt/25.lts.30.1034943-gold (unlike Gecko), Unknown_TV_Unknown_0/Unknown (Unknown, Unknown)",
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
    name: "WEB",
    version: "2.20260708.00.00",
    header_id: "1",
    user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
    device_make: None,
    device_model: None,
    os_name: Some("Windows"),
    os_version: Some("10.0"),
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
        client.insert("clientName".to_string(), json!(self.name));
        client.insert("clientVersion".to_string(), json!(self.version));
        client.insert("hl".to_string(), json!(locale.hl));

        if let Some(gl) = locale.gl.as_deref().filter(|s| !s.is_empty()) {
            client.insert("gl".to_string(), json!(gl));
        }
        if let Some(vd) = visitor_data.filter(|s| !s.is_empty()) {
            client.insert("visitorData".to_string(), json!(vd));
        }
        if let Some(make) = self.device_make {
            client.insert("deviceMake".to_string(), json!(make));
        }
        if let Some(model) = self.device_model {
            client.insert("deviceModel".to_string(), json!(model));
        }
        if let Some(os) = self.os_name {
            client.insert("osName".to_string(), json!(os));
        }
        if let Some(os_ver) = self.os_version {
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
            .with_header("user-agent", self.user_agent)
            .with_header("x-youtube-client-name", self.header_id)
            .with_header("x-youtube-client-version", self.version)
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
