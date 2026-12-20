//! yt-dlp-style output filename templates, `--print` rendering, and filename
//! sanitization options (`--restrict-filenames`, `--windows-filenames`,
//! `--trim-filenames`).

use mh_types::ExtractResult;
use std::path::{Component, PathBuf};

/// Filename sanitization options derived from CLI flags.
#[derive(Debug, Clone, Default)]
pub struct SanitizeOptions {
    pub restrict_filenames: bool,
    pub windows_filenames: bool,
    pub trim_filenames: Option<usize>,
}

/// Values available to output/print templates.
#[derive(Debug, Clone, Default)]
pub struct TemplateContext {
    pub id: String,
    pub title: String,
    pub ext: String,
    pub channel_name: Option<String>,
    /// Upload date formatted as `YYYYMMDD`.
    pub upload_date: Option<String>,
    pub duration_secs: Option<u64>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub fps: Option<f32>,
    pub format_id: String,
    pub webpage_url: String,
    pub extractor: String,
    pub extractor_key: String,
    pub playlist_index: Option<usize>,
    pub playlist_title: Option<String>,
}

impl TemplateContext {
    /// Builds a template context from extraction metadata (format fields added by caller).
    pub fn from_result(result: &ExtractResult) -> Self {
        let item = &result.item;
        let upload_date = item
            .upload_date
            .as_deref()
            .map(|d| d.chars().filter(char::is_ascii_digit).collect::<String>())
            .filter(|d| !d.is_empty());
        Self {
            id: item.id.clone(),
            title: item.title.clone(),
            ext: String::new(),
            channel_name: item.channel_name.clone(),
            upload_date,
            duration_secs: item.duration_secs,
            width: None,
            height: None,
            fps: None,
            format_id: String::new(),
            webpage_url: item.url.clone(),
            extractor: item.plugin_id.clone(),
            extractor_key: item.plugin_id.clone(),
            playlist_index: None,
            playlist_title: None,
        }
    }

    /// Looks up a template field; returns `None` for unknown/missing fields.
    pub fn lookup(&self, field: &str) -> Option<String> {
        match field.trim().to_ascii_lowercase().as_str() {
            "id" => Some(self.id.clone()),
            "title" => Some(self.title.clone()),
            "ext" => Some(self.ext.clone()),
            "uploader" | "channel" | "creator" | "channel_name" => self.channel_name.clone(),
            "upload_date" => self.upload_date.clone(),
            "duration" => self.duration_secs.map(|d| d.to_string()),
            "duration_string" => self.duration_secs.map(format_duration_string),
            "width" => self.width.map(|w| w.to_string()),
            "height" => self.height.map(|h| h.to_string()),
            "resolution" => match (self.width, self.height) {
                (Some(w), Some(h)) => Some(format!("{w}x{h}")),
                (None, Some(h)) => Some(format!("?x{h}")),
                _ => None,
            },
            "fps" => self.fps.map(|f| {
                if (f.fract()).abs() < 0.01 {
                    format!("{}", f as u64)
                } else {
                    format!("{f}")
                }
            }),
            "format_id" | "format" => Some(self.format_id.clone()),
            "webpage_url" => Some(self.webpage_url.clone()),
            "extractor" => Some(self.extractor.clone()),
            "extractor_key" => Some(self.extractor_key.clone()),
            "playlist_index" => self.playlist_index.map(|i| i.to_string()),
            "playlist_title" => self.playlist_title.clone(),
            _ => None,
        }
    }
}

