//! Chapter extraction from InnerTube `/youtubei/v1/next` and video descriptions.

use mh_types::{Chapter, HostServices};
use serde_json::{json, Value};

use crate::clients::{LocaleConfig, WEB};
use crate::json_walk::{walk_array, walk_text, walk_u64};

/// Data extracted from a single InnerTube `/youtubei/v1/next` response.
#[derive(Debug, Clone, Default)]
pub(crate) struct NextMetadata {
    pub chapters: Vec<Chapter>,
    pub like_count: Option<u64>,
}

/// Fetches chapter markers and like count from InnerTube `/youtubei/v1/next` using `locale`.
pub(crate) async fn fetch_next_metadata(
    video_id: &str,
    visitor_data: Option<&str>,
    duration_secs: Option<u64>,
    locale: &LocaleConfig,
    host: &dyn HostServices,
) -> Option<NextMetadata> {
    let payload = json!({
        "context": WEB.build_context_with_locale(visitor_data, locale),
        "videoId": video_id,
    });
    let req = WEB
        .post_request_with_locale("next", &payload, visitor_data, locale)
        .ok()?
        .with_cookies(false)
        .with_timeout_secs(10);
    let resp = host.http(req).await.ok()?;
    if !(200..300).contains(&resp.status) {
        return None;
    }
    let root: Value = resp.json().ok()?;
    let chapters = parse_chapters_from_next(&root, duration_secs);
    let like_count = parse_like_count_from_next(&root);
    if chapters.is_empty() && like_count.is_none() {
        None
    } else {
        Some(NextMetadata {
            chapters,
            like_count,
        })
    }
}

/// Extracts like count from an InnerTube `/youtubei/v1/next` JSON payload.
///
/// Checks `likeButtonViewModel`, `segmentedLikeDislikeButtonViewModel`, and
/// `segmentedLikeDislikeButtonRenderer` accessibility/title labels.
pub fn parse_like_count_from_next(root: &Value) -> Option<u64> {
    let results = walk_array(
        root,
        &[
            "contents",
            "twoColumnWatchNextResults",
            "results",
            "results",
            "contents",
        ],
    )?;
    for entry in results {
        let Some(actions) = walk_array(
            entry,
            &[
                "videoPrimaryInfoRenderer",
                "videoActions",
                "menuRenderer",
                "topLevelButtons",
            ],
        ) else {
            continue;
        };
        for btn in actions {
            if let Some(count) = extract_like_from_button(btn) {
                return Some(count);
            }
        }
    }
    None
}

fn extract_like_from_button(btn: &Value) -> Option<u64> {
    let paths: &[&[&str]] = &[
        &[
            "segmentedLikeDislikeButtonViewModel",
            "likeButtonViewModel",
            "likeButtonViewModel",
            "toggleButtonViewModel",
            "toggleButtonViewModel",
            "defaultButtonViewModel",
            "buttonViewModel",
            "accessibilityText",
        ],
        &[
            "segmentedLikeDislikeButtonViewModel",
            "likeButtonViewModel",
            "likeButtonViewModel",
            "toggleButtonViewModel",
            "toggleButtonViewModel",
            "defaultButtonViewModel",
            "buttonViewModel",
            "title",
        ],
        &[
            "segmentedLikeDislikeButtonRenderer",
            "likeButton",
            "toggleButtonRenderer",
            "defaultText",
            "accessibility",
            "accessibilityData",
            "label",
        ],
        &[
            "segmentedLikeDislikeButtonRenderer",
            "likeButton",
            "toggleButtonRenderer",
            "defaultText",
            "simpleText",
        ],
    ];
    for path in paths {
        let mut cur = btn;
        for seg in *path {
            cur = match cur.get(*seg) {
                Some(v) => v,
                None => {
                    cur = &Value::Null;
                    break;
                }
            };
        }
        if let Some(text) = cur.as_str() {
            if let Some(n) = parse_like_text(text) {
                return Some(n);
            }
        }
    }
    None
}

