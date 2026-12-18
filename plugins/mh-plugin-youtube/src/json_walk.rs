//! Defensive JSON navigation helpers for deeply nested, frequently changing Inner
//!
//! Every helper returns `Option` and never panics on missing keys or unexpected t
use mh_types::Thumbnail;
use serde_json::Value;
/// Walks a path of object keys (and numeric array indices encoded as digits, e.g
pub fn walk<'a>(mut current: &'a Value, path: &[&str]) -> Option<&'a Value> {
    for segment in path {
        current = match current {
            Value::Object(map) => map.get(*segment)?,
            Value::Array(arr) => {
                let idx = segment.parse::<usize>().ok()?;
                arr.get(idx)?
            }
            _ => return None,
        };
    }
    Some(current)
}
/// Walks `path` and returns a string slice if the target is a JSON string.
pub fn walk_str<'a>(root: &'a Value, path: &[&str]) -> Option<&'a str> {
    walk(root, path)?.as_str()
}
/// Walks `path` and parses a `u64` from either a JSON number or a numeric string
pub fn walk_u64(root: &Value, path: &[&str]) -> Option<u64> {
    let val = walk(root, path)?;
    if let Some(n) = val.as_u64() {
        return Some(n);
    }
    val.as_str().and_then(|s| s.trim().parse::<u64>().ok())
}
/// Walks `path` and parses an `f32` from either a JSON number or a numeric string
pub fn walk_f32(root: &Value, path: &[&str]) -> Option<f32> {
    let val = walk(root, path)?;
    if let Some(n) = val.as_f64() {
        return Some(n as f32);
    }
    val.as_str().and_then(|s| s.trim().parse::<f32>().ok())
}
/// Walks `path` and returns a boolean if the target is a JSON bool.
pub fn walk_bool(root: &Value, path: &[&str]) -> Option<bool> {
    walk(root, path)?.as_bool()
}
/// Walks `path` and returns a slice of JSON values if the target is an array.
pub fn walk_array<'a>(root: &'a Value, path: &[&str]) -> Option<&'a [Value]> {
    walk(root, path)?.as_array().map(Vec::as_slice)
}
/// Extracts human-readable text from a YouTube text object (`simpleText`, `runs[]
pub fn extract_text(val: &Value) -> Option<String> {
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(simple) = val.get("simpleText").and_then(Value::as_str) {
        let trimmed = simple.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    if let Some(runs) = val.get("runs").and_then(Value::as_array) {
        let mut combined = String::new();
        for run in runs {
            if let Some(text) = run.get("text").and_then(Value::as_str) {
                combined.push_str(text);
            }
        }
        let trimmed = combined.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    None
}
/// Walks `path` and extracts text via [`extract_text`].
pub fn walk_text(root: &Value, path: &[&str]) -> Option<String> {
    extract_text(walk(root, path)?)
}
/// Extracts a list of [`Thumbnail`] entries from a YouTube thumbnail container (`
pub fn extract_thumbnails(val: &Value) -> Vec<Thumbnail> {
    let arr = val
        .get("thumbnails")
        .and_then(Value::as_array)
        .or_else(|| val.as_array());
    let Some(items) = arr else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|entry| {
            let url = entry.get("url")?.as_str()?.to_string();
            let width = entry.get("width").and_then(Value::as_u64).map(|n| n as u32);
            let height = entry
                .get("height")
                .and_then(Value::as_u64)
                .map(|n| n as u32);
            Some(Thumbnail { url, width, height })
        })
        .collect()
}
/// Extracts a continuation token from a `continuationItemRenderer` object if pres
pub fn extract_continuation_token(item: &Value) -> Option<String> {
    walk_str(
        item,
        &[
            "continuationItemRenderer",
            "continuationEndpoint",
            "continuationCommand",
            "token",
        ],
    )
    .or_else(|| {
        walk_str(
            item,
            &[
                "continuationItemViewModel",
                "continuationCommand",
                "innertubeCommand",
                "continuationCommand",
                "token",
            ],
        )
    })
    .map(str::to_string)
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn walks_nested_innertube_player_fixture() {
        let fixture = json!({
        "playabilityStatus": { "status": "OK" },
        "videoDetails": {
        "videoId": "dQw4w9WgXcQ",
        "title": "Sample Track",
        "lengthSeconds": "213",
        "viewCount": "1500000000",
        "isLiveContent": false,
        "thumbnail": {
        "thumbnails": [
        { "url": "https://i.ytimg.com/vi/dQw4w9WgXcQ/hqdefault.jpg", "width": 480, "height": 360 }
        ]
        }
        },
        "streamingData": {
        "formats": [
        { "itag": 18, "bitrate": 524288, "fps": 30 }
        ]
        }
        });
        assert_eq!(
            walk_str(&fixture, &["playabilityStatus", "status"]),
            Some("OK")
        );
        assert_eq!(
            walk_u64(&fixture, &["videoDetails", "lengthSeconds"]),
            Some(213)
        );
        assert_eq!(
            walk_u64(&fixture, &["videoDetails", "viewCount"]),
            Some(1_500_000_000)
        );
        assert_eq!(
            walk_bool(&fixture, &["videoDetails", "isLiveContent"]),
            Some(false)
        );
        assert_eq!(
            walk_u64(&fixture, &["streamingData", "formats", "0", "itag"]),
            Some(18)
        );
        assert_eq!(
            walk_f32(&fixture, &["streamingData", "formats", "0", "fps"]),
            Some(30.0)
        );
        assert_eq!(walk_str(&fixture, &["nonexistent", "deep", "path"]), None);
        let thumbs = walk(&fixture, &["videoDetails", "thumbnail"])
            .map(extract_thumbnails)
            .unwrap_or_default();
        assert_eq!(thumbs.len(), 1);
        assert_eq!(thumbs[0].width, Some(480));
    }
    #[test]
    fn extracts_runs_simple_text_and_continuation() {
        let search_item = json!({
        "videoRenderer": {
        "title": { "runs": [{ "text": "Rust " }, { "text": "Async Deep Dive" }] },
        "lengthText": { "simpleText": "14:22" }
        }
        });
        assert_eq!(
            walk_text(&search_item, &["videoRenderer", "title"]).as_deref(),
            Some("Rust Async Deep Dive")
        );
        assert_eq!(
            walk_text(&search_item, &["videoRenderer", "lengthText"]).as_deref(),
            Some("14:22")
        );
        let cont = json!({
        "continuationItemRenderer": {
        "continuationEndpoint": {
        "continuationCommand": {
        "token": "4qmFsgI0EglGRXNlYXJjaA"
        }
        }
        }
        });
        assert_eq!(
            extract_continuation_token(&cont).as_deref(),
            Some("4qmFsgI0EglGRXNlYXJjaA")
        );
    }
}