fn format_duration_string(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

fn render_inner(
    template: &str,
    ctx: &TemplateContext,
    sanitize: Option<&SanitizeOptions>,
) -> String {
    let mut out = String::new();
    let bytes = template.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if bytes.get(i + 1) == Some(&b'%') {
                out.push('%');
                i += 2;
                continue;
            }
            if bytes.get(i + 1) == Some(&b'(') {
                if let Some(rel_end) = template[i + 2..].find(')') {
                    let close = i + 2 + rel_end;
                    let field = &template[i + 2..close];
                    let mut next = close + 1;
                    if matches!(bytes.get(next), Some(b's' | b'd')) {
                        next += 1;
                    }
                    let raw = ctx.lookup(field).unwrap_or_else(|| "NA".to_string());
                    let value = match sanitize {
                        Some(opts) => sanitize_value(&raw, opts),
                        None => raw,
                    };
                    out.push_str(&value);
                    i = next;
                    continue;
                }
            }
        }
        if let Some(ch) = template[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

/// Renders a `--print` template with raw (unsanitized) values; missing fields become `NA`.
pub fn render_template(template: &str, ctx: &TemplateContext) -> String {
    render_inner(template, ctx, None)
}

/// Renders an output path template, sanitizing field values and splitting the
/// result into `(parent_dir_relative, file_stem)`.
///
/// The downloader appends the final extension, so `%(ext)s` (when present) is
/// stripped from the stem. Absolute paths and `..` components are rejected.
pub fn resolve_output_template(
    template: &str,
    ctx: &TemplateContext,
    opts: &SanitizeOptions,
    ext: &str,
) -> Result<(PathBuf, String), String> {
    let has_ext_placeholder = template.contains("%(ext)");
    let ext_clean = sanitize_value(ext, opts);
    let mut rendered = render_inner(template, ctx, Some(opts));
    if rendered.trim().is_empty() {
        return Err("output template rendered an empty path".to_string());
    }
    if !has_ext_placeholder {
        rendered.push('.');
        rendered.push_str(&ext_clean);
    }
    let mut comps: Vec<String> = Vec::new();
    for comp in PathBuf::from(&rendered).components() {
        match comp {
            Component::Normal(part) => comps.push(part.to_string_lossy().to_string()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!(
                    "output template must be a relative path without '..': {rendered}"
                ));
            }
        }
    }
    let filename = comps
        .pop()
        .ok_or_else(|| "output template rendered an empty path".to_string())?;
    let suffix = format!(".{ext_clean}");
    let raw_stem = filename
        .strip_suffix(&suffix)
        .unwrap_or(filename.as_str())
        .to_string();
    let stem = apply_name_options(&raw_stem, opts, false);
    let stem = if stem.is_empty() {
        "media".to_string()
    } else {
        stem
    };
    let parent = if comps.is_empty() {
        PathBuf::new()
    } else {
        comps.iter().collect()
    };
    Ok((parent, stem))
}

/// Applies `--restrict-filenames` / `--windows-filenames` / `--trim-filenames` to a plain
/// base filename (without extension).
pub fn sanitize_base_name(name: &str, opts: &SanitizeOptions) -> String {
    let sanitized = sanitize_value(name, opts);
    apply_name_options(&sanitized, opts, true)
}

/// Sanitizes a single filename component (no directory separators).
pub fn sanitize_value(raw: &str, opts: &SanitizeOptions) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_control() {
            continue;
        }
        let illegal_path = matches!(ch, '/' | '\\');
        let windows_illegal =
            opts.windows_filenames && matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*');
        let restricted_illegal = opts.restrict_filenames
            && !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'));
        let mapped = if illegal_path || windows_illegal || restricted_illegal {
            '_'
        } else {
            ch
        };
        out.push(mapped);
    }
    let is_dots = !out.is_empty() && out.chars().all(|c| c == '.');
    let trimmed = out.trim_end_matches([' ', '.']);
    if is_dots || trimmed.is_empty() {
        return "_".to_string();
    }
    let cleaned = trimmed.to_string();
    let upper_stem = cleaned
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if is_windows_reserved(&upper_stem) {
        format!("_{cleaned}")
    } else {
        cleaned
    }
}

