//! InnerTube `/youtubei/v1/player` extraction, `visitorData` session bootstrap &
//! re-bootstrap, playability classification with error precedence, parallel
//! `/youtubei/v1/player` + `/youtubei/v1/next` chapter extraction, lazy secondary
//! progressive format probing, translatable ASR subtitles, and hot-updatable
//! 2026 client-matrix fallback.

pub mod chapters;
pub mod decipher;
pub mod formats;
pub mod playability;
pub mod subtitles;

#[cfg(test)]
mod tests;

pub use chapters::{
    apply_duration_to_chapters, parse_chapters_from_description, parse_chapters_from_next,
    parse_like_count_from_next,
};
pub use formats::disambiguate_format_ids;
pub use playability::classify_playability;
pub use subtitles::parse_subtitles;

use mh_types::{ExtractResult, HostServices, MediaFormat, MediaItem, PluginError, PluginResult};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};
use tracing::{debug, warn};
use url::Url;

use crate::clients::{
    ClientMatrix, InnerTubeClient, LocaleConfig, PLAYER_CLIENT_MATRIX, PROGRESSIVE_PROBE_CLIENTS,
    WEB,
};
use crate::json_walk::{extract_thumbnails, walk, walk_bool, walk_str, walk_u64};
use crate::po_token::{append_pot_param, PoTokenContext, PoTokenProvider};

use chapters::{fetch_next_metadata, NextMetadata};
use formats::{expand_hls_manifest, parse_formats_with_solver};
use playability::{error_precedence, pick_higher_precedence_error};

/// Cache key storing the anonymous YouTube `visitorData` session token.
const VISITOR_DATA_CACHE_KEY: &str = "yt:visitor_data:v1";
/// TTL for cached `visitorData` (6 hours).
const VISITOR_DATA_TTL_SECS: u64 = 6 * 60 * 60;

/// Extracts a YouTube video's metadata, playable formats (including expanded HLS
/// variants), subtitles, and chapters by walking the default InnerTube client matrix.
pub async fn extract_video(raw_url: &str, host: &dyn HostServices) -> PluginResult<ExtractResult> {
    extract_video_with_po_token(raw_url, host, None).await
}

/// Extracts a YouTube video's metadata, formats, subtitles, and chapters with an optional
/// Proof-of-Origin ([`PoTokenProvider`]) wired into `/youtubei/v1/player` and GVS playback URLs.
///
/// Launches `/youtubei/v1/next` chapter extraction concurrently with the primary client's
/// `/youtubei/v1/player` + HLS expansion pipeline so chapter enrichment adds ~0 ms to `info` latency.
pub async fn extract_video_with_po_token(
    raw_url: &str,
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
) -> PluginResult<ExtractResult> {
    extract_video_with_options(raw_url, host, po_provider, &LocaleConfig::default()).await
}

/// Extracts a YouTube video's metadata, formats, subtitles, and chapters with an optional
/// Proof-of-Origin ([`PoTokenProvider`]) and explicit [`LocaleConfig`] (`hl`/`gl`).
pub async fn extract_video_with_options(
    raw_url: &str,
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
    locale: &LocaleConfig,
) -> PluginResult<ExtractResult> {
    extract_video_with_clients(raw_url, host, po_provider, locale, PLAYER_CLIENT_MATRIX).await
}

/// Extracts a YouTube video using a hot-updatable [`ClientMatrix`].
pub async fn extract_video_with_matrix(
    raw_url: &str,
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
    locale: &LocaleConfig,
    matrix: &ClientMatrix,
) -> PluginResult<ExtractResult> {
    let clients = if matrix.player_clients.is_empty() {
        PLAYER_CLIENT_MATRIX
    } else {
        matrix.player_clients.as_slice()
    };
    extract_video_with_clients(raw_url, host, po_provider, locale, clients).await
}

