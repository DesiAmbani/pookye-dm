//! Segmented, multi-connection HTTP download engine.
//!
//! A job is split into byte ranges that are fetched in parallel, each range
//! written straight into its offset in one preallocated file. A worker that runs
//! out of ranges takes over part of the slowest one left. Progress is kept in
//! atomics so the UI can read it without locking the workers.
//!
//! A manager also owns the queue: only `max_concurrent` jobs download at once,
//! and every worker passes its bytes through one shared rate limiter so a
//! system-wide speed cap applies to all connections.

pub mod adapters;
pub mod convert;
mod download;
mod epub;
mod manager;
mod resume;
mod share;
#[cfg(test)]
mod stress;
#[cfg(test)]
pub(crate) mod testsite;
pub mod tools;
pub mod torrent;
mod video;

pub use adapters::Adapter;
pub use download::{probe, proxy_is_valid, ProbeInfo};
pub use manager::{Job, Manager};
pub use video::{
    estimate, is_video_url, read_page, AudioKind, PlaylistEntry, Subtitle, SubtitleChoice,
    VideoChoice, VideoPage,
};
#[cfg(test)]
pub use video::{Playlist, VideoQuality};

use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub const USER_AGENT_VALUE: &str = concat!(
    "PookyeDM/",
    env!("CARGO_PKG_VERSION"),
    " (+https://github.com/DesiAmbani/pookye-dm)"
);

pub(crate) const CHUNK: usize = 64 * 1024;
pub(crate) const MAX_RETRIES: u32 = 6;
pub(crate) const MIN_SEGMENT: u64 = 256 * 1024;
/// How long the site may keep a worker waiting before others take over its range.
pub(crate) const STALLED_MS: u64 = 3000;
/// How long a failed request waits before the next one, times the failures so far.
pub(crate) const RETRY_STEP: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 400 });
/// How often a paused download reads one `CHUNK` from a site that cannot resume.
/// Sites commonly hang up after 60 silent seconds, and one can only write again once
/// about a third of its send buffer has drained: at this pace, 13 seconds at most.
pub(crate) const HOLD_EVERY: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 500 });

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Queued,
    Downloading,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Status::Queued => "Queued",
            Status::Downloading => "Downloading",
            Status::Paused => "Paused",
            Status::Completed => "Complete",
            Status::Failed => "Failed",
            Status::Cancelled => "Cancelled",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Status::Queued | Status::Downloading | Status::Paused)
    }

    pub fn is_finished(self) -> bool {
        matches!(self, Status::Completed | Status::Failed | Status::Cancelled)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Category {
    Videos,
    Music,
    Documents,
    Programs,
    Archives,
    Other,
}

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Category::Videos => "Videos",
            Category::Music => "Music",
            Category::Documents => "Documents",
            Category::Programs => "Programs",
            Category::Archives => "Archives",
            Category::Other => "Other",
        }
    }

    pub fn of(name: &str) -> Self {
        let ext = name
            .rsplit_once('.')
            .map(|(_, ext)| ext.to_ascii_lowercase())
            .unwrap_or_default();
        match ext.as_str() {
            "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "flv" | "wmv" | "mpg" | "mpeg"
            | "ts" | "m2ts" => Category::Videos,
            "mp3" | "m4a" | "flac" | "wav" | "ogg" | "opus" | "aac" | "wma" => Category::Music,
            "pdf" | "doc" | "docx" | "txt" | "md" | "epub" | "rtf" | "odt" | "xls" | "xlsx"
            | "ppt" | "pptx" | "csv" => Category::Documents,
            "exe" | "msi" | "apk" | "dmg" | "pkg" | "deb" | "rpm" | "appimage" | "bat" | "sh" => {
                Category::Programs
            }
            "zip" | "rar" | "7z" | "tar" | "gz" | "bz2" | "xz" | "zst" | "iso" => {
                Category::Archives
            }
            _ => Category::Other,
        }
    }
}

/// Browser context handed over with a download: its cookies, referer and agent.
///
/// Sites that only serve a file to a signed-in session need the cookies the
/// browser already holds; passing the referer and agent too keeps hotlink
/// protection and server-side checks happy.
#[derive(Clone, Debug, Default)]
pub struct RequestContext {
    pub cookies: Option<String>,
    pub referer: Option<String>,
    pub user_agent: Option<String>,
    /// The yt-dlp format selector a video page was asked for, if chosen.
    pub format: Option<String>,
    /// What to take from a video page; goes before `format`.
    pub video: Option<VideoChoice>,
    /// The torrent this job fetches, and the files to take from it.
    pub torrent: Option<torrent::TorrentChoice>,
}