fn parse_like_text(raw: &str) -> Option<u64> {
    let lower = raw.trim().to_ascii_lowercase();
    // Accessibility text examples:
    // "like this video along with 12,345 other people"
    // "I like this along with 1.2M other people"
    // Short button titles: "12K", "1.4M", "342"
    let token = lower
        .split_whitespace()
        .find(|w| w.chars().any(|c| c.is_ascii_digit()))?;
    let cleaned = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != ',');
    if cleaned.is_empty() {
        return None;
    }
    let last = cleaned.chars().last()?;
    let (num_str, mult): (&str, f64) = match last {
        'k' => (&cleaned[..cleaned.len() - 1], 1_000.0),
        'm' => (&cleaned[..cleaned.len() - 1], 1_000_000.0),
        'b' => (&cleaned[..cleaned.len() - 1], 1_000_000_000.0),
        _ => (cleaned, 1.0),
    };
    let normalized = num_str.replace(',', "");
    let val: f64 = normalized.parse().ok()?;
    if !val.is_finite() || val < 0.0 {
        return None;
    }
    let scaled = val * mult;
    if !scaled.is_finite() || scaled > u64::MAX as f64 {
        return None;
    }
    Some(scaled.round() as u64)
}

/// Parses chapter markers from a `/youtubei/v1/next` JSON payload.
///
/// Checks both `engagementPanels -> ... -> macroMarkersListRenderer -> contents`
/// (creator chapters and YouTube auto-chapters) and `playerOverlays -> ... -> markersMap`.
pub fn parse_chapters_from_next(root: &Value, duration_secs: Option<u64>) -> Vec<Chapter> {
    // 1. Engagement panels (`macroMarkersListRenderer`).
    if let Some(panels) = walk_array(root, &["engagementPanels"]) {
        for panel in panels {
            let Some(contents) = walk_array(
                panel,
                &[
                    "engagementPanelSectionListRenderer",
                    "content",
                    "macroMarkersListRenderer",
                    "contents",
                ],
            ) else {
                continue;
            };
            let mut raw: Vec<(u64, String)> = Vec::new();
            for entry in contents {
                let Some(item) = entry.get("macroMarkersListItemRenderer") else {
                    continue;
                };
                let title = match walk_text(item, &["title"]) {
                    Some(t) if !t.trim().is_empty() => t.trim().to_string(),
                    _ => continue,
                };
                let start = walk_u64(item, &["onTap", "watchEndpoint", "startTimeSeconds"])
                    .or_else(|| {
                        walk_text(item, &["timeDescription"])
                            .and_then(|s| parse_timestamp_secs(s.trim()))
                    });
                if let Some(secs) = start {
                    raw.push((secs, title));
                }
            }
            let built = finalize_chapters(raw, duration_secs);
            if !built.is_empty() {
                return built;
            }
        }
    }

    // 2. Fallback: player bar `markersMap` (`chapterRenderer`).
    if let Some(markers_map) = walk_array(
        root,
        &[
            "playerOverlays",
            "playerOverlayRenderer",
            "decoratedPlayerBarRenderer",
            "decoratedPlayerBarRenderer",
            "playerBar",
            "multiMarkersPlayerBarRenderer",
            "markersMap",
        ],
    ) {
        for entry in markers_map {
            let Some(chapters_arr) = walk_array(entry, &["value", "chapters"]) else {
                continue;
            };
            let mut raw: Vec<(u64, String)> = Vec::new();
            for ch in chapters_arr {
                let Some(cr) = ch.get("chapterRenderer") else {
                    continue;
                };
                let title = match walk_text(cr, &["title"]) {
                    Some(t) if !t.trim().is_empty() => t.trim().to_string(),
                    _ => continue,
                };
                if let Some(ms) = walk_u64(cr, &["timeRangeStartMillis"]) {
                    raw.push((ms / 1000, title));
                }
            }
            let built = finalize_chapters(raw, duration_secs);
            if !built.is_empty() {
                return built;
            }
        }
    }

    Vec::new()
}

fn finalize_chapters(raw: Vec<(u64, String)>, duration_secs: Option<u64>) -> Vec<Chapter> {
    let mut deduped: Vec<(u64, String)> = Vec::new();
    for (secs, title) in raw {
        if let Some(dur) = duration_secs {
            if secs >= dur {
                continue;
            }
        }
        if let Some((last_secs, _)) = deduped.last() {
            if secs <= *last_secs {
                continue;
            }
        }
        deduped.push((secs, title));
    }
    if deduped.is_empty() {
        return Vec::new();
    }
    let mut chapters = Vec::with_capacity(deduped.len());
    for i in 0..deduped.len() {
        let (start_secs, ref title) = deduped[i];
        let end_secs = if i + 1 < deduped.len() {
            Some(deduped[i + 1].0)
        } else {
            duration_secs
        };
        chapters.push(Chapter {
            title: title.clone(),
            start_secs,
            end_secs,
        });
    }
    chapters
}

