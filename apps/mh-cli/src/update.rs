//! Self-update check (`mh update`) against GitHub Releases and remote
//! YouTube InnerTube client-matrix synchronization.
//!
//! Safety policy: `mh update` never blindly downloads and executes remote binaries.
//! It checks GitHub Releases for newer versions, matches the release asset for the
//! current OS/architecture, prints exact upgrade steps, and can safely refresh the
//! validated JSON client matrix into the local cache directory.

use base64::Engine as _;
use mh_plugin_youtube::clients::{
    fetch_remote_client_matrix_body, fetch_remote_client_matrix_signature, ClientMatrix,
    DEFAULT_CLIENT_MATRIX_URL,
};
use mh_types::{HostServices, HttpRequest, PluginError, PluginResult};
use ring::signature::{UnparsedPublicKey, ED25519};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::Write as _;

/// Maximum decompressed `mh` binary size allowed from a release zip (64 MiB).
const MAX_BINARY_BYTES: u64 = 64 * 1024 * 1024;

/// Pinned release Ed25519 public key (32 bytes, base64-encoded).
/// Overridable via `MEDIAHUB_UPDATE_PUBKEY` for custom/test builds.
const DEFAULT_RELEASE_ED25519_PUBKEY_B64: &str = "sXrAma4gX5Z/2491VhfRWN8yQgV9zYa+OB82hwEw2AQ=";

/// Pinned Ed25519 public key for the remote YouTube client matrix signature.
/// Defaults to the release signing key; overridable via `MEDIAHUB_CLIENTS_PUBKEY`.
const DEFAULT_CLIENTS_ED25519_PUBKEY_B64: &str = DEFAULT_RELEASE_ED25519_PUBKEY_B64;

fn clients_matrix_pubkey() -> String {
    std::env::var("MEDIAHUB_CLIENTS_PUBKEY")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| DEFAULT_CLIENTS_ED25519_PUBKEY_B64.to_string())
}

/// Downloads a remote client matrix and verifies its detached Ed25519 signature
/// (`<url>.sig`) before parsing it.
///
/// When the signature file is missing (HTTP 404), syncing is refused unless
/// `allow_unsigned` is `true`.
/// Downloads, optionally verifies detached Ed25519 signature (`<url>.sig`), and parses a
/// remote client matrix. Returns `(matrix, signature_verified)`.
pub async fn fetch_signed_client_matrix(
    url: &str,
    host: &dyn HostServices,
    pubkey_b64: &str,
    allow_unsigned: bool,
) -> PluginResult<(ClientMatrix, bool)> {
    let body = fetch_remote_client_matrix_body(url, host).await?;
    let signed = match fetch_remote_client_matrix_signature(url, host).await? {
        Some(sig_b64) => {
            verify_ed25519_signature(body.as_bytes(), &sig_b64, pubkey_b64)?;
            true
        }
        None if !allow_unsigned => {
            return Err(PluginError::Other(
                "remote client matrix has no Ed25519 signature (<url>.sig); refusing to sync unsigned content. Pass --allow-unsigned-clients to override.".to_string(),
            ));
        }
        None => false,
    };
    let matrix = ClientMatrix::parse_and_validate(&body)?;
    Ok((matrix, signed))
}

use std::cmp::Ordering;
use std::io::Read;
use std::path::{Path, PathBuf};

/// GitHub Releases API endpoint for MediaHub-RS. The list endpoint is used
/// (not `/releases/latest`) because Alpha/Beta builds ship as prereleases,
/// which GitHub excludes from `/latest`.
pub const GITHUB_LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/MarwanMohsenAhmed/mediahub-rs/releases?per_page=20";

/// Compiled crate version of the running `mh` binary.
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Parsed SemVer 2.0 version supporting optional prerelease tags (e.g. `0.1.0-beta.1`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub prerelease: Option<String>,
}

