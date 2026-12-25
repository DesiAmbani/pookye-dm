//! Persistent settings and download history.
//!
//! One destination, downloads at once, a hard speed limit, a slow mode, a weekly
//! schedule and a proxy. A field an older version wrote and this one does not know
//! is skipped, so old files keep loading.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::engine::{now_secs, Job};

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct HistoryEntry {
    pub url: String,
    pub file_name: String,
    pub bytes: u64,
    pub finished_at: u64,
    /// Empty in files from earlier versions; `load` fills it in.
    #[serde(default)]
    pub folder: String,
    /// Sent along when it is downloaded again. The browser's cookies are left
    /// out on purpose: this file is kept for months.
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
}

impl HistoryEntry {
    pub fn of(job: &Job) -> Self {
        Self {
            url: job.url.clone(),
            file_name: job.display_name(),
            bytes: job.progress.bytes(),
            finished_at: job.finished_at.unwrap_or_else(now_secs),
            folder: job.folder.to_string_lossy().to_string(),
            referer: job.context.referer.clone(),
            user_agent: job.context.user_agent.clone(),
        }
    }

    /// Whether this is the entry written when `job` finished.
    pub fn is(&self, job: &Job) -> bool {
        job.finished_at == Some(self.finished_at) && job.url == self.url
    }

    pub fn path(&self) -> PathBuf {
        Path::new(&self.folder).join(&self.file_name)
    }
}

/// The past downloads the list has no row for and that hold `needle` in their
/// name or link, as positions in the history. `needle` is lower case.
pub fn past(history: &[HistoryEntry], jobs: &[Job], needle: &str) -> Vec<usize> {
    history
        .iter()
        .enumerate()
        .filter(|(_, entry)| {
            entry.file_name.to_lowercase().contains(needle)
                || entry.url.to_lowercase().contains(needle)
        })
        .filter(|(_, entry)| !jobs.iter().any(|job| entry.is(job)))
        .map(|(index, _)| index)
        .collect()
}

/// When downloads are allowed to run, in minutes since midnight.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Schedule {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_start")]
    pub start_minute: u32,
    #[serde(default = "default_end")]
    pub end_minute: u32,
    /// 0 = Sunday … 6 = Saturday.
    #[serde(default = "default_days")]
    pub days: Vec<u8>,
    #[serde(default)]
    pub end_date: Option<String>,
}

fn default_start() -> u32 {
    60
}

fn default_end() -> u32 {
    420
}

fn default_days() -> Vec<u8> {
    (0..7).collect()
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            enabled: false,
            start_minute: default_start(),
            end_minute: default_end(),
            days: default_days(),
            end_date: None,
        }
    }
}

impl Schedule {
    /// Whether a download may start at `weekday` (0 = Sunday) and `minute`.
    /// A window with the same start and end is open all day, and an `end_date`
    /// (`YYYY-MM-DD`) closes the window once that day has passed.
    pub fn allows(&self, weekday: u8, minute: u32) -> bool {
        self.allows_on(weekday, minute, local_date())
    }

    /// The same check against an explicit date, so it can be tested.
    pub fn allows_on(&self, weekday: u8, minute: u32, today: (i32, u16, u16)) -> bool {
        if !self.enabled || self.days.is_empty() {
            return true;
        }
        if let Some(end) = self.end_date.as_deref().and_then(parse_date) {
            if today > end {
                return false;
            }
        }
        if !self.days.contains(&weekday) {
            return false;
        }
        if self.start_minute == self.end_minute {
            return true;
        }
        if self.start_minute < self.end_minute {
            minute >= self.start_minute && minute < self.end_minute
        } else {
            minute >= self.start_minute || minute < self.end_minute
        }
    }
}

/// Parses a `YYYY-MM-DD` date into a comparable `(year, month, day)`.
pub fn parse_date(text: &str) -> Option<(i32, u16, u16)> {
    let mut parts = text.trim().split('-');
    let year = parts.next()?.parse::<i32>().ok()?;
    let month = parts.next()?.parse::<u16>().ok()?;
    let day = parts.next()?.parse::<u16>().ok()?;
    if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some((year, month, day))
}