/// Patches `end_secs` on chapters extracted before `duration_secs` was known (e.g. when
/// `/youtubei/v1/next` ran in parallel with `/youtubei/v1/player`), dropping any markers
/// at or past `duration_secs`.
pub fn apply_duration_to_chapters(chapters: &mut Vec<Chapter>, duration_secs: Option<u64>) {
    let Some(dur) = duration_secs else {
        return;
    };
    chapters.retain(|ch| ch.start_secs < dur);
    if let Some(last) = chapters.last_mut() {
        if last.end_secs.is_none() || last.end_secs.is_some_and(|e| e > dur) {
            last.end_secs = Some(dur);
        }
    }
}

/// Parses timed chapter markers from a YouTube video description.
///
/// Recognizes lines with `MM:SS` or `H:MM:SS` timestamps (including leading emojis,
/// bullets, or parentheses such as `⌨️ (0:00:00) Introduction` and `01:23 - Verse 1`)
/// in ascending order.
pub fn parse_chapters_from_description(
    description: &str,
    duration_secs: Option<u64>,
) -> Vec<Chapter> {
    let mut raw_chapters: Vec<(u64, String)> = Vec::new();
    for line in description.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((secs, title)) = parse_chapter_line(trimmed) {
            if let Some(dur) = duration_secs {
                if secs >= dur {
                    continue;
                }
            }
            raw_chapters.push((secs, title));
        }
    }

    if raw_chapters.len() < 2 {
        return Vec::new();
    }
    if raw_chapters[0].0 > 300 {
        return Vec::new();
    }
    let chapters = finalize_chapters(raw_chapters, duration_secs);
    if chapters.len() < 2 {
        Vec::new()
    } else {
        chapters
    }
}

fn parse_chapter_line(line: &str) -> Option<(u64, String)> {
    // Scan past leading bullets, brackets, emojis, and non-alphanumeric prefixes
    // to locate the first ASCII digit starting a timestamp token (e.g. `⌨️ (0:00:00) Intro`).
    let digit_pos = line.char_indices().find_map(|(idx, ch)| {
        if ch.is_ascii_digit() {
            Some(idx)
        } else if ch.is_ascii_alphabetic() {
            // Stop scanning if normal words precede any timestamp.
            None
        } else {
            None
        }
    });
    // Reject lines starting with regular ASCII words before the timestamp unless
    // only punctuation/symbols/emojis/whitespace precede the first digit.
    let start_idx = digit_pos?;
    let prefix = &line[..start_idx];
    if prefix.chars().any(|c| c.is_ascii_alphanumeric()) {
        return None;
    }

    let from_digit = &line[start_idx..];
    let token = from_digit
        .split(|c: char| {
            c.is_whitespace() || c == ')' || c == ']' || c == '-' || c == '–' || c == '—'
        })
        .next()?;
    let secs = parse_timestamp_secs(token)?;
    let rest = from_digit.get(token.len()..)?.trim();
    let rest = rest.trim_start_matches([')', ']', '-', '–', '—', ':', '|', '•', ' ']);
    let title = rest.trim();
    if title.is_empty() {
        return None;
    }
    Some((secs, title.to_string()))
}

fn parse_timestamp_secs(token: &str) -> Option<u64> {
    let parts: Vec<&str> = token.split(':').collect();
    match parts.as_slice() {
        [m, s] if (1..=2).contains(&m.len()) && s.len() == 2 => {
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if secs < 60 {
                Some(mins * 60 + secs)
            } else {
                None
            }
        }
        [h, m, s] if (1..=2).contains(&h.len()) && m.len() == 2 && s.len() == 2 => {
            let hrs: u64 = h.parse().ok()?;
            let mins: u64 = m.parse().ok()?;
            let secs: u64 = s.parse().ok()?;
            if mins < 60 && secs < 60 {
                Some(hrs * 3600 + mins * 60 + secs)
            } else {
                None
            }
        }
        _ => None,
    }
}