impl SemVer {
    /// Parses a version string such as `"v0.1.0-beta.1"`, `"0.2.0"`, or `"v1.0.0+build1"`.
    pub fn parse(raw: &str) -> Option<Self> {
        let stripped = raw.trim().trim_start_matches(['v', 'V']);
        let without_build = stripped.split('+').next().unwrap_or(stripped);
        let (core, prerelease) = match without_build.split_once('-') {
            Some((c, pre)) if !pre.is_empty() => (c, Some(pre.to_string())),
            _ => (without_build, None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next()?.parse::<u64>().ok()?;
        let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self {
            major,
            minor,
            patch,
            prerelease,
        })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.prerelease, &other.prerelease) {
                (None, None) => Ordering::Equal,
                // Stable release has higher precedence than any prerelease of the same core.
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => compare_prerelease(a, b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn compare_prerelease(a: &str, b: &str) -> Ordering {
    let a_ids: Vec<&str> = a.split('.').collect();
    let b_ids: Vec<&str> = b.split('.').collect();
    for (left, right) in a_ids.iter().zip(b_ids.iter()) {
        let ord = match (left.parse::<u64>(), right.parse::<u64>()) {
            (Ok(ln), Ok(rn)) => ln.cmp(&rn),
            // Numeric identifiers have lower precedence than non-numeric identifiers per SemVer 2.0.
            (Ok(_), Err(_)) => Ordering::Less,
            (Err(_), Ok(_)) => Ordering::Greater,
            (Err(_), Err(_)) => left.cmp(right),
        };
        if ord != Ordering::Equal {
            return ord;
        }
    }
    a_ids.len().cmp(&b_ids.len())
}

/// Returns `true` if `latest` is strictly newer than `current` according to SemVer 2.0.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    match (SemVer::parse(current), SemVer::parse(latest)) {
        (Some(cur), Some(lat)) => lat > cur,
        _ => false,
    }
}

/// Metadata for a single GitHub Release downloadable asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReleaseAsset {
    pub name: String,
    pub download_url: String,
    pub size_bytes: Option<u64>,
}

/// Parsed summary of a GitHub Release response.
#[derive(Debug, Clone)]
pub struct ReleaseInfo {
    pub tag_name: String,
    pub html_url: String,
    pub published_at: Option<String>,
    pub assets: Vec<ReleaseAsset>,
}

/// Parses a GitHub `/releases/latest` JSON payload into [`ReleaseInfo`].
pub fn parse_github_release(root: &Value) -> PluginResult<ReleaseInfo> {
    let tag_name = root
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PluginError::Parse {
            context: "GitHub release response".to_string(),
            message: "missing tag_name".to_string(),
        })?
        .to_string();
    let html_url = root
        .get("html_url")
        .and_then(Value::as_str)
        .unwrap_or("https://github.com/MarwanMohsenAhmed/mediahub-rs/releases")
        .to_string();
    let published_at = root
        .get("published_at")
        .and_then(Value::as_str)
        .map(str::to_string);
    let mut assets = Vec::new();
    if let Some(arr) = root.get("assets").and_then(Value::as_array) {
        for item in arr {
            if let (Some(name), Some(url)) = (
                item.get("name").and_then(Value::as_str),
                item.get("browser_download_url").and_then(Value::as_str),
            ) {
                assets.push(ReleaseAsset {
                    name: name.to_string(),
                    download_url: url.to_string(),
                    size_bytes: item.get("size").and_then(Value::as_u64),
                });
            }
        }
    }
    Ok(ReleaseInfo {
        tag_name,
        html_url,
        published_at,
        assets,
    })
}

/// Selects the best matching release asset for `(target_os, target_arch)`.
pub fn select_release_asset<'a>(
    assets: &'a [ReleaseAsset],
    target_os: &str,
    target_arch: &str,
) -> Option<&'a ReleaseAsset> {
    let os_tokens: &[&str] = match target_os {
        "windows" => &["windows", "win64", "pc-windows"],
        "macos" => &["macos", "darwin", "apple"],
        "android" => &["android", "termux"],
        "linux" => &["linux", "unknown-linux"],
        _ => return None,
    };
    let (arch_tokens, arch_exclude): (&[&str], &[&str]) = match target_arch {
        "aarch64" => (&["aarch64", "arm64"], &[]),
        "arm" => (&["armv7", "armhf", "arm"], &["arm64", "aarch64"]),
        "x86" => (&["i686", "x86", "win32"], &["x86_64"]),
        "x86_64" => (&["x86_64", "amd64", "x64", "win64"], &[]),
        _ => return None,
    };

    // Ignore checksum/signature/metadata sidecars when choosing a binary archive.
    let binaries: Vec<&ReleaseAsset> = assets
        .iter()
        .filter(|a| {
            let lower = a.name.to_ascii_lowercase();
            !lower.ends_with(".sha256")
                && !lower.ends_with(".sha512")
                && !lower.ends_with(".sig")
                && !lower.ends_with(".asc")
                && !lower.ends_with(".txt")
                && !lower.ends_with(".json")
        })
        .collect();

    // Match BOTH OS and architecture so e.g. Intel macOS never downloads an aarch64 binary.
    binaries.iter().copied().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        os_tokens.iter().any(|t| lower.contains(t))
            && arch_tokens.iter().any(|t| lower.contains(t))
            && !arch_exclude.iter().any(|t| lower.contains(t))
    })
}

/// GitHub token from environment, if set. Never logged.
fn github_token() -> Option<String> {
    ["GITHUB_TOKEN", "GH_TOKEN"].iter().find_map(|k| {
        std::env::var(k)
            .ok()
            .map(|v| v.trim().to_string())
            .filter(|v| !v.is_empty())
    })
}