async fn extract_video_with_clients(
    raw_url: &str,
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
    locale: &LocaleConfig,
    clients: &[InnerTubeClient],
) -> PluginResult<ExtractResult> {
    let video_id = parse_video_id(raw_url)?;
    let mut visitor_data = load_or_bootstrap_visitor_data(host).await;
    let (mut player_po_token, mut gvs_po_token) =
        resolve_po_tokens(po_provider, &video_id, visitor_data.as_deref(), host).await;
    let mut rebootstrapped = false;
    let mut warnings = Vec::new();
    let mut failure_reasons = Vec::new();
    let mut best_error: Option<PluginError> = None;
    let mut cached_next_meta: Option<NextMetadata> = None;

    for (idx, client) in clients.iter().enumerate() {
        debug!(
            video_id = %video_id,
            client = %client.name,
            has_visitor_data = visitor_data.is_some(),
            has_player_po_token = player_po_token.is_some(),
            has_gvs_po_token = gvs_po_token.is_some(),
            "attempting player extraction"
        );
        let player_res = if idx == 0 {
            let player_fut = fetch_with_client(
                &video_id,
                client,
                visitor_data.as_deref(),
                player_po_token.as_deref(),
                gvs_po_token.as_deref(),
                locale,
                host,
            );
            let next_fut =
                fetch_next_metadata(&video_id, visitor_data.as_deref(), None, locale, host);
            let (res, next_meta) = tokio::join!(player_fut, next_fut);
            cached_next_meta = next_meta;
            res
        } else {
            fetch_with_client(
                &video_id,
                client,
                visitor_data.as_deref(),
                player_po_token.as_deref(),
                gvs_po_token.as_deref(),
                locale,
                host,
            )
            .await
        };

        match player_res {
            Ok((mut item, mut client_warnings, resp_visitor_data)) => {
                if visitor_data.is_none() {
                    if let Some(vd) = resp_visitor_data {
                        let _ = host
                            .cache_set(VISITOR_DATA_CACHE_KEY, vd.as_bytes(), VISITOR_DATA_TTL_SECS)
                            .await;
                    }
                }
                if let Some(mut next_meta) = cached_next_meta.take() {
                    if item.like_count.is_none() {
                        item.like_count = next_meta.like_count;
                    }
                    if !item.is_live {
                        apply_duration_to_chapters(&mut next_meta.chapters, item.duration_secs);
                        if !next_meta.chapters.is_empty() {
                            item.chapters = next_meta.chapters;
                        }
                    }
                }
                warnings.append(&mut client_warnings);
                return Ok(ExtractResult { item, warnings });
            }
            Err(err) => {
                if matches!(err, PluginError::PoTokenRequired { .. })
                    && !rebootstrapped
                    && idx + 1 < clients.len()
                {
                    let _ = host.cache_set(VISITOR_DATA_CACHE_KEY, b"", 0).await;
                    visitor_data = bootstrap_visitor_data(host).await;
                    rebootstrapped = true;
                    // Tokens are bound to visitorData / session state, so refresh both
                    // (bypassing cache) before trying the next client.
                    let (new_player, new_gvs) =
                        refresh_po_tokens(po_provider, &video_id, visitor_data.as_deref(), host)
                            .await;
                    player_po_token = new_player;
                    gvs_po_token = new_gvs;
                }
                let msg = format!("{}: {err}", client.name);
                warn!(
                    video_id = %video_id,
                    client = %client.name,
                    error = %err,
                    "client extraction failed"
                );
                if !err.should_try_next_client() {
                    return Err(err);
                }
                warnings.push(format!("fallback after {msg}"));
                failure_reasons.push(msg);
                best_error = Some(pick_higher_precedence_error(best_error, err));
            }
        }
    }

    if let Some(err) = best_error {
        if error_precedence(&err) >= 3 {
            return Err(err);
        }
    }
    Err(PluginError::AllClientsFailed(failure_reasons))
}