fn apply_name_options(stem: &str, opts: &SanitizeOptions, _is_plain: bool) -> String {
    let mut out = stem.to_string();
    if opts.restrict_filenames {
        out = out
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
    }
    if let Some(limit) = opts.trim_filenames {
        if limit > 0 && out.chars().count() > limit {
            out = out.chars().take(limit).collect();
        }
    }
    let trimmed = out.trim_end_matches([' ', '.']);
    let result = if trimmed.is_empty() {
        "_".to_string()
    } else {
        trimmed.to_string()
    };
    let upper_stem = result
        .split('.')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    if is_windows_reserved(&upper_stem) {
        format!("_{result}")
    } else {
        result
    }
}

fn is_windows_reserved(stem_upper: &str) -> bool {
    matches!(
        stem_upper,
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn sample_ctx() -> TemplateContext {
        TemplateContext {
            id: "dQw4w9WgXcQ".to_string(),
            title: "A/B: Test \"Title\"".to_string(),
            ext: "mp4".to_string(),
            channel_name: Some("Test Channel".to_string()),
            upload_date: Some("20261219".to_string()),
            duration_secs: Some(212),
            width: Some(1920),
            height: Some(1080),
            fps: Some(30.0),
            format_id: "137+140".to_string(),
            webpage_url: "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string(),
            extractor: "youtube".to_string(),
            extractor_key: "youtube".to_string(),
            playlist_index: Some(3),
            playlist_title: Some("My Playlist".to_string()),
        }
    }

    #[test]
    fn renders_known_placeholders_and_missing_as_na() {
        let ctx = sample_ctx();
        assert_eq!(
            render_template(
                "%(title)s | %(id)s | %(ext)s | %(uploader)s | %(upload_date)s | %(duration)s | %(duration_string)s | %(resolution)s | %(fps)s | %(format_id)s | %(playlist_index)s | %(unknown)s | 100%%",
                &ctx
            ),
            "A/B: Test \"Title\" | dQw4w9WgXcQ | mp4 | Test Channel | 20261219 | 212 | 3:32 | 1920x1080 | 30 | 137+140 | 3 | NA | 100%"
        );
    }

    #[test]
    fn output_template_sanitizes_fields_and_rejects_traversal() {
        let ctx = sample_ctx();
        let opts = SanitizeOptions::default();
        let (parent, stem) = resolve_output_template(
            "sub/%(uploader)s/%(title)s [%(id)s].%(ext)s",
            &ctx,
            &opts,
            "mp4",
        )
        .expect("template");
        assert_eq!(parent, PathBuf::from("sub").join("Test Channel"));
        assert_eq!(stem, "A_B: Test \"Title\" [dQw4w9WgXcQ]");
        assert!(resolve_output_template("../escape/%(id)s", &ctx, &opts, "mp4").is_err());
        assert!(resolve_output_template("/abs/%(id)s", &ctx, &opts, "mp4").is_err());
    }

    #[test]
    fn output_template_appends_extension_when_missing() {
        let ctx = sample_ctx();
        let opts = SanitizeOptions::default();
        let (parent, stem) =
            resolve_output_template("%(id)s", &ctx, &opts, "webm").expect("template");
        assert!(parent.as_os_str().is_empty());
        assert_eq!(stem, "dQw4w9WgXcQ");
    }

    #[test]
    fn restrict_windows_and_trim_options() {
        let mut ctx = sample_ctx();
        ctx.title = "CON".to_string();
        let opts = SanitizeOptions {
            restrict_filenames: true,
            windows_filenames: true,
            trim_filenames: Some(6),
        };
        let (_, stem) =
            resolve_output_template("%(title)s-%(uploader)s", &ctx, &opts, "mp4").expect("tpl");
        // "CON-Test_Channel" trimmed to 6 chars.
        assert_eq!(stem.chars().count(), 6);
        assert!(stem.starts_with("_CON-T"));
        let sanitized = sanitize_base_name("CON", &SanitizeOptions::default());
        assert_eq!(sanitized, "_CON");
        let restricted = sanitize_base_name(
            "hello world ünïcode!",
            &SanitizeOptions {
                restrict_filenames: true,
                ..SanitizeOptions::default()
            },
        );
        assert_eq!(restricted, "hello_world__n_code_");
    }
}