/// True when a response is a GitHub rate-limit (403/429 with remaining 0 or rate-limit body).
pub fn is_rate_limited(
    status: u16,
    headers: &std::collections::BTreeMap<String, String>,
    body: &[u8],
) -> bool {
    if status == 429 {
        return true;
    }
    if status != 403 {
        return false;
    }
    if headers.get("x-ratelimit-remaining").map(|v| v.trim()) == Some("0") {
        return true;
    }
    String::from_utf8_lossy(body)
        .to_ascii_lowercase()
        .contains("rate limit")
}

/// Human reset hint from x-ratelimit-reset (unix) or retry-after (seconds).
pub fn rate_limit_reset_hint(
    headers: &std::collections::BTreeMap<String, String>,
) -> Option<String> {
    if let Some(reset) = headers
        .get("x-ratelimit-reset")
        .and_then(|v| v.trim().parse::<i64>().ok())
    {
        let secs = reset.rem_euclid(86400);
        return Some(format!(
            "try again after {:02}:{:02} UTC",
            secs / 3600,
            (secs % 3600) / 60
        ));
    }
    headers
        .get("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|s| format!("try again in {} minute(s)", s.div_ceil(60).max(1)))
}

fn update_cache_path(cache_dir: &Path) -> PathBuf {
    cache_dir.join("update-check.json")
}

fn save_update_cache(cache_dir: &Path, info: &ReleaseInfo) {
    let checked = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let payload = json!({"tag_name": info.tag_name, "html_url": info.html_url, "checked_at_unix": checked,
        "assets": info.assets.iter().map(|a| json!({"name": a.name, "download_url": a.download_url, "size_bytes": a.size_bytes})).collect::<Vec<_>>()});
    if std::fs::create_dir_all(cache_dir).is_ok() {
        let tmp = cache_dir.join("update-check.json.tmp");
        if std::fs::write(&tmp, payload.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, update_cache_path(cache_dir));
        }
    }
}

