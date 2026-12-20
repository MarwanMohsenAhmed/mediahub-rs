//! yt-dlp-compatible format selector expressions (`-f`) and format sorting (`-S`).
//!
//! This module implements a practical, pure-Rust subset of yt-dlp's format
//! selection language. It never touches the network or performs IO; it ranks and
//! selects from an in-memory slice of [`MediaFormat`] values.
//!
//! # Supported expression grammar (`-f`)
//!
//! ```text
//! expression  := alternative ( "/" alternative )*
//! alternative := term ( "+" term )?          // "+" is a video+audio merge
//! term        := word filter*
//! filter      := "[" [ "!" ] field operator value "]"
//! ```
//!
//! * Alternatives separated by `/` are tried left to right; the first alternative
//!   that yields a selection wins.
//! * A merge alternative (`video_term+audio_term`) succeeds only when both terms
//!   yield a single format; it returns [`FormatSelection::Merge`].
//! * Term words:
//!   * `best` / `worst` — best/worst **combined** (video+audio) format.
//!   * `bestvideo` / `worstvideo` — best/worst **video-only** format.
//!   * `bestaudio` / `worstaudio` — best/worst **audio-only** format.
//!   * `best*` / `worst*` — best/worst of any kind.
//!   * `bestvideo*` / `worstvideo*` — best/worst format containing video
//!     (video-only or combined).
//!   * `bestaudio*` / `worstaudio*` — best/worst format containing audio.
//!   * `all` — every matching format, sorted, as [`FormatSelection::Multiple`].
//!   * Any other word is treated as a literal format id (e.g. `137`, `251-drc`).
//!     Ids may contain ASCII alphanumerics, `_`, `-`, and `.`; words containing
//!     any other character are rejected as invalid syntax.
//!
//! ## Filter fields and operators
//!
//! Operators: `=`, `!=`, `<`, `<=`, `>`, `>=`, `^=` (starts with),
//! `$=` (ends with), `*=` (contains), `~=` (case-insensitive contains).
//! A leading `!` negates a filter, and chained filters are implicitly ANDed.
//! Values may be bare (`mp4`) or quoted (`"mp4"`).
//!
//! Fields: `id` (`format_id`), `ext` (`container`), `height`, `width`,
//! `res` (min(width, height) when both are known, else height), `fps`,
//! `vcodec`/`acodec` (`"none"` when the track is absent), `br`/`tbr`
//! (`bitrate_bps`), `abr` (bitrate for audio-only formats), `vbr` (bitrate for
//! video-only formats), `filesize`/`filesize_approx`/`size` (`content_length`),
//! `lang`/`language`, `channels`, `drc` (`true`/`false`/`1`/`0`),
//! `protocol`/`proto` (`"m3u8"` when HLS, else `"https"`), and `duration`
//! (caller-supplied `duration_secs`; comparisons fail when it is `None`).
//!
//! Numeric comparison values accept `K`, `M`, `G` suffixes (case-insensitive,
//! 1024-based) for bitrate, size, and duration fields.
//!
//! ## Missing-value semantics
//!
//! When a format has no value for a field (for example `height` on audio-only
//! streams, or `duration` when the caller does not know it): equality (`=`),
//! ordering, and string operators evaluate to `false`; `!=` evaluates to
//! `true` (yt-dlp treats a missing attribute as unequal to any concrete value).
//! A leading `!` then negates the result.
//!
//! # Sorting (`-S`)
//!
//! [`SortSpec`] parses a comma-separated list of keys. By default each key sorts
//! best-first (descending); a `+` prefix reverses the direction (ascending),
//! and a `~` prefix is accepted and ignored (approximate-marker tolerance).
//! Missing values always sort last. Supported keys: `res`, `fps`, `hdr`
//! (always equal; dynamic range is not tracked), `vcodec`, `acodec`, `ext`,
//! `filesize`/`size`, `br`/`tbr`, `abr`, `vbr`, `lang`, `quality` (always
//! equal; quality metadata is not tracked), `proto`/`protocol`, and `id`.
//!
//! Without `-S`, the default ranking is: video codec preference
//! `av01` > `vp9.2`/`vp09` > `vp9` > `avc1`/`avc` > other, then audio codec
//! preference `opus` > `mp4a`/`aac` > other, then higher resolution (minimum
//! dimension), fps, bitrate, and filesize, with `format_id` ascending as the
//! deterministic final tiebreak. Codec comparisons only apply when both formats
//! carry the relevant track (so a combined stream and a video-only stream are
//! ranked by video codec and resolution, not by the video-only format's lack of
//! audio codec).

use mh_types::MediaFormat;
use std::cmp::Ordering;
use std::fmt;

/// Default selector expression equivalent to yt-dlp's implicit default.
pub const DEFAULT_SELECTOR: &str = "bestvideo+bestaudio/best";

/// Returns the default selector expression (`bestvideo+bestaudio/best`).
pub fn default_selector() -> &'static str {
    DEFAULT_SELECTOR
}

/// Validates the syntax of a selector expression and sort specification without
/// evaluating them against a format list.
pub fn validate_selector(expression: &str, sort: Option<&str>) -> Result<(), SelectorError> {
    parse_selector(expression)?;
    if let Some(spec) = sort {
        SortSpec::parse(spec)?;
    }
    Ok(())
}

/// Errors produced while parsing or evaluating a format selector or sort spec.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectorError {
    /// The selector expression was empty.
    EmptySelector,
    /// The expression had malformed syntax (unclosed bracket, bad operator, ...).
    InvalidSyntax(String),
    /// A filter referenced an unknown field name.
    UnknownField(String),
    /// A filter value could not be parsed for its field/operator.
    InvalidValue(String),
    /// A `-S` sort key was not recognized.
    InvalidSortKey(String),
    /// The expression parsed but no alternative selected a format.
    NoMatch(String),
}

