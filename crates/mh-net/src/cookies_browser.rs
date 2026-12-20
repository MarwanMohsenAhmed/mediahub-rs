//! Browser cookie import (`--cookies-from-browser`-style) for Firefox (SQLite) and
//! Chromium-family browsers (Chrome, Chromium, Edge, Brave, Vivaldi, Opera).
//!
//! Supported decryption:
//! - Firefox: `cookies.sqlite` values are plaintext (no OS keyring involved).
//! - Chromium on Windows: `v10` AES-256-GCM encrypted values using the DPAPI-wrapped master key
//!   from `Local State` (`os_crypt.encrypted_key`), including the 32-byte `SHA256(host_key)` prefix
//!   strip (with legacy raw-DPAPI fallback for older Chrome `< 80` rows). `v20` App-Bound encrypted
//!   rows cannot be decrypted without browser elevation and are skipped (with an actionable error if
//!   nothing could be imported).
//! - Chromium on Linux/macOS: plaintext values only; encrypted rows are skipped and reported.
//!
//! The database file is copied to a temporary location before reading so a running browser's
//! locks do not block import and the original profile is never modified.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use mh_types::{PluginError, PluginResult};
use rusqlite::{Connection, OpenFlags};
#[cfg(windows)]
use sha2::{Digest, Sha256};

use crate::cookies::{CookieEntry, CookieJar};

/// Supported browsers for cookie import.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserKind {
    Chrome,
    Chromium,
    Edge,
    Brave,
    Opera,
    Vivaldi,
    Firefox,
}

impl BrowserKind {
    /// Returns the canonical lowercase name for this browser.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Chrome => "chrome",
            Self::Chromium => "chromium",
            Self::Edge => "edge",
            Self::Brave => "brave",
            Self::Opera => "opera",
            Self::Vivaldi => "vivaldi",
            Self::Firefox => "firefox",
        }
    }

    /// Parses a `browser[:profile]` specification.
    pub fn parse(spec: &str) -> PluginResult<(Self, Option<String>)> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err(PluginError::Other(supported_browsers_message(
                "empty browser name",
            )));
        }
        let (name, profile) = match trimmed.split_once(':') {
            Some((name, profile)) => {
                let profile = profile.trim();
                (
                    name.trim(),
                    Some(profile.to_string()).filter(|p| !p.is_empty()),
                )
            }
            None => (trimmed, None),
        };
        let kind = match name.to_ascii_lowercase().as_str() {
            "chrome" => Self::Chrome,
            "chromium" => Self::Chromium,
            "edge" => Self::Edge,
            "brave" => Self::Brave,
            "opera" => Self::Opera,
            "vivaldi" => Self::Vivaldi,
            "firefox" => Self::Firefox,
            _ => {
                return Err(PluginError::Other(supported_browsers_message(&format!(
                    "unsupported browser '{name}'"
                ))))
            }
        };
        Ok((kind, profile))
    }
}

fn supported_browsers_message(detail: &str) -> String {
    format!(
        "cookies-from-browser: {detail}; supported browsers: chrome, chromium, edge, brave, opera, vivaldi, firefox (optional profile suffix like chrome:Profile 1)"
    )
}

/// Loads cookies from an installed browser profile.
///
/// `spec` is `browser` or `browser:profile` (e.g. `chrome`, `chrome:Default`,
/// `firefox:abc.default-release`). This performs blocking file/SQLite/DPAPI I/O; callers on a
/// runtime thread should wrap it in `spawn_blocking`.
pub fn load_browser_cookies(spec: &str) -> PluginResult<CookieJar> {
    let (kind, profile) = BrowserKind::parse(spec)?;
    match kind {
        BrowserKind::Firefox => load_firefox(profile.as_deref()),
        other => load_chromium(other, profile.as_deref()),
    }
}

// ---------------------------------------------------------------------------
// Shared SQLite helpers
// ---------------------------------------------------------------------------

static TEMP_DB_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII guard that removes copied temporary cookie database files on drop.
/// Always place the `Connection` BEFORE this guard (or drop `conn` explicitly before the guard)
/// so SQLite releases its Windows file handle before deletion.
struct TempDbGuard {
    paths: Vec<PathBuf>,
}