fn load_update_cache(cache_dir: &Path) -> Option<(ReleaseInfo, u64)> {
    let raw = std::fs::read(update_cache_path(cache_dir)).ok()?;
    let root: Value = serde_json::from_slice(&raw).ok()?;
    let checked = root
        .get("checked_at_unix")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let assets = root
        .get("assets")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|a| {
                    Some(ReleaseAsset {
                        name: a.get("name")?.as_str()?.to_string(),
                        download_url: a.get("download_url")?.as_str()?.to_string(),
                        size_bytes: a.get("size_bytes").and_then(Value::as_u64),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some((
        ReleaseInfo {
            tag_name: root.get("tag_name")?.as_str()?.to_string(),
            html_url: root
                .get("html_url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            published_at: None,
            assets,
        },
        checked,
    ))
}

/// Verify `data` against a SHA256SUMS.txt body entry for `name`.
pub fn verify_sha256sums(data: &[u8], sums: &str, name: &str) -> bool {
    let digest = format!("{:x}", Sha256::digest(data));
    sums.lines().any(|line| {
        let mut parts = line.split_whitespace();
        matches!((parts.next(), parts.next()), (Some(h), Some(f)) if h.eq_ignore_ascii_case(&digest) && f.trim_start_matches('*') == name)
    })
}

/// Extract the `mh`/`mh.exe` binary from a release zip.
pub fn extract_mh_from_zip(data: &[u8]) -> PluginResult<Vec<u8>> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(data))
        .map_err(|e| PluginError::Other(format!("invalid release archive: {e}")))?;
    for i in 0..archive.len() {
        let file = archive
            .by_index(i)
            .map_err(|e| PluginError::Other(format!("release archive entry: {e}")))?;
        let name = file.name().map(|n| n.to_string()).unwrap_or_default();
        let base = name.rsplit('/').next().unwrap_or("").to_string();
        if base == "mh" || base == "mh.exe" {
            let mut buf = Vec::new();
            file.take(MAX_BINARY_BYTES + 1)
                .read_to_end(&mut buf)
                .map_err(|e| PluginError::Other(format!("reading mh from archive: {e}")))?;
            if (buf.len() as u64) > MAX_BINARY_BYTES {
                return Err(PluginError::Other(format!(
                    "release binary exceeds maximum allowed size of {MAX_BINARY_BYTES} bytes"
                )));
            }
            if buf.len() > 100_000 {
                return Ok(buf);
            }
        }
    }
    Err(PluginError::Other(
        "release archive contains no mh binary".to_string(),
    ))
}

/// Swap current executable with `new_bytes`, keeping `.old` rollback.
pub fn sibling_exe_path(exe: &Path, suffix: &str) -> PathBuf {
    let mut os = exe.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

/// Verifies a base64-encoded Ed25519 signature over `message` against `pubkey_b64`.
pub fn verify_ed25519_signature(
    message: &[u8],
    sig_b64: &str,
    pubkey_b64: &str,
) -> PluginResult<()> {
    let pubkey_bytes = base64::engine::general_purpose::STANDARD
        .decode(pubkey_b64.trim())
        .map_err(|e| PluginError::Other(format!("invalid Ed25519 public key encoding: {e}")))?;
    if pubkey_bytes.len() != 32 || pubkey_bytes.iter().all(|&b| b == 0) {
        return Err(PluginError::Other(
            "release Ed25519 public key is not configured (set MEDIAHUB_UPDATE_PUBKEY or embed release key)"
                .to_string(),
        ));
    }
    let sig_bytes = base64::engine::general_purpose::STANDARD
        .decode(sig_b64.trim())
        .map_err(|e| PluginError::Other(format!("invalid Ed25519 signature encoding: {e}")))?;
    let key = UnparsedPublicKey::new(&ED25519, &pubkey_bytes);
    key.verify(message, &sig_bytes).map_err(|_| {
        PluginError::Other(
            "Ed25519 signature verification failed; refusing untrusted content".to_string(),
        )
    })
}

pub fn swap_current_exe(new_bytes: &[u8]) -> PluginResult<PathBuf> {
    let exe = std::env::current_exe()
        .map_err(|e| PluginError::Other(format!("locating current exe: {e}")))?;
    let new_path = sibling_exe_path(&exe, ".new");
    let old_path = sibling_exe_path(&exe, ".old");
    {
        let mut f = std::fs::File::create(&new_path)
            .map_err(|e| PluginError::Other(format!("creating {}: {e}", new_path.display())))?;
        f.write_all(new_bytes)
            .map_err(|e| PluginError::Other(format!("writing {}: {e}", new_path.display())))?;
        f.sync_all()
            .map_err(|e| PluginError::Other(format!("syncing {}: {e}", new_path.display())))?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&new_path, std::fs::Permissions::from_mode(0o755));
    }
    if old_path.exists() {
        // Keep previous backup if backup rename fails; use a staging name when replacing.
        let _ = std::fs::remove_file(&old_path);
    }
    if let Err(e) = std::fs::rename(&exe, &old_path) {
        let _ = std::fs::remove_file(&new_path);
        return Err(PluginError::Other(format!("backing up current exe: {e}")));
    }
    if let Err(e) = std::fs::rename(&new_path, &exe) {
        let _ = std::fs::remove_file(&new_path);
        let rollback = std::fs::rename(&old_path, &exe);
        let suffix = if rollback.is_ok() {
            "rolled back"
        } else {
            "ROLLBACK FAILED - restore manually from .old"
        };
        return Err(PluginError::Other(format!(
            "installing new exe ({suffix}): {e}"
        )));
    }
    Ok(old_path)
}

async fn apply_update(
    host: &dyn HostServices,
    info: &ReleaseInfo,
    json_mode: bool,
) -> PluginResult<Value> {
    let target_os = if std::env::var_os("TERMUX_VERSION").is_some() {
        "android"
    } else {
        std::env::consts::OS
    };
    let asset =
        select_release_asset(&info.assets, target_os, std::env::consts::ARCH).ok_or_else(|| {
            PluginError::Other(format!(
                "no release asset for {target_os}/{}",
                std::env::consts::ARCH
            ))
        })?;
    let sums_asset = info
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
        .ok_or_else(|| {
            PluginError::Other(
                "release has no SHA256SUMS.txt; refusing unverified self-update".to_string(),
            )
        })?;
    let sig_asset = info
        .assets
        .iter()
        .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt.sig"))
        .ok_or_else(|| {
            PluginError::Other(
                "release has no SHA256SUMS.txt.sig; refusing unsigned self-update".to_string(),
            )
        })?;
    // NEVER attach GITHUB_TOKEN/GH_TOKEN to release asset URLs (they redirect to S3/CDN).
    let fetch_asset = |url: &str| -> PluginResult<HttpRequest> {
        if !url.starts_with("https://") {
            return Err(PluginError::InvalidUrl(format!(
                "refusing non-HTTPS update asset URL: {url}"
            )));
        }
        Ok(HttpRequest::get(url)
            .with_cookies(false)
            .with_header("user-agent", format!("mediahub-rs/{CURRENT_VERSION}")))
    };
    // Fetch and verify SHA256SUMS.txt + signature BEFORE downloading the release zip.
    let sums_resp = host.http(fetch_asset(&sums_asset.download_url)?).await?;
    if !(200..300).contains(&sums_resp.status) {
        return Err(PluginError::Network {
            message: format!(
                "downloading SHA256SUMS.txt failed (HTTP {})",
                sums_resp.status
            ),
            status: Some(sums_resp.status),
            retryable: sums_resp.status >= 500 || sums_resp.status == 429,
        });
    }
    let sig_resp = host.http(fetch_asset(&sig_asset.download_url)?).await?;
    if !(200..300).contains(&sig_resp.status) {
        return Err(PluginError::Network {
            message: format!(
                "downloading SHA256SUMS.txt.sig failed (HTTP {})",
                sig_resp.status
            ),
            status: Some(sig_resp.status),
            retryable: sig_resp.status >= 500 || sig_resp.status == 429,
        });
    }
    let pubkey_b64 = std::env::var("MEDIAHUB_UPDATE_PUBKEY")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_RELEASE_ED25519_PUBKEY_B64.to_string());
    let sig_b64 = String::from_utf8_lossy(&sig_resp.body);
    verify_ed25519_signature(&sums_resp.body, &sig_b64, &pubkey_b64)?;
    let asset_resp = host.http(fetch_asset(&asset.download_url)?).await?;
    if !(200..300).contains(&asset_resp.status) {
        return Err(PluginError::Network {
            message: format!(
                "downloading update asset '{}' failed (HTTP {})",
                asset.name, asset_resp.status
            ),
            status: Some(asset_resp.status),
            retryable: asset_resp.status >= 500 || asset_resp.status == 429,
        });
    }
    let sums = String::from_utf8_lossy(&sums_resp.body).to_string();
    if !verify_sha256sums(&asset_resp.body, &sums, &asset.name) {
        return Err(PluginError::Other(format!(
            "SHA256 mismatch for {}; refusing to install",
            asset.name
        )));
    }
    let binary = extract_mh_from_zip(&asset_resp.body)?;
    let backup = swap_current_exe(&binary)?;
    if !json_mode {
        println!(
            "Updated to {} (previous binary kept at {}).",
            info.tag_name,
            backup.display()
        );
    }
    Ok(
        json!({"applied": true, "version": info.tag_name, "asset": asset.name, "backup": backup.display().to_string()}),
    )
}

fn finish_update(release_json: Value, json_mode: bool) -> PluginResult<()> {
    if json_mode {
        let payload = json!({"release": release_json, "client_matrix": Value::Null});
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).unwrap_or_default()
        );
    }
    Ok(())
}

