//! Pure application state machine for MediaHub-RS TUI.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use mh_dl::{AudioCodecChoice, DownloadPhase, DownloadProgress, MergeFormat};
use mh_types::{ExtractResult, FeedPage, MediaCard, MediaCardKind};
use ratatui::layout::Rect;

use crate::thumbs::{ThumbCache, ThumbMode};

/// Primary navigation tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Search,
    Info,
    Sq,
    Queue,
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 5] = [Tab::Search, Tab::Info, Tab::Sq, Tab::Queue, Tab::Settings];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Search => "1 Search/URL",
            Tab::Info => "2 Info",
            Tab::Sq => "3 SQ",
            Tab::Queue => "4 Queue",
            Tab::Settings => "5 Settings",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Tab::Search => Tab::Info,
            Tab::Info => Tab::Sq,
            Tab::Sq => Tab::Queue,
            Tab::Queue => Tab::Settings,
            Tab::Settings => Tab::Search,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Tab::Search => Tab::Settings,
            Tab::Info => Tab::Search,
            Tab::Sq => Tab::Info,
            Tab::Queue => Tab::Sq,
            Tab::Settings => Tab::Queue,
        }
    }
}

/// Whether keyboard input edits a text box or triggers navigation shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputMode {
    Normal,
    Editing,
}

/// Which mode the Search/Browse tab is currently displaying.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FeedMode {
    Search,
    Browse,
}

/// Search sort order (client-side over loaded cards; bypasses YouTube's broken CAI= sort).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortFilter {
    Relevance,
    Views,
    Newest,
    Duration,
}

impl SortFilter {
    pub fn cycle(self) -> Self {
        match self {
            Self::Relevance => Self::Views,
            Self::Views => Self::Newest,
            Self::Newest => Self::Duration,
            Self::Duration => Self::Relevance,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Views => "views",
            Self::Newest => "newest",
            Self::Duration => "duration",
        }
    }

    pub fn as_option(self) -> Option<String> {
        match self {
            Self::Views => Some("views".to_string()),
            // YouTube 2026 ignores legacy CAI= upload-date sort; use client-side sorting
            // paired with the dedicated `upload_date` server-side filter instead.
            Self::Relevance | Self::Newest | Self::Duration => None,
        }
    }
}

/// Server-side upload-date filter (still enforced by YouTube InnerTube in 2026).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadDateFilter {
    Any,
    Hour,
    Today,
    Week,
    Month,
    Year,
}

impl UploadDateFilter {
    pub fn cycle(self) -> Self {
        match self {
            Self::Any => Self::Hour,
            Self::Hour => Self::Today,
            Self::Today => Self::Week,
            Self::Week => Self::Month,
            Self::Month => Self::Year,
            Self::Year => Self::Any,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Hour => "hour",
            Self::Today => "today",
            Self::Week => "week",
            Self::Month => "month",
            Self::Year => "year",
        }
    }

    pub fn as_option(self) -> Option<String> {
        match self {
            Self::Any => None,
            other => Some(other.label().to_string()),
        }
    }
}

/// Search content-type filter options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypeFilter {
    All,
    Video,
    Channel,
    Playlist,
}

impl TypeFilter {
    pub fn cycle(self) -> Self {
        match self {
            Self::All => Self::Video,
            Self::Video => Self::Channel,
            Self::Channel => Self::Playlist,
            Self::Playlist => Self::All,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Video => "video",
            Self::Channel => "channel",
            Self::Playlist => "playlist",
        }
    }

    pub fn as_option(self) -> Option<String> {
        match self {
            Self::All => None,
            other => Some(other.label().to_string()),
        }
    }
}

/// Search duration filter options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DurationFilter {
    Any,
    Short,
    Medium,
    Long,
}

impl DurationFilter {
    pub fn cycle(self) -> Self {
        match self {
            Self::Any => Self::Short,
            Self::Short => Self::Medium,
            Self::Medium => Self::Long,
            Self::Long => Self::Any,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Short => "short",
            Self::Medium => "medium",
            Self::Long => "long",
        }
    }

    pub fn as_option(self) -> Option<String> {
        match self {
            Self::Any => None,
            other => Some(other.label().to_string()),
        }
    }
}

const MAX_INPUT_UNDO: usize = 50;
const MAX_NAV_HISTORY: usize = 20;
const MAX_QUERY_HISTORY: usize = 30;

/// Snapshot of a Search / Browse view for instant Back/Forward navigation.
#[derive(Debug, Clone)]
pub struct SearchSnapshot {
    pub input: String,
    pub mode: FeedMode,
    pub active_target: Option<String>,
    pub page_title: Option<String>,
    pub sort: SortFilter,
    pub upload_date: UploadDateFilter,
    pub kind: TypeFilter,
    pub duration: DurationFilter,
    pub raw_results: Vec<MediaCard>,
    pub results: Vec<MediaCard>,
    pub selected: usize,
    pub multi_selected: BTreeSet<usize>,
    pub continuation: Option<String>,
}

/// State for the unified Search / URL / Browse tab.
#[derive(Debug, Clone)]
pub struct SearchState {
    pub input: String,
    pub cursor: usize,
    pub mode: FeedMode,
    pub active_target: Option<String>,
    pub page_title: Option<String>,
    pub sort: SortFilter,
    pub upload_date: UploadDateFilter,
    pub kind: TypeFilter,
    pub duration: DurationFilter,
    pub raw_results: Vec<MediaCard>,
    pub results: Vec<MediaCard>,
    pub selected: usize,
    pub multi_selected: BTreeSet<usize>,
    pub continuation: Option<String>,
    pub loading: bool,
    /// Target minimum number of cards to load automatically on a fresh search.
    pub fetch_target: usize,
    pub undo_stack: Vec<(String, usize)>,
    pub redo_stack: Vec<(String, usize)>,
    pub query_history: Vec<String>,
    pub query_history_idx: Option<usize>,
    pub back_stack: Vec<SearchSnapshot>,
    pub forward_stack: Vec<SearchSnapshot>,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            input: String::new(),
            cursor: 0,
            mode: FeedMode::Search,
            active_target: None,
            page_title: None,
            sort: SortFilter::Relevance,
            upload_date: UploadDateFilter::Any,
            kind: TypeFilter::All,
            duration: DurationFilter::Any,
            raw_results: Vec::new(),
            results: Vec::new(),
            selected: 0,
            multi_selected: BTreeSet::new(),
            continuation: None,
            loading: false,
            fetch_target: 20,
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            query_history: Vec::new(),
            query_history_idx: None,
            back_stack: Vec::new(),
            forward_stack: Vec::new(),
        }
    }
}