impl Drop for TempDbGuard {
    fn drop(&mut self) {
        for path in &self.paths {
            let _ = fs::remove_file(path);
        }
    }
}

fn unique_temp_db(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = TEMP_DB_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "mh-cookies-{tag}-{}-{nanos}-{seq}.sqlite",
        std::process::id()
    ))
}

#[cfg(unix)]
fn restrict_file_mode(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
}

#[cfg(not(unix))]
fn restrict_file_mode(_path: &Path) {}

/// Copies a cookie database (plus `-wal`/`-shm` siblings when present) to a temp location and
/// opens it read-only. Returns `(guard, connection)` so dropping the tuple drops `conn` FIRST
/// (releasing SQLite handles on Windows) before `guard` deletes the temporary files.
fn open_copied_db(db_path: &Path) -> PluginResult<(TempDbGuard, Connection)> {
    if !db_path.is_file() {
        return Err(PluginError::Other(format!(
            "cookie database not found at {}",
            db_path.display()
        )));
    }
    let tmp = unique_temp_db("db");
    let mut guard = TempDbGuard {
        paths: vec![tmp.clone()],
    };
    fs::copy(db_path, &tmp).map_err(|err| {
        PluginError::Other(format!(
            "failed to copy cookie database {}: {err}",
            db_path.display()
        ))
    })?;
    restrict_file_mode(&tmp);
    for suffix in ["-wal", "-shm"] {
        let sibling = append_suffix(db_path, suffix);
        if sibling.is_file() {
            let dest = append_suffix(&tmp, suffix);
            if fs::copy(&sibling, &dest).is_ok() {
                restrict_file_mode(&dest);
                guard.paths.push(dest);
            }
        }
    }
    let conn = Connection::open_with_flags(
        &tmp,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|err| {
        PluginError::Other(format!(
            "failed to open cookie database {}: {err}",
            db_path.display()
        ))
    })?;
    Ok((guard, conn))
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

#[cfg(not(windows))]
fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn firefox_profiles_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|base| base.join("Mozilla").join("Firefox").join("Profiles"))
    }
    #[cfg(target_os = "macos")]
    {
        home_dir().map(|h| {
            h.join("Library")
                .join("Application Support")
                .join("Firefox")
                .join("Profiles")
        })
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        home_dir().map(|h| h.join(".mozilla").join("firefox").join("Profiles"))
    }
}

// ---------------------------------------------------------------------------
// Firefox
// ---------------------------------------------------------------------------

fn load_firefox(profile: Option<&str>) -> PluginResult<CookieJar> {
    let root = firefox_profiles_root().ok_or_else(|| {
        PluginError::Other("could not determine the Firefox profiles directory".to_string())
    })?;
    let profile_dir = match profile {
        Some(name) => resolve_firefox_profile(&root, name)?,
        None => find_default_firefox_profile(&root)?,
    };
    let db = profile_dir.join("cookies.sqlite");
    if !db.is_file() {
        return Err(PluginError::Other(format!(
            "Firefox cookie database not found at {} (is Firefox installed and the profile initialized?)",
            db.display()
        )));
    }
    load_firefox_db(&db)
}

fn resolve_firefox_profile(root: &Path, name: &str) -> PluginResult<PathBuf> {
    let direct = PathBuf::from(name);
    if direct.join("cookies.sqlite").is_file() {
        return Ok(direct);
    }
    let candidate = root.join(name);
    if candidate.join("cookies.sqlite").is_file() {
        return Ok(candidate);
    }
    // Firefox profiles.ini uses relative profile names under the base directory.
    if let Some(base) = root.parent() {
        let alt = base.join(name);
        if alt.join("cookies.sqlite").is_file() {
            return Ok(alt);
        }
    }
    Err(PluginError::Other(format!(
        "Firefox profile '{name}' not found under {}",
        root.display()
    )))
}