/// Lazily probes secondary InnerTube clients (skipping client names already in `already_tried`)
/// to recover progressive streams (`formats[]`, e.g. `itag 18`) or client-specific format IDs
/// omitted by the primary client (`VISIONOS`). Never invoked on standard `mh info` or adaptive runs.
pub async fn probe_secondary_formats(
    video_id: &str,
    already_tried: &[String],
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
) -> (Vec<MediaFormat>, Vec<String>) {
    probe_secondary_formats_with_locale(
        video_id,
        already_tried,
        host,
        po_provider,
        &LocaleConfig::default(),
    )
    .await
}

/// Locale-aware secondary progressive client probe using the compiled-in default matrix.
pub async fn probe_secondary_formats_with_locale(
    video_id: &str,
    already_tried: &[String],
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
    locale: &LocaleConfig,
) -> (Vec<MediaFormat>, Vec<String>) {
    probe_secondary_formats_with_clients(
        video_id,
        already_tried,
        host,
        po_provider,
        locale,
        PROGRESSIVE_PROBE_CLIENTS,
    )
    .await
}

/// Locale- and [`ClientMatrix`]-aware secondary progressive client probe.
pub async fn probe_secondary_formats_with_matrix(
    video_id: &str,
    already_tried: &[String],
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
    locale: &LocaleConfig,
    matrix: &ClientMatrix,
) -> (Vec<MediaFormat>, Vec<String>) {
    let probe_clients = if matrix.progressive_probe_clients.is_empty() {
        PROGRESSIVE_PROBE_CLIENTS
    } else {
        matrix.progressive_probe_clients.as_slice()
    };
    probe_secondary_formats_with_clients(
        video_id,
        already_tried,
        host,
        po_provider,
        locale,
        probe_clients,
    )
    .await
}

async fn probe_secondary_formats_with_clients(
    video_id: &str,
    already_tried: &[String],
    host: &dyn HostServices,
    po_provider: Option<&dyn PoTokenProvider>,
    locale: &LocaleConfig,
    probe_clients: &[InnerTubeClient],
) -> (Vec<MediaFormat>, Vec<String>) {
    let visitor_data = load_or_bootstrap_visitor_data(host).await;
    let (player_po_token, gvs_po_token) =
        resolve_po_tokens(po_provider, video_id, visitor_data.as_deref(), host).await;
    let mut extra_formats = Vec::new();
    let mut warnings = Vec::new();

    for client in probe_clients {
        if already_tried
            .iter()
            .any(|name| name.eq_ignore_ascii_case(client.name.as_ref()))
        {
            continue;
        }
        match fetch_player_formats_only(
            video_id,
            client,
            visitor_data.as_deref(),
            player_po_token.as_deref(),
            gvs_po_token.as_deref(),
            locale,
            host,
        )
        .await
        {
            Ok((mut fmts, mut client_warnings)) => {
                warnings.append(&mut client_warnings);
                let found_prog = fmts.iter().any(|f| f.is_progressive());
                extra_formats.append(&mut fmts);
                if found_prog {
                    break;
                }
            }
            Err(err) => {
                debug!(
                    video_id,
                    client = %client.name,
                    error = %err,
                    "secondary progressive probe client failed"
                );
                warnings.push(format!("secondary probe {} failed: {err}", client.name));
            }
        }
    }

    (extra_formats, warnings)
}

async fn fetch_player_formats_only(
    video_id: &str,
    client: &InnerTubeClient,
    visitor_data: Option<&str>,
    player_po_token: Option<&str>,
    gvs_po_token: Option<&str>,
    locale: &LocaleConfig,
    host: &dyn HostServices,
) -> PluginResult<(Vec<MediaFormat>, Vec<String>)> {
    let payload =
        build_player_payload_with_locale(video_id, client, visitor_data, player_po_token, locale);
    let req = client.post_request_with_locale("player", &payload, visitor_data, locale)?;
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!("InnerTube player returned HTTP {}", resp.status),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let root: Value = resp.json()?;
    if let Some(returned_id) = walk_str(&root, &["videoDetails", "videoId"]) {
        if !returned_id.is_empty() && returned_id != video_id {
            return Err(PluginError::Unavailable {
                reason: format!(
                    "client {} returned mismatched videoId '{}' (expected '{video_id}')",
                    client.name, returned_id
                ),
            });
        }
    }
    classify_playability(&root, client)?;
    let extracted_at = current_unix_secs();
    let solver = maybe_load_decipher_solver(&root, client, host).await;
    let (mut formats, warnings, _hls_manifest_url) =
        parse_formats_with_solver(&root, client, extracted_at, video_id, solver.as_ref())?;
    if let Some(pot) = gvs_po_token.map(str::trim).filter(|s| !s.is_empty()) {
        for fmt in &mut formats {
            if !fmt.is_hls {
                fmt.url = append_pot_param(&fmt.url, pot);
            }
        }
    }
    Ok((formats, warnings))
}

