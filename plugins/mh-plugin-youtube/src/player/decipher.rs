//! Embedded QuickJS-based signature/`nsig` solver for YouTube player JS.
//!
//! Runs extracted player-JS transformation functions inside [`rquickjs`] (QuickJS) with
//! strict memory and execution-time limits. No external JavaScript runtime (Node/Deno/
//! Python) is required and no host functions are exposed to the evaluated snippets.

use std::fmt;
#[cfg(feature = "js-decipher")]
use std::time::{Duration, Instant};

use mh_types::PluginError;
#[cfg(feature = "js-decipher")]
use rquickjs::{Context, Runtime};

#[cfg(feature = "js-decipher")]
/// Hard cap on accepted player JS input size.
const MAX_PLAYER_JS_BYTES: usize = 5 * 1024 * 1024;
#[cfg(feature = "js-decipher")]
/// Hard cap on the extracted function snippet size.
const MAX_SNIPPET_BYTES: usize = 256 * 1024;
#[cfg(feature = "js-decipher")]
/// QuickJS memory limit for a single transformation.
const MEMORY_LIMIT_BYTES: usize = 32 * 1024 * 1024;
#[cfg(feature = "js-decipher")]
/// Wall-clock execution limit for a single transformation.
const EXEC_TIMEOUT: Duration = Duration::from_millis(500);

/// Errors produced while parsing cipher metadata or solving signatures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecipherError {
    InvalidCipher(String),
    InvalidUrl(String),
    MissingSignatureFunction,
    MissingNFunction,
    MissingFunctions,
    LimitExceeded(String),
    Js(String),
    FeatureDisabled,
}

impl fmt::Display for DecipherError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidCipher(msg) => write!(f, "invalid signatureCipher payload: {msg}"),
            Self::InvalidUrl(msg) => write!(f, "invalid URL in signatureCipher: {msg}"),
            Self::MissingSignatureFunction => {
                write!(f, "could not locate the player-JS signature function")
            }
            Self::MissingNFunction => write!(f, "could not locate the player-JS n function"),
            Self::MissingFunctions => write!(
                f,
                "player JS did not contain recognizable signature or n transformation functions"
            ),
            Self::LimitExceeded(msg) => write!(f, "JS execution limit exceeded: {msg}"),
            Self::Js(msg) => write!(f, "JS execution failed: {msg}"),
            Self::FeatureDisabled => write!(
                f,
                "embedded JS player decipher is disabled in this build (compile with --features js-decipher or use a direct-URL InnerTube client)"
            ),
        }
    }
}

impl std::error::Error for DecipherError {}

impl DecipherError {
    /// Converts this decipher error into the typed plugin error used by client fallback.
    pub fn to_plugin_error(&self, client: &str) -> PluginError {
        PluginError::DecipherRequired {
            client: client.to_string(),
            detail: self.to_string(),
        }
    }
}

/// Parsed YouTube `signatureCipher` / `cipher` metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignatureCipher {
    /// Encrypted signature value (`s` param).
    pub s: String,
    /// Query parameter name to use for the decrypted signature (default `signature`).
    pub sp: String,
    /// Media URL lacking the signature parameter (`url` param, percent-decoded).
    pub url: String,
}