/// Formats a minute of the day as `HH:MM`.
pub fn clock(minute: u32) -> String {
    let minute = minute % (24 * 60);
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

/// Local weekday (0 = Sunday), minute of the day and date in one read.
#[cfg(windows)]
fn local_parts() -> (u8, u32, i32, u16, u16) {
    #[repr(C)]
    struct LocalTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }
    extern "system" {
        fn GetLocalTime(time: *mut LocalTime);
    }
    let mut time = LocalTime {
        year: 0,
        month: 0,
        day_of_week: 0,
        day: 0,
        hour: 0,
        minute: 0,
        second: 0,
        milliseconds: 0,
    };
    unsafe { GetLocalTime(&mut time) };
    (
        (time.day_of_week % 7) as u8,
        time.hour as u32 * 60 + time.minute as u32,
        time.year as i32,
        time.month,
        time.day,
    )
}

/// UTC fallback for platforms without a local-time call.
#[cfg(not(windows))]
fn local_parts() -> (u8, u32, i32, u16, u16) {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    let minute = ((seconds % 86_400) / 60) as u32;
    // 1970-01-01 was a Thursday.
    let weekday = ((days + 4).rem_euclid(7)) as u8;
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (weekday, minute, year as i32, month as u16, day as u16)
}

/// The computer's local weekday (0 = Sunday) and minute of the day.
pub fn local_now() -> (u8, u32) {
    let (weekday, minute, _, _, _) = local_parts();
    (weekday, minute)
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// A local wall-clock label for a past moment, as a finished row shows it:
/// `Today 20:14`, `Yesterday 18:02`, `21 Nov 09:40` for anything older, and the
/// year instead of the time once that year is over.
pub fn when_label(epoch: u64) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    if epoch > now + 60 {
        return String::new();
    }
    // The local clock's distance from UTC, from the same read that gives us the
    // date, so the label needs no timezone database.
    let (_, minute, this_year, _, _) = local_parts();
    let mut offset = minute as i64 * 60 - (now % 86_400) as i64;
    if offset > 14 * 3600 {
        offset -= 86_400;
    } else if offset < -12 * 3600 {
        offset += 86_400;
    }
    let local = epoch as i64 + offset;
    let days_ago = (now as i64 + offset).div_euclid(86_400) - local.div_euclid(86_400);
    let secs = local.rem_euclid(86_400);
    let time = format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60);
    match days_ago {
        0 => format!("Today {time}"),
        1 => format!("Yesterday {time}"),
        n if n < 0 => time,
        _ => {
            let (year, month, day) = civil_from_days(local.div_euclid(86_400));
            let month = MONTHS[(month as usize).saturating_sub(1).min(11)];
            if year == this_year as i64 {
                format!("{day} {month} {time}")
            } else {
                format!("{day} {month} {year}")
            }
        }
    }
}

/// Howard Hinnant's civil_from_days: a day number since the epoch to `(y, m, d)`.
fn civil_from_days(days: i64) -> (i64, u16, u16) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    (year, month as u16, day as u16)
}

/// The computer's local date as `(year, month, day)`.
pub fn local_date() -> (i32, u16, u16) {
    let (_, _, year, month, day) = local_parts();
    (year, month, day)
}

fn default_folder() -> String {
    default_download_folder().to_string_lossy().to_string()
}

fn default_connections() -> usize {
    8
}

fn default_concurrent() -> usize {
    3
}

fn default_true() -> bool {
    true
}

