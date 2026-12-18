//! Self-update check (`mh update`) against GitHub Releases and remote
//! YouTube InnerTube client-matrix synchronization.
//!
//! Safety policy: `mh update` never blindly downloads and executes remote binaries.
//! It checks GitHub Releases for newer versions, matches the release asset for the
//! current OS/architecture, prints exact upgrade steps, and can safely refresh the
//! validated JSON client matrix into the local cache directory.

use mh_plugin_youtube::clients::{
    fetch_remote_client_matrix, ClientMatrix, DEFAULT_CLIENT_MATRIX_URL,
};
use mh_types::{HostServices, HttpRequest, PluginError, PluginResult};
use serde_json::{json, Value};
use std::cmp::Ordering;
use std::path::Path;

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
        _ => {
            current.trim().trim_start_matches(['v', 'V'])
                != latest.trim().trim_start_matches(['v', 'V'])
        }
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
        _ => &["linux", "unknown-linux"],
    };
    let arch_tokens: &[&str] = match target_arch {
        "aarch64" => &["aarch64", "arm64"],
        "arm" => &["armv7", "arm"],
        "x86" => &["i686", "x86", "win32"],
        _ => &["x86_64", "amd64", "x64", "win64"],
    };

    // Ignore checksum/signature sidecars when choosing a binary archive.
    let binaries: Vec<&ReleaseAsset> = assets
        .iter()
        .filter(|a| {
            let lower = a.name.to_ascii_lowercase();
            !lower.ends_with(".sha256")
                && !lower.ends_with(".sha512")
                && !lower.ends_with(".sig")
                && !lower.ends_with(".asc")
        })
        .collect();

    // First pass: match both OS and architecture.
    if let Some(found) = binaries.iter().copied().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        os_tokens.iter().any(|t| lower.contains(t)) && arch_tokens.iter().any(|t| lower.contains(t))
    }) {
        return Some(found);
    }

    // Second pass: match OS only (e.g. single-arch release asset).
    binaries.iter().copied().find(|a| {
        let lower = a.name.to_ascii_lowercase();
        os_tokens.iter().any(|t| lower.contains(t))
    })
}

/// Executes `mh update`: checks GitHub Releases for a newer binary version and/or
/// refreshes the remote YouTube client matrix into `cache_dir`.
pub async fn run_update(
    host: &dyn HostServices,
    cache_dir: &Path,
    check_only: bool,
    clients_only: bool,
    sync_clients: bool,
    matrix_url: Option<&str>,
    json_mode: bool,
) -> PluginResult<()> {
    let should_check_release = !clients_only;
    let should_sync_clients = (clients_only || sync_clients || matrix_url.is_some()) && !check_only;

    let mut release_json = Value::Null;
    if should_check_release {
        let req = HttpRequest::get(GITHUB_LATEST_RELEASE_URL)
            .with_cookies(false)
            .with_header("accept", "application/vnd.github+json")
            .with_header("user-agent", format!("mediahub-rs/{CURRENT_VERSION}"));
        let resp = host.http(req).await?;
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
            return Err(PluginError::Network {
                message: format!("GitHub Releases API returned HTTP {}", resp.status),
                status: Some(resp.status),
                retryable: resp.status >= 500 || resp.status == 429,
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
            let update_available = is_newer_version(CURRENT_VERSION, &info.tag_name);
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
        let url = matrix_url.unwrap_or(DEFAULT_CLIENT_MATRIX_URL);
        let matrix = fetch_remote_client_matrix(url, host).await?;
        let dest = ClientMatrix::cache_path(cache_dir);
        matrix.save_to_path(&dest).await?;
        if !json_mode {
            println!(
                "Client matrix synced: {} player client(s) ({}) -> {}",
                matrix.player_clients.len(),
                matrix.summary_names(),
                dest.display()
            );
        }
        matrix_json = json!({
            "source_url": url,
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
}