fn char_to_byte_idx(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

impl SearchState {
    pub fn selected_card(&self) -> Option<&MediaCard> {
        self.results.get(self.selected)
    }

    pub fn move_selection(&mut self, delta: isize) {
        if self.results.is_empty() {
            self.selected = 0;
            return;
        }
        let max = self.results.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, max) as usize;
    }

    pub fn toggle_multi_select(&mut self) {
        if self.selected >= self.results.len() {
            return;
        }
        if !self.multi_selected.remove(&self.selected) {
            self.multi_selected.insert(self.selected);
        }
    }

    pub fn input_char_len(&self) -> usize {
        self.input.chars().count()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn can_go_back(&self) -> bool {
        !self.back_stack.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward_stack.is_empty()
    }

    pub fn has_non_default_filters(&self) -> bool {
        self.sort != SortFilter::Relevance
            || self.upload_date != UploadDateFilter::Any
            || self.kind != TypeFilter::All
            || self.duration != DurationFilter::Any
    }

    pub fn reset_filters(&mut self) -> bool {
        if !self.has_non_default_filters() {
            return false;
        }
        self.sort = SortFilter::Relevance;
        self.upload_date = UploadDateFilter::Any;
        self.kind = TypeFilter::All;
        self.duration = DurationFilter::Any;
        self.apply_sort();
        true
    }

    /// Re-sorts `self.results` from `self.raw_results` according to `self.sort`.
    /// Preserves marked multi-selection by `(kind, id)` identity!
    pub fn apply_sort(&mut self) {
        let marked_ids: BTreeSet<String> = self
            .multi_selected
            .iter()
            .filter_map(|&idx| self.results.get(idx).map(|c| c.id.clone()))
            .collect();
        let selected_id = self.results.get(self.selected).map(|c| c.id.clone());

        let mut sorted = self.raw_results.clone();
        match self.sort {
            SortFilter::Relevance => {}
            SortFilter::Views => {
                sorted.sort_by(|a, b| {
                    let va = a
                        .view_count_text
                        .as_deref()
                        .map(parse_view_count_text)
                        .unwrap_or(0);
                    let vb = b
                        .view_count_text
                        .as_deref()
                        .map(parse_view_count_text)
                        .unwrap_or(0);
                    vb.cmp(&va)
                });
            }
            SortFilter::Newest => {
                sorted.sort_by(|a, b| {
                    let aa = a
                        .subtitle
                        .as_deref()
                        .map(parse_relative_age_secs)
                        .unwrap_or(u64::MAX);
                    let ab = b
                        .subtitle
                        .as_deref()
                        .map(parse_relative_age_secs)
                        .unwrap_or(u64::MAX);
                    aa.cmp(&ab)
                });
            }
            SortFilter::Duration => {
                sorted.sort_by(|a, b| {
                    let da = a
                        .duration_text
                        .as_deref()
                        .map(parse_duration_text)
                        .unwrap_or(0);
                    let db = b
                        .duration_text
                        .as_deref()
                        .map(parse_duration_text)
                        .unwrap_or(0);
                    db.cmp(&da)
                });
            }
        }
        self.results = sorted;
        self.multi_selected = self
            .results
            .iter()
            .enumerate()
            .filter(|(_, c)| marked_ids.contains(&c.id))
            .map(|(i, _)| i)
            .collect();
        if let Some(id) = selected_id {
            if let Some(pos) = self.results.iter().position(|c| c.id == id) {
                self.selected = pos;
                return;
            }
        }
        self.selected = self.selected.min(self.results.len().saturating_sub(1));
    }

    /// Selects all downloadable cards in the current result list (or clears if all already marked).
    pub fn toggle_select_all_downloadable(&mut self) -> usize {
        let downloadable: Vec<usize> = self
            .results
            .iter()
            .enumerate()
            .filter(|(_, c)| AppState::is_downloadable_card(c))
            .map(|(i, _)| i)
            .collect();
        if downloadable.is_empty() {
            return 0;
        }
        let all_marked = downloadable.iter().all(|i| self.multi_selected.contains(i));
        if all_marked {
            self.multi_selected.clear();
            0
        } else {
            self.multi_selected = downloadable.into_iter().collect();
            self.multi_selected.len()
        }
    }

    fn push_undo_snapshot(&mut self) {
        if self
            .undo_stack
            .last()
            .is_some_and(|(prev, cur)| prev == &self.input && *cur == self.cursor)
        {
            return;
        }
        self.undo_stack.push((self.input.clone(), self.cursor));
        if self.undo_stack.len() > MAX_INPUT_UNDO {
            self.undo_stack.remove(0);
        }
        self.redo_stack.clear();
        self.query_history_idx = None;
    }

    pub fn insert_char(&mut self, c: char) {
        if c == '\n' || c == '\r' {
            return;
        }
        self.push_undo_snapshot();
        let byte_idx = char_to_byte_idx(&self.input, self.cursor);
        self.input.insert(byte_idx, c);
        self.cursor += 1;
    }

    pub fn insert_str(&mut self, text: &str) {
        let cleaned: String = text
            .chars()
            .filter(|c| *c != '\n' && *c != '\r' && *c != '\0')
            .collect();
        if cleaned.is_empty() {
            return;
        }
        self.push_undo_snapshot();
        let byte_idx = char_to_byte_idx(&self.input, self.cursor);
        self.input.insert_str(byte_idx, &cleaned);
        self.cursor += cleaned.chars().count();
    }

    pub fn backspace(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.push_undo_snapshot();
        let end = char_to_byte_idx(&self.input, self.cursor);
        let start = char_to_byte_idx(&self.input, self.cursor - 1);
        self.input.replace_range(start..end, "");
        self.cursor -= 1;
    }

    pub fn delete_char(&mut self) {
        let len = self.input_char_len();
        if self.cursor >= len {
            return;
        }
        self.push_undo_snapshot();
        let start = char_to_byte_idx(&self.input, self.cursor);
        let end = char_to_byte_idx(&self.input, self.cursor + 1);
        self.input.replace_range(start..end, "");
    }

    pub fn delete_prev_word(&mut self) {
        if self.cursor == 0 {
            return;
        }
        self.push_undo_snapshot();
        let chars: Vec<char> = self.input.chars().collect();
        let mut new_cur = self.cursor;
        while new_cur > 0 && chars[new_cur - 1].is_whitespace() {
            new_cur -= 1;
        }
        while new_cur > 0 && !chars[new_cur - 1].is_whitespace() {
            new_cur -= 1;
        }
        let start = char_to_byte_idx(&self.input, new_cur);
        let end = char_to_byte_idx(&self.input, self.cursor);
        self.input.replace_range(start..end, "");
        self.cursor = new_cur;
    }

    pub fn clear_input(&mut self) -> bool {
        if self.input.is_empty() {
            return false;
        }
        self.push_undo_snapshot();
        self.input.clear();
        self.cursor = 0;
        true
    }

    pub fn move_cursor_left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn move_cursor_right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.input_char_len());
    }

    pub fn move_cursor_home(&mut self) {
        self.cursor = 0;
    }

    pub fn move_cursor_end(&mut self) {
        self.cursor = self.input_char_len();
    }

    pub fn undo_input(&mut self) -> bool {
        let Some((prev_text, prev_cursor)) = self.undo_stack.pop() else {
            return false;
        };
        self.redo_stack.push((self.input.clone(), self.cursor));
        self.input = prev_text;
        self.cursor = prev_cursor.min(self.input_char_len());
        true
    }

    pub fn redo_input(&mut self) -> bool {
        let Some((next_text, next_cursor)) = self.redo_stack.pop() else {
            return false;
        };
        self.undo_stack.push((self.input.clone(), self.cursor));
        self.input = next_text;
        self.cursor = next_cursor.min(self.input_char_len());
        true
    }

    pub fn record_query(&mut self, query: &str) {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return;
        }
        if let Some(pos) = self.query_history.iter().position(|q| q == trimmed) {
            self.query_history.remove(pos);
        }
        self.query_history.push(trimmed.to_string());
        if self.query_history.len() > MAX_QUERY_HISTORY {
            self.query_history.remove(0);
        }
        self.query_history_idx = None;
    }

    pub fn history_prev(&mut self) -> bool {
        if self.query_history.is_empty() {
            return false;
        }
        let next_idx = match self.query_history_idx {
            None => self.query_history.len() - 1,
            Some(0) => 0,
            Some(i) => i - 1,
        };
        if self.query_history_idx.is_none() {
            self.push_undo_snapshot();
        }
        self.query_history_idx = Some(next_idx);
        self.input = self.query_history[next_idx].clone();
        self.cursor = self.input_char_len();
        true
    }

    pub fn history_next(&mut self) -> bool {
        let Some(idx) = self.query_history_idx else {
            return false;
        };
        if idx + 1 >= self.query_history.len() {
            self.query_history_idx = None;
            self.input.clear();
            self.cursor = 0;
        } else {
            let next_idx = idx + 1;
            self.query_history_idx = Some(next_idx);
            self.input = self.query_history[next_idx].clone();
            self.cursor = self.input_char_len();
        }
        true
    }

    pub fn snapshot(&self) -> SearchSnapshot {
        SearchSnapshot {
            input: self.input.clone(),
            mode: self.mode,
            active_target: self.active_target.clone(),
            page_title: self.page_title.clone(),
            sort: self.sort,
            upload_date: self.upload_date,
            kind: self.kind,
            duration: self.duration,
            raw_results: self.raw_results.clone(),
            results: self.results.clone(),
            selected: self.selected,
            multi_selected: self.multi_selected.clone(),
            continuation: self.continuation.clone(),
        }
    }

    pub fn restore_snapshot(&mut self, snap: SearchSnapshot) {
        self.input = snap.input;
        self.cursor = self.input.chars().count();
        self.mode = snap.mode;
        self.active_target = snap.active_target;
        self.page_title = snap.page_title;
        self.sort = snap.sort;
        self.upload_date = snap.upload_date;
        self.kind = snap.kind;
        self.duration = snap.duration;
        self.raw_results = snap.raw_results;
        self.results = snap.results;
        self.selected = snap.selected.min(self.results.len().saturating_sub(1));
        self.multi_selected = snap.multi_selected;
        self.continuation = snap.continuation;
        self.loading = false;
    }

    pub fn push_nav_history(&mut self) {
        if self.active_target.is_none() && self.results.is_empty() {
            return;
        }
        let snap = self.snapshot();
        self.back_stack.push(snap);
        if self.back_stack.len() > MAX_NAV_HISTORY {
            self.back_stack.remove(0);
        }
        self.forward_stack.clear();
    }

    pub fn go_back(&mut self) -> bool {
        let Some(prev) = self.back_stack.pop() else {
            return false;
        };
        if self.active_target.is_some() || !self.results.is_empty() {
            let cur = self.snapshot();
            self.forward_stack.push(cur);
            if self.forward_stack.len() > MAX_NAV_HISTORY {
                self.forward_stack.remove(0);
            }
        }
        self.restore_snapshot(prev);
        true
    }

    pub fn go_forward(&mut self) -> bool {
        let Some(next) = self.forward_stack.pop() else {
            return false;
        };
        if self.active_target.is_some() || !self.results.is_empty() {
            let cur = self.snapshot();
            self.back_stack.push(cur);
            if self.back_stack.len() > MAX_NAV_HISTORY {
                self.back_stack.remove(0);
            }
        }
        self.restore_snapshot(next);
        true
    }
}