fn default_slow_mode_speed() -> usize {
    2 * 1024 * 1024
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Settings {
    /// Where downloads are written.
    #[serde(default = "default_folder")]
    pub folder: String,
    /// Streams (parallel range requests) per network.
    #[serde(default = "default_connections")]
    pub connections: usize,
    /// How many downloads may run at the same time.
    #[serde(default = "default_concurrent")]
    pub max_concurrent: usize,
    /// System-wide speed cap in KB/s; 0 means unlimited.
    #[serde(default)]
    pub speed_limit: usize,
    /// Hold every download to `slow_mode_speed` while on.
    #[serde(default)]
    pub slow_mode: bool,
    /// Slow-mode cap in bytes per second.
    #[serde(default = "default_slow_mode_speed")]
    pub slow_mode_speed: usize,
    /// When downloads may run.
    #[serde(default)]
    pub schedule: Schedule,
    /// IPv4 addresses of adapters the user left out. Empty means no choice has
    /// been made, so new downloads keep the default route.
    #[serde(default)]
    pub networks_off: Vec<String>,
    /// Closing the window keeps the app in the tray.
    #[serde(default)]
    pub close_to_tray: bool,
    #[serde(default)]
    pub proxy_on: bool,
    #[serde(default)]
    pub proxy: String,
    /// Watch the clipboard for copied links.
    #[serde(default = "default_true")]
    pub clipboard: bool,
    /// Magnet links and torrent files open in Pookye.
    #[serde(default)]
    pub open_torrents: bool,
    /// Ask GitHub for a newer version once a day.
    #[serde(default = "default_true")]
    pub check_updates: bool,
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            folder: default_folder(),
            connections: default_connections(),
            max_concurrent: default_concurrent(),
            speed_limit: 0,
            slow_mode: false,
            slow_mode_speed: default_slow_mode_speed(),
            schedule: Schedule::default(),
            networks_off: Vec::new(),
            close_to_tray: false,
            proxy_on: false,
            proxy: String::new(),
            clipboard: true,
            open_torrents: false,
            check_updates: true,
            history: Vec::new(),
        }
    }
}

impl Settings {
    /// The rate the limiter should hold, in bytes per second. Zero is unlimited.
    pub fn effective_rate(&self) -> u64 {
        let hard = self.speed_limit as u64 * 1024;
        let slow = if self.slow_mode {
            self.slow_mode_speed as u64
        } else {
            0
        };
        match (hard, slow) {
            (0, 0) => 0,
            (0, slow) => slow,
            (hard, 0) => hard,
            (hard, slow) => hard.min(slow),
        }
    }

    /// Earlier versions did not keep a past download's folder. The one in use now
    /// is the best guess, and a file that is not there says so on its row.
    fn fill_history_folders(&mut self) {
        for entry in &mut self.history {
            if entry.folder.trim().is_empty() {
                entry.folder = self.folder.clone();
            }
        }
    }

    /// The proxy the engine should use: only when switched on and usable.
    pub fn active_proxy(&self) -> Option<String> {
        if !self.proxy_on {
            return None;
        }
        let proxy = self.proxy.trim();
        (!proxy.is_empty()).then(|| proxy.to_string())
    }
}

pub fn default_download_folder() -> PathBuf {
    if let Some(downloads) = dirs::download_dir() {
        return downloads;
    }
    if let Some(home) = dirs::home_dir() {
        let downloads = home.join("Downloads");
        if downloads.exists() {
            return downloads;
        }
        return home;
    }
    PathBuf::from(".")
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("PookyeDM")
}

fn settings_path() -> PathBuf {
    config_dir().join("settings.json")
}

pub fn load() -> Settings {
    let mut settings = std::fs::read_to_string(settings_path())
        .ok()
        .and_then(|text| serde_json::from_str::<Settings>(&text).ok())
        .unwrap_or_default();
    if settings.folder.trim().is_empty() {
        settings.folder = default_folder();
    }
    settings.connections = settings.connections.clamp(1, 32);
    settings.max_concurrent = settings.max_concurrent.clamp(1, 10);
    settings.speed_limit = settings.speed_limit.min(102_400);
    settings.slow_mode_speed = settings.slow_mode_speed.clamp(64 * 1024, 100 * 1024 * 1024);
    settings.schedule.days.retain(|day| *day < 7);
    settings.history.truncate(40);
    settings.fill_history_folders();
    settings
}