impl SignatureCipher {
    /// Parses `s=...&sp=...&url=...` (URL-encoded query-string form).
    pub fn parse(raw: &str) -> Result<Self, DecipherError> {
        let mut s = None;
        let mut sp = None;
        let mut url = None;
        for (key, value) in url::form_urlencoded::parse(raw.as_bytes()) {
            match key.as_ref() {
                "s" => s = Some(value.into_owned()),
                "sp" => sp = Some(value.into_owned()),
                "url" => url = Some(value.into_owned()),
                _ => {}
            }
        }
        let s = s.ok_or_else(|| DecipherError::InvalidCipher("missing 's' parameter".into()))?;
        let url =
            url.ok_or_else(|| DecipherError::InvalidCipher("missing 'url' parameter".into()))?;
        url::Url::parse(&url).map_err(|err| DecipherError::InvalidUrl(format!("{url}: {err}")))?;
        let sp = sp
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| "signature".to_string());
        Ok(Self { s, sp, url })
    }

    /// Returns the URL with the solved signature appended under the `sp` parameter name,
    /// preserving the exact encoding of all existing query parameters.
    pub fn into_url(self, solved_signature: &str) -> Result<String, DecipherError> {
        let parsed = url::Url::parse(&self.url)
            .map_err(|err| DecipherError::InvalidUrl(format!("{}: {err}", self.url)))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(DecipherError::InvalidUrl(format!(
                "unsupported cipher URL scheme '{}'",
                parsed.scheme()
            )));
        }
        let encoded_sp: String = url::form_urlencoded::byte_serialize(self.sp.as_bytes()).collect();
        let encoded_sig: String =
            url::form_urlencoded::byte_serialize(solved_signature.as_bytes()).collect();
        let (before_frag, frag_suffix) = match self.url.split_once('#') {
            Some((head, frag)) => (head, format!("#{frag}")),
            None => (self.url.as_str(), String::new()),
        };
        let sep = if before_frag.contains('?') {
            if before_frag.ends_with('?') || before_frag.ends_with('&') {
                ""
            } else {
                "&"
            }
        } else {
            "?"
        };
        Ok(format!(
            "{before_frag}{sep}{encoded_sp}={encoded_sig}{frag_suffix}"
        ))
    }
}

#[derive(Debug, Clone)]
#[cfg(feature = "js-decipher")]
pub(super) struct FunctionCandidate {
    params: String,
    source: String,
    body: String,
}

/// Solver holding extracted player-JS transformation functions.
#[derive(Debug, Clone, Default)]
pub struct DecipherSolver {
    sig_function: Option<String>,
    n_function: Option<String>,
}

impl DecipherSolver {
    /// Extracts signature and `n` transformation functions from YouTube player JS.
    pub fn from_player_js(player_js: &str) -> Result<Self, DecipherError> {
        #[cfg(not(feature = "js-decipher"))]
        {
            let _ = player_js;
            Err(DecipherError::FeatureDisabled)
        }
        #[cfg(feature = "js-decipher")]
        {
            if player_js.len() > MAX_PLAYER_JS_BYTES {
                return Err(DecipherError::LimitExceeded(format!(
                    "player JS is {} bytes (max {MAX_PLAYER_JS_BYTES})",
                    player_js.len()
                )));
            }
            let candidates = find_function_candidates(player_js);
            let transforms: Vec<&FunctionCandidate> = candidates
                .iter()
                .filter(|c| looks_like_transform(c))
                .collect();
            if transforms.is_empty() {
                return Err(DecipherError::MissingFunctions);
            }
            let n_candidate = transforms
                .iter()
                .find(|c| looks_like_n_helper(&c.body))
                .copied();
            let sig_candidate = transforms
                .iter()
                .filter(|c| n_candidate.map(|n| n.source != c.source).unwrap_or(true))
                .find(|c| {
                    c.body.contains(".splice(")
                        || c.body.contains(".reverse(")
                        || c.body.contains(".slice(")
                })
                .copied()
                .or_else(|| {
                    transforms
                        .iter()
                        .find(|c| n_candidate.map(|n| n.source != c.source).unwrap_or(true))
                        .copied()
                });
            let solver = Self {
                sig_function: sig_candidate.map(|c| c.source.clone()),
                n_function: n_candidate.map(|c| c.source.clone()),
            };
            if solver.sig_function.is_none() && solver.n_function.is_none() {
                return Err(DecipherError::MissingFunctions);
            }
            Ok(solver)
        }
    }

    /// Returns `true` when a signature transformation function was extracted.
    pub fn has_signature_solver(&self) -> bool {
        self.sig_function.is_some()
    }

    /// Returns `true` when an `n` transformation function was extracted.
    pub fn has_n_solver(&self) -> bool {
        self.n_function.is_some()
    }

    /// Solves the `s` signature value.
    pub fn solve_signature(&self, s: &str) -> Result<String, DecipherError> {
        #[cfg(not(feature = "js-decipher"))]
        {
            let _ = s;
            Err(DecipherError::FeatureDisabled)
        }
        #[cfg(feature = "js-decipher")]
        {
            let function = self
                .sig_function
                .as_deref()
                .ok_or(DecipherError::MissingSignatureFunction)?;
            eval_single_arg_function(function, s)
        }
    }