/// State for the Info & Format picker tab.
#[derive(Debug, Clone, Default)]
pub struct InfoState {
    pub result: Option<ExtractResult>,
    pub selected_format: usize,
    pub paired_video_id: Option<String>,
    pub paired_audio_id: Option<String>,
    pub loading: bool,
}

impl InfoState {
    pub fn move_selection(&mut self, delta: isize) {
        let len = self
            .result
            .as_ref()
            .map(|r| r.item.formats.len())
            .unwrap_or(0);
        if len == 0 {
            self.selected_format = 0;
            return;
        }
        let max = len.saturating_sub(1) as isize;
        self.selected_format = (self.selected_format as isize + delta).clamp(0, max) as usize;
    }

    pub fn toggle_pair_selected(&mut self) -> Option<String> {
        let fmt = self
            .result
            .as_ref()?
            .item
            .formats
            .get(self.selected_format)?;
        if fmt.is_video_only() {
            if self.paired_video_id.as_deref() == Some(&fmt.format_id) {
                self.paired_video_id = None;
                Some(format!("Unselected video {}", fmt.format_id))
            } else {
                self.paired_video_id = Some(fmt.format_id.clone());
                Some(format!("Paired video {}", fmt.format_id))
            }
        } else if fmt.is_audio_only() {
            if self.paired_audio_id.as_deref() == Some(&fmt.format_id) {
                self.paired_audio_id = None;
                Some(format!("Unselected audio {}", fmt.format_id))
            } else {
                self.paired_audio_id = Some(fmt.format_id.clone());
                Some(format!("Paired audio {}", fmt.format_id))
            }
        } else {
            self.paired_video_id = Some(fmt.format_id.clone());
            self.paired_audio_id = None;
            Some(format!("Selected progressive {}", fmt.format_id))
        }
    }
}

/// Lifecycle state for a queued download item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueStatus {
    Queued,
    Extracting,
    Downloading,
    Muxing,
    Done,
    Failed,
    Cancelled,
}

impl QueueStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::Queued => "WAIT",
            Self::Extracting => "INFO",
            Self::Downloading => "DL",
            Self::Muxing => "MUX",
            Self::Done => "DONE",
            Self::Failed => "FAIL",
            Self::Cancelled => "STOP",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Extracting | Self::Downloading | Self::Muxing)
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Cancelled)
    }
}

/// Per-stream progress snapshot (keyed by `"video"` / `"audio"` / `"stream"`).
#[derive(Debug, Clone)]
pub struct StreamProgress {
    pub phase: DownloadPhase,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    pub speed_bps: f64,
}

impl StreamProgress {
    pub fn percent(&self) -> Option<f64> {
        let total = self.total_bytes?;
        if total == 0 {
            return None;
        }
        Some(((self.downloaded_bytes as f64 / total as f64) * 100.0).min(100.0))
    }
}

/// What stream selection a download job should request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadSpec {
    pub selector: String,
    pub label: String,
}

/// Execution concurrency mode for the download queue (default: Sequential 1-by-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueExecMode {
    Sequential,
    Parallel2,
    Parallel3,
}

impl QueueExecMode {
    pub fn max_concurrent(self) -> usize {
        match self {
            Self::Sequential => 1,
            Self::Parallel2 => 2,
            Self::Parallel3 => 3,
        }
    }

    pub fn cycle(self) -> Self {
        match self {
            Self::Sequential => Self::Parallel2,
            Self::Parallel2 => Self::Parallel3,
            Self::Parallel3 => Self::Sequential,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Sequential => "1-by-1",
            Self::Parallel2 => "2x parallel",
            Self::Parallel3 => "3x parallel",
        }
    }
}

/// One staged video in the Setup Queue (SQ) supporting multiple format targets per video.
#[derive(Debug, Clone)]
pub struct SetupQueueItem {
    pub media_id: String,
    pub title: String,
    pub url: String,
    pub duration_text: Option<String>,
    pub view_count_text: Option<String>,
    pub formats: Vec<DownloadSpec>,
    pub write_subs: bool,
}

/// One item in the live download queue.
#[derive(Debug, Clone)]
pub struct QueueItem {
    pub id: u64,
    pub media_id: String,
    pub title: String,
    pub url: String,
    pub spec: DownloadSpec,
    pub status: QueueStatus,
    pub streams: BTreeMap<String, StreamProgress>,
    pub output_path: Option<PathBuf>,
    pub bytes: Option<u64>,
    pub error: Option<String>,
    pub warnings: Vec<String>,
    pub snapshot_settings: SettingsSnapshot,
}

impl QueueItem {
    /// Combined completion percentage across tracked streams (`0.0..=100.0`).
    pub fn overall_percent(&self) -> f64 {
        if self.status == QueueStatus::Done {
            return 100.0;
        }
        let mut dl = 0u64;
        let mut total = 0u64;
        for st in self.streams.values() {
            if let Some(t) = st.total_bytes {
                dl = dl.saturating_add(st.downloaded_bytes.min(t));
                total = total.saturating_add(t);
            }
        }
        if total == 0 {
            0.0
        } else {
            ((dl as f64 / total as f64) * 100.0).min(100.0)
        }
    }

    pub fn combined_speed_bps(&self) -> f64 {
        if self.status != QueueStatus::Downloading {
            return 0.0;
        }
        self.streams
            .values()
            .filter(|s| s.percent().unwrap_or(0.0) < 100.0)
            .map(|s| s.speed_bps)
            .sum()
    }
}

/// Immutable copy of user settings captured when a job is enqueued.
#[derive(Debug, Clone)]
pub struct SettingsSnapshot {
    pub output_dir: PathBuf,
    pub merge_format: MergeFormat,
    pub audio_codec: AudioCodecChoice,
    pub audio_lang: Option<String>,
    pub write_subs: bool,
    pub write_auto_subs: bool,
    pub sub_langs: Vec<String>,
    pub sub_format: String,
    pub weak_pc: bool,
    pub concurrency: usize,
    pub rate_limit_bps: Option<u64>,
}