impl fmt::Display for SelectorError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptySelector => write!(f, "format selector expression is empty"),
            Self::InvalidSyntax(msg) => write!(f, "invalid format selector syntax: {msg}"),
            Self::UnknownField(name) => write!(f, "unknown format selector field '{name}'"),
            Self::InvalidValue(msg) => write!(f, "invalid format selector value: {msg}"),
            Self::InvalidSortKey(key) => write!(f, "unknown format sort key '{key}'"),
            Self::NoMatch(selector) => {
                write!(f, "no format matched selector '{selector}'")
            }
        }
    }
}

impl std::error::Error for SelectorError {}

/// Result of evaluating a format selector expression.
#[derive(Debug, Clone, PartialEq)]
pub enum FormatSelection {
    /// A single format (combined, video-only, audio-only, or explicit id).
    Single(Box<MediaFormat>),
    /// A video format merged with an audio format (`video+audio`).
    Merge {
        /// Selected video (or arbitrary left-hand) format.
        video: Box<MediaFormat>,
        /// Selected audio (or arbitrary right-hand) format.
        audio: Box<MediaFormat>,
    },
    /// Multiple formats returned by the `all` term, in sorted order.
    Multiple(Vec<MediaFormat>),
}

/// Supported `-S` sort keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    /// Resolution (minimum dimension, or height when width is unknown).
    Res,
    /// Frame rate.
    Fps,
    /// Dynamic range presence (not tracked; always equal).
    Hdr,
    /// Video codec preference.
    Vcodec,
    /// Audio codec preference.
    Acodec,
    /// Container / extension.
    Ext,
    /// Byte length (`content_length`).
    Filesize,
    /// Total bitrate.
    Br,
    /// Audio-only bitrate.
    Abr,
    /// Video-only bitrate.
    Vbr,
    /// Language code.
    Lang,
    /// Quality (not tracked; always equal).
    Quality,
    /// Protocol (`m3u8` for HLS, otherwise `https`).
    Proto,
    /// Format identifier.
    Id,
}

impl SortKey {
    /// Parses a single sort key name (no prefix).
    pub fn parse(raw: &str) -> Result<Self, SelectorError> {
        let key = raw.trim().to_ascii_lowercase();
        match key.as_str() {
            "res" => Ok(Self::Res),
            "fps" => Ok(Self::Fps),
            "hdr" => Ok(Self::Hdr),
            "vcodec" => Ok(Self::Vcodec),
            "acodec" => Ok(Self::Acodec),
            "ext" => Ok(Self::Ext),
            "filesize" | "size" => Ok(Self::Filesize),
            "br" | "tbr" => Ok(Self::Br),
            "abr" => Ok(Self::Abr),
            "vbr" => Ok(Self::Vbr),
            "lang" => Ok(Self::Lang),
            "quality" => Ok(Self::Quality),
            "proto" | "protocol" => Ok(Self::Proto),
            "id" => Ok(Self::Id),
            other => Err(SelectorError::InvalidSortKey(other.to_string())),
        }
    }
}

/// One parsed sort key with its direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SortKeySpec {
    /// Key being compared.
    pub key: SortKey,
    /// `true` when the key was prefixed with `+` (ascending / reverse order).
    pub ascending: bool,
}

/// Parsed `-S` format sort specification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SortSpec {
    keys: Vec<SortKeySpec>,
}

impl SortSpec {
    /// Parses a comma-separated sort specification such as `res,fps` or `+res`.
    ///
    /// A leading `+` reverses the default best-first order; a leading `~` is
    /// accepted as a no-op marker.
    pub fn parse(spec: &str) -> Result<Self, SelectorError> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err(SelectorError::InvalidSortKey(
                "empty sort specification".to_string(),
            ));
        }
        let mut keys = Vec::new();
        for part in trimmed.split(',') {
            let token = part.trim();
            if token.is_empty() {
                return Err(SelectorError::InvalidSortKey("empty sort key".to_string()));
            }
            let mut rest = token;
            let mut ascending = false;
            loop {
                if let Some(stripped) = rest.strip_prefix('+') {
                    ascending = true;
                    rest = stripped.trim_start();
                } else if let Some(stripped) = rest.strip_prefix('~') {
                    rest = stripped.trim_start();
                } else {
                    break;
                }
            }
            if rest.is_empty() {
                return Err(SelectorError::InvalidSortKey(token.to_string()));
            }
            keys.push(SortKeySpec {
                key: SortKey::parse(rest)?,
                ascending,
            });
        }
        Ok(Self { keys })
    }

    /// Returns the parsed key specifications in order.
    pub fn keys(&self) -> &[SortKeySpec] {
        &self.keys
    }
}

// ---------------------------------------------------------------------------
// Expression AST
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Alternative {
    Single(Term),
    Merge(Term, Term),
}

#[derive(Debug, Clone, PartialEq)]
struct Term {
    kind: TermKind,
    filters: Vec<Filter>,
}

