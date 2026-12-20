//! Netscape `cookies.txt` parser and lightweight domain/path/expiry matcher.
use mh_types::{PluginError, PluginResult};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};
use url::Url;

/// A single cookie parsed from a Netscape-format cookie file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CookieEntry {
    /// Cookie domain (normalized lowercase, without leading dot).
    pub domain: String,
    /// Whether subdomains of `domain` should also receive this cookie.
    pub include_subdomains: bool,
    /// URL path prefix (e.g. `"/"`).
    pub path: String,
    /// Only transmit over HTTPS when `true`.
    pub secure: bool,
    /// Unix expiration timestamp in seconds (`0` indicates a session cookie).
    pub expires: u64,
    pub name: String,
    pub value: String,
}

/// Read-only cookie store loaded from a Netscape `cookies.txt` file.
#[derive(Debug, Clone, Default)]
pub struct CookieJar {
    entries: Vec<CookieEntry>,
}

impl CookieJar {
    /// Creates an empty cookie jar.
    pub fn empty() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Loads cookies from a Netscape `cookies.txt` file on disk.
    pub fn from_netscape_file(path: &Path) -> PluginResult<Self> {
        let content = std::fs::read_to_string(path).map_err(|err| {
            PluginError::Other(format!(
                "failed to read cookie file {}: {err}",
                path.display()
            ))
        })?;
        Ok(Self::from_netscape_str(&content))
    }

    /// Parses cookies from Netscape `cookies.txt` text content.
    ///
    /// Supports `#HttpOnly_` prefixed lines emitted by browser export extensions.
    /// Rows with malformed/non-numeric expiry timestamps are rejected rather than
    /// promoted to permanent session cookies.
    pub fn from_netscape_str(content: &str) -> Self {
        let mut entries = Vec::new();
        for raw_line in content.lines() {
            let trimmed = raw_line.trim_end_matches(['\r', '\n']);
            let lead_trimmed = trimmed.trim_start();
            if lead_trimmed.is_empty() {
                continue;
            }
            let line = if let Some(stripped) = lead_trimmed.strip_prefix("#HttpOnly_") {
                stripped
            } else if lead_trimmed.starts_with('#') {
                continue;
            } else {
                lead_trimmed
            };
            let fields: Vec<&str> = line.split('\t').collect();
            if fields.len() < 7 {
                continue;
            }
            let raw_domain = fields[0].trim();
            let include_subdomains =
                fields[1].trim().eq_ignore_ascii_case("TRUE") || raw_domain.starts_with('.');
            let domain = raw_domain.trim_start_matches('.').to_ascii_lowercase();
            let path = fields[2].trim().to_string();

            let secure_field = fields[3].trim();
            let secure = if secure_field.eq_ignore_ascii_case("TRUE") {
                true
            } else if secure_field.eq_ignore_ascii_case("FALSE") {
                false
            } else {
                // Fail closed on malformed secure column.
                continue;
            };
            let Ok(expires) = fields[4].trim().parse::<u64>() else {
                continue;
            };
            let name = fields[5].trim().to_string();
            let value = fields[6].trim().to_string();
            if domain.is_empty()
                || name.is_empty()
                || !is_valid_cookie_name_or_value(&name, true)
                || !is_valid_cookie_name_or_value(&value, false)
            {
                continue;
            }
            entries.push(CookieEntry {
                domain,
                include_subdomains,
                path,
                secure,
                expires,
                name,
                value,
            });
        }
        Self { entries }
    }

    /// Builds a jar from pre-collected cookie entries (e.g. imported from a browser profile).
    pub fn from_entries(entries: Vec<CookieEntry>) -> Self {
        Self { entries }
    }

    /// Returns the loaded cookie entries in insertion order.
    pub fn entries(&self) -> &[CookieEntry] {
        &self.entries
    }

    /// Returns the number of loaded cookie entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no cookies are loaded.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Builds a `Cookie` HTTP header value for `url`, or `None` if no cookies match.
    pub fn header_for_url(&self, url: &Url) -> Option<String> {
        self.header_for_url_at(url, current_unix_secs())
    }

    fn header_for_url_at(&self, url: &Url, now_secs: u64) -> Option<String> {
        let host = url.host_str()?.to_ascii_lowercase();
        let req_path = url.path();
        let is_https = url.scheme().eq_ignore_ascii_case("https");
        let mut pairs = Vec::new();
        for cookie in &self.entries {
            if cookie.expires != 0 && cookie.expires <= now_secs {
                continue;
            }
            if cookie.secure && !is_https {
                continue;
            }
            if !domain_matches(&host, &cookie.domain, cookie.include_subdomains) {
                continue;
            }
            if !path_matches(req_path, &cookie.path) {
                continue;
            }
            pairs.push(format!("{}={}", cookie.name, cookie.value));
        }
        if pairs.is_empty() {
            None
        } else {
            Some(pairs.join("; "))
        }
    }
}