fn find_default_firefox_profile(root: &Path) -> PluginResult<PathBuf> {
    if let Some(base) = root.parent() {
        if let Some(path) = default_from_profiles_ini(base) {
            let dir = if path.is_absolute() {
                path
            } else {
                base.join(path)
            };
            if dir.join("cookies.sqlite").is_file() {
                return Ok(dir);
            }
        }
    }
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    let entries = fs::read_dir(root).map_err(|err| {
        PluginError::Other(format!(
            "failed to list Firefox profiles directory {}: {err}",
            root.display()
        ))
    })?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() && path.join("cookies.sqlite").is_file() {
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            candidates.push((name, path));
        }
    }
    candidates.sort_by(|a, b| a.0.cmp(&b.0));
    if let Some((_, path)) = candidates
        .iter()
        .find(|(n, _)| n.contains("default-release"))
    {
        return Ok(path.clone());
    }
    if let Some((_, path)) = candidates.iter().find(|(n, _)| n.contains("default")) {
        return Ok(path.clone());
    }
    candidates
        .into_iter()
        .next()
        .map(|(_, p)| p)
        .ok_or_else(|| {
            PluginError::Other(format!(
                "no Firefox profile with cookies.sqlite found under {}",
                root.display()
            ))
        })
}

fn default_from_profiles_ini(base: &Path) -> Option<PathBuf> {
    let text = fs::read_to_string(base.join("profiles.ini")).ok()?;
    let mut in_install_section = false;
    let mut install_default: Option<PathBuf> = None;
    let mut current_is_default = false;
    let mut current_rel: Option<bool> = None;
    let mut current_path: Option<String> = None;
    let mut best: Option<PathBuf> = None;
    let flush = |is_default: bool, rel: Option<bool>, path: Option<String>| {
        if is_default {
            if let Some(path) = path {
                let p = PathBuf::from(path);
                return Some(if rel.unwrap_or(true) { base.join(p) } else { p });
            }
        }
        None
    };
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') {
            if let Some(found) = flush(current_is_default, current_rel, current_path.take()) {
                best = best.or(Some(found));
            }
            in_install_section = line.starts_with("[Install");
            current_is_default = false;
            current_rel = None;
            current_path = None;
            continue;
        }
        if let Some((k, v)) = line.split_once('=') {
            let (k, v) = (k.trim(), v.trim());
            if in_install_section && k.eq_ignore_ascii_case("Default") && !v.is_empty() {
                install_default = install_default.or_else(|| Some(base.join(v)));
                continue;
            }
            if k.eq_ignore_ascii_case("Default") {
                current_is_default = v == "1";
            } else if k.eq_ignore_ascii_case("IsRelative") {
                current_rel = Some(v == "1");
            } else if k.eq_ignore_ascii_case("Path") {
                current_path = Some(v.to_string());
            }
        }
    }
    if let Some(found) = flush(current_is_default, current_rel, current_path) {
        best = best.or(Some(found));
    }
    install_default.or(best)
}

fn load_firefox_db(db_path: &Path) -> PluginResult<CookieJar> {
    let (_guard, conn) = open_copied_db(db_path)?;
    let mut stmt = conn
        .prepare("SELECT host, name, value, path, expiry, isSecure FROM moz_cookies")
        .map_err(|err| {
            PluginError::Other(format!(
                "failed to query Firefox cookie database {}: {err}",
                db_path.display()
            ))
        })?;
    let mut entries = Vec::new();
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        })
        .map_err(|err| PluginError::Other(format!("failed to read Firefox cookies: {err}")))?;
    for row in rows {
        let (host, name, value, path, expiry, secure) =
            row.map_err(|err| PluginError::Other(format!("invalid Firefox cookie row: {err}")))?;
        let Some(expires) = normalize_unix(expiry) else {
            continue;
        };
        let Some(entry) = build_entry(&host, &name, value, &path, expires, secure != 0) else {
            continue;
        };
        entries.push(entry);
    }
    Ok(CookieJar::from_entries(entries))
}

// ---------------------------------------------------------------------------
// Chromium family
// ---------------------------------------------------------------------------