#[derive(Debug, Clone, PartialEq)]
enum TermKind {
    Best(Scope),
    Worst(Scope),
    All,
    FormatId(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Scope {
    Combined,
    VideoOnly,
    AudioOnly,
    Any,
    HasVideo,
    HasAudio,
}

impl Scope {
    fn matches(self, fmt: &MediaFormat) -> bool {
        match self {
            Self::Combined => fmt.is_progressive(),
            Self::VideoOnly => fmt.is_video_only(),
            Self::AudioOnly => fmt.is_audio_only(),
            Self::Any => true,
            Self::HasVideo => fmt.has_video,
            Self::HasAudio => fmt.has_audio,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct Filter {
    field: Field,
    op: FilterOp,
    value: FilterValue,
    negate: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    Id,
    Ext,
    Height,
    Width,
    Res,
    Fps,
    Vcodec,
    Acodec,
    Br,
    Abr,
    Vbr,
    Filesize,
    Lang,
    Channels,
    Drc,
    Proto,
    Duration,
}

impl Field {
    fn parse(raw: &str) -> Result<Self, SelectorError> {
        let name = raw.trim().to_ascii_lowercase();
        match name.as_str() {
            "id" => Ok(Self::Id),
            "ext" => Ok(Self::Ext),
            "height" => Ok(Self::Height),
            "width" => Ok(Self::Width),
            "res" => Ok(Self::Res),
            "fps" => Ok(Self::Fps),
            "vcodec" => Ok(Self::Vcodec),
            "acodec" => Ok(Self::Acodec),
            "br" | "tbr" => Ok(Self::Br),
            "abr" => Ok(Self::Abr),
            "vbr" => Ok(Self::Vbr),
            "filesize" | "filesize_approx" | "size" => Ok(Self::Filesize),
            "lang" | "language" => Ok(Self::Lang),
            "channels" => Ok(Self::Channels),
            "drc" => Ok(Self::Drc),
            "protocol" | "proto" => Ok(Self::Proto),
            "duration" => Ok(Self::Duration),
            other => Err(SelectorError::UnknownField(other.to_string())),
        }
    }

    fn kind(self) -> FieldKind {
        match self {
            Self::Id | Self::Ext | Self::Vcodec | Self::Acodec | Self::Lang | Self::Proto => {
                FieldKind::Text
            }
            Self::Drc => FieldKind::Bool,
            Self::Height
            | Self::Width
            | Self::Res
            | Self::Fps
            | Self::Br
            | Self::Abr
            | Self::Vbr
            | Self::Filesize
            | Self::Channels
            | Self::Duration => FieldKind::Numeric,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldKind {
    Text,
    Numeric,
    Bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FilterOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    StartsWith,
    EndsWith,
    Contains,
    IContains,
}

#[derive(Debug, Clone, PartialEq)]
enum FilterValue {
    Text(String),
    Num(f64),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq)]
enum Actual {
    Text(String),
    Num(f64),
    Bool(bool),
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn split_top_level(input: &str, sep: char) -> Result<Vec<&str>, SelectorError> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    for (idx, ch) in input.char_indices() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => quote = Some(ch),
            '[' => depth += 1,
            ']' => {
                if depth == 0 {
                    return Err(SelectorError::InvalidSyntax(
                        "unexpected ']' without matching '['".to_string(),
                    ));
                }
                depth -= 1;
            }
            c if c == sep && depth == 0 => {
                parts.push(&input[start..idx]);
                start = idx + ch.len_utf8();
            }
            _ => {}
        }
    }
    if quote.is_some() {
        return Err(SelectorError::InvalidSyntax(
            "unterminated quoted string".to_string(),
        ));
    }
    if depth != 0 {
        return Err(SelectorError::InvalidSyntax(
            "unclosed '[' in selector".to_string(),
        ));
    }
    parts.push(&input[start..]);
    Ok(parts)
}

fn parse_selector(selector: &str) -> Result<Vec<Alternative>, SelectorError> {
    let trimmed = selector.trim();
    if trimmed.is_empty() {
        return Err(SelectorError::EmptySelector);
    }
    let mut alternatives = Vec::new();
    for alt_str in split_top_level(trimmed, '/')? {
        if alt_str.trim().is_empty() {
            return Err(SelectorError::InvalidSyntax(format!(
                "empty alternative in selector '{selector}'"
            )));
        }
        alternatives.push(parse_alternative(alt_str)?);
    }
    Ok(alternatives)
}

fn parse_alternative(input: &str) -> Result<Alternative, SelectorError> {
    let parts = split_top_level(input, '+')?;
    if parts.len() == 1 {
        Ok(Alternative::Single(parse_term(parts[0])?))
    } else if parts.len() == 2 {
        let left = parse_term(parts[0])?;
        let right = parse_term(parts[1])?;
        Ok(Alternative::Merge(left, right))
    } else {
        Err(SelectorError::InvalidSyntax(format!(
            "merge supports exactly two terms, got {} in '{input}'",
            parts.len()
        )))
    }
}

fn parse_term(input: &str) -> Result<Term, SelectorError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(SelectorError::InvalidSyntax(
            "empty term in selector".to_string(),
        ));
    }
    let (word, rest) = match trimmed.find('[') {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };
    let word = word.trim();
    if word.is_empty() {
        return Err(SelectorError::InvalidSyntax(format!(
            "missing term before filter in '{trimmed}'"
        )));
    }
    let kind = parse_term_kind(word)?;
    let filters = parse_filters(rest)?;
    Ok(Term { kind, filters })
}

fn parse_term_kind(word: &str) -> Result<TermKind, SelectorError> {
    let lower = word.to_ascii_lowercase();
    let kind = match lower.as_str() {
        "best" => TermKind::Best(Scope::Combined),
        "worst" => TermKind::Worst(Scope::Combined),
        "bestvideo" => TermKind::Best(Scope::VideoOnly),
        "worstvideo" => TermKind::Worst(Scope::VideoOnly),
        "bestaudio" => TermKind::Best(Scope::AudioOnly),
        "worstaudio" => TermKind::Worst(Scope::AudioOnly),
        "best*" => TermKind::Best(Scope::Any),
        "worst*" => TermKind::Worst(Scope::Any),
        "bestvideo*" => TermKind::Best(Scope::HasVideo),
        "worstvideo*" => TermKind::Worst(Scope::HasVideo),
        "bestaudio*" => TermKind::Best(Scope::HasAudio),
        "worstaudio*" => TermKind::Worst(Scope::HasAudio),
        "all" => TermKind::All,
        _ => {
            let valid_id = word
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
            if !valid_id {
                return Err(SelectorError::InvalidSyntax(format!(
                    "unrecognized selector term '{word}'"
                )));
            }
            TermKind::FormatId(word.to_string())
        }
    };
    Ok(kind)
}

fn parse_filters(mut rest: &str) -> Result<Vec<Filter>, SelectorError> {
    let mut filters = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if !rest.starts_with('[') {
            return Err(SelectorError::InvalidSyntax(format!(
                "unexpected trailing text '{rest}' in selector term"
            )));
        }
        let mut quote: Option<char> = None;
        let mut close = None;
        for (idx, ch) in rest.char_indices().skip(1) {
            if let Some(q) = quote {
                if ch == q {
                    quote = None;
                }
                continue;
            }
            match ch {
                '"' | '\'' => quote = Some(ch),
                ']' => {
                    close = Some(idx);
                    break;
                }
                '[' => {
                    return Err(SelectorError::InvalidSyntax(
                        "unexpected '[' inside filter".to_string(),
                    ));
                }
                _ => {}
            }
        }
        let Some(close) = close else {
            return Err(SelectorError::InvalidSyntax(
                "unclosed '[' in selector".to_string(),
            ));
        };
        let inner = &rest[1..close];
        filters.push(parse_filter(inner)?);
        rest = &rest[close + 1..];
    }
    Ok(filters)
}

fn parse_filter(input: &str) -> Result<Filter, SelectorError> {
    let mut body = input.trim();
    if body.is_empty() {
        return Err(SelectorError::InvalidSyntax(
            "empty filter '[]'".to_string(),
        ));
    }
    let mut negate = false;
    if let Some(stripped) = body.strip_prefix('!') {
        negate = true;
        body = stripped.trim_start();
    }
    let (field_str, op, value_str) = split_filter(body)?;
    let field = Field::parse(field_str)?;
    let kind = field.kind();
    let raw_value = unquote(value_str.trim())?;
    let value = match kind {
        FieldKind::Numeric => {
            if matches!(
                op,
                FilterOp::StartsWith
                    | FilterOp::EndsWith
                    | FilterOp::Contains
                    | FilterOp::IContains
            ) {
                return Err(SelectorError::InvalidSyntax(format!(
                    "operator not valid for numeric field '{}'",
                    field_str.trim()
                )));
            }
            FilterValue::Num(parse_numeric_value(&raw_value)?)
        }
        FieldKind::Text => FilterValue::Text(raw_value),
        FieldKind::Bool => {
            if !matches!(op, FilterOp::Eq | FilterOp::Ne) {
                return Err(SelectorError::InvalidSyntax(
                    "boolean field supports only '=' and '!='".to_string(),
                ));
            }
            let lowered = raw_value.to_ascii_lowercase();
            let b = match lowered.as_str() {
                "true" | "1" => true,
                "false" | "0" => false,
                other => {
                    return Err(SelectorError::InvalidValue(format!(
                        "invalid boolean value '{other}'"
                    )))
                }
            };
            FilterValue::Bool(b)
        }
    };
    Ok(Filter {
        field,
        op,
        value,
        negate,
    })
}

fn split_filter(body: &str) -> Result<(&str, FilterOp, &str), SelectorError> {
    let bytes = body.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let rest = &body[i..];
        let matched = if rest.starts_with("!=") {
            Some((FilterOp::Ne, 2))
        } else if rest.starts_with("<=") {
            Some((FilterOp::Le, 2))
        } else if rest.starts_with(">=") {
            Some((FilterOp::Ge, 2))
        } else if rest.starts_with("^=") {
            Some((FilterOp::StartsWith, 2))
        } else if rest.starts_with("$=") {
            Some((FilterOp::EndsWith, 2))
        } else if rest.starts_with("*=") {
            Some((FilterOp::Contains, 2))
        } else if rest.starts_with("~=") {
            Some((FilterOp::IContains, 2))
        } else if let Some(b'=') = bytes.get(i) {
            Some((FilterOp::Eq, 1))
        } else if let Some(b'<') = bytes.get(i) {
            Some((FilterOp::Lt, 1))
        } else if let Some(b'>') = bytes.get(i) {
            Some((FilterOp::Gt, 1))
        } else {
            None
        };
        if let Some((op, len)) = matched {
            let field = body[..i].trim();
            if field.is_empty() {
                return Err(SelectorError::InvalidSyntax(format!(
                    "filter '{body}' is missing a field name"
                )));
            }
            let value = &body[i + len..];
            return Ok((field, op, value));
        }
        i += rest.chars().next().map_or(1, char::len_utf8);
    }
    Err(SelectorError::InvalidSyntax(format!(
        "filter '{body}' is missing an operator"
    )))
}

fn unquote(raw: &str) -> Result<String, SelectorError> {
    let trimmed = raw.trim();
    let mut chars = trimmed.chars();
    match chars.next() {
        Some(q @ ('"' | '\'')) => {
            if trimmed.len() < 2 || !trimmed.ends_with(q) {
                return Err(SelectorError::InvalidSyntax(format!(
                    "unterminated quoted value '{trimmed}'"
                )));
            }
            Ok(trimmed[q.len_utf8()..trimmed.len() - q.len_utf8()].to_string())
        }
        _ => Ok(trimmed.to_string()),
    }
}

fn parse_numeric_value(raw: &str) -> Result<f64, SelectorError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SelectorError::InvalidValue(
            "empty numeric filter value".to_string(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    let (num_part, multiplier) = match lower.as_bytes().last() {
        Some(b'k') => (&lower[..lower.len() - 1], 1024.0_f64),
        Some(b'm') => (&lower[..lower.len() - 1], 1024.0_f64 * 1024.0),
        Some(b'g') => (&lower[..lower.len() - 1], 1024.0_f64 * 1024.0 * 1024.0),
        _ => (lower.as_str(), 1.0_f64),
    };
    let parsed: f64 = num_part.trim().parse().map_err(|_| {
        SelectorError::InvalidValue(format!("invalid numeric filter value '{trimmed}'"))
    })?;
    let scaled = parsed * multiplier;
    if !parsed.is_finite() || !scaled.is_finite() {
        return Err(SelectorError::InvalidValue(format!(
            "numeric filter value '{trimmed}' is not finite"
        )));
    }
    Ok(scaled)
}

// ---------------------------------------------------------------------------
// Evaluation
// ---------------------------------------------------------------------------

/// Evaluates a yt-dlp-style selector expression against `formats`.
///
/// `sort` is an optional `-S` sort specification; when `None`, the default
/// ranking is used. `duration_secs` supplies the media duration for `duration`
/// filters (comparisons against `duration` fail when it is `None`).
pub fn select_with_expression(
    formats: &[MediaFormat],
    selector: &str,
    sort: Option<&str>,
    duration_secs: Option<f64>,
) -> Result<FormatSelection, SelectorError> {
    let alternatives = parse_selector(selector)?;
    let sort_spec = match sort {
        Some(spec) => Some(SortSpec::parse(spec)?),
        None => None,
    };
    for alt in &alternatives {
        if let Some(selection) =
            evaluate_alternative(alt, formats, sort_spec.as_ref(), duration_secs)
        {
            return Ok(selection);
        }
    }
    Err(SelectorError::NoMatch(selector.to_string()))
}

fn evaluate_alternative(
    alt: &Alternative,
    formats: &[MediaFormat],
    sort: Option<&SortSpec>,
    duration_secs: Option<f64>,
) -> Option<FormatSelection> {
    match alt {
        Alternative::Single(term) => evaluate_term(term, formats, sort, duration_secs),
        Alternative::Merge(left, right) => {
            let video = single_from_term(left, formats, sort, duration_secs);
            let audio = single_from_term(right, formats, sort, duration_secs);
            match (video, audio) {
                (Some(video), Some(audio)) => Some(FormatSelection::Merge {
                    video: Box::new(video),
                    audio: Box::new(audio),
                }),
                _ => None,
            }
        }
    }
}

fn single_from_term(
    term: &Term,
    formats: &[MediaFormat],
    sort: Option<&SortSpec>,
    duration_secs: Option<f64>,
) -> Option<MediaFormat> {
    match evaluate_term(term, formats, sort, duration_secs) {
        Some(FormatSelection::Single(fmt)) => Some(*fmt),
        _ => None,
    }
}

fn evaluate_term(
    term: &Term,
    formats: &[MediaFormat],
    sort: Option<&SortSpec>,
    duration_secs: Option<f64>,
) -> Option<FormatSelection> {
    let mut candidates: Vec<&MediaFormat> = formats
        .iter()
        .filter(|fmt| term.filters.iter().all(|f| f.matches(fmt, duration_secs)))
        .filter(|fmt| match &term.kind {
            TermKind::Best(scope) | TermKind::Worst(scope) => scope.matches(fmt),
            TermKind::All => true,
            TermKind::FormatId(id) => fmt.format_id == *id,
        })
        .collect();
    if candidates.is_empty() {
        return None;
    }
    sort_candidates(&mut candidates, sort);
    match term.kind {
        TermKind::Best(_) => candidates
            .first()
            .map(|f| FormatSelection::Single(Box::new((*f).clone()))),
        TermKind::Worst(_) => candidates
            .last()
            .map(|f| FormatSelection::Single(Box::new((*f).clone()))),
        TermKind::FormatId(_) => candidates
            .first()
            .map(|f| FormatSelection::Single(Box::new((*f).clone()))),
        TermKind::All => Some(FormatSelection::Multiple(
            candidates.into_iter().cloned().collect(),
        )),
    }
}

fn sort_candidates(candidates: &mut [&MediaFormat], sort: Option<&SortSpec>) {
    match sort {
        Some(spec) => candidates.sort_by(|a, b| {
            compare_with_spec(a, b, spec).then_with(|| a.format_id.cmp(&b.format_id))
        }),
        None => candidates.sort_by(|a, b| default_compare(a, b)),
    }
}

impl Filter {
    fn matches(&self, fmt: &MediaFormat, duration_secs: Option<f64>) -> bool {
        let actual = self.field.value_of(fmt, duration_secs);
        let outcome = match actual {
            None => self.op == FilterOp::Ne,
            Some(actual) => compare_actual(&actual, self.op, &self.value),
        };
        outcome != self.negate
    }
}

impl Field {
    fn value_of(self, fmt: &MediaFormat, duration_secs: Option<f64>) -> Option<Actual> {
        match self {
            Self::Id => Some(Actual::Text(fmt.format_id.clone())),
            Self::Ext => Some(Actual::Text(fmt.container.clone())),
            Self::Height => fmt.height.map(|v| Actual::Num(f64::from(v))),
            Self::Width => fmt.width.map(|v| Actual::Num(f64::from(v))),
            Self::Res => resolution(fmt).map(|v| Actual::Num(f64::from(v))),
            Self::Fps => fmt.fps.map(|v| Actual::Num(f64::from(v))),
            Self::Vcodec => Some(Actual::Text(if fmt.has_video {
                fmt.video_codec
                    .clone()
                    .unwrap_or_else(|| "none".to_string())
            } else {
                "none".to_string()
            })),
            Self::Acodec => Some(Actual::Text(if fmt.has_audio {
                fmt.audio_codec
                    .clone()
                    .unwrap_or_else(|| "none".to_string())
            } else {
                "none".to_string()
            })),
            Self::Br => fmt.bitrate_bps.map(|v| Actual::Num(v as f64)),
            Self::Abr => {
                if fmt.is_audio_only() {
                    fmt.bitrate_bps.map(|v| Actual::Num(v as f64))
                } else {
                    None
                }
            }
            Self::Vbr => {
                if fmt.is_video_only() {
                    fmt.bitrate_bps.map(|v| Actual::Num(v as f64))
                } else {
                    None
                }
            }
            Self::Filesize => fmt.content_length.map(|v| Actual::Num(v as f64)),
            Self::Lang => fmt.language.clone().map(Actual::Text),
            Self::Channels => fmt.audio_channels.map(|v| Actual::Num(f64::from(v))),
            Self::Drc => Some(Actual::Bool(fmt.is_drc)),
            Self::Proto => Some(Actual::Text(
                if fmt.is_hls { "m3u8" } else { "https" }.to_string(),
            )),
            Self::Duration => duration_secs.map(Actual::Num),
        }
    }
}

fn compare_actual(actual: &Actual, op: FilterOp, expected: &FilterValue) -> bool {
    match (actual, expected) {
        (Actual::Num(a), FilterValue::Num(b)) => match op {
            FilterOp::Eq => *a == *b,
            FilterOp::Ne => *a != *b,
            FilterOp::Lt => *a < *b,
            FilterOp::Le => *a <= *b,
            FilterOp::Gt => *a > *b,
            FilterOp::Ge => *a >= *b,
            _ => false,
        },
        (Actual::Text(a), FilterValue::Text(b)) => match op {
            FilterOp::Eq => a == b,
            FilterOp::Ne => a != b,
            FilterOp::Lt => a < b,
            FilterOp::Le => a <= b,
            FilterOp::Gt => a > b,
            FilterOp::Ge => a >= b,
            FilterOp::StartsWith => a.starts_with(b.as_str()),
            FilterOp::EndsWith => a.ends_with(b.as_str()),
            FilterOp::Contains => a.contains(b.as_str()),
            FilterOp::IContains => a.to_lowercase().contains(&b.to_lowercase()),
        },
        (Actual::Bool(a), FilterValue::Bool(b)) => match op {
            FilterOp::Eq => a == b,
            FilterOp::Ne => a != b,
            _ => false,
        },
        _ => false,
    }
}

fn resolution(fmt: &MediaFormat) -> Option<u32> {
    match (fmt.width, fmt.height) {
        (Some(w), Some(h)) => Some(w.min(h)),
        (None, Some(h)) => Some(h),
        (Some(_), None) | (None, None) => None,
    }
}

// ---------------------------------------------------------------------------
// Sorting
// ---------------------------------------------------------------------------

fn vcodec_score(codec: Option<&str>) -> Option<f64> {
    let codec = codec?.trim().to_ascii_lowercase();
    if codec.is_empty() {
        return None;
    }
    let score = if codec.starts_with("av01") {
        5.0
    } else if codec.starts_with("vp9.2") || codec.starts_with("vp09") {
        4.0
    } else if codec.starts_with("vp9") {
        3.0
    } else if codec.starts_with("avc1") || codec.starts_with("avc") {
        2.0
    } else {
        1.0
    };
    Some(score)
}

fn acodec_score(codec: Option<&str>) -> Option<f64> {
    let codec = codec?.trim().to_ascii_lowercase();
    if codec.is_empty() {
        return None;
    }
    let score = if codec.starts_with("opus") {
        3.0
    } else if codec.starts_with("mp4a") || codec.starts_with("aac") {
        2.0
    } else {
        1.0
    };
    Some(score)
}

fn compare_option_f64(a: Option<f64>, b: Option<f64>, descending: bool) -> Ordering {
    match (a, b) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            let ord = x.partial_cmp(&y).unwrap_or(Ordering::Equal);
            if descending {
                ord.reverse()
            } else {
                ord
            }
        }
    }
}