/// One byte range of a job. `done` counts bytes written inside the range.
pub struct Segment {
    pub start: u64,
    /// Bytes in the range, `u64::MAX` when unbounded. It shrinks when another worker
    /// takes over the rest, and drops to `done` when an unbounded range ends.
    pub length: AtomicU64,
    pub done: AtomicU64,
    pub unbounded: bool,
    /// Which selected network carries this range; 0 when there is only one.
    pub network: AtomicUsize,
    /// Held while bytes are written and while the range is split, so the two never
    /// overlap. Never take the list of ranges while holding it. Holds the file while a
    /// worker writes to it, so others can close it when that worker is stuck.
    pub(crate) edge: Mutex<Option<File>>,
    /// A worker is on this range. Only that worker writes in it.
    pub(crate) busy: AtomicBool,
    /// Bytes per second lately; 0 while unknown.
    pub(crate) rate: AtomicU64,
    /// When the worker began waiting for the site, in ms since the job began; 0 when
    /// it is not waiting.
    pub(crate) waiting: AtomicU64,
    /// How many ms of waiting make it stalled.
    pub(crate) patience: u64,
}

impl Segment {
    pub(crate) fn from_plan(plan: &SegmentPlan) -> Self {
        let length = if plan.unbounded {
            u64::MAX
        } else {
            plan.end.saturating_sub(plan.start).saturating_add(1)
        };
        Self {
            start: plan.start,
            length: AtomicU64::new(length),
            done: AtomicU64::new(plan.done),
            unbounded: plan.unbounded,
            network: AtomicUsize::new(plan.network),
            edge: Mutex::new(None),
            busy: AtomicBool::new(false),
            rate: AtomicU64::new(0),
            waiting: AtomicU64::new(0),
            patience: STALLED_MS,
        }
    }

    pub fn length(&self) -> u64 {
        self.length.load(Ordering::Relaxed)
    }

    /// Bytes still to fetch.
    pub(crate) fn left(&self) -> u64 {
        self.length().saturating_sub(self.done.load(Ordering::Relaxed))
    }
}

/// One byte range as it is remembered between runs: where it starts and ends,
/// and how many of its bytes had landed when the queue was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SegmentPlan {
    pub start: u64,
    pub end: u64,
    pub done: u64,
    pub network: usize,
    pub unbounded: bool,
}

/// What an interrupted job needs to carry on: the file it was writing, the size
/// it expects, and the ranges with the bytes they already hold.
pub struct ResumePlan {
    pub name: String,
    pub total: u64,
    pub segments: Vec<SegmentPlan>,
}

/// Everything the workers share with the UI.
pub struct Progress {
    pub total: AtomicU64,
    pub bytes: AtomicU64,
    pub cancel: AtomicBool,
    pub pause: AtomicBool,
    pub finished: AtomicBool,
    pub outcome: Mutex<Option<Result<(), String>>>,
    pub segments: Mutex<Vec<std::sync::Arc<Segment>>>,
    pub ranges: AtomicBool,
    /// A torrent's: people connected, and bytes per second shared with them.
    pub people: AtomicU32,
    pub sharing: AtomicU64,
}

impl Progress {
    pub(crate) fn new() -> Self {
        Self {
            total: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            cancel: AtomicBool::new(false),
            pause: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            outcome: Mutex::new(None),
            segments: Mutex::new(Vec::new()),
            ranges: AtomicBool::new(false),
            people: AtomicU32::new(0),
            sharing: AtomicU64::new(0),
        }
    }