#[cfg(any(not(target_os = "macos"), test))]
fn chromium_user_data_dirs(kind: BrowserKind) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
        let Some(local) = local else {
            return Vec::new();
        };
        if kind == BrowserKind::Opera {
            // Opera Stable stores its profile under %APPDATA% (Roaming) on Windows.
            return std::env::var_os("APPDATA")
                .map(|base| {
                    vec![PathBuf::from(base)
                        .join("Opera Software")
                        .join("Opera Stable")]
                })
                .unwrap_or_default();
        }
        let rel = match kind {
            BrowserKind::Chrome => Some(Path::new("Google").join("Chrome").join("User Data")),
            BrowserKind::Chromium => Some(Path::new("Chromium").join("User Data")),
            BrowserKind::Edge => Some(Path::new("Microsoft").join("Edge").join("User Data")),
            BrowserKind::Brave => Some(
                Path::new("BraveSoftware")
                    .join("Brave-Browser")
                    .join("User Data"),
            ),
            BrowserKind::Vivaldi => Some(Path::new("Vivaldi").join("User Data")),
            BrowserKind::Opera | BrowserKind::Firefox => None,
        };
        rel.map(|r| vec![local.join(r)]).unwrap_or_default()
    }
    #[cfg(target_os = "macos")]
    {
        let _ = kind;
        Vec::new()
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| home_dir().map(|h| h.join(".config")));
        let Some(base) = base else {
            return Vec::new();
        };
        let rel = match kind {
            BrowserKind::Chrome => Some("google-chrome"),
            BrowserKind::Chromium => Some("chromium"),
            BrowserKind::Edge => Some("microsoft-edge"),
            BrowserKind::Brave => Some("BraveSoftware/Brave-Browser"),
            BrowserKind::Vivaldi => Some("vivaldi"),
            BrowserKind::Opera => Some("opera"),
            BrowserKind::Firefox => None,
        };
        rel.map(|r| vec![base.join(r)]).unwrap_or_default()
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn operand_profile_dir(user_data_dir: &Path, kind: BrowserKind, profile: Option<&str>) -> PathBuf {
    // Opera's "Stable" directory is itself the profile directory (no extra Default level).
    if kind == BrowserKind::Opera && profile.is_none() {
        user_data_dir.to_path_buf()
    } else {
        user_data_dir.join(profile.unwrap_or("Default"))
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn chromium_cookie_db(profile_dir: &Path) -> Option<PathBuf> {
    let network = profile_dir.join("Network").join("Cookies");
    if network.is_file() {
        return Some(network);
    }
    let legacy = profile_dir.join("Cookies");
    if legacy.is_file() {
        return Some(legacy);
    }
    None
}

fn load_chromium(kind: BrowserKind, profile: Option<&str>) -> PluginResult<CookieJar> {
    #[cfg(target_os = "macos")]
    {
        let _ = (kind, profile);
        Err(PluginError::Unavailable {
            reason: "cookies-from-browser on macOS requires Keychain access and is not supported yet; export a cookies.txt file instead".to_string(),
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let dirs = chromium_user_data_dirs(kind);
        if dirs.is_empty() {
            return Err(PluginError::Other(format!(
                "could not determine the {} profile directory on this system",
                kind.as_str()
            )));
        }
        let mut searched = Vec::new();
        for user_data_dir in dirs {
            let profile_dir = operand_profile_dir(&user_data_dir, kind, profile);
            if let Some(db) = chromium_cookie_db(&profile_dir) {
                return load_chromium_db(&db);
            }
            searched.push(profile_dir.join("Network").join("Cookies"));
        }
        Err(PluginError::Other(format!(
            "no {} cookie database found (searched: {}). Is the browser installed and the profile used?",
            kind.as_str(),
            searched
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )))
    }
}

#[cfg(any(not(target_os = "macos"), test))]
fn load_chromium_db(db_path: &Path) -> PluginResult<CookieJar> {
    let (_guard, conn) = open_copied_db(db_path)?;
    #[cfg(windows)]
    let master_key = load_chromium_master_key(db_path);
    #[cfg(not(windows))]
    let master_key: Option<[u8; 32]> = None;
    let mut stmt = conn
        .prepare(
            "SELECT host_key, name, value, encrypted_value, path, expires_utc, is_secure FROM cookies",
        )
        .map_err(|err| {
            PluginError::Other(format!(
                "failed to query Chromium cookie database {}: {err}",
                db_path.display()
            ))
        })?;
    let mut entries = Vec::new();
    let mut skipped_encrypted = 0usize;
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Vec<u8>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
            ))
        })
        .map_err(|err| PluginError::Other(format!("failed to read Chromium cookies: {err}")))?;
    for row in rows {
        let (host, name, value, encrypted, path, expires_utc, secure) =
            row.map_err(|err| PluginError::Other(format!("invalid Chromium cookie row: {err}")))?;
        let plaintext = if !value.is_empty() {
            Some(value)
        } else {
            match decrypt_chromium_value(&host, &encrypted, master_key.as_ref()) {
                Some(v) => Some(v),
                None => {
                    if !encrypted.is_empty() {
                        skipped_encrypted += 1;
                    }
                    None
                }
            }
        };
        let Some(plaintext) = plaintext else {
            continue;
        };
        let Some(expires) = normalize_chromium_expiry(expires_utc) else {
            continue;
        };
        let Some(entry) = build_entry(&host, &name, plaintext, &path, expires, secure != 0) else {
            continue;
        };
        entries.push(entry);
    }
    if entries.is_empty() && skipped_encrypted > 0 {
        return Err(PluginError::Unavailable {
            reason: format!(
                "found {skipped_encrypted} encrypted Chromium cookie(s) that this build cannot decrypt (e.g. Chrome v20 App-Bound encryption or missing Local State key). Close the browser and use an exported cookies.txt file instead."
            ),
        });
    }
    Ok(CookieJar::from_entries(entries))
}