fn default_compare(a: &MediaFormat, b: &MediaFormat) -> Ordering {
    // Total strict weak ordering: resolution -> fps -> video codec -> audio codec -> bitrate -> size.
    // Always compare total Option<f64> scores (never gated on `a.has_video && b.has_video`) so
    // mixed video/audio/combined lists can never form an ordering cycle.
    let res_cmp = compare_option_f64(
        resolution(a).map(f64::from),
        resolution(b).map(f64::from),
        true,
    );
    let fps_cmp = compare_option_f64(
        a.fps.filter(|v| v.is_finite()).map(f64::from),
        b.fps.filter(|v| v.is_finite()).map(f64::from),
        true,
    );
    let vcodec_cmp = compare_option_f64(
        a.has_video
            .then(|| vcodec_score(a.video_codec.as_deref()))
            .flatten(),
        b.has_video
            .then(|| vcodec_score(b.video_codec.as_deref()))
            .flatten(),
        true,
    );
    let acodec_cmp = compare_option_f64(
        a.has_audio
            .then(|| acodec_score(a.audio_codec.as_deref()))
            .flatten(),
        b.has_audio
            .then(|| acodec_score(b.audio_codec.as_deref()))
            .flatten(),
        true,
    );
    let br_cmp = compare_option_f64(
        a.bitrate_bps.map(|v| v as f64),
        b.bitrate_bps.map(|v| v as f64),
        true,
    );
    let size_cmp = compare_option_f64(
        a.content_length.map(|v| v as f64),
        b.content_length.map(|v| v as f64),
        true,
    );
    res_cmp
        .then(fps_cmp)
        .then(vcodec_cmp)
        .then(acodec_cmp)
        .then(br_cmp)
        .then(size_cmp)
        .then_with(|| a.format_id.cmp(&b.format_id))
}