    /// Solves the throttling `n` value.
    pub fn solve_n(&self, n: &str) -> Result<String, DecipherError> {
        #[cfg(not(feature = "js-decipher"))]
        {
            let _ = n;
            Err(DecipherError::FeatureDisabled)
        }
        #[cfg(feature = "js-decipher")]
        {
            let function = self
                .n_function
                .as_deref()
                .ok_or(DecipherError::MissingNFunction)?;
            eval_single_arg_function(function, n)
        }
    }

    /// Deciphers a `signatureCipher` into a playable URL (signature + `n` transform).
    pub fn decipher_url(&self, cipher: &SignatureCipher) -> Result<String, DecipherError> {
        let solved_sig = self.solve_signature(&cipher.s)?;
        let url = cipher.clone().into_url(&solved_sig)?;
        self.transform_url_n(&url)
    }

    /// Applies the `n` throttling transform to a URL's `n` query parameter, if present,
    /// preserving the exact encoding of all other query parameters.
    pub fn transform_url_n(&self, raw_url: &str) -> Result<String, DecipherError> {
        let parsed = url::Url::parse(raw_url)
            .map_err(|err| DecipherError::InvalidUrl(format!("{raw_url}: {err}")))?;
        let n_value = parsed
            .query_pairs()
            .find(|(k, _)| k == "n")
            .map(|(_, v)| v.into_owned());
        let Some(n_value) = n_value else {
            return Ok(raw_url.to_string());
        };
        let solved_n = self.solve_n(&n_value)?;
        let encoded_n: String = url::form_urlencoded::byte_serialize(solved_n.as_bytes()).collect();
        let (before_frag, frag_suffix) = match raw_url.split_once('#') {
            Some((head, frag)) => (head, format!("#{frag}")),
            None => (raw_url, String::new()),
        };
        let Some((base, raw_query)) = before_frag.split_once('?') else {
            return Ok(raw_url.to_string());
        };
        let rebuilt_query = raw_query
            .split('&')
            .map(|pair| {
                let key = pair.split_once('=').map(|(k, _)| k).unwrap_or(pair);
                if key == "n" {
                    format!("n={encoded_n}")
                } else {
                    pair.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("&");
        Ok(format!("{base}?{rebuilt_query}{frag_suffix}"))
    }
}

#[cfg(feature = "js-decipher")]
const MAX_STACK_SIZE_BYTES: usize = 1024 * 1024;
#[cfg(feature = "js-decipher")]
const MAX_OUTPUT_BYTES: usize = 16 * 1024;

#[cfg(feature = "js-decipher")]
mod js_runtime {
    use super::*;

    pub(super) fn eval_single_arg_function(
        function_source: &str,
        input: &str,
    ) -> Result<String, DecipherError> {
        let runtime = Runtime::new().map_err(|err| DecipherError::Js(err.to_string()))?;
        runtime.set_memory_limit(MEMORY_LIMIT_BYTES);
        runtime.set_max_stack_size(MAX_STACK_SIZE_BYTES);
        let deadline = Instant::now() + EXEC_TIMEOUT;
        runtime.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
        let context = Context::full(&runtime).map_err(|err| DecipherError::Js(err.to_string()))?;
        let arg = serde_json::to_string(input)
            .map_err(|err| DecipherError::Js(format!("failed to encode argument: {err}")))?;
        let script = format!(
        "(function() {{ var __mh_transform = {function_source}; return String(__mh_transform({arg})); }})()"
    );
        let result = context.with(|ctx| ctx.eval::<String, _>(script));
        match result {
            Ok(value) if value.len() > MAX_OUTPUT_BYTES => Err(DecipherError::LimitExceeded(
                format!("JS output exceeded {MAX_OUTPUT_BYTES} bytes"),
            )),
            Ok(value) => Ok(value),
            Err(_) if Instant::now() >= deadline => Err(DecipherError::LimitExceeded(
                "JS execution timed out".to_string(),
            )),
            Err(err) => {
                let message = err.to_string();
                let lower = message.to_ascii_lowercase();
                if lower.contains("out of memory") || lower.contains("interrupted") {
                    Err(DecipherError::LimitExceeded(message))
                } else {
                    Err(DecipherError::Js(message))
                }
            }
        }
    }

    pub(super) fn find_function_candidates(js: &str) -> Vec<FunctionCandidate> {
        let bytes = js.as_bytes();
        let mut out = Vec::new();
        let mut search = 0usize;
        while let Some(rel) = js[search..].find("function") {
            let start = search + rel;
            search = start + "function".len();
            if start > 0 {
                let prev = bytes[start - 1];
                if prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'$' {
                    continue;
                }
            }
            let mut i = start + "function".len();
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) != Some(&b'(') {
                continue;
            }
            let params_start = i + 1;
            let mut depth_paren = 1usize;
            i += 1;
            while i < bytes.len() && depth_paren > 0 {
                match bytes[i] {
                    b'(' => depth_paren += 1,
                    b')' => depth_paren -= 1,
                    _ => {}
                }
                i += 1;
            }
            if depth_paren != 0 {
                break;
            }
            let params = js[params_start..i.saturating_sub(1)].trim().to_string();
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if bytes.get(i) != Some(&b'{') {
                continue;
            }
            let Some(end_idx) = find_matching_brace(js, i) else {
                continue;
            };
            let source = &js[start..=end_idx];
            if source.len() > MAX_SNIPPET_BYTES {
                continue;
            }
            out.push(FunctionCandidate {
                params,
                source: source.to_string(),
                body: js[i..=end_idx].to_string(),
            });
        }
        out
    }

    fn find_matching_brace(s: &str, open_idx: usize) -> Option<usize> {
        let bytes = s.as_bytes();
        if bytes.get(open_idx) != Some(&b'{') {
            return None;
        }
        let mut depth = 0usize;
        let mut i = open_idx;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == b'\\' {
                    i += 2;
                    continue;
                }
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            match b {
                b'"' | b'\'' | b'`' => {
                    quote = Some(b);
                    i += 1;
                }
                b'/' if bytes.get(i + 1) == Some(&b'/') => {
                    i += 2;
                    while i < bytes.len() && bytes[i] != b'\n' {
                        i += 1;
                    }
                }
                b'/' if bytes.get(i + 1) == Some(&b'*') => {
                    i += 2;
                    while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(bytes.len());
                }
                b'{' => {
                    depth += 1;
                    i += 1;
                }
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(i);
                    }
                    i += 1;
                }
                _ => i += 1,
            }
        }
        None
    }

    pub(super) fn looks_like_transform(candidate: &FunctionCandidate) -> bool {
        let body = &candidate.body;
        let has_split = body.contains(".split(\"\")") || body.contains(".split('')");
        let has_join = body.contains(".join(\"\")") || body.contains(".join('')");
        let single_param = candidate.params == "a" || !candidate.params.contains(',');
        has_split && has_join && body.contains("return") && single_param
    }

    pub(super) fn looks_like_n_helper(body: &str) -> bool {
        let bytes = body.as_bytes();
        let mut i = 0usize;
        while i + 3 < bytes.len() {
            if bytes[i] == b'[' {
                let mut j = i + 1;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > i + 1 && bytes.get(j) == Some(&b']') && bytes.get(j + 1) == Some(&b'(') {
                    return true;
                }
            }
            i += 1;
        }
        false
    }
}
#[cfg(feature = "js-decipher")]
use js_runtime::*;

#[cfg(all(test, feature = "js-decipher"))]
#[path = "decipher_tests.rs"]
mod decipher_tests;

#[cfg(all(test, not(feature = "js-decipher")))]
mod decipher_disabled_tests {
    use super::*;

    #[test]
    fn decipher_is_disabled_by_default_without_feature() -> Result<(), DecipherError> {
        assert!(matches!(
            DecipherSolver::from_player_js("var x = function(a){return a};"),
            Err(DecipherError::FeatureDisabled)
        ));
        let cipher =
            SignatureCipher::parse("s=abc&sp=sig&url=https%3A%2F%2Fexample.com%2Fv%3Fa%3D1")?;
        let url = cipher.into_url("solved")?;
        assert_eq!(url, "https://example.com/v?a=1&sig=solved");
        Ok(())
    }
}