#[cfg(windows)]
fn load_chromium_master_key(db_path: &Path) -> Option<[u8; 32]> {
    use base64::Engine;
    // Walk up from `<User Data>/<Profile>/Network/Cookies` or `<Profile>/Cookies` to locate Local State.
    let mut candidates = Vec::new();
    let mut cur = db_path.parent();
    for _ in 0..4 {
        let Some(dir) = cur else {
            break;
        };
        candidates.push(dir.join("Local State"));
        cur = dir.parent();
    }
    for path in candidates {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) else {
            continue;
        };
        let Some(b64) = json
            .get("os_crypt")
            .and_then(|v| v.get("encrypted_key"))
            .and_then(serde_json::Value::as_str)
        else {
            continue;
        };
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(b64.trim()) else {
            continue;
        };
        let Some(wrapped) = decoded.strip_prefix(b"DPAPI") else {
            continue;
        };
        let Ok(key_bytes) = dpapi::unprotect(wrapped) else {
            continue;
        };
        if let Ok(key) = <[u8; 32]>::try_from(key_bytes.as_slice()) {
            return Some(key);
        }
    }
    None
}

#[cfg(windows)]
fn decrypt_aes_256_gcm(key: &[u8; 32], payload: &[u8]) -> Option<Vec<u8>> {
    use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
    if payload.len() < 12 + 16 {
        return None;
    }
    let nonce = Nonce::try_assume_unique_for_key(&payload[..12]).ok()?;
    let mut buf = payload[12..].to_vec();
    let unbound = UnboundKey::new(&AES_256_GCM, key).ok()?;
    let opening = LessSafeKey::new(unbound);
    let plain = opening.open_in_place(nonce, Aad::empty(), &mut buf).ok()?;
    Some(plain.to_vec())
}

#[cfg(any(not(target_os = "macos"), test))]
fn decrypt_chromium_value(
    host_key: &str,
    encrypted: &[u8],
    master_key: Option<&[u8; 32]>,
) -> Option<String> {
    if encrypted.len() < 3 {
        return None;
    }
    let prefix = &encrypted[..3];
    let payload = &encrypted[3..];
    match prefix {
        b"v10" => {
            #[cfg(windows)]
            {
                let mut plain = master_key
                    .and_then(|key| decrypt_aes_256_gcm(key, payload))
                    .or_else(|| dpapi::unprotect(payload).ok())?;
                if plain.len() >= 32 {
                    let digest = Sha256::digest(host_key.as_bytes());
                    if plain[..32] == digest[..] {
                        plain.drain(..32);
                    }
                }
                String::from_utf8(plain).ok()
            }
            #[cfg(not(windows))]
            {
                let _ = (host_key, payload, master_key);
                None
            }
        }
        // v20 = App-Bound Encryption; v11 = Linux keyring/AES; unsupported here.
        _ => None,
    }
}