async fn resolve_po_tokens(
    provider: Option<&dyn PoTokenProvider>,
    video_id: &str,
    visitor_data: Option<&str>,
    host: &dyn HostServices,
) -> (Option<String>, Option<String>) {
    let Some(provider) = provider else {
        return (None, None);
    };
    tokio::join!(
        provider.get_po_token_for(PoTokenContext::Player, video_id, visitor_data, host),
        provider.get_po_token_for(PoTokenContext::Gvs, video_id, visitor_data, host),
    )
}

async fn refresh_po_tokens(
    provider: Option<&dyn PoTokenProvider>,
    video_id: &str,
    visitor_data: Option<&str>,
    host: &dyn HostServices,
) -> (Option<String>, Option<String>) {
    let Some(provider) = provider else {
        return (None, None);
    };
    tokio::join!(
        provider.refresh_po_token_for(PoTokenContext::Player, video_id, visitor_data, host),
        provider.refresh_po_token_for(PoTokenContext::Gvs, video_id, visitor_data, host),
    )
}

async fn load_or_bootstrap_visitor_data(host: &dyn HostServices) -> Option<String> {
    if let Ok(Some(bytes)) = host.cache_get(VISITOR_DATA_CACHE_KEY).await {
        if let Ok(s) = String::from_utf8(bytes) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    bootstrap_visitor_data(host).await
}

async fn bootstrap_visitor_data(host: &dyn HostServices) -> Option<String> {
    let payload = json!({
        "context": WEB.build_context(),
    });
    let req = WEB
        .post_request("visitor_id", &payload)
        .ok()?
        .with_cookies(false);
    let resp = host.http(req).await.ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let root: Value = resp.json().ok()?;
    let vd = walk_str(&root, &["responseContext", "visitorData"])?
        .trim()
        .to_string();
    if vd.is_empty() {
        return None;
    }
    let _ = host
        .cache_set(VISITOR_DATA_CACHE_KEY, vd.as_bytes(), VISITOR_DATA_TTL_SECS)
        .await;
    debug!("bootstrapped and cached anonymous YouTube visitorData");
    Some(vd)
}

#[cfg(test)]
fn build_player_payload(
    video_id: &str,
    client: &InnerTubeClient,
    visitor_data: Option<&str>,
    po_token: Option<&str>,
) -> Value {
    build_player_payload_with_locale(
        video_id,
        client,
        visitor_data,
        po_token,
        &LocaleConfig::default(),
    )
}

fn build_player_payload_with_locale(
    video_id: &str,
    client: &InnerTubeClient,
    visitor_data: Option<&str>,
    po_token: Option<&str>,
    locale: &LocaleConfig,
) -> Value {
    let mut payload = json!({
        "context": client.build_context_with_locale(visitor_data, locale),
        "videoId": video_id,
        "contentCheckOk": true,
        "racyCheckOk": true,
    });
    if let Some(pot) = po_token.map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(obj) = payload.as_object_mut() {
            obj.insert(
                "serviceIntegrityDimensions".to_string(),
                json!({ "poToken": pot }),
            );
        }
    }
    payload
}

