//! Pure application state machine for MediaHub-RS TUI.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use mh_dl::{AudioCodecChoice, DownloadPhase, DownloadProgress, MergeFormat};
use mh_types::{ExtractResult, FeedPage, MediaCard, MediaCardKind};
use ratatui::layout::Rect;

/// Primary navigation tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Search,
    Info,
    Queue,
    Settings,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Search, Tab::Info, Tab::Queue, Tab::Settings];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Search => "1 Search/URL",
            Tab::Info => "2 Info/Formats",
            Tab::Queue => "3 Queue",
            Tab::Settings => "4 Settings",
        }
    }

    pub fn next(self) -> Self {
        match self {
            Tab::Search => Tab::Info,
            Tab::Info => Tab::Queue,
            Tab::Queue => Tab::Settings,
            Tab::Settings => Tab::Search,
        }
    }

    pub fn prev(self) -> Self {
        match self {
            Tab::Search => Tab::Settings,
            Tab::Info => Tab::Search,
            Tab::Queue => Tab::Info,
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

/// Search sort filter options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortFilter {
    Relevance,
    Date,
    Views,
    Rating,
}

impl SortFilter {
    pub fn cycle(self) -> Self {
        match self {
            Self::Relevance => Self::Date,
            Self::Date => Self::Views,
            Self::Views => Self::Rating,
            Self::Rating => Self::Relevance,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Relevance => "relevance",
            Self::Date => "date",
            Self::Views => "views",
            Self::Rating => "rating",
        }
    }

    pub fn as_option(self) -> Option<String> {
        match self {
            Self::Relevance => None,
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

/// State for the unified Search / URL / Browse tab.
#[derive(Debug, Clone)]
pub struct SearchState {
    pub input: String,
    pub mode: FeedMode,
    pub active_target: Option<String>,
    pub page_title: Option<String>,
    pub sort: SortFilter,
    pub kind: TypeFilter,
    pub duration: DurationFilter,
    pub results: Vec<MediaCard>,
    pub selected: usize,
    pub multi_selected: BTreeSet<usize>,
    pub continuation: Option<String>,
    pub loading: bool,
}

impl Default for SearchState {
    fn default() -> Self {
        Self {
            input: String::new(),
            mode: FeedMode::Search,
            active_target: None,
            page_title: None,
            sort: SortFilter::Relevance,
            kind: TypeFilter::All,
            duration: DurationFilter::Any,
            results: Vec::new(),
            selected: 0,
            multi_selected: BTreeSet::new(),
            continuation: None,
            loading: false,
        }
    }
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
#[derive(Debug, Clone)]
pub struct DownloadSpec {
    pub selector: String,
    pub label: String,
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
}

impl SettingField {
    pub const ALL: [SettingField; 11] = [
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

/// Cached screen coordinates from the last render pass for mouse click hit-testing.
#[derive(Debug, Clone, Default)]
pub struct LayoutRegions {
    pub tab_rects: Vec<(Tab, Rect)>,
    pub list_area: Option<Rect>,
    pub list_row_height: u16,
    pub list_offset: usize,
}

/// Complete TUI application state.
#[derive(Debug)]
pub struct AppState {
    pub tab: Tab,
    pub input_mode: InputMode,
    pub search: SearchState,
    pub info: InfoState,
    pub queue: Vec<QueueItem>,
    pub queue_selected: usize,
    pub next_queue_id: u64,
    pub settings: SettingsState,
    pub modal: Option<Modal>,
    pub toast: Option<(String, u16)>,
    pub tick: usize,
    pub should_quit: bool,
    pub regions: LayoutRegions,
}

impl AppState {
    pub fn new(output_dir: PathBuf, weak_pc: bool, concurrency: usize) -> Self {
        Self {
            tab: Tab::Search,
            input_mode: InputMode::Editing,
            search: SearchState::default(),
            info: InfoState::default(),
            queue: Vec::new(),
            queue_selected: 0,
            next_queue_id: 1,
            settings: SettingsState::new(output_dir, weak_pc, concurrency),
            modal: None,
            toast: None,
            tick: 0,
            should_quit: false,
            regions: LayoutRegions::default(),
        }
    }

    pub fn set_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), 30));
    }

    pub fn on_tick(&mut self) {
        self.tick = self.tick.wrapping_add(1);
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
        self.search.mode = FeedMode::Search;
        self.search.active_target = Some(query);
        self.search.page_title = page.title;
        self.search.continuation = page.continuation;
        if append {
            self.search.results.extend(page.items);
        } else {
            self.search.results = page.items;
            self.search.selected = 0;
            self.search.multi_selected.clear();
        }
    }

    pub fn apply_browse_page(&mut self, target: String, append: bool, page: FeedPage) {
        self.search.loading = false;
        self.search.mode = FeedMode::Browse;
        self.search.active_target = Some(target);
        self.search.page_title = page.title;
        self.search.continuation = page.continuation;
        if append {
            self.search.results.extend(page.items);
        } else {
            self.search.results = page.items;
            self.search.selected = 0;
            self.search.multi_selected.clear();
        }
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
}