/// Rows in the interactive Settings tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingField {
    OutputDir,
    MergeFormat,
    AudioCodec,
    AudioLang,
    WriteSubs,
    WriteAutoSubs,
    SubLangs,
    SubFormat,
    WeakPc,
    Concurrency,
    RateLimitMbps,
    InitialSearchLimit,
    ArabicShaping,
    ThumbMode,
}

impl SettingField {
    pub const ALL: [SettingField; 14] = [
        Self::OutputDir,
        Self::MergeFormat,
        Self::AudioCodec,
        Self::AudioLang,
        Self::WriteSubs,
        Self::WriteAutoSubs,
        Self::SubLangs,
        Self::SubFormat,
        Self::WeakPc,
        Self::Concurrency,
        Self::RateLimitMbps,
        Self::InitialSearchLimit,
        Self::ArabicShaping,
        Self::ThumbMode,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::OutputDir => "Output directory",
            Self::MergeFormat => "Container format",
            Self::AudioCodec => "Audio codec",
            Self::AudioLang => "Audio language",
            Self::WriteSubs => "Write manual subtitles",
            Self::WriteAutoSubs => "Write auto subtitles",
            Self::SubLangs => "Subtitle languages",
            Self::SubFormat => "Subtitle format",
            Self::WeakPc => "Weak-PC mode",
            Self::Concurrency => "Chunk concurrency",
            Self::RateLimitMbps => "Rate limit (MiB/s)",
            Self::InitialSearchLimit => "Search fetch count",
            Self::ArabicShaping => "Arabic shaping / RTL",
            Self::ThumbMode => "Thumbnail quality",
        }
    }

    pub fn is_text(self) -> bool {
        matches!(self, Self::OutputDir | Self::AudioLang | Self::SubLangs)
    }
}

/// Mutable settings edited in the Settings tab.
#[derive(Debug, Clone)]
pub struct SettingsState {
    pub output_dir: String,
    pub merge_format: MergeFormat,
    pub audio_codec: AudioCodecChoice,
    pub audio_lang: String,
    pub write_subs: bool,
    pub write_auto_subs: bool,
    pub sub_langs: String,
    pub sub_format: String,
    pub weak_pc: bool,
    pub concurrency: usize,
    pub rate_limit_mib_s: u32,
    pub initial_search_limit: usize,
    pub arabic_shaping: bool,
    pub thumb_mode: ThumbMode,
    pub selected: usize,
    pub edit_buffer: String,
}

impl SettingsState {
    pub fn new(output_dir: PathBuf, weak_pc: bool, concurrency: usize) -> Self {
        Self {
            output_dir: output_dir.display().to_string(),
            merge_format: MergeFormat::Auto,
            audio_codec: AudioCodecChoice::Copy,
            audio_lang: String::new(),
            write_subs: false,
            write_auto_subs: false,
            sub_langs: "en".to_string(),
            sub_format: "vtt".to_string(),
            weak_pc,
            concurrency: concurrency.clamp(1, 16),
            rate_limit_mib_s: 0,
            initial_search_limit: 20,
            arabic_shaping: cfg!(windows),
            thumb_mode: ThumbMode::Auto,
            selected: 0,
            edit_buffer: String::new(),
        }
    }

    pub fn selected_field(&self) -> SettingField {
        SettingField::ALL[self.selected.min(SettingField::ALL.len() - 1)]
    }

    pub fn move_selection(&mut self, delta: isize) {
        let max = SettingField::ALL.len().saturating_sub(1) as isize;
        self.selected = (self.selected as isize + delta).clamp(0, max) as usize;
    }

    pub fn adjust_selected(&mut self, delta: isize) {
        match self.selected_field() {
            SettingField::MergeFormat => {
                let variants = [
                    MergeFormat::Auto,
                    MergeFormat::Mp4,
                    MergeFormat::Mkv,
                    MergeFormat::Webm,
                ];
                let idx = variants
                    .iter()
                    .position(|v| *v == self.merge_format)
                    .unwrap_or(0) as isize;
                let next = (idx + delta).rem_euclid(variants.len() as isize) as usize;
                self.merge_format = variants[next];
            }
            SettingField::AudioCodec => {
                let variants = [
                    AudioCodecChoice::Copy,
                    AudioCodecChoice::Opus,
                    AudioCodecChoice::Aac,
                    AudioCodecChoice::Mp3,
                    AudioCodecChoice::Flac,
                ];
                let idx = variants
                    .iter()
                    .position(|v| *v == self.audio_codec)
                    .unwrap_or(0) as isize;
                let next = (idx + delta).rem_euclid(variants.len() as isize) as usize;
                self.audio_codec = variants[next];
            }
            SettingField::WriteSubs => self.write_subs = !self.write_subs,
            SettingField::WriteAutoSubs => self.write_auto_subs = !self.write_auto_subs,
            SettingField::SubFormat => {
                self.sub_format = if self.sub_format == "vtt" {
                    "srt".to_string()
                } else {
                    "vtt".to_string()
                };
            }
            SettingField::WeakPc => self.weak_pc = !self.weak_pc,
            SettingField::Concurrency => {
                self.concurrency = (self.concurrency as isize + delta).clamp(1, 16) as usize;
            }
            SettingField::RateLimitMbps => {
                self.rate_limit_mib_s =
                    (self.rate_limit_mib_s as isize + delta).clamp(0, 200) as u32;
            }
            SettingField::InitialSearchLimit => {
                let cur = self.initial_search_limit as isize;
                self.initial_search_limit = (cur + delta * 20).clamp(20, 100) as usize;
            }
            SettingField::ArabicShaping => {
                self.arabic_shaping = !self.arabic_shaping;
            }
            SettingField::ThumbMode => {
                self.thumb_mode = if delta >= 0 {
                    self.thumb_mode.cycle()
                } else {
                    self.thumb_mode.cycle().cycle().cycle()
                };
            }
            SettingField::OutputDir | SettingField::AudioLang | SettingField::SubLangs => {}
        }
    }

    pub fn begin_edit_text(&mut self) -> bool {
        let field = self.selected_field();
        if !field.is_text() {
            return false;
        }
        self.edit_buffer = match field {
            SettingField::OutputDir => self.output_dir.clone(),
            SettingField::AudioLang => self.audio_lang.clone(),
            SettingField::SubLangs => self.sub_langs.clone(),
            _ => String::new(),
        };
        true
    }

    pub fn commit_edit_text(&mut self) {
        let val = self.edit_buffer.trim().to_string();
        match self.selected_field() {
            SettingField::OutputDir if !val.is_empty() => self.output_dir = val,
            SettingField::AudioLang => self.audio_lang = val,
            SettingField::SubLangs if !val.is_empty() => self.sub_langs = val,
            _ => {}
        }
        self.edit_buffer.clear();
    }

    pub fn snapshot(&self) -> SettingsSnapshot {
        let sub_langs = self
            .sub_langs
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let audio_lang =
            (!self.audio_lang.trim().is_empty()).then(|| self.audio_lang.trim().to_string());
        let rate_limit_bps =
            (self.rate_limit_mib_s > 0).then(|| u64::from(self.rate_limit_mib_s) * 1024 * 1024);
        let concurrency = if self.weak_pc {
            self.concurrency.clamp(1, 2)
        } else {
            self.concurrency.clamp(1, 16)
        };
        SettingsSnapshot {
            output_dir: PathBuf::from(self.output_dir.trim()),
            merge_format: self.merge_format,
            audio_codec: self.audio_codec,
            audio_lang,
            write_subs: self.write_subs,
            write_auto_subs: self.write_auto_subs,
            sub_langs,
            sub_format: self.sub_format.clone(),
            weak_pc: self.weak_pc,
            concurrency,
            rate_limit_bps,
        }
    }
}

/// Modal overlay displayed above the active screen.
#[derive(Debug, Clone)]
pub enum Modal {
    Help,
    Error { title: String, message: String },
}

