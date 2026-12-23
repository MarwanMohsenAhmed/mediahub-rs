//! Event types flowing into the main TUI reducer loop.

use std::path::PathBuf;

use mh_dl::DownloadProgress;
use mh_types::{ExtractResult, FeedPage};

use crate::thumbs::CachedThumb;

/// Messages produced by terminal input, periodic ticks, and background workers.
#[derive(Debug)]
pub enum AppEvent {
    /// Thumbnail finished fetching and decoding (`None` on decode/network failure).
    ThumbLoaded {
        url: String,
        thumb: Option<CachedThumb>,
    },
    /// Search completed for a query (with `append = true` for continuation pages).
    SearchDone {
        query: String,
        append: bool,
        page: FeedPage,
    },
    /// Channel/playlist browse completed (with `append = true` for continuation pages).
    BrowseDone {
        target: String,
        append: bool,
        page: FeedPage,
    },
    /// Single video extraction completed.
    InfoDone { result: Box<ExtractResult> },
    /// Search / browse / info failed with a user-facing message.
    TaskError { title: String, message: String },
    /// Download job started metadata extraction before fetching streams.
    DownloadExtracting { queue_id: u64 },
    /// Live progress update for a queued download.
    DownloadProgress {
        queue_id: u64,
        progress: DownloadProgress,
    },
    /// Download finished successfully.
    DownloadDone {
        queue_id: u64,
        path: PathBuf,
        bytes: u64,
        warnings: Vec<String>,
    },
    /// Download failed with a user-facing message.
    DownloadFailed { queue_id: u64, message: String },
    /// Download was cancelled by the user.
    DownloadCancelled { queue_id: u64 },
}