/// Loads the player JS and builds an embedded JS decipher solver when the response
/// contains cipher-only formats. Failures are logged and degrade to typed errors.
async fn maybe_load_decipher_solver(
    root: &Value,
    client: &InnerTubeClient,
    host: &dyn HostServices,
) -> Option<decipher::DecipherSolver> {
    #[cfg(not(feature = "js-decipher"))]
    {
        let _ = (root, client, host);
        None
    }
    #[cfg(feature = "js-decipher")]
    {
        use mh_types::HttpRequest;
        if !formats::has_cipher_formats(root) {
            return None;
        }
        let js_url = formats::player_js_url_from_response(root)?;
        let req = HttpRequest::get(js_url)
            .with_cookies(false)
            .with_header("user-agent", client.user_agent.as_ref());
        let resp = match host.http(req).await {
            Ok(resp) if (200..300).contains(&resp.status) => resp,
            Ok(resp) => {
                warn!(client = %client.name, status = resp.status, "player JS fetch failed");
                return None;
            }
            Err(err) => {
                warn!(client = %client.name, error = %err, "player JS fetch failed");
                return None;
            }
        };
        let js = match resp.text() {
            Ok(text) => text,
            Err(err) => {
                warn!(client = %client.name, error = %err, "player JS body read failed");
                return None;
            }
        };
        match tokio::task::spawn_blocking(move || decipher::DecipherSolver::from_player_js(&js))
            .await
        {
            Ok(Ok(solver)) => Some(solver),
            Ok(Err(err)) => {
                warn!(client = %client.name, error = %err, "embedded JS decipher solver unavailable");
                None
            }
            Err(err) => {
                warn!(client = %client.name, error = %err, "embedded JS decipher solver task failed");
                None
            }
        }
    }
}