/// Actions triggered by clicking rendered UI controls (tabs, chips, buttons).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MouseAction {
    SwitchTab(Tab),
    FocusSearchInput,
    SubmitSearch,
    ClearSearchInput,
    UndoSearchInput,
    RedoSearchInput,
    SearchBack,
    SearchForward,
    CycleSearchSort,
    CycleSearchUploadDate,
    CycleSearchKind,
    CycleSearchDuration,
    ResetSearchFilters,
    ToggleSearchPreview,
    SelectAllSearchResults,
    LoadMoreResults,
    AddSearchToSq,
    QueueSearchSelection,
    ClearSearchMarks,
    BackToSearch,
    AddInfoToSq(&'static str),
    EnqueuePreset(&'static str),
    SqAddFormat(&'static str),
    SqRemoveLastFormat,
    SqApplyAll(&'static str),
    SqToggleSubs,
    SqMoveUp,
    SqMoveDown,
    SqInspectSelected,
    SqRemoveSelected,
    SqClear,
    SqCycleMode,
    SqStartQueue,
    QueueRetrySelected,
    QueueCancelOrRemoveSelected,
    QueueClearFinished,
    ToggleHelp,
    Quit,
}

const DOUBLE_CLICK_WINDOW: Duration = Duration::from_millis(450);

/// Cached screen coordinates from the last render pass for mouse click hit-testing.
#[derive(Debug, Clone, Default)]
pub struct LayoutRegions {
    pub buttons: Vec<(Rect, MouseAction)>,
    pub modal_area: Option<Rect>,
    pub list_area: Option<Rect>,
    pub list_row_height: u16,
    pub list_offset: usize,
    /// Slot reserved for a native Sixel thumbnail overlay rendered after `terminal.draw()`.
    pub thumb_slot: Option<(Rect, String)>,
}

impl LayoutRegions {
    pub fn push_button(&mut self, rect: Rect, action: MouseAction) {
        if rect.width > 0 && rect.height > 0 {
            self.buttons.push((rect, action));
        }
    }

    pub fn clear(&mut self) {
        self.buttons.clear();
        self.modal_area = None;
        self.list_area = None;
        self.list_row_height = 1;
        self.list_offset = 0;
        self.thumb_slot = None;
    }

    pub fn button_at(&self, col: u16, row: u16) -> Option<MouseAction> {
        self.buttons
            .iter()
            .rev()
            .find(|(rect, _)| rect_contains(*rect, col, row))
            .map(|(_, action)| *action)
    }
}

pub fn rect_contains(rect: Rect, col: u16, row: u16) -> bool {
    col >= rect.x && col < rect.right() && row >= rect.y && row < rect.bottom()
}

/// Complete TUI application state.
#[derive(Debug)]
pub struct AppState {
    pub tab: Tab,
    pub input_mode: InputMode,
    pub search: SearchState,
    pub info: InfoState,
    pub sq: Vec<SetupQueueItem>,
    pub sq_selected: usize,
    pub exec_mode: QueueExecMode,
    pub queue: Vec<QueueItem>,
    pub queue_selected: usize,
    pub next_queue_id: u64,
    pub settings: SettingsState,
    pub modal: Option<Modal>,
    pub toast: Option<(String, u16)>,
    pub tick: usize,
    /// Remaining ticks for the animated launch splash intro (0 = main UI visible).
    pub intro_ticks_left: usize,
    pub should_quit: bool,
    pub show_search_preview: bool,
    pub thumbs: ThumbCache,
    pub regions: LayoutRegions,
    pub last_list_click: Option<(Instant, Tab, usize)>,
}

impl AppState {
    pub fn new(output_dir: PathBuf, weak_pc: bool, concurrency: usize) -> Self {
        Self {
            tab: Tab::Search,
            input_mode: InputMode::Editing,
            search: SearchState::default(),
            info: InfoState::default(),
            sq: Vec::new(),
            sq_selected: 0,
            exec_mode: QueueExecMode::Sequential,
            queue: Vec::new(),
            queue_selected: 0,
            next_queue_id: 1,
            settings: SettingsState::new(output_dir, weak_pc, concurrency),
            modal: None,
            toast: None,
            tick: 0,
            intro_ticks_left: 0,
            should_quit: false,
            show_search_preview: true,
            thumbs: ThumbCache::default(),
            regions: LayoutRegions::default(),
            last_list_click: None,
        }
    }

    /// Records a left-click on a list row and returns `true` if it completes a double-click.
    pub fn register_list_click(&mut self, tab: Tab, idx: usize) -> bool {
        let now = Instant::now();
        let is_double = self.last_list_click.is_some_and(|(t, prev_tab, prev_idx)| {
            prev_tab == tab && prev_idx == idx && now.duration_since(t) <= DOUBLE_CLICK_WINDOW
        });
        self.last_list_click = if is_double {
            None
        } else {
            Some((now, tab, idx))
        };
        is_double
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), 30));
    }

    pub fn on_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
        if self.intro_ticks_left > 0 {
            self.intro_ticks_left -= 1;
        }
        if let Some((_, ttl)) = self.toast.as_mut() {
            if *ttl == 0 {
                self.toast = None;
            } else {
                *ttl -= 1;
            }
        }
    }

    pub fn active_download_count(&self) -> usize {
        self.queue.iter().filter(|q| q.status.is_active()).count()
    }

    pub fn move_queue_selection(&mut self, delta: isize) {
        if self.queue.is_empty() {
            self.queue_selected = 0;
            return;
        }
        let max = self.queue.len().saturating_sub(1) as isize;
        self.queue_selected = (self.queue_selected as isize + delta).clamp(0, max) as usize;
    }

    pub fn enqueue(
        &mut self,
        media_id: String,
        title: String,
        url: String,
        spec: DownloadSpec,
    ) -> QueueItem {
        let item = QueueItem {
            id: self.next_queue_id,
            media_id,
            title: title.clone(),
            url,
            spec: spec.clone(),
            status: QueueStatus::Queued,
            streams: BTreeMap::new(),
            output_path: None,
            bytes: None,
            error: None,
            warnings: Vec::new(),
            snapshot_settings: self.settings.snapshot(),
        };
        self.next_queue_id += 1;
        self.queue.push(item.clone());
        self.set_toast(format!("Queued: {title} [{}]", spec.label));
        item
    }

    pub fn apply_search_page(&mut self, query: String, append: bool, page: FeedPage) {
        self.search.loading = false;
        if !append {
            let same_query = self.search.mode == FeedMode::Search
                && self.search.active_target.as_deref() == Some(query.as_str());
            if !same_query {
                self.search.push_nav_history();
            }
            self.search.record_query(&query);
            self.search.raw_results = page.items;
            self.search.selected = 0;
            self.search.multi_selected.clear();
        } else {
            let seen: BTreeSet<String> = self
                .search
                .raw_results
                .iter()
                .map(|c| c.id.clone())
                .collect();
            for card in page.items {
                if !seen.contains(&card.id) {
                    self.search.raw_results.push(card);
                }
            }
        }
        self.search.mode = FeedMode::Search;
        self.search.active_target = Some(query);
        self.search.page_title = page.title;
        self.search.continuation = page.continuation;
        self.search.apply_sort();
    }

    pub fn apply_browse_page(&mut self, target: String, append: bool, page: FeedPage) {
        self.search.loading = false;
        if !append {
            let same_target = self.search.mode == FeedMode::Browse
                && self.search.active_target.as_deref() == Some(target.as_str());
            if !same_target {
                self.search.push_nav_history();
            }
            self.search.record_query(&target);
            self.search.raw_results = page.items;
            self.search.selected = 0;
            self.search.multi_selected.clear();
        } else {
            let seen: BTreeSet<String> = self
                .search
                .raw_results
                .iter()
                .map(|c| c.id.clone())
                .collect();
            for card in page.items {
                if !seen.contains(&card.id) {
                    self.search.raw_results.push(card);
                }
            }
        }
        self.search.mode = FeedMode::Browse;
        self.search.active_target = Some(target);
        self.search.page_title = page.title;
        self.search.continuation = page.continuation;
        self.search.apply_sort();
    }

    // ---- Setup Queue (SQ) / Chain Install ----

    pub fn sq_total_jobs(&self) -> usize {
        self.sq.iter().map(|item| item.formats.len()).sum()
    }

    pub fn move_sq_selection(&mut self, delta: isize) {
        if self.sq.is_empty() {
            self.sq_selected = 0;
            return;
        }
        let max = self.sq.len().saturating_sub(1) as isize;
        self.sq_selected = (self.sq_selected as isize + delta).clamp(0, max) as usize;
    }

    pub fn add_to_sq(
        &mut self,
        media_id: String,
        title: String,
        url: String,
        duration_text: Option<String>,
        view_count_text: Option<String>,
        spec: DownloadSpec,
    ) {
        if let Some(existing) = self.sq.iter_mut().find(|i| i.media_id == media_id) {
            if !existing.formats.iter().any(|f| f.selector == spec.selector) {
                existing.formats.push(spec.clone());
                self.set_toast(format!("SQ: added [{}] to {}", spec.label, title));
            } else {
                self.set_toast(format!("SQ: [{}] already on {}", spec.label, title));
            }
            return;
        }
        let item = SetupQueueItem {
            media_id,
            title: title.clone(),
            url,
            duration_text,
            view_count_text,
            formats: vec![spec.clone()],
            write_subs: self.settings.write_subs || self.settings.write_auto_subs,
        };
        self.sq.push(item);
        self.set_toast(format!("SQ: staged {title} [{}]", spec.label));
    }

    pub fn add_format_to_selected_sq(&mut self, spec: DownloadSpec) {
        let Some(item) = self.sq.get_mut(self.sq_selected) else {
            return;
        };
        if !item.formats.iter().any(|f| f.selector == spec.selector) {
            item.formats.push(spec.clone());
            let title = item.title.clone();
            self.set_toast(format!("SQ: added [{}] to {title}", spec.label));
        } else {
            let label = spec.label;
            self.set_toast(format!("SQ: [{label}] already queued for this video"));
        }
    }

    pub fn remove_last_format_selected_sq(&mut self) {
        let Some(item) = self.sq.get_mut(self.sq_selected) else {
            return;
        };
        if item.formats.len() > 1 {
            if let Some(removed) = item.formats.pop() {
                self.set_toast(format!("SQ: removed [{}]", removed.label));
            }
        } else {
            self.set_toast("SQ: each video keeps at least 1 format (press x to remove video)");
        }
    }

    pub fn apply_preset_to_all_sq(&mut self, preset: &str) {
        if self.sq.is_empty() {
            return;
        }
        let spec = DownloadSpec {
            selector: preset.to_string(),
            label: preset.to_string(),
        };
        for item in &mut self.sq {
            item.formats = vec![spec.clone()];
        }
        self.set_toast(format!(
            "SQ: set all {} video(s) to [{preset}]",
            self.sq.len()
        ));
    }

    pub fn toggle_subs_selected_sq(&mut self) {
        if let Some(item) = self.sq.get_mut(self.sq_selected) {
            item.write_subs = !item.write_subs;
            let state_str = if item.write_subs { "on" } else { "off" };
            self.set_toast(format!("SQ: subtitles {state_str} for selected video"));
        }
    }

    pub fn reorder_selected_sq(&mut self, delta: isize) {
        if self.sq.len() < 2 {
            return;
        }
        let cur = self.sq_selected;
        let next = (cur as isize + delta).clamp(0, self.sq.len() as isize - 1) as usize;
        if cur != next {
            self.sq.swap(cur, next);
            self.sq_selected = next;
        }
    }

    pub fn remove_selected_sq(&mut self) {
        if self.sq_selected < self.sq.len() {
            self.sq.remove(self.sq_selected);
            if self.sq_selected >= self.sq.len() {
                self.sq_selected = self.sq.len().saturating_sub(1);
            }
        }
    }

    pub fn clear_sq(&mut self) {
        self.sq.clear();
        self.sq_selected = 0;
        self.set_toast("Cleared Setup Queue");
    }

    /// Moves every staged `(video, format)` pair from SQ into the live Queue as `Queued` jobs
    /// in exact chain order. Returns how many download jobs were queued.
    pub fn drain_sq_to_queue(&mut self) -> usize {
        if self.sq.is_empty() {
            return 0;
        }
        let items = std::mem::take(&mut self.sq);
        self.sq_selected = 0;
        let mut count = 0usize;
        let base_settings = self.settings.snapshot();
        for sq_item in items {
            for spec in sq_item.formats {
                let mut snap = base_settings.clone();
                if sq_item.write_subs && !snap.write_subs && !snap.write_auto_subs {
                    snap.write_subs = true;
                    snap.write_auto_subs = true;
                } else if !sq_item.write_subs {
                    snap.write_subs = false;
                    snap.write_auto_subs = false;
                }
                self.queue.push(QueueItem {
                    id: self.next_queue_id,
                    media_id: sq_item.media_id.clone(),
                    title: sq_item.title.clone(),
                    url: sq_item.url.clone(),
                    spec,
                    status: QueueStatus::Queued,
                    streams: BTreeMap::new(),
                    output_path: None,
                    bytes: None,
                    error: None,
                    warnings: Vec::new(),
                    snapshot_settings: snap,
                });
                self.next_queue_id += 1;
                count += 1;
            }
        }
        self.set_toast(format!(
            "Started {count} job(s) ({})",
            self.exec_mode.label()
        ));
        count
    }

    pub fn apply_info(&mut self, result: ExtractResult) {
        self.info.loading = false;
        self.info.selected_format = 0;
        self.info.paired_video_id = None;
        self.info.paired_audio_id = None;
        self.info.result = Some(result);
        self.tab = Tab::Info;
        self.input_mode = InputMode::Normal;
    }

    pub fn apply_progress(&mut self, queue_id: u64, progress: DownloadProgress) {
        let Some(item) = self.queue.iter_mut().find(|q| q.id == queue_id) else {
            return;
        };
        if item.status == QueueStatus::Cancelled {
            return;
        }
        match progress.phase {
            DownloadPhase::Starting => {
                item.status = QueueStatus::Downloading;
            }
            DownloadPhase::Downloading => {
                item.status = QueueStatus::Downloading;
                // Avoid redundant 100.0% refreshes once a sibling track is already finished.
                let is_done_repeat = progress.percent().is_some_and(|p| p >= 100.0)
                    && item
                        .streams
                        .get(&progress.label)
                        .and_then(StreamProgress::percent)
                        .is_some_and(|p| p >= 100.0);
                if !is_done_repeat {
                    item.streams.insert(
                        progress.label,
                        StreamProgress {
                            phase: progress.phase,
                            downloaded_bytes: progress.downloaded_bytes,
                            total_bytes: progress.total_bytes,
                            speed_bps: progress.speed_bps,
                        },
                    );
                }
            }
            DownloadPhase::Muxing => {
                item.status = QueueStatus::Muxing;
            }
            DownloadPhase::Finished => {
                if let Some(st) = item.streams.get_mut(&progress.label) {
                    st.phase = DownloadPhase::Finished;
                    st.speed_bps = 0.0;
                }
            }
        }
    }

    pub fn apply_download_extracting(&mut self, queue_id: u64) {
        if let Some(item) = self.queue.iter_mut().find(|q| q.id == queue_id) {
            if matches!(item.status, QueueStatus::Queued) {
                item.status = QueueStatus::Extracting;
            }
        }
    }

    pub fn apply_download_done(
        &mut self,
        queue_id: u64,
        path: PathBuf,
        bytes: u64,
        warnings: Vec<String>,
    ) {
        let title = if let Some(item) = self.queue.iter_mut().find(|q| q.id == queue_id) {
            item.status = QueueStatus::Done;
            item.output_path = Some(path);
            item.bytes = Some(bytes);
            item.warnings = warnings;
            item.error = None;
            for st in item.streams.values_mut() {
                st.speed_bps = 0.0;
                if let Some(t) = st.total_bytes {
                    st.downloaded_bytes = t;
                }
            }
            Some(item.title.clone())
        } else {
            None
        };
        if let Some(title) = title {
            self.set_toast(format!("Finished: {title}"));
        }
    }

    pub fn apply_download_failed(&mut self, queue_id: u64, message: String) {
        if let Some(item) = self.queue.iter_mut().find(|q| q.id == queue_id) {
            item.status = QueueStatus::Failed;
            item.error = Some(message);
        }
    }

    pub fn apply_download_cancelled(&mut self, queue_id: u64) {
        if let Some(item) = self.queue.iter_mut().find(|q| q.id == queue_id) {
            item.status = QueueStatus::Cancelled;
            item.error = Some("cancelled by user".to_string());
        }
    }

    pub fn clear_finished_queue(&mut self) {
        self.queue.retain(|q| !q.status.is_finished());
        if self.queue_selected >= self.queue.len() {
            self.queue_selected = self.queue.len().saturating_sub(1);
        }
    }

    pub fn selected_download_spec(&self) -> DownloadSpec {
        match (
            self.info.paired_video_id.as_deref(),
            self.info.paired_audio_id.as_deref(),
        ) {
            (Some(v), Some(a)) => DownloadSpec {
                selector: format!("{v}+{a}"),
                label: format!("{v}+{a}"),
            },
            (Some(v), None) => DownloadSpec {
                selector: v.to_string(),
                label: v.to_string(),
            },
            (None, Some(a)) => DownloadSpec {
                selector: a.to_string(),
                label: a.to_string(),
            },
            (None, None) => DownloadSpec {
                selector: "best".to_string(),
                label: "best".to_string(),
            },
        }
    }

    pub fn is_downloadable_card(card: &MediaCard) -> bool {
        matches!(card.kind, MediaCardKind::Video | MediaCardKind::Live)
    }
}