fn build_entry(
    host: &str,
    name: &str,
    value: String,
    path: &str,
    expires: u64,
    secure: bool,
) -> Option<CookieEntry> {
    let name = name.trim();
    if name.is_empty() {
        return None;
    }
    let raw_host = host.trim();
    if raw_host.is_empty() {
        return None;
    }
    let include_subdomains = raw_host.starts_with('.');
    let domain = raw_host.trim_start_matches('.').to_ascii_lowercase();
    if domain.is_empty() {
        return None;
    }
    let path = if path.trim().is_empty() {
        "/".to_string()
    } else {
        path.trim().to_string()
    };
    Some(CookieEntry {
        domain,
        include_subdomains,
        path,
        secure,
        expires,
        name: name.to_string(),
        value,
    })
}

/// Returns `Some(0)` for session cookies (`expiry == 0`), `None` for negative/invalid expiries.
fn normalize_unix(expiry: i64) -> Option<u64> {
    if expiry < 0 {
        None
    } else {
        Some(expiry as u64)
    }
}

/// Converts a Chromium timestamp (microseconds since 1601-01-01) to Unix seconds.
/// Returns `Some(0)` for session cookies (`expires_utc == 0`), `None` for negative/pre-1970 values.
#[cfg(any(not(target_os = "macos"), test))]
fn normalize_chromium_expiry(expires_utc: i64) -> Option<u64> {
    const WINDOWS_EPOCH_OFFSET_SECS: i64 = 11_644_473_600;
    if expires_utc == 0 {
        return Some(0);
    }
    if expires_utc < 0 {
        return None;
    }
    let secs = expires_utc / 1_000_000 - WINDOWS_EPOCH_OFFSET_SECS;
    if secs <= 0 {
        None
    } else {
        Some(secs as u64)
    }
}

#[cfg(windows)]
mod dpapi {
    //! Minimal Windows DPAPI wrappers (`CryptUnprotectData` / `CryptProtectData`) via crypt32.
    use std::ffi::c_void;
    use std::ptr;

    #[repr(C)]
    struct DataBlob {
        cb_data: u32,
        pb_data: *mut u8,
    }