enum SortVal {
    Num(f64),
    Str(String),
}

fn compare_with_spec(a: &MediaFormat, b: &MediaFormat, spec: &SortSpec) -> Ordering {
    for key_spec in &spec.keys {
        let ord = compare_key(a, b, key_spec.key, key_spec.ascending);
        if ord != Ordering::Equal {
            return ord;
        }
    }
    Ordering::Equal
}

fn compare_key(a: &MediaFormat, b: &MediaFormat, key: SortKey, ascending: bool) -> Ordering {
    let av = sort_value(a, key);
    let bv = sort_value(b, key);
    match (av, bv) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(av), Some(bv)) => {
            let base = match (av, bv) {
                (SortVal::Num(x), SortVal::Num(y)) => order_f64(x, y),
                (SortVal::Str(x), SortVal::Str(y)) => x.cmp(&y),
                (SortVal::Num(_), SortVal::Str(_)) | (SortVal::Str(_), SortVal::Num(_)) => {
                    Ordering::Equal
                }
            };
            if ascending {
                base
            } else {
                base.reverse()
            }
        }
    }
}

fn order_f64(x: f64, y: f64) -> Ordering {
    // Normalize NaN and -0.0 so ordering is total and deterministic.
    let rank = |v: f64| -> f64 {
        if v.is_nan() {
            f64::NEG_INFINITY
        } else if v == 0.0 {
            0.0
        } else {
            v
        }
    };
    rank(x).partial_cmp(&rank(y)).unwrap_or(Ordering::Equal)
}