/// Classifies free-form text typed into the Search/URL bar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputIntent {
    Search(String),
    ExtractVideo(String),
    Browse(String),
}

pub fn classify_input(raw: &str) -> Option<InputIntent> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_space = trimmed.chars().any(char::is_whitespace);
    if !has_space {
        let lower = trimmed.to_ascii_lowercase();
        let is_browse_path = lower.contains("/@")
            || lower.contains("/channel/")
            || lower.contains("/playlist")
            || lower.contains("/c/")
            || lower.contains("/user/");
        let is_bare_browse_id = (trimmed.starts_with("UC")
            || trimmed.starts_with("PL")
            || trimmed.starts_with("UU")
            || trimmed.starts_with("OL"))
            && trimmed.len() >= 10
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if (is_browse_path && !lower.contains("watch?")) || is_bare_browse_id {
            return Some(InputIntent::Browse(trimmed.to_string()));
        }
        let is_video_url = lower.starts_with("http://")
            || lower.starts_with("https://")
            || lower.starts_with("youtube.com/")
            || lower.starts_with("www.youtube.com/")
            || lower.starts_with("youtu.be/");
        let is_bare_video_id = trimmed.len() == 11
            && trimmed
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if is_video_url || is_bare_video_id {
            return Some(InputIntent::ExtractVideo(trimmed.to_string()));
        }
    }
    Some(InputIntent::Search(trimmed.to_string()))
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.1} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