    #[link(name = "crypt32")]
    extern "system" {
        fn CryptUnprotectData(
            p_data_in: *const DataBlob,
            ppsz_data_descr: *mut *mut u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
        #[cfg(test)]
        fn CryptProtectData(
            p_data_in: *const DataBlob,
            sz_data_descr: *const u16,
            p_optional_entropy: *const DataBlob,
            pv_reserved: *mut c_void,
            p_prompt_struct: *mut c_void,
            dw_flags: u32,
            p_data_out: *mut DataBlob,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn LocalFree(h_mem: *mut c_void) -> *mut c_void;
    }

    const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>, String> {
        if data.is_empty() {
            return Err("empty DPAPI input".to_string());
        }
        let cb_data =
            u32::try_from(data.len()).map_err(|_| "DPAPI input exceeds u32::MAX".to_string())?;
        let input = DataBlob {
            cb_data,
            pb_data: data.as_ptr() as *mut u8,
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        // SAFETY: pointers reference live local buffers for the duration of the call; the
        // returned output blob is null-checked, copied out, and released with LocalFree.
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(format!(
                "CryptUnprotectData failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if output.pb_data.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: on success DPAPI allocated non-null output.pb_data with output.cb_data bytes.
        let bytes = unsafe {
            let slice = std::slice::from_raw_parts(output.pb_data, output.cb_data as usize);
            let copied = slice.to_vec();
            LocalFree(output.pb_data as *mut c_void);
            copied
        };
        Ok(bytes)
    }

    #[cfg(test)]
    pub fn protect(data: &[u8]) -> Result<Vec<u8>, String> {
        let cb_data =
            u32::try_from(data.len()).map_err(|_| "DPAPI input exceeds u32::MAX".to_string())?;
        let input = DataBlob {
            cb_data,
            pb_data: data.as_ptr() as *mut u8,
        };
        let mut output = DataBlob {
            cb_data: 0,
            pb_data: ptr::null_mut(),
        };
        // SAFETY: pointers reference live local buffers for the duration of the call; the
        // returned output blob is null-checked, copied out, and released with LocalFree.
        let ok = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null_mut(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(format!(
                "CryptProtectData failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        if output.pb_data.is_null() {
            return Ok(Vec::new());
        }
        // SAFETY: on success DPAPI allocated non-null output.pb_data with output.cb_data bytes.
        let bytes = unsafe {
            let slice = std::slice::from_raw_parts(output.pb_data, output.cb_data as usize);
            let copied = slice.to_vec();
            LocalFree(output.pb_data as *mut c_void);
            copied
        };
        Ok(bytes)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use url::Url;

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "mh-cookiestest-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn parses_browser_specs() {
        assert_eq!(
            BrowserKind::parse("chrome").unwrap(),
            (BrowserKind::Chrome, None)
        );
        assert_eq!(
            BrowserKind::parse("Edge:Profile 1").unwrap(),
            (BrowserKind::Edge, Some("Profile 1".to_string()))
        );
        assert_eq!(
            BrowserKind::parse("firefox:abc.default-release").unwrap(),
            (
                BrowserKind::Firefox,
                Some("abc.default-release".to_string())
            )
        );
        assert!(BrowserKind::parse("").is_err());
        assert!(BrowserKind::parse("netscape").is_err());
        assert!(BrowserKind::parse("chrome:").unwrap().1.is_none());
    }

    #[test]
    fn imports_firefox_cookies_from_sqlite() {
        let dir = temp_dir("firefox");
        let db = dir.join("cookies.sqlite");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE moz_cookies (
                    host TEXT, name TEXT, value TEXT, path TEXT,
                    expiry INTEGER, isSecure INTEGER
                );
                INSERT INTO moz_cookies VALUES
                    ('.youtube.com', 'SAPISID', 'abc123', '/', 4102444800, 1),
                    ('example.com', 'PLAIN', 'val', '/', 0, 0);",
            )
            .unwrap();
        }
        let jar = load_firefox_db(&db).unwrap();
        assert_eq!(jar.len(), 2);
        let url = Url::parse("https://www.youtube.com/watch?v=x").unwrap();
        assert_eq!(jar.header_for_url(&url).as_deref(), Some("SAPISID=abc123"));
        let http = Url::parse("http://www.youtube.com/").unwrap();
        assert_eq!(jar.header_for_url(&http), None);
        drop(jar);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn chromium_expiry_conversion() {
        let unix = 1_700_000_000i64;
        let chrome_micros = (unix + 11_644_473_600) * 1_000_000;
        assert_eq!(normalize_chromium_expiry(chrome_micros), Some(unix as u64));
        assert_eq!(normalize_chromium_expiry(0), Some(0));
        assert_eq!(normalize_chromium_expiry(1), None);
    }

    #[test]
    fn chromium_plaintext_rows_import_and_v20_reports_actionable_error() {
        let dir = temp_dir("chromium");
        let db = dir.join("Cookies");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE cookies (
                    host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB,
                    path TEXT, expires_utc INTEGER, is_secure INTEGER
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    ".youtube.com",
                    "SID",
                    "plain",
                    Vec::<u8>::new(),
                    "/",
                    0i64,
                    1i64
                ],
            )
            .unwrap();
        }
        let jar = load_chromium_db(&db).unwrap();
        let url = Url::parse("https://www.youtube.com/").unwrap();
        assert_eq!(jar.header_for_url(&url).as_deref(), Some("SID=plain"));

        // Replace with an unsupported v20 encrypted cookie only.
        fs::remove_file(&db).unwrap();
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE cookies (
                    host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB,
                    path TEXT, expires_utc INTEGER, is_secure INTEGER
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![
                    ".youtube.com",
                    "SID",
                    "",
                    b"v20fakeciphertext".to_vec(),
                    "/",
                    0i64,
                    1i64
                ],
            )
            .unwrap();
        }
        let err = load_chromium_db(&db).unwrap_err();
        assert!(matches!(err, PluginError::Unavailable { .. }));
        assert!(err.to_string().contains("v20"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn chromium_windows_v10_dpapi_decrypts_and_strips_host_prefix() {
        let dir = temp_dir("chrome-win");
        let db = dir.join("Cookies");
        let host = ".youtube.com";
        let mut plaintext = Sha256::digest(host.as_bytes()).to_vec();
        plaintext.extend_from_slice(b"secret-cookie");
        let mut encrypted = b"v10".to_vec();
        encrypted.extend_from_slice(&dpapi::protect(&plaintext).unwrap());
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE cookies (
                    host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB,
                    path TEXT, expires_utc INTEGER, is_secure INTEGER
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![host, "SAPISID", "", encrypted, "/", 0i64, 1i64],
            )
            .unwrap();
        }
        let jar = load_chromium_db(&db).unwrap();
        let url = Url::parse("https://www.youtube.com/").unwrap();
        assert_eq!(
            jar.header_for_url(&url).as_deref(),
            Some("SAPISID=secret-cookie")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn chromium_windows_v10_aes_gcm_local_state_decrypts() {
        use base64::Engine;
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};

        let dir = temp_dir("chrome-aes-gcm");
        let profile_dir = dir.join("Default");
        let net_dir = profile_dir.join("Network");
        fs::create_dir_all(&net_dir).unwrap();
        let db = net_dir.join("Cookies");

        // Create a real DPAPI-wrapped master key inside Local State.
        let key = [0x42u8; 32];
        let mut wrapped = b"DPAPI".to_vec();
        wrapped.extend_from_slice(&dpapi::protect(&key).unwrap());
        let b64 = base64::engine::general_purpose::STANDARD.encode(wrapped);
        fs::write(
            dir.join("Local State"),
            serde_json::json!({ "os_crypt": { "encrypted_key": b64 } }).to_string(),
        )
        .unwrap();

        let host = ".youtube.com";
        let mut plain = Sha256::digest(host.as_bytes()).to_vec();
        plain.extend_from_slice(b"aes-gcm-cookie-value");
        let nonce_bytes = [0x11u8; 12];
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);
        let unbound = UnboundKey::new(&AES_256_GCM, &key).unwrap();
        let sealing = LessSafeKey::new(unbound);
        sealing
            .seal_in_place_append_tag(nonce, Aad::empty(), &mut plain)
            .unwrap();
        let mut encrypted = b"v10".to_vec();
        encrypted.extend_from_slice(&nonce_bytes);
        encrypted.extend_from_slice(&plain);

        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch(
                "CREATE TABLE cookies (
                    host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB,
                    path TEXT, expires_utc INTEGER, is_secure INTEGER
                );",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO cookies VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                rusqlite::params![host, "LOGIN_INFO", "", encrypted, "/", 0i64, 1i64],
            )
            .unwrap();
        }
        let jar = load_chromium_db(&db).unwrap();
        let url = Url::parse("https://www.youtube.com/").unwrap();
        assert_eq!(
            jar.header_for_url(&url).as_deref(),
            Some("LOGIN_INFO=aes-gcm-cookie-value")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_db_guard_deletes_copied_file_after_connection_drop() {
        let dir = temp_dir("guard-drop");
        let db = dir.join("cookies.sqlite");
        {
            let conn = Connection::open(&db).unwrap();
            conn.execute_batch("CREATE TABLE t (x INTEGER);").unwrap();
        }
        let copied_path = {
            let (guard, _conn) = open_copied_db(&db).unwrap();
            let path = guard.paths[0].clone();
            assert!(path.exists());
            path
        };
        assert!(
            !copied_path.exists(),
            "temp cookie DB must be removed after connection drops: {}",
            copied_path.display()
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
