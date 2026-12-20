//! Playability status classification and client-fallback error precedence.

use mh_types::{PluginError, PluginResult};
use serde_json::Value;

use crate::clients::InnerTubeClient;
use crate::json_walk::{walk, walk_str, walk_text};

pub fn classify_playability(root: &Value, client: &InnerTubeClient) -> PluginResult<()> {
    let status = walk_str(root, &["playabilityStatus", "status"]).unwrap_or("UNKNOWN");
    if status == "OK" {
        return Ok(());
    }

    let reason = walk_str(root, &["playabilityStatus", "reason"])
        .map(str::to_string)
        .or_else(|| {
            walk_text(
                root,
                &[
                    "playabilityStatus",
                    "errorScreen",
                    "playerErrorMessageRenderer",
                    "reason",
                ],
            )
        })
        .or_else(|| {
            walk_text(
                root,
                &[
                    "playabilityStatus",
                    "errorScreen",
                    "playerErrorMessageRenderer",
                    "subreason",
                ],
            )
        })
        .unwrap_or_else(|| "unknown upstream playability error".to_string());

    let lower = reason.to_ascii_lowercase();
    let has_legacy_age_gate = match walk(root, &["playabilityStatus", "desktopLegacyAgeGateReason"])
    {
        Some(serde_json::Value::Null) | None => false,
        Some(serde_json::Value::Bool(b)) => *b,
        Some(serde_json::Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0),
        Some(serde_json::Value::String(s)) => !s.trim().is_empty() && s.trim() != "0",
        Some(_) => true,
    };

    // 1. Age-gate check FIRST (never shadow with bot-check substrings).
    if has_legacy_age_gate
        || matches!(status, "AGE_CHECK_REQUIRED" | "AGE_VERIFICATION_REQUIRED")
        || is_age_gate_reason(&lower)
    {
        return Err(PluginError::AgeRestricted(reason));
    }

    match status {
        "LIVE_STREAM_OFFLINE" => Err(PluginError::LiveStreamOffline(reason)),
        "LOGIN_REQUIRED" => {
            if is_bot_check_reason(&lower) {
                Err(PluginError::PoTokenRequired {
                    client: client.name.to_string(),
                    detail: reason,
                })
            } else {
                Err(PluginError::AuthRequired(reason))
            }
        }
        "UNPLAYABLE" => {
            if lower.contains("country") || lower.contains("region") {
                Err(PluginError::GeoRestricted(reason))
            } else if lower.contains("private") || lower.contains("members-only") {
                Err(PluginError::AuthRequired(reason))
            } else if lower.contains("has been removed") || lower.contains("terminated") {
                Err(PluginError::NotFound(reason))
            } else {
                Err(PluginError::Unavailable { reason })
            }
        }
        "ERROR" => {
            if lower.contains("country") || lower.contains("region") {
                Err(PluginError::GeoRestricted(reason))
            } else if lower.contains("private") {
                Err(PluginError::AuthRequired(reason))
            } else if lower.contains("removed")
                || lower.contains("unavailable")
                || lower.contains("not available")
            {
                Err(PluginError::NotFound(reason))
            } else {
                Err(PluginError::Unavailable { reason })
            }
        }
        other => Err(PluginError::Unavailable {
            reason: format!("{other}: {reason}"),
        }),
    }
}

fn is_age_gate_reason(lower: &str) -> bool {
    lower.contains("confirm your age")
        || lower.contains("age-restricted")
        || lower.contains("age restricted")
        || lower.contains("inappropriate for some users")
}

fn is_bot_check_reason(lower: &str) -> bool {
    lower.contains("not a bot")
        || lower.contains("confirm you're not")
        || lower.contains("confirm you\u{2019}re not")
}

pub(crate) fn error_precedence(err: &PluginError) -> u8 {
    match err {
        PluginError::AgeRestricted(_)
        | PluginError::GeoRestricted(_)
        | PluginError::LiveStreamOffline(_) => 6,
        PluginError::PoTokenRequired { .. }
        | PluginError::DecipherRequired { .. }
        | PluginError::SabrRequired { .. } => 5,
        PluginError::AuthRequired(_) => 4,
        PluginError::NotFound(_) => 3,
        PluginError::RateLimited { .. } => 2,
        PluginError::Unavailable { .. } => 1,
        _ => 0,
    }
}

pub(crate) fn pick_higher_precedence_error(
    current: Option<PluginError>,
    candidate: PluginError,
) -> PluginError {
    match current {
        None => candidate,
        Some(prev) => {
            if error_precedence(&candidate) > error_precedence(&prev) {
                candidate
            } else {
                prev
            }
        }
    }
}