pub fn format_duration(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m}:{s:02}")
    }
}

pub fn format_compact_count(n: u64) -> String {
    if n >= 1_000_000_000 {
        format!("{:.1}B", n as f64 / 1_000_000_000.0)
    } else if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1_000_000.0)
    } else if n >= 1_000 {
        format!("{:.1}K", n as f64 / 1_000.0)
    } else {
        n.to_string()
    }
}

/// Parses human view-count strings like `"1.2M views"`, `"45K"`, `"1,234 views"`.
pub fn parse_view_count_text(raw: &str) -> u64 {
    let lower = raw.trim().to_ascii_lowercase();
    let Some(token) = lower
        .split_whitespace()
        .find(|w| w.chars().any(|c| c.is_ascii_digit()))
    else {
        return 0;
    };
    let cleaned = token.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != ',');
    if cleaned.is_empty() {
        return 0;
    }
    let last = cleaned.chars().last().unwrap_or('0');
    let (num_str, mult) = match last {
        'k' => (&cleaned[..cleaned.len() - 1], 1_000.0),
        'm' => (&cleaned[..cleaned.len() - 1], 1_000_000.0),
        'b' => (&cleaned[..cleaned.len() - 1], 1_000_000_000.0),
        _ => (cleaned, 1.0),
    };
    let Ok(val) = num_str.replace(',', "").parse::<f64>() else {
        return 0;
    };
    if !val.is_finite() || val < 0.0 {
        return 0;
    }
    (val * mult).round() as u64
}

/// Parses `"MM:SS"` or `"H:MM:SS"` duration strings into total seconds.
pub fn parse_duration_text(raw: &str) -> u64 {
    let parts: Vec<u64> = raw
        .trim()
        .split(':')
        .filter_map(|p| p.trim().parse::<u64>().ok())
        .collect();
    match parts.as_slice() {
        [h, m, s] => h * 3600 + m * 60 + s,
        [m, s] => m * 60 + s,
        [s] => *s,
        _ => 0,
    }
}