/// Executes `mh update`: checks GitHub Releases for a newer binary version and/or
/// refreshes the remote YouTube client matrix into `cache_dir`.
#[allow(clippy::too_many_arguments)]
pub async fn run_update(
    host: &dyn HostServices,
    cache_dir: &Path,
    check_only: bool,
    clients_only: bool,
    sync_clients: bool,
    matrix_url: Option<&str>,
    apply: bool,
    json_mode: bool,
    allow_unsigned_clients: bool,
    require_signed_clients: bool,
) -> PluginResult<()> {
    let should_check_release = !clients_only;
    let should_sync_clients = (clients_only || sync_clients || matrix_url.is_some()) && !check_only;

    let mut release_json = Value::Null;
    if should_check_release {
        let mut req = HttpRequest::get(GITHUB_LATEST_RELEASE_URL)
            .with_cookies(false)
            .with_header("accept", "application/vnd.github+json")
            .with_header("user-agent", format!("mediahub-rs/{CURRENT_VERSION}"));
        if let Some(token) = github_token() {
            req = req.with_header("authorization", format!("Bearer {token}"));
        }
        let resp = match host.http(req).await {
            Ok(r) => r,
            Err(e) => {
                if check_only && !apply {
                    if let Some((cached, checked)) = load_update_cache(cache_dir) {
                        if !json_mode {
                            println!("Current version: v{CURRENT_VERSION}");
                            println!("Latest release:  {} (stale cache, last checked unix {checked}; live check failed)", cached.tag_name);
                        }
                        release_json = json!({"current_version": CURRENT_VERSION, "latest_version": cached.tag_name,
                            "update_available": is_newer_version(CURRENT_VERSION, &cached.tag_name), "stale": true, "checked_at_unix": checked});
                        // fall through to output below via empty release handling
                        return finish_update(release_json, json_mode);
                    }
                }
                return Err(e);
            }
        };
        // The list endpoint returns an array (possibly empty); pick the
        // highest SemVer among non-draft releases, prereleases included.
        let release_root: Option<Value> = if (200..300).contains(&resp.status) {
            let root: Value = resp.json()?;
            match root {
                Value::Array(items) => items
                    .into_iter()
                    .filter(|r| r.get("draft").and_then(Value::as_bool) != Some(true))
                    .filter_map(|r| {
                        let tag = r.get("tag_name").and_then(Value::as_str)?.to_string();
                        SemVer::parse(&tag).map(|v| (v, r))
                    })
                    .max_by(|a, b| a.0.cmp(&b.0))
                    .map(|(_, r)| r),
                other => Some(other),
            }
        } else if resp.status == 404 {
            None
        } else {
            let limited = is_rate_limited(resp.status, &resp.headers, &resp.body);
            if check_only && !apply {
                if let Some((cached, checked)) = load_update_cache(cache_dir) {
                    let hint = rate_limit_reset_hint(&resp.headers)
                        .unwrap_or_else(|| "try again later".to_string());
                    if !json_mode {
                        println!("Current version: v{CURRENT_VERSION}");
                        println!("Latest release:  {} (stale cache, last checked unix {checked}; GitHub rate-limited, {hint})", cached.tag_name);
                    }
                    release_json = json!({"current_version": CURRENT_VERSION, "latest_version": cached.tag_name,
                        "update_available": is_newer_version(CURRENT_VERSION, &cached.tag_name), "stale": true, "checked_at_unix": checked});
                    return finish_update(release_json, json_mode);
                }
            }
            let hint = if limited {
                rate_limit_reset_hint(&resp.headers)
                    .map(|h| format!("; rate-limited, {h}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            return Err(PluginError::Network {
                message: format!("GitHub Releases API returned HTTP {}{hint}", resp.status),
                status: Some(resp.status),
                retryable: resp.status >= 500 || limited,
            });
        };
        if release_root.is_none() {
            if !json_mode {
                println!("Current version: v{CURRENT_VERSION}");
                println!("No published GitHub release found yet at {GITHUB_LATEST_RELEASE_URL}.");
            }
            release_json = json!({
                "current_version": CURRENT_VERSION,
                "latest_version": Value::Null,
                "update_available": false,
                "status": "no_releases_published",
            });
        } else if let Some(root) = release_root.as_ref() {
            let info = parse_github_release(root)?;
            save_update_cache(cache_dir, &info);
            let update_available = is_newer_version(CURRENT_VERSION, &info.tag_name);
            if apply {
                if update_available {
                    let applied = apply_update(host, &info, json_mode).await?;
                    release_json = applied;
                    if !should_sync_clients {
                        if json_mode {
                            println!(
                                "{}",
                                serde_json::to_string_pretty(&json!({"release": release_json}))
                                    .unwrap_or_default()
                            );
                        }
                        return Ok(());
                    }
                } else if !json_mode {
                    println!("Already up to date (v{CURRENT_VERSION}).");
                }
            }
            let target_os = if std::env::var_os("TERMUX_VERSION").is_some() {
                "android"
            } else {
                std::env::consts::OS
            };
            let matched = select_release_asset(&info.assets, target_os, std::env::consts::ARCH);

            if !json_mode {
                println!("Current version: v{CURRENT_VERSION}");
                println!("Latest release:  {}", info.tag_name);
                if update_available {
                    println!("Status:          Update available!");
                    println!("Release page:    {}", info.html_url);
                    if let Some(asset) = matched {
                        println!("Download asset:  {} ({})", asset.name, asset.download_url);
                    }
                    println!("Upgrade hint:    Download the release archive above or rebuild via `git pull && cargo build --release -p mh-cli`.");
                } else {
                    println!("Status:          Up to date.");
                }
            }

            release_json = json!({
                "current_version": CURRENT_VERSION,
                "latest_version": info.tag_name,
                "update_available": update_available,
                "release_url": info.html_url,
                "published_at": info.published_at,
                "matched_asset": matched.map(|a| json!({
                    "name": a.name,
                    "download_url": a.download_url,
                    "size_bytes": a.size_bytes,
                })),
            });
        }
    }

    let mut matrix_json = Value::Null;
    if should_sync_clients {
        let is_default_url = matrix_url.is_none();
        let url = matrix_url.unwrap_or(DEFAULT_CLIENT_MATRIX_URL);
        // Policy:
        // - If `<url>.sig` exists, Ed25519 verification is ALWAYS strictly enforced.
        // - If `<url>.sig` is 404:
        //   * Custom `--matrix-url` or `--require-signed-clients` refuses unless `--allow-unsigned-clients`.
        //   * The pinned official HTTPS default URL falls back to HTTPS-transport-only with an explicit notice
        //     until an upstream `.sig` is published (so `mh update --clients-only` works out of the box).
        let effective_allow_unsigned =
            allow_unsigned_clients || (is_default_url && !require_signed_clients);
        let (matrix, signed) = fetch_signed_client_matrix(
            url,
            host,
            &clients_matrix_pubkey(),
            effective_allow_unsigned,
        )
        .await?;
        let dest = ClientMatrix::cache_path(cache_dir);
        matrix.save_to_path(&dest).await?;
        if !json_mode {
            if !signed && is_default_url {
                eprintln!(
                    "note: upstream <url>.sig not yet published; synced over HTTPS transport only (pass --require-signed-clients to enforce Ed25519)."
                );
            }
            println!(
                "Client matrix synced ({}): {} player client(s) ({}) -> {}",
                if signed {
                    "Ed25519 signed"
                } else {
                    "UNSIGNED / HTTPS-only"
                },
                matrix.player_clients.len(),
                matrix.summary_names(),
                dest.display()
            );
        }
        matrix_json = json!({
            "source_url": url,
            "signed": signed,
            "verification": if signed { "ed25519" } else { "https_transport_only" },
            "saved_path": dest.display().to_string(),
            "schema_version": matrix.schema_version,
            "updated_at": matrix.updated_at,
            "player_clients": matrix.player_clients.iter().map(|c| json!({
                "name": c.name,
                "version": c.version,
            })).collect::<Vec<_>>(),
        });
    } else if check_only && (clients_only || sync_clients || matrix_url.is_some()) && !json_mode {
        println!("Client matrix sync skipped (--check-only).");
    }

    if json_mode {
        let payload = json!({
            "release": release_json,
            "client_matrix": matrix_json,
        });
        let rendered = serde_json::to_string_pretty(&payload)
            .map_err(|e| PluginError::Other(format!("failed serializing update output: {e}")))?;
        println!("{rendered}");
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_handles_prerelease_and_stable_ordering() {
        assert!(is_newer_version("0.1.0-alpha.4", "0.1.0-beta.1"));
        assert!(is_newer_version("0.1.0-beta.1", "0.1.0"));
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.0-alpha.2", "0.1.0-alpha.10"));
        assert!(!is_newer_version("0.1.0", "v0.1.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.1.0", "0.1.0-beta.1"));
    }

    #[test]
    fn release_asset_selector_picks_matching_os_and_arch_ignoring_checksums() {
        let assets = vec![
            ReleaseAsset {
                name: "mh-windows-x86_64.zip.sha256".to_string(),
                download_url: "https://example.com/win.sha256".to_string(),
                size_bytes: Some(64),
            },
            ReleaseAsset {
                name: "mh-windows-x86_64.zip".to_string(),
                download_url: "https://example.com/win.zip".to_string(),
                size_bytes: Some(5_000_000),
            },
            ReleaseAsset {
                name: "mh-linux-aarch64.tar.gz".to_string(),
                download_url: "https://example.com/arm64.tar.gz".to_string(),
                size_bytes: Some(4_500_000),
            },
        ];

        let win = select_release_asset(&assets, "windows", "x86_64");
        assert_eq!(win.map(|a| a.name.as_str()), Some("mh-windows-x86_64.zip"));

        let arm = select_release_asset(&assets, "linux", "aarch64");
        assert_eq!(
            arm.map(|a| a.name.as_str()),
            Some("mh-linux-aarch64.tar.gz")
        );
    }
    #[test]
    fn rate_limit_403_remaining_zero_is_retryable_with_reset_hint() {
        let mut headers = std::collections::BTreeMap::new();
        headers.insert("x-ratelimit-remaining".to_string(), "0".to_string());
        headers.insert("x-ratelimit-reset".to_string(), "3600".to_string());
        assert!(is_rate_limited(403, &headers, b"{}"));
        assert!(!is_rate_limited(
            403,
            &std::collections::BTreeMap::new(),
            b"forbidden"
        ));
        assert_eq!(
            rate_limit_reset_hint(&headers).as_deref(),
            Some("try again after 01:00 UTC")
        );
    }

    #[test]
    fn sha256sums_verification_and_cache_roundtrip() {
        let data = b"hello mh";
        let sums = format!("{:x}  mh-linux-x86_64.zip\n", Sha256::digest(data));
        assert!(verify_sha256sums(data, &sums, "mh-linux-x86_64.zip"));
        assert!(!verify_sha256sums(
            b"tampered",
            &sums,
            "mh-linux-x86_64.zip"
        ));
        let dir = std::env::temp_dir().join(format!("mh-update-cache-test-{}", std::process::id()));
        let info = ReleaseInfo {
            tag_name: "v0.2.0-beta.1".into(),
            html_url: "https://example.com".into(),
            published_at: None,
            assets: vec![],
        };
        save_update_cache(&dir, &info);
        let loaded = load_update_cache(&dir);
        assert!(loaded.is_some());
        if let Some((cached, checked)) = loaded {
            assert_eq!(cached.tag_name, "v0.2.0-beta.1");
            assert!(checked > 0);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn non_semver_strings_are_not_treated_as_newer() {
        assert!(!is_newer_version("0.2.0", "garbage-tag"));
        assert!(!is_newer_version("0.2.0", "0.1.9"));
        assert!(is_newer_version("0.2.0", "0.2.1"));
    }

    #[test]
    fn preserves_exe_extension_in_sibling_paths() {
        let p = Path::new("/opt/bin/mh.exe");
        assert_eq!(
            sibling_exe_path(p, ".new"),
            Path::new("/opt/bin/mh.exe.new")
        );
        assert_eq!(
            sibling_exe_path(p, ".old"),
            Path::new("/opt/bin/mh.exe.old")
        );
    }

    #[test]
    fn verifies_valid_and_rejects_invalid_ed25519_signatures() {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair};
        let rng = SystemRandom::new();
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_b64 = base64::engine::general_purpose::STANDARD.encode(kp.public_key().as_ref());
        let msg = b"deadbeef  mh-linux-x86_64.zip
";
        let sig_b64 = base64::engine::general_purpose::STANDARD.encode(kp.sign(msg).as_ref());

        assert!(verify_ed25519_signature(msg, &sig_b64, &pub_b64).is_ok());
        assert!(verify_ed25519_signature(b"tampered", &sig_b64, &pub_b64).is_err());
        assert!(
            verify_ed25519_signature(msg, &sig_b64, DEFAULT_RELEASE_ED25519_PUBKEY_B64).is_err()
        );
    }

    struct MatrixHost {
        body: String,
        sig: Option<String>,
    }

    #[async_trait::async_trait]
    impl HostServices for MatrixHost {
        async fn http(&self, req: HttpRequest) -> PluginResult<mh_types::HttpResponse> {
            let (status, body) = if req.url.ends_with(".sig") {
                match &self.sig {
                    Some(sig) => (200u16, sig.clone().into_bytes()),
                    None => (404u16, Vec::new()),
                }
            } else {
                (200u16, self.body.clone().into_bytes())
            };
            Ok(mh_types::HttpResponse {
                status,
                headers: std::collections::BTreeMap::new(),
                multi_headers: std::collections::BTreeMap::new(),
                body,
                final_url: req.url,
            })
        }

        async fn cache_get(&self, _key: &str) -> PluginResult<Option<Vec<u8>>> {
            Ok(None)
        }

        async fn cache_set(&self, _key: &str, _value: &[u8], _ttl_secs: u64) -> PluginResult<()> {
            Ok(())
        }
    }

    fn test_matrix_body() -> String {
        let mut matrix = ClientMatrix::builtin();
        matrix.updated_at = Some("2026-12-19".to_string());
        serde_json::to_string(&matrix).unwrap()
    }

    fn test_keypair() -> (String, ring::signature::Ed25519KeyPair) {
        use ring::rand::SystemRandom;
        use ring::signature::{Ed25519KeyPair, KeyPair as _};
        let pkcs8 = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let kp = Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
        let pub_b64 = base64::engine::general_purpose::STANDARD.encode(kp.public_key().as_ref());
        (pub_b64, kp)
    }

    #[tokio::test]
    async fn signed_client_matrix_accepts_valid_signature_and_rejects_tampering(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let body = test_matrix_body();
        let (pub_b64, kp) = test_keypair();
        let sig_b64 =
            base64::engine::general_purpose::STANDARD.encode(kp.sign(body.as_bytes()).as_ref());
        let url = "https://example.com/clients_matrix.json";

        // Valid signature over canonical body succeeds.
        let host = MatrixHost {
            body: body.clone(),
            sig: Some(format!("{sig_b64}\n")),
        };
        let (matrix, signed) = fetch_signed_client_matrix(url, &host, &pub_b64, false).await?;
        assert!(signed);
        assert_eq!(matrix.updated_at.as_deref(), Some("2026-12-19"));

        // Tampered body is rejected even though the signature is valid for the original.
        let tampered = body.replace("2026-12-19", "2099-01-01");
        let host = MatrixHost {
            body: tampered,
            sig: Some(sig_b64.clone()),
        };
        assert!(fetch_signed_client_matrix(url, &host, &pub_b64, false)
            .await
            .is_err());

        // Wrong public key is rejected.
        let (other_pub, _) = test_keypair();
        let host = MatrixHost {
            body: body.clone(),
            sig: Some(sig_b64.clone()),
        };
        assert!(fetch_signed_client_matrix(url, &host, &other_pub, false)
            .await
            .is_err());

        // Missing signature is refused by default, allowed only with explicit opt-in.
        let host = MatrixHost {
            body: body.clone(),
            sig: None,
        };
        assert!(fetch_signed_client_matrix(url, &host, &pub_b64, false)
            .await
            .is_err());
        let (matrix, signed) = fetch_signed_client_matrix(url, &host, &pub_b64, true).await?;
        assert!(!signed);
        assert_eq!(matrix.player_clients.len(), 4);
        Ok(())
    }

    #[test]
    fn select_release_asset_never_mismatches_arch() {
        let assets = vec![
            ReleaseAsset {
                name: "mh-macos-aarch64.zip".to_string(),
                download_url: "https://example.com/mac-arm64.zip".to_string(),
                size_bytes: Some(1),
            },
            ReleaseAsset {
                name: "mh-linux-x86_64.zip".to_string(),
                download_url: "https://example.com/linux-x64.zip".to_string(),
                size_bytes: Some(1),
            },
        ];
        assert!(select_release_asset(&assets, "macos", "x86_64").is_none());
        assert!(select_release_asset(&assets, "linux", "arm").is_none());
        assert!(select_release_asset(&assets, "linux", "x86").is_none());
        assert_eq!(
            select_release_asset(&assets, "macos", "aarch64").map(|a| a.name.as_str()),
            Some("mh-macos-aarch64.zip")
        );
    }
}