fn is_valid_cookie_name_or_value(s: &str, is_name: bool) -> bool {
    !s.chars()
        .any(|c| c.is_control() || c == ';' || (is_name && (c == '=' || c.is_ascii_whitespace())))
}

fn domain_matches(host: &str, cookie_domain: &str, include_subdomains: bool) -> bool {
    if host == cookie_domain {
        return true;
    }
    if include_subdomains
        && host.parse::<std::net::IpAddr>().is_err()
        && cookie_domain.parse::<std::net::IpAddr>().is_err()
        && host.ends_with(cookie_domain)
    {
        let prefix_len = host.len().saturating_sub(cookie_domain.len());
        return host.as_bytes().get(prefix_len.saturating_sub(1)) == Some(&b'.');
    }
    false
}

fn path_matches(req_path: &str, cookie_path: &str) -> bool {
    if cookie_path.is_empty() || cookie_path == "/" {
        return true;
    }
    req_path == cookie_path
        || (req_path.starts_with(cookie_path)
            && (cookie_path.ends_with('/')
                || req_path.as_bytes().get(cookie_path.len()) == Some(&b'/')))
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_netscape_and_matches_urls() -> Result<(), Box<dyn std::error::Error>> {
        let sample = "\
# Netscape HTTP Cookie File
.youtube.com\tTRUE\t/\tTRUE\t4102444800\tCONSENT\tYES+1
#HttpOnly_.youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\tabc123
.youtube.com\tTRUE\t/\tTRUE\t1000\tEXPIRED\tdead
example.com\tFALSE\t/api\tFALSE\t0\tSID\txyz
";
        let jar = CookieJar::from_netscape_str(sample);
        assert_eq!(jar.len(), 4);
        let yt_https = Url::parse("https://www.youtube.com/watch?v=dQw4w9WgXcQ")?;
        let header = jar.header_for_url_at(&yt_https, 1_700_000_000);
        assert_eq!(header.as_deref(), Some("CONSENT=YES+1; SAPISID=abc123"));
        let yt_http = Url::parse("http://www.youtube.com/watch?v=dQw4w9WgXcQ")?;
        assert_eq!(jar.header_for_url_at(&yt_http, 1_700_000_000), None);
        let ex_api = Url::parse("http://example.com/api/v1")?;
        assert_eq!(
            jar.header_for_url_at(&ex_api, 1_700_000_000).as_deref(),
            Some("SID=xyz")
        );
        let ex_other = Url::parse("http://example.com/other")?;
        assert_eq!(jar.header_for_url_at(&ex_other, 1_700_000_000), None);
        Ok(())
    }

    #[test]
    fn skips_malformed_or_negative_expiry_rows() {
        let sample = "\
.youtube.com\tTRUE\t/\tTRUE\t-1\tBADNEG\tval1
.youtube.com\tTRUE\t/\tTRUE\tnot_a_number\tBADSTR\tval2
.youtube.com\tTRUE\t/\tTRUE\t0\tVALID_SESSION\tval3
";
        let jar = CookieJar::from_netscape_str(sample);
        assert_eq!(jar.len(), 1);
        let url = Url::parse("https://www.youtube.com/").unwrap();
        assert_eq!(
            jar.header_for_url_at(&url, 1_700_000_000).as_deref(),
            Some("VALID_SESSION=val3")
        );
    }

    #[test]
    fn preserves_empty_value_cookie_and_rejects_malformed_secure_and_ip_subdomains() {
        let sample = "\
.youtube.com\tTRUE\t/\tTRUE\t0\tEMPTY\t
.youtube.com\tTRUE\t/\tMAYBE\t0\tBADSEC\tval
.youtube.com\tTRUE\t/\tTRUE\t0\tINJ\ta; b=c
0.0.1\tTRUE\t/\tFALSE\t0\tIPCK\t1
";
        let jar = CookieJar::from_netscape_str(sample);
        assert_eq!(jar.len(), 2);
        let yt = Url::parse("https://www.youtube.com/").unwrap();
        assert_eq!(
            jar.header_for_url_at(&yt, 1_700_000_000).as_deref(),
            Some("EMPTY=")
        );
        let ip = Url::parse("http://10.0.0.1/").unwrap();
        assert_eq!(jar.header_for_url_at(&ip, 1_700_000_000), None);
    }
}