async fn fetch_with_client(
    video_id: &str,
    client: &InnerTubeClient,
    visitor_data: Option<&str>,
    player_po_token: Option<&str>,
    gvs_po_token: Option<&str>,
    locale: &LocaleConfig,
    host: &dyn HostServices,
) -> PluginResult<(MediaItem, Vec<String>, Option<String>)> {
    let payload =
        build_player_payload_with_locale(video_id, client, visitor_data, player_po_token, locale);
    let req = client.post_request_with_locale("player", &payload, visitor_data, locale)?;
    let resp = host.http(req).await?;
    if !(200..300).contains(&resp.status) {
        return Err(PluginError::Network {
            message: format!("InnerTube player returned HTTP {}", resp.status),
            status: Some(resp.status),
            retryable: resp.status >= 500 || resp.status == 429,
        });
    }
    let root: Value = resp.json()?;
    let resp_visitor_data = walk_str(&root, &["responseContext", "visitorData"])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    if let Some(returned_id) = walk_str(&root, &["videoDetails", "videoId"]) {
        if !returned_id.is_empty() && returned_id != video_id {
            return Err(PluginError::Unavailable {
                reason: format!(
                    "client {} returned mismatched videoId '{}' (expected '{video_id}')",
                    client.name, returned_id
                ),
            });
        }
    }

    classify_playability(&root, client)?;
    let extracted_at = current_unix_secs();
    let solver = maybe_load_decipher_solver(&root, client, host).await;
    let (mut formats, mut warnings, hls_manifest_url) =
        parse_formats_with_solver(&root, client, extracted_at, video_id, solver.as_ref())?;
    if let Some(pot) = gvs_po_token.map(str::trim).filter(|s| !s.is_empty()) {
        for fmt in &mut formats {
            if !fmt.is_hls {
                fmt.url = append_pot_param(&fmt.url, pot);
            }
        }
    }

    let title = walk_str(&root, &["videoDetails", "title"])
        .unwrap_or("Untitled YouTube Video")
        .to_string();
    let description = walk_str(&root, &["videoDetails", "shortDescription"]).map(str::to_string);
    let channel_name = walk_str(&root, &["videoDetails", "author"]).map(str::to_string);
    let channel_id = walk_str(&root, &["videoDetails", "channelId"]).map(str::to_string);
    let duration_secs = walk_u64(&root, &["videoDetails", "lengthSeconds"]);
    let view_count = walk_u64(&root, &["videoDetails", "viewCount"]);
    let is_live = walk_bool(&root, &["videoDetails", "isLive"]).unwrap_or(false);
    let upload_date = walk_str(
        &root,
        &["microformat", "playerMicroformatRenderer", "uploadDate"],
    )
    .or_else(|| {
        walk_str(
            &root,
            &["microformat", "playerMicroformatRenderer", "publishDate"],
        )
    })
    .map(str::to_string);
    let thumbnails = walk(&root, &["videoDetails", "thumbnail"])
        .map(extract_thumbnails)
        .unwrap_or_default();
    let mut subtitles = parse_subtitles(&root);
    for sub in &mut subtitles {
        // Caption tracks inherit the extracting client's cookie policy so cookie-free
        // native client profiles never send browser cookies to timedtext either.
        sub.send_cookies = client.supports_cookies;
    }

    if let Some(hls_url) = hls_manifest_url.as_deref() {
        match expand_hls_manifest(hls_url, client, extracted_at, host, video_id).await {
            Ok(expanded) if !expanded.is_empty() => {
                formats.retain(|f| !(f.is_hls && f.format_id == "hls"));
                let mut existing_keys: HashSet<(String, Option<String>, Option<String>, bool)> =
                    formats
                        .iter()
                        .map(|f| {
                            (
                                f.format_id.clone(),
                                f.language.clone(),
                                f.provenance.note.clone(),
                                f.is_hls,
                            )
                        })
                        .collect();
                for fmt in expanded {
                    let key = (
                        fmt.format_id.clone(),
                        fmt.language.clone(),
                        fmt.provenance.note.clone(),
                        fmt.is_hls,
                    );
                    if existing_keys.insert(key) {
                        formats.push(fmt);
                    }
                }
            }
            Ok(_) => {}
            Err(err) => {
                warnings.push(format!(
                    "failed to expand HLS manifest for {}: {err}",
                    client.name
                ));
            }
        }
    }

    disambiguate_format_ids(&mut formats);

    let chapters = description
        .as_deref()
        .map(|desc| parse_chapters_from_description(desc, duration_secs))
        .unwrap_or_default();

    let item = MediaItem {
        id: video_id.to_string(),
        plugin_id: "youtube".to_string(),
        url: format!("https://www.youtube.com/watch?v={video_id}"),
        title,
        description,
        channel_name,
        channel_id,
        duration_secs,
        view_count,
        like_count: None,
        upload_date,
        is_live,
        thumbnails,
        formats,
        subtitles,
        chapters,
    };
    Ok((item, warnings, resp_visitor_data))
}

pub fn parse_video_id(raw_url: &str) -> PluginResult<String> {
    let trimmed = raw_url.trim();
    if is_valid_video_id(trimmed) {
        return Ok(trimmed.to_string());
    }
    let parsed =
        Url::parse(trimmed).map_err(|err| PluginError::InvalidUrl(format!("{trimmed}: {err}")))?;
    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
    if host == "youtu.be" {
        if let Some(seg) = parsed.path_segments().and_then(|mut s| s.next()) {
            if is_valid_video_id(seg) {
                return Ok(seg.to_string());
            }
        }
    }
    for (k, v) in parsed.query_pairs() {
        if k == "v" && is_valid_video_id(&v) {
            return Ok(v.into_owned());
        }
    }
    if let Some(segments) = parsed.path_segments() {
        let segs: Vec<&str> = segments.filter(|s| !s.is_empty()).collect();
        if segs.len() >= 2
            && matches!(segs[0], "shorts" | "embed" | "live" | "v")
            && is_valid_video_id(segs[1])
        {
            return Ok(segs[1].to_string());
        }
    }
    Err(PluginError::InvalidUrl(format!(
        "could not extract YouTube video ID from '{raw_url}'"
    )))
}

fn is_valid_video_id(s: &str) -> bool {
    s.len() == 11
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn current_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