/// Parses relative publish age like `"2 hours ago"`, `"3 days ago"`, `"1 year ago"` into seconds.
pub fn parse_relative_age_secs(raw: &str) -> u64 {
    let lower = raw.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    for pair in tokens.windows(2) {
        if let Ok(n) = pair[0].parse::<u64>() {
            let unit = pair[1];
            let mult = if unit.starts_with("sec") {
                1
            } else if unit.starts_with("min") {
                60
            } else if unit.starts_with("hour") || unit.starts_with("hr") {
                3_600
            } else if unit.starts_with("day") {
                86_400
            } else if unit.starts_with("week") || unit.starts_with("wk") {
                7 * 86_400
            } else if unit.starts_with("month") || unit.starts_with("mo") {
                30 * 86_400
            } else if unit.starts_with("year") || unit.starts_with("yr") {
                365 * 86_400
            } else {
                continue;
            };
            return n.saturating_mul(mult);
        }
    }
    u64::MAX
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_card(id: &str, kind: MediaCardKind) -> MediaCard {
        MediaCard {
            id: id.to_string(),
            plugin_id: "youtube".to_string(),
            kind,
            url: format!("https://www.youtube.com/watch?v={id}"),
            title: format!("Title {id}"),
            subtitle: None,
            channel_name: Some("Chan".to_string()),
            duration_text: Some("1:23".to_string()),
            view_count_text: Some("1K views".to_string()),
            thumbnails: Vec::new(),
        }
    }

    #[test]
    fn classifies_search_video_and_browse_inputs() {
        assert_eq!(
            classify_input("rust tutorial"),
            Some(InputIntent::Search("rust tutorial".to_string()))
        );
        assert_eq!(
            classify_input("-H0R6mmfA80"),
            Some(InputIntent::ExtractVideo("-H0R6mmfA80".to_string()))
        );
        assert_eq!(
            classify_input("https://www.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(InputIntent::ExtractVideo(
                "https://www.youtube.com/watch?v=dQw4w9WgXcQ".to_string()
            ))
        );
        assert_eq!(
            classify_input("https://www.youtube.com/@BlenderFoundation"),
            Some(InputIntent::Browse(
                "https://www.youtube.com/@BlenderFoundation".to_string()
            ))
        );
        assert_eq!(
            classify_input("PL1234567890"),
            Some(InputIntent::Browse("PL1234567890".to_string()))
        );
        assert_eq!(classify_input("   "), None);
    }

    #[test]
    fn search_selection_and_multi_select_work() {
        let mut state = AppState::new(PathBuf::from("."), false, 4);
        state.apply_search_page(
            "q".to_string(),
            false,
            FeedPage {
                title: None,
                items: vec![
                    sample_card("a", MediaCardKind::Video),
                    sample_card("b", MediaCardKind::Video),
                ],
                continuation: Some("tok".to_string()),
            },
        );
        assert_eq!(state.search.results.len(), 2);
        state.search.toggle_multi_select();
        assert!(state.search.multi_selected.contains(&0));
        state.search.move_selection(5);
        assert_eq!(state.search.selected, 1);
        state.search.toggle_multi_select();
        assert_eq!(state.search.multi_selected.len(), 2);
    }

    #[test]
    fn queue_lifecycle_dedupes_100_percent_and_tracks_completion() {
        let mut state = AppState::new(PathBuf::from("."), false, 4);
        let item = state.enqueue(
            "vid1".to_string(),
            "Video 1".to_string(),
            "https://www.youtube.com/watch?v=vid1".to_string(),
            DownloadSpec {
                selector: "best".to_string(),
                label: "best".to_string(),
            },
        );
        let prog = DownloadProgress {
            label: "video".to_string(),
            phase: DownloadPhase::Downloading,
            downloaded_bytes: 1000,
            total_bytes: Some(1000),
            speed_bps: 500.0,
        };
        state.apply_progress(item.id, prog.clone());
        // Duplicate 100% update with different speed should be ignored.
        let mut dup = prog;
        dup.speed_bps = 999.0;
        state.apply_progress(item.id, dup);
        assert_eq!(
            state.queue[0].streams["video"].speed_bps, 500.0,
            "duplicate 100% ticker update must not overwrite"
        );
        assert_eq!(state.queue[0].combined_speed_bps(), 0.0);
        state.apply_download_done(item.id, PathBuf::from("out.mkv"), 1000, vec![]);
        assert_eq!(state.queue[0].status, QueueStatus::Done);
        assert_eq!(state.queue[0].overall_percent(), 100.0);
        state.clear_finished_queue();
        assert!(state.queue.is_empty());
    }

    #[test]
    fn settings_cycle_and_weak_pc_caps_concurrency() {
        let mut s = SettingsState::new(PathBuf::from("downloads"), true, 8);
        assert_eq!(s.snapshot().concurrency, 2);
        s.selected = 1; // MergeFormat
        s.adjust_selected(1);
        assert_eq!(s.merge_format, MergeFormat::Mp4);
        s.selected = 4; // WriteSubs
        s.adjust_selected(1);
        assert!(s.write_subs);
    }

    #[test]
    fn search_cursor_undo_redo_and_word_delete_handle_unicode() {
        let mut s = SearchState::default();
        s.insert_str("سلام rust");
        assert_eq!(s.cursor, 9);
        s.delete_prev_word();
        assert_eq!(s.input, "سلام ");
        assert!(s.undo_input());
        assert_eq!(s.input, "سلام rust");
        assert!(s.redo_input());
        assert_eq!(s.input, "سلام ");
        assert!(s.clear_input());
        assert_eq!(s.input, "");
        assert!(s.undo_input());
        assert_eq!(s.input, "سلام ");
        s.move_cursor_home();
        s.insert_char('!');
        assert_eq!(s.input, "!سلام ");
        s.move_cursor_right();
        s.delete_char();
        assert_eq!(s.input, "!سام ");
    }

    #[test]
    fn search_history_back_forward_and_filter_reset_work() {
        let mut state = AppState::new(PathBuf::from("."), false, 4);
        state.apply_search_page(
            "first".to_string(),
            false,
            FeedPage {
                title: None,
                items: vec![sample_card("aaa", MediaCardKind::Video)],
                continuation: None,
            },
        );
        state.search.sort = SortFilter::Views;
        state.apply_search_page(
            "second".to_string(),
            false,
            FeedPage {
                title: None,
                items: vec![sample_card("bbb", MediaCardKind::Video)],
                continuation: None,
            },
        );
        assert!(state.search.can_go_back());
        assert!(state.search.go_back());
        assert_eq!(state.search.active_target.as_deref(), Some("first"));
        assert!(state.search.can_go_forward());
        assert!(state.search.go_forward());
        assert_eq!(state.search.active_target.as_deref(), Some("second"));
        assert!(state.search.has_non_default_filters());
        assert!(state.search.reset_filters());
        assert!(!state.search.has_non_default_filters());

        // Query recall via Up/Down.
        assert!(state.search.history_prev());
        assert_eq!(state.search.input, "second");
        assert!(state.search.history_prev());
        assert_eq!(state.search.input, "first");
        assert!(state.search.history_next());
        assert_eq!(state.search.input, "second");
        assert!(state.search.history_next());
        assert_eq!(state.search.input, "");
    }

    #[test]
    fn sort_parsers_and_client_side_sort_work() {
        assert_eq!(parse_view_count_text("1.2M views"), 1_200_000);
        assert_eq!(parse_view_count_text("45,678 views"), 45_678);
        assert_eq!(parse_duration_text("1:02:03"), 3723);
        assert_eq!(parse_duration_text("04:12"), 252);
        assert!(parse_relative_age_secs("2 hours ago") < parse_relative_age_secs("3 days ago"));
        assert!(parse_relative_age_secs("3 days ago") < parse_relative_age_secs("1 year ago"));

        let mut c1 = sample_card("low", MediaCardKind::Video);
        c1.view_count_text = Some("500 views".to_string());
        let mut c2 = sample_card("high", MediaCardKind::Video);
        c2.view_count_text = Some("2.4M views".to_string());
        let mut state = AppState::new(PathBuf::from("."), false, 4);
        state.apply_search_page(
            "test".to_string(),
            false,
            FeedPage {
                title: None,
                items: vec![c1, c2],
                continuation: None,
            },
        );
        state.search.selected = 0; // "low"
        state.search.toggle_multi_select();
        let mut c3 = sample_card("mid", MediaCardKind::Video);
        c3.view_count_text = Some("50K views".to_string());
        state.apply_search_page(
            "test".to_string(),
            true,
            FeedPage {
                title: None,
                items: vec![c3],
                continuation: Some("NEXT".to_string()),
            },
        );
        assert_eq!(state.search.results.len(), 3);
        state.search.sort = SortFilter::Views;
        state.search.apply_sort();
        assert_eq!(state.search.results.len(), 3);
        assert_eq!(state.search.results[0].id, "high");
        assert_eq!(state.search.results[1].id, "mid");
        assert_eq!(state.search.results[2].id, "low");
        // Marked selection must follow "low" to its new sorted index (2).
        assert!(state.search.multi_selected.contains(&2));
        assert_eq!(state.search.multi_selected.len(), 1);

        // InitialSearchLimit cycles 20..=100 in steps of 20.
        state.settings.selected = 11; // InitialSearchLimit
        assert_eq!(state.settings.initial_search_limit, 20);
        state.settings.adjust_selected(1);
        assert_eq!(state.settings.initial_search_limit, 40);
        state.settings.adjust_selected(-2);
        assert_eq!(state.settings.initial_search_limit, 20);
    }

    #[test]
    fn sq_supports_multi_format_reorder_and_sequential_drain() {
        let mut state = AppState::new(PathBuf::from("downloads"), false, 4);
        state.add_to_sq(
            "vid1".to_string(),
            "Video 1".to_string(),
            "https://www.youtube.com/watch?v=vid1".to_string(),
            Some("1:00".to_string()),
            Some("1K views".to_string()),
            DownloadSpec {
                selector: "1080p".to_string(),
                label: "1080p".to_string(),
            },
        );
        state.add_to_sq(
            "vid1".to_string(),
            "Video 1".to_string(),
            "https://www.youtube.com/watch?v=vid1".to_string(),
            Some("1:00".to_string()),
            Some("1K views".to_string()),
            DownloadSpec {
                selector: "audio".to_string(),
                label: "audio".to_string(),
            },
        );
        state.add_to_sq(
            "vid2".to_string(),
            "Video 2".to_string(),
            "https://www.youtube.com/watch?v=vid2".to_string(),
            Some("2:00".to_string()),
            Some("2K views".to_string()),
            DownloadSpec {
                selector: "720p".to_string(),
                label: "720p".to_string(),
            },
        );
        assert_eq!(state.sq.len(), 2);
        assert_eq!(state.sq_total_jobs(), 3);
        state.sq_selected = 1;
        state.reorder_selected_sq(-1);
        assert_eq!(state.sq[0].media_id, "vid2");
        assert_eq!(state.drain_sq_to_queue(), 3);
        assert!(state.sq.is_empty());
        assert_eq!(state.queue.len(), 3);
        assert_eq!(state.queue[0].media_id, "vid2");
        assert_eq!(state.queue[1].spec.label, "1080p");
        assert_eq!(state.queue[2].spec.label, "audio");
    }
}