pub fn save(settings: &Settings) {
    let path = settings_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string_pretty(settings) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Manager, RequestContext};

    /// Two jobs that never start, the second one marked as finished.
    fn jobs() -> Manager {
        let mut manager = Manager::new(1, 0);
        manager.set_allowed(false);
        for name in ["running.iso", "done.iso"] {
            let context = RequestContext {
                cookies: Some("session=secret".to_string()),
                referer: Some("https://example.test/page".to_string()),
                user_agent: Some("Browser/1".to_string()),
                ..RequestContext::default()
            };
            manager
                .add(
                    format!("https://example.test/{name}"),
                    None,
                    Path::new("downloads"),
                    1,
                    context,
                )
                .unwrap();
        }
        manager.jobs[1].finished_at = Some(1_000);
        manager
    }

    #[test]
    fn a_past_download_keeps_what_it_needs_but_no_cookies() {
        let entry = HistoryEntry::of(&jobs().jobs[1]);
        assert_eq!(entry.path(), Path::new("downloads").join("done.iso"));
        assert_eq!(entry.finished_at, 1_000);
        assert_eq!(entry.referer.as_deref(), Some("https://example.test/page"));
        assert_eq!(entry.user_agent.as_deref(), Some("Browser/1"));
        let text = serde_json::to_string(&entry).unwrap();
        assert!(!text.contains("secret"), "{text}");
    }

    #[test]
    fn a_download_is_listed_once_and_found_by_name_or_link() {
        let manager = jobs();
        let mut older = HistoryEntry::of(&manager.jobs[1]);
        older.finished_at = 500;
        older.file_name = "Report.pdf".to_string();
        let history = [HistoryEntry::of(&manager.jobs[1]), older];
        assert_eq!(past(&history, &manager.jobs, ""), [1]);
        assert_eq!(past(&history, &[], ""), [0, 1]);
        assert_eq!(past(&history, &[], "report"), [1]);
        assert_eq!(past(&history, &[], "example.test"), [0, 1]);
        assert!(past(&history, &[], "nothing").is_empty());
    }

    #[test]
    fn a_history_from_an_earlier_version_still_loads() {
        let text = r#"{"folder":"D:\\Downloads","history":[{"url":"https://example.test/a.zip",
            "file_name":"a.zip","bytes":5,"finished_at":9}]}"#;
        let mut settings: Settings = serde_json::from_str(text).unwrap();
        settings.fill_history_folders();
        assert_eq!(settings.history[0].folder, "D:\\Downloads");
        assert_eq!(settings.history[0].referer, None);
    }

    #[test]
    fn settings_from_an_older_version_still_load() {
        let old = r#"{
            "theme": "light", "folder": "D:\\Files", "connections": 4, "system_mode": true,
            "proxy_on": true, "proxy": "socks5://10.0.0.1:1080", "proxy_auto": true,
            "usb_tether": true, "guide_done": true, "category": "Video"
        }"#;
        let settings: Settings = serde_json::from_str(old).unwrap();
        assert_eq!(settings.folder, "D:\\Files");
        assert_eq!(settings.connections, 4);
        assert_eq!(settings.active_proxy().as_deref(), Some("socks5://10.0.0.1:1080"));
        // Not in that file, so they start with their defaults.
        assert!(settings.clipboard);
        assert_eq!(settings.max_concurrent, 3);
    }

    #[test]
    fn an_end_date_closes_the_window_after_that_day() {
        let schedule = Schedule {
            enabled: true,
            start_minute: 0,
            end_minute: 0,
            days: (0..7).collect(),
            end_date: Some("2026-11-24".to_string()),
            ..Schedule::default()
        };
        assert!(schedule.allows_on(1, 600, (2026, 11, 24)));
        assert!(!schedule.allows_on(1, 600, (2026, 11, 25)));
    }

    #[test]
    fn a_window_that_crosses_midnight_stays_open() {
        let schedule = Schedule {
            enabled: true,
            start_minute: 22 * 60,
            end_minute: 6 * 60,
            days: (0..7).collect(),
            ..Schedule::default()
        };
        assert!(schedule.allows_on(1, 23 * 60, (2026, 11, 24)));
        assert!(schedule.allows_on(1, 5 * 60, (2026, 11, 24)));
        assert!(!schedule.allows_on(1, 12 * 60, (2026, 11, 24)));
    }
}