    /// One row per range, in file order: `(length, done, start, network)`.
    pub fn snapshot_segments(&self) -> Vec<(u64, u64, u64, usize)> {
        match self.segments.lock() {
            Ok(segments) => segments
                .iter()
                .map(|s| {
                    let done = s.done.load(Ordering::Relaxed);
                    let len = if s.unbounded { done.max(1) } else { s.length() };
                    (len, done.min(len), s.start, s.network.load(Ordering::Relaxed))
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    /// The ranges as planned, with the bytes each holds right now.
    pub fn plans(&self) -> Vec<SegmentPlan> {
        match self.segments.lock() {
            Ok(segments) => segments
                .iter()
                .filter(|s| s.length() > 0)
                .map(|s| SegmentPlan {
                    start: s.start,
                    end: s.start.saturating_add(s.length().saturating_sub(1)),
                    done: s.done.load(Ordering::Relaxed),
                    network: s.network.load(Ordering::Relaxed),
                    unbounded: s.unbounded,
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    pub fn total(&self) -> u64 {
        self.total.load(Ordering::Relaxed)
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

/// One shared bandwidth budget for every worker in every job.
pub struct Limiter {
    state: Mutex<LimitState>,
}

struct LimitState {
    next: Instant,
    rate: f64,
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new()
    }
}

impl Limiter {
    pub fn new() -> Self {
        Self {
            state: Mutex::new(LimitState {
                next: Instant::now(),
                rate: 0.0,
            }),
        }
    }

    /// Bytes per second; zero or less means unlimited.
    pub fn set_rate(&self, bytes_per_second: f64) {
        if let Ok(mut state) = self.state.lock() {
            state.rate = bytes_per_second.max(0.0);
            state.next = Instant::now();
        }
    }

    /// Bytes per second; 0 means unlimited.
    pub(crate) fn rate(&self) -> u64 {
        self.state.lock().map_or(0, |state| state.rate as u64)
    }

    pub(crate) fn consume(&self, bytes: u64, cancel: &AtomicBool) {
        let wait = {
            let Ok(mut state) = self.state.lock() else {
                return;
            };
            if state.rate <= 0.0 {
                state.next = Instant::now();
                return;
            }
            let now = Instant::now();
            if state.next < now {
                state.next = now;
            }
            let rate = state.rate;
            state.next += Duration::from_secs_f64(bytes as f64 / rate);
            state.next.saturating_duration_since(now)
        };
        let mut left = wait;
        while left > Duration::ZERO {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let slice = left.min(Duration::from_millis(80));
            thread::sleep(slice);
            left -= slice;
        }
    }
}

pub(crate) fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 || value >= 100.0 {
        format!("{:.0} {}", value, UNITS[unit])
    } else {
        format!("{:.1} {}", value, UNITS[unit])
    }
}

pub fn format_speed(bytes_per_second: f64) -> String {
    if bytes_per_second <= 0.0 {
        return "0 B/s".to_string();
    }
    format!("{}/s", format_bytes(bytes_per_second.round() as u64))
}

pub fn format_eta(seconds: f64) -> String {
    if !seconds.is_finite() || seconds < 0.0 {
        return String::new();
    }
    // Quantised on purpose: a countdown that rewrites itself four times a
    // second reads as broken. The buckets get coarser as the wait grows, since
    // the estimate is only ever a guess.
    let total = seconds.round();
    if total < 60.0 {
        format!("{}s left", ((total / 5.0).round() as u64 * 5).max(5))
    } else if total < 600.0 {
        format!("{}m left", (total / 60.0).round().max(1.0) as u64)
    } else if total < 3600.0 {
        format!("{}m left", (total / 300.0).round().max(1.0) as u64 * 5)
    } else {
        format!("{:.1}h left", (total / 360.0).round() / 10.0)
    }
}

/// A compact duration for the stat tiles: "3s", "1m 04s", "1h 04m".
pub fn format_duration(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "—".to_string();
    }
    let total = seconds.round() as u64;
    if total < 60 {
        format!("{total}s")
    } else if total < 3600 {
        format!("{}m {:02}s", total / 60, total % 60)
    } else {
        format!("{}h {:02}m", total / 3600, (total % 3600) / 60)
    }
}

/// A countdown clock for the sidebar card: "04:12" or "1:04:12".
pub fn format_clock(seconds: f64) -> String {
    if !seconds.is_finite() || seconds <= 0.0 {
        return "—".to_string();
    }
    let total = seconds.ceil() as u64;
    if total >= 3600 {
        format!("{}:{:02}:{:02}", total / 3600, (total % 3600) / 60, total % 60)
    } else {
        format!("{}:{:02}", total / 60, total % 60)
    }
}

pub fn format_percent(value: Option<f32>) -> String {
    match value {
        Some(fraction) => format!("{}%", (fraction * 100.0).round() as u64),
        None => "—".to_string(),
    }
}