fn sort_value(fmt: &MediaFormat, key: SortKey) -> Option<SortVal> {
    match key {
        SortKey::Res => resolution(fmt).map(|v| SortVal::Num(f64::from(v))),
        SortKey::Fps => fmt.fps.map(|v| SortVal::Num(f64::from(v))),
        SortKey::Hdr => Some(SortVal::Num(0.0)),
        SortKey::Vcodec => vcodec_score(fmt.video_codec.as_deref()).map(SortVal::Num),
        SortKey::Acodec => acodec_score(fmt.audio_codec.as_deref()).map(SortVal::Num),
        SortKey::Ext => Some(SortVal::Str(fmt.container.to_ascii_lowercase())),
        SortKey::Filesize => fmt.content_length.map(|v| SortVal::Num(v as f64)),
        SortKey::Br => fmt.bitrate_bps.map(|v| SortVal::Num(v as f64)),
        SortKey::Abr => {
            if fmt.is_audio_only() {
                fmt.bitrate_bps.map(|v| SortVal::Num(v as f64))
            } else {
                None
            }
        }
        SortKey::Vbr => {
            if fmt.is_video_only() {
                fmt.bitrate_bps.map(|v| SortVal::Num(v as f64))
            } else {
                None
            }
        }
        SortKey::Lang => fmt
            .language
            .as_ref()
            .map(|l| SortVal::Str(l.to_ascii_lowercase())),
        SortKey::Quality => Some(SortVal::Num(0.0)),
        SortKey::Proto => Some(SortVal::Str(
            if fmt.is_hls { "m3u8" } else { "https" }.to_string(),
        )),
        SortKey::Id => Some(SortVal::Str(fmt.format_id.clone())),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use mh_types::{FormatProvenance, MediaFormat};
    use std::collections::BTreeMap;

    fn base(
        id: &str,
        container: &str,
        vcodec: Option<&str>,
        acodec: Option<&str>,
        width: Option<u32>,
        height: Option<u32>,
    ) -> MediaFormat {
        MediaFormat {
            format_id: id.to_string(),
            url: format!("https://example.invalid/{id}"),
            container: container.to_string(),
            mime_type: None,
            video_codec: vcodec.map(str::to_string),
            audio_codec: acodec.map(str::to_string),
            width,
            height,
            fps: height.map(|_| 30.0),
            bitrate_bps: Some(500_000),
            audio_sample_rate: None,
            audio_channels: None,
            content_length: Some(1_000_000),
            dynamic_range: None,
            quality_label: None,
            has_video: vcodec.is_some(),
            has_audio: acodec.is_some(),
            is_hls: false,
            language: None,
            audio_track_id: None,
            is_default_audio: false,
            is_drc: false,
            send_cookies: false,
            resume_key: None,
            headers: BTreeMap::new(),
            provenance: FormatProvenance {
                client_name: "test".to_string(),
                client_version: "1".to_string(),
                extracted_at_unix: 0,
                direct_url: true,
                note: None,
            },
        }
    }

    fn youtube_like() -> Vec<MediaFormat> {
        let mut v137 = base(
            "137",
            "mp4",
            Some("avc1.640028"),
            None,
            Some(1920),
            Some(1080),
        );
        v137.bitrate_bps = Some(4_000_000);
        v137.content_length = Some(20_000_000);
        let mut v136 = base(
            "136",
            "mp4",
            Some("avc1.4d401f"),
            None,
            Some(1280),
            Some(720),
        );
        v136.bitrate_bps = Some(2_000_000);
        v136.content_length = Some(10_000_000);
        let mut v248 = base("248", "webm", Some("vp9"), None, Some(1920), Some(1080));
        v248.bitrate_bps = Some(3_000_000);
        v248.content_length = Some(15_000_000);
        let mut a140 = base("140", "m4a", None, Some("mp4a.40.2"), None, None);
        a140.bitrate_bps = Some(128_000);
        let mut a251 = base("251", "webm", None, Some("opus"), None, None);
        a251.bitrate_bps = Some(160_000);
        let mut p18 = base(
            "18",
            "mp4",
            Some("avc1.42001E"),
            Some("mp4a.40.2"),
            Some(640),
            Some(360),
        );
        p18.bitrate_bps = Some(500_000);
        vec![v137, v136, v248, a140, a251, p18]
    }

    fn single_id(sel: Result<FormatSelection, SelectorError>) -> String {
        match sel.expect("selection should succeed") {
            FormatSelection::Single(f) => f.format_id,
            other => panic!("expected single selection, got {other:?}"),
        }
    }

    #[test]
    fn bestvideo_with_height_filter_plus_bestaudio_merges() {
        let formats = youtube_like();
        let sel = select_with_expression(
            &formats,
            "bestvideo[height<=720]+bestaudio/best",
            None,
            None,
        )
        .expect("selection");
        match sel {
            FormatSelection::Merge { video, audio } => {
                assert_eq!(video.format_id, "136");
                assert_eq!(audio.format_id, "251");
            }
            other => panic!("expected merge, got {other:?}"),
        }
    }

    #[test]
    fn falls_back_to_best_combined_when_no_separate_streams() {
        let combined = vec![base(
            "18",
            "mp4",
            Some("avc1.42001E"),
            Some("mp4a.40.2"),
            Some(640),
            Some(360),
        )];
        let sel = select_with_expression(&combined, "bestvideo+bestaudio/best", None, None)
            .expect("fallback selection");
        assert_eq!(single_id(Ok(sel)), "18");
    }

    #[test]
    fn explicit_id_merge_and_extension_filter() {
        let formats = youtube_like();
        match select_with_expression(&formats, "137+140", None, None).expect("id merge") {
            FormatSelection::Merge { video, audio } => {
                assert_eq!(video.format_id, "137");
                assert_eq!(audio.format_id, "140");
            }
            other => panic!("expected merge, got {other:?}"),
        }
        assert_eq!(
            single_id(select_with_expression(
                &formats,
                "best[ext=mp4]",
                None,
                None
            )),
            "18"
        );
    }

    #[test]
    fn filters_support_codec_prefix_negation_and_filesize_units() {
        let mut formats = youtube_like();
        formats[0].fps = Some(60.0);
        assert_eq!(
            single_id(select_with_expression(
                &formats,
                "bestvideo[vcodec^=avc][fps>=60]",
                None,
                None
            )),
            "137"
        );
        let sel = select_with_expression(&formats, "bestvideo[!height>720]", None, None)
            .expect("negated filter");
        match sel {
            FormatSelection::Single(f) => assert_eq!(f.format_id, "136"),
            other => panic!("expected single, got {other:?}"),
        }
        assert_eq!(
            single_id(select_with_expression(
                &formats,
                "bestvideo[height<=720][filesize<15M]",
                None,
                None
            )),
            "136"
        );
        assert!(select_with_expression(&formats, "bestaudio[acodec!=none]", None, None).is_ok());
    }

    #[test]
    fn all_returns_sorted_multiple_and_worstaudio_picks_lowest() {
        let formats = youtube_like();
        match select_with_expression(&formats, "all", None, None).expect("all") {
            FormatSelection::Multiple(items) => assert_eq!(items.len(), 6),
            other => panic!("expected multiple, got {other:?}"),
        }
        assert_eq!(
            single_id(select_with_expression(&formats, "worstaudio", None, None)),
            "140"
        );
        assert_eq!(
            single_id(select_with_expression(&formats, "bestaudio", None, None)),
            "251"
        );
    }

    #[test]
    fn sort_spec_controls_ranking() {
        let formats = youtube_like();
        assert_eq!(
            single_id(select_with_expression(
                &formats,
                "bestvideo",
                Some("res"),
                None
            )),
            "137"
        );
        assert_eq!(
            single_id(select_with_expression(
                &formats,
                "bestvideo",
                Some("+res"),
                None
            )),
            "136"
        );
        assert_eq!(
            single_id(select_with_expression(
                &formats,
                "bestvideo",
                Some("res,fps"),
                None
            )),
            "137"
        );
    }

    #[test]
    fn invalid_selectors_and_sort_keys_return_typed_errors() {
        let formats = youtube_like();
        assert!(matches!(
            select_with_expression(&formats, "", None, None),
            Err(SelectorError::EmptySelector)
        ));
        assert!(matches!(
            select_with_expression(&formats, "bestvideo[", None, None),
            Err(SelectorError::InvalidSyntax(_))
        ));
        assert!(matches!(
            select_with_expression(&formats, "best[unknown=1]", None, None),
            Err(SelectorError::UnknownField(_))
        ));
        assert!(matches!(
            select_with_expression(&formats, "best", Some("bogus"), None),
            Err(SelectorError::InvalidSortKey(_))
        ));
        assert!(matches!(
            select_with_expression(&formats, "id-that-does-not-exist", None, None),
            Err(SelectorError::NoMatch(_))
        ));
    }
}
