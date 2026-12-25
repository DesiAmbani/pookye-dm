//! Video pages: yt-dlp fetches the stream, ffmpeg finishes the mp4.
//!
//! The original treats a list of video sites as "pages" rather than files: it
//! asks yt-dlp for the stream's details, downloads the best audio and video it
//! offers over one network, then remuxes the result into a fast-start mp4.
//! Without the two tools it says which install command to run instead of
//! failing a download. This module does the same.

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::download::{sanitize_name, set_error, unique_path, FormatOption};
use super::{now_secs, ProbeInfo, Progress};

/// Everything the video window shows about a page.
#[derive(Clone, Debug, Default)]
pub struct VideoPage {
    pub title: String,
    pub channel: Option<String>,
    pub seconds: Option<u64>,
    /// "3 Nov 2026"
    pub uploaded: Option<String>,
    /// PNG, at most 640 wide.
    pub thumbnail: Option<Vec<u8>>,
    /// Best first.
    pub qualities: Vec<VideoQuality>,
    pub audio_bytes: Option<u64>,
    /// The page's own first, then automatic ones.
    pub subtitles: Vec<Subtitle>,
    pub playlist: Option<Playlist>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoQuality {
    pub height: u32,
    /// "8K", "4K", "1440p HD", "Full HD", "HD" or nothing.
    pub note: &'static str,
    /// Picture and sound together.
    pub bytes: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Subtitle {
    pub code: String,
    pub name: String,
    pub automatic: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Playlist {
    pub title: String,
    pub entries: Vec<PlaylistEntry>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlaylistEntry {
    pub url: String,
    pub title: String,
    pub seconds: Option<u64>,
}

/// What to take from a video page.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VideoChoice {
    /// None: the best there is.
    #[serde(default)]
    pub height: Option<u32>,
    /// Some: sound only.
    #[serde(default)]
    pub audio: Option<AudioKind>,
    /// Seconds, start and end.
    #[serde(default)]
    pub part: Option<(u32, u32)>,
    #[serde(default)]
    pub subtitles: Option<SubtitleChoice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum AudioKind {
    Mp3,
    M4a,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SubtitleChoice {
    pub code: String,
    pub automatic: bool,
    /// Inside the video file, rather than a file beside it.
    pub inside: bool,
}

/// The original's answer when the tools are missing.
pub const INSTALL_HINT: &str =
    "Downloading videos needs yt-dlp and ffmpeg. Install them with: winget install yt-dlp ffmpeg";

/// Best video with sound, for a link that came without a choice.
const FORMAT: &str = "bv*[ext=mp4]+ba[ext=m4a]/b[ext=mp4]/b";
const LIVE: &str = "This is a live stream, which has no end to download";
const STOPPED: &str = "Stopped";
/// The most videos of a playlist that are listed.
const PLAYLIST_LIMIT: &str = "500";
/// What our own lines in yt-dlp's output start with.
const PAGE: &str = "pookye-page ";
const TRACKS: &str = "pookye-tracks ";
const PROGRESS: &str = "pookye-progress ";
const FILE: &str = "pookye-file ";
/// What the folders downloads work in start with.
const SCRATCH: &str = ".pookye-video-";

/// Sites the original hands to yt-dlp.
const HOSTS: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "music.youtube.com",
    "vimeo.com",
    "dailymotion.com",
    "facebook.com",
    "instagram.com",
    "tiktok.com",
    "x.com",
    "twitter.com",
    "reddit.com",
    "clips.twitch.tv",
    "twitch.tv",
    "ted.com",
    "bilibili.com",
];

fn host_of(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, rest)| rest)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let host = authority.split(':').next()?.trim_end_matches('.');
    let host = host.strip_prefix("www.").unwrap_or(host);
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// Whether a link points at a page yt-dlp has to resolve first.
pub fn is_video_url(url: &str) -> bool {
    let Some(host) = host_of(url.trim()) else {
        return false;
    };
    if HOSTS
        .iter()
        .any(|site| host == *site || host.ends_with(&format!(".{site}")))
    {
        return true;
    }
    if host == "archive.org" || host.ends_with(".archive.org") {
        let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or("");
        let path = rest.split_once('/').map(|(_, path)| path).unwrap_or("");
        return path.starts_with("details/") || path.starts_with("video/");
    }
    false
}

/// yt-dlp and ffmpeg, from the app's `tools` folder or from `PATH`.
#[derive(Clone, Debug)]
pub struct Tools {
    pub yt_dlp: PathBuf,
    pub ffmpeg: PathBuf,
    pub ffmpeg_dir: PathBuf,
    /// YouTube's pages need it to be read in full.
    pub deno: Option<PathBuf>,
}

fn executable(dir: &Path, stem: &str) -> Option<PathBuf> {
    let names: [String; 2] = if cfg!(windows) {
        [format!("{stem}.exe"), stem.to_string()]
    } else {
        [stem.to_string(), format!("{stem}.exe")]
    };
    names
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
}

/// Both tools have to be there: the original says it needs both.
pub fn find_tools() -> Option<Tools> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            dirs.push(dir.join("tools"));
            dirs.push(dir.to_path_buf());
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("tools"));
        dirs.push(cwd);
    }
    for dir in &dirs {
        if let (Some(yt_dlp), Some(ffmpeg)) = (executable(dir, "yt-dlp"), executable(dir, "ffmpeg")) {
            return Some(Tools {
                yt_dlp,
                ffmpeg,
                ffmpeg_dir: dir.clone(),
                deno: deno(),
            });
        }
    }
    let path = std::env::var_os("PATH")?;
    let yt_dlp = std::env::split_paths(&path).find_map(|dir| executable(&dir, "yt-dlp"))?;
    let ffmpeg = std::env::split_paths(&path).find_map(|dir| executable(&dir, "ffmpeg"))?;
    let ffmpeg_dir = ffmpeg.parent().map(Path::to_path_buf).unwrap_or_default();
    Some(Tools {
        yt_dlp,
        ffmpeg,
        ffmpeg_dir,
        deno: deno(),
    })
}

fn deno() -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).find_map(|dir| executable(&dir, "deno"))
}

/// A child process that never flashes a console window.
fn command(program: &Path) -> Command {
    let mut cmd = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn kill(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(not(windows))]
    {
        let _ = Command::new("kill")
            .args(["-9", &pid.to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Runs a program to its end, handing over each line it prints. Returns whether it
/// ended well and the last of what it wrote to stderr. `stop`, or `false` from `line`,
/// kills it.
fn run_program(
    mut cmd: Command,
    stop: &AtomicBool,
    mut line: impl FnMut(&str) -> bool,
) -> Result<(bool, Vec<u8>), String> {
    let mut child = cmd.spawn().map_err(|e| match e.kind() {
        // Removed since it was found.
        std::io::ErrorKind::NotFound => INSTALL_HINT.to_string(),
        _ => format!("Couldn't run {}: {e}", cmd.get_program().to_string_lossy()),
    })?;
    let pid = child.id();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let done = AtomicBool::new(false);
    let refused = AtomicBool::new(false);
    let (status, errors) = thread::scope(|scope| {
        scope.spawn(|| {
            while !done.load(Ordering::Relaxed) {
                if stop.load(Ordering::Relaxed) || refused.load(Ordering::Relaxed) {
                    kill(pid);
                    return;
                }
                thread::sleep(Duration::from_millis(100));
            }
        });
        // Read while it runs: a full pipe would stop the program.
        let errors = scope.spawn(|| stderr.map(last_of).unwrap_or_default());
        if let Some(stdout) = stdout {
            let mut reader = BufReader::new(stdout);
            let mut bytes = Vec::new();
            while reader.read_until(b'\n', &mut bytes).is_ok_and(|read| read > 0) {
                if !line(String::from_utf8_lossy(&bytes).trim_end()) {
                    refused.store(true, Ordering::Relaxed);
                }
                bytes.clear();
            }
        }
        let status = child.wait();
        done.store(true, Ordering::Relaxed);
        (status, errors.join().unwrap_or_default())
    });
    if stop.load(Ordering::Relaxed) {
        return Err(STOPPED.to_string());
    }
    let status = status.map_err(|e| format!("Couldn't follow the program: {e}"))?;
    Ok((status.success(), errors))
}

/// The end of a stream; ffmpeg can fill megabytes with its counters.
fn last_of(mut pipe: impl Read) -> Vec<u8> {
    const KEEP: usize = 64 * 1024;
    let mut kept = Vec::new();
    let mut chunk = [0u8; 4096];
    while let Ok(read @ 1..) = pipe.read(&mut chunk) {
        kept.extend(chunk.iter().take(read));
        if kept.len() > 2 * KEEP {
            kept.drain(..kept.len() - KEEP);
        }
    }
    kept
}

/// yt-dlp's reason in plain words.
fn failure(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| line.starts_with("ERROR"))
        .or_else(|| {
            text.lines()
                .rev()
                .map(str::trim)
                .find(|line| !line.is_empty() && !line.starts_with("WARNING"))
        })
        .unwrap_or("");
    let lower = line.to_lowercase().replace('’', "'");
    let has = |parts: &[&str]| parts.iter().any(|part| lower.contains(part));
    let known = if has(&["in your country", "from your location", "geo restrict", "geo-restrict"]) {
        "This video isn't available in your country"
    } else if has(&["confirm your age", "age-restricted", "age restricted", "inappropriate for some"]) {
        "This video needs an age check, so it can't be downloaded without signing in"
    } else if has(&["not a bot"]) {
        "The site wants a sign-in to show you aren't a robot. Try again later"
    } else if has(&["private video", "video is private", "has been removed", "been terminated"])
        || has(&["video unavailable", "no longer available", "isn't available anymore"])
        || has(&["video is not available", "video is unavailable", "does not exist"])
    {
        "This video is private or was removed"
    } else if has(&["sign in", "log in", "login", "logged-in", "members-only", "channel's members"])
        || has(&["--cookies", "requires payment"])
    {
        "This video can only be watched after signing in"
    } else if has(&["live event will begin", "premieres in", "premiere will begin"]) {
        "This video hasn't started yet"
    } else if has(&["unable to download video subtitles"]) {
        "The site didn't hand out the subtitles. Try again later, or without subtitles"
    } else if has(&["unsupported url"]) {
        "There is no video on this page that yt-dlp can read"
    } else if has(&["getaddrinfo", "failed to resolve", "timed out", "failed to establish"]) {
        "Couldn't reach the site. Check the connection"
    } else if has(&["latest version", "unable to extract", "nsig", "http error 403"])
        || has(&["requested format is not available"])
    {
        // yt-dlp adds "make sure you are using the latest version" when a page surprises it.
        "yt-dlp couldn't read this page and may be out of date. Choose Update in Settings"
    } else {
        ""
    };
    if !known.is_empty() {
        return known.to_string();
    }
    if line.is_empty() {
        return "yt-dlp stopped early".to_string();
    }
    // "ERROR: [site] id: reason"
    let line = line.trim_start_matches("ERROR: ");
    match line.strip_prefix('[').and_then(|rest| rest.split_once(": ")) {
        Some((_, reason)) => reason.to_string(),
        None => line.to_string(),
    }
}

/// What every call of yt-dlp starts with. Someone's own yt-dlp settings are left out:
/// they could name, convert or place the file in ways this code doesn't expect.
fn common_args(tools: &Tools, proxy: Option<&str>) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["--ignore-config", "--no-warnings", "--socket-timeout", "10"]
        .map(OsString::from)
        .into();
    args.push("--ffmpeg-location".into());
    args.push(tools.ffmpeg_dir.clone().into());
    if let Some(deno) = &tools.deno {
        let mut runtime = OsString::from("deno:");
        runtime.push(deno);
        args.push("--js-runtimes".into());
        args.push(runtime);
    }
    if let Some(proxy) = proxy.map(str::trim).filter(|proxy| !proxy.is_empty()) {
        args.push("--proxy".into());
        args.push(proxy.into());
    }
    args
}

/// yt-dlp's selector for a height. The exact height comes first, because the mp4 track
/// that fits "at most this height" is often a smaller one.
fn selector(height: u32) -> String {
    format!(
        "bv*[height={height}][ext=mp4]+ba[ext=m4a]/bv*[height={height}]+ba/\
         bv*[height<={height}][ext=mp4]+ba[ext=m4a]/bv*[height<={height}]+ba/b[height<={height}]"
    )
}

/// The arguments of one download, which runs inside its scratch folder. `old_format` is
/// the selector a job from an earlier version was saved with.
fn download_args(
    tools: &Tools,
    url: &str,
    proxy: Option<&str>,
    choice: Option<&VideoChoice>,
    old_format: Option<&str>,
) -> Vec<OsString> {
    let mut args = common_args(tools, proxy);
    let mut add = |more: &[&str]| args.extend(more.iter().map(OsString::from));
    let format = match choice {
        None => old_format.unwrap_or(FORMAT).to_string(),
        Some(VideoChoice { audio: Some(AudioKind::M4a), .. }) => "ba[ext=m4a]/ba/b".to_string(),
        Some(VideoChoice { audio: Some(AudioKind::Mp3), .. }) => "ba/b".to_string(),
        Some(VideoChoice { height: Some(height), .. }) => selector(*height),
        Some(_) => "bv*+ba[ext=m4a]/bv*+ba/b".to_string(),
    };
    add(&["-f", &format, "--no-playlist", "--playlist-items", "1"]);
    add(&["--concurrent-fragments", "8", "--embed-metadata", "--windows-filenames"]);
    // The folder's own path stays out of the template, where % and $ mean something.
    add(&["-o", "video.%(ext)s", "--newline", "--progress"]);
    add(&["--print", &format!("before_dl:{PAGE}%(.{{title,is_live,format_id,filesize,filesize_approx}})j")]);
    add(&["--print", &format!("before_dl:{TRACKS}%(requested_formats.:.{{format_id,filesize,filesize_approx}})j")]);
    add(&["--print", &format!("after_move:{FILE}%(filepath)j")]);
    add(&["--progress-template", &format!(
        "download:{PROGRESS}%(progress.downloaded_bytes)s %(progress.total_bytes)s \
         %(progress.total_bytes_estimate)s %(progress.speed)s %(info.format_id)s"
    )]);

    let audio = choice.and_then(|choice| choice.audio);
    match audio {
        Some(kind) => {
            add(&["-x", "--audio-format", kind.extension(), "--audio-quality", "0"]);
            add(&["--embed-thumbnail", "--convert-thumbnails", "jpg"]);
        }
        None => add(&["--merge-output-format", "mp4"]),
    }
    if let Some((start, end)) = choice.and_then(|choice| choice.part) {
        add(&["--download-sections", &format!("*{start}-{end}"), "--force-keyframes-at-cuts"]);
    }
    if let Some(subtitles) = choice.and_then(|choice| choice.subtitles.as_ref()).filter(|_| audio.is_none()) {
        add(&[if subtitles.automatic { "--write-auto-subs" } else { "--write-subs" }]);
        add(&["--sub-langs", &subtitles.code, "--convert-subs", "srt"]);
        // yt-dlp leaves subtitles at the times of the whole video, so `run` cuts them to
        // a part and puts them in itself.
        if subtitles.inside && choice.is_some_and(|choice| choice.part.is_none()) {
            add(&["--embed-subs"]);
        }
    }
    add(&["--", url]);
    args
}

impl AudioKind {
    fn extension(self) -> &'static str {
        match self {
            AudioKind::Mp3 => "mp3",
            AudioKind::M4a => "m4a",
        }
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string)
}

fn number(value: &Value, key: &str) -> Option<u64> {
    value.get(key).and_then(Value::as_f64).and_then(whole)
}

/// A size or length as yt-dlp gives it. One beyond any real file can't overflow a sum.
fn whole(number: f64) -> Option<u64> {
    (number > 0.0 && number < 1e13).then_some(number as u64)
}

fn size_of(format: &Value) -> Option<u64> {
    number(format, "filesize").or_else(|| number(format, "filesize_approx"))
}

fn is_live(value: &Value) -> bool {
    value.get("is_live").and_then(Value::as_bool).unwrap_or(false)
}

/// Asks yt-dlp about a link.
fn dump(
    tools: &Tools,
    url: &str,
    proxy: Option<&str>,
    list: &[&str],
    stop: &AtomicBool,
) -> Result<Value, String> {
    let mut cmd = command(&tools.yt_dlp);
    cmd.args(common_args(tools, proxy))
        .arg("--dump-single-json")
        .args(list)
        .arg("--")
        .arg(url);
    let mut json = None;
    let (ended_well, stderr) = run_program(cmd, stop, |line| {
        if line.starts_with('{') {
            json = serde_json::from_str(line).ok();
        }
        true
    })?;
    if !ended_well {
        return Err(failure(&stderr));
    }
    let value = json.ok_or_else(|| "yt-dlp gave no answer".to_string())?;
    if is_live(&value) {
        return Err(LIVE.to_string());
    }
    Ok(value)
}

/// The page of a single video, without its picture.
fn page_of(value: &Value) -> VideoPage {
    let formats: &[Value] = value.get("formats").and_then(Value::as_array).map_or(&[], Vec::as_slice);
    let has = |format: &Value, track: &str| format.get(track).and_then(Value::as_str) != Some("none");
    let ext = |format: &Value, ext: &str| format.get("ext").and_then(Value::as_str) == Some(ext);

    // yt-dlp lists formats worst first, and picks the last that fits: mp4 and m4a first.
    let sound = || formats.iter().rev().filter(|format| !has(format, "vcodec") && has(format, "acodec"));
    let audio = sound().find(|format| ext(format, "m4a")).or_else(|| sound().next());
    let audio_bytes = audio.and_then(size_of);

    let mut heights: Vec<u32> = formats
        .iter()
        .filter(|format| has(format, "vcodec"))
        .filter_map(|format| number(format, "height"))
        .filter_map(|height| u32::try_from(height).ok())
        .filter(|height| (144..=4320).contains(height))
        .collect();
    heights.sort_unstable_by(|a, b| b.cmp(a));
    heights.dedup();
    let qualities = heights
        .into_iter()
        .map(|height| {
            let at = || {
                formats.iter().rev().filter(move |format| {
                    has(format, "vcodec") && number(format, "height") == Some(u64::from(height))
                })
            };
            let picture = at().find(|format| ext(format, "mp4")).or_else(|| at().next());
            let alone = picture.is_some_and(|format| !has(format, "acodec"));
            let bytes = picture.and_then(size_of).and_then(|bytes| match audio {
                Some(_) if alone => audio_bytes.map(|audio| bytes + audio),
                _ => Some(bytes),
            });
            VideoQuality { height, note: note(height), bytes }
        })
        .collect();

    let mut subtitles = Vec::new();
    for (key, automatic) in [("subtitles", false), ("automatic_captions", true)] {
        for (code, files) in value.get(key).and_then(Value::as_object).into_iter().flatten() {
            // The chat of a past stream is listed among the subtitles.
            if code == "live_chat" {
                continue;
            }
            let name = files.get(0).and_then(|file| text(file, "name"));
            subtitles.push(Subtitle {
                code: code.clone(),
                name: name.unwrap_or_else(|| code.clone()),
                automatic,
            });
        }
    }

    VideoPage {
        title: text(value, "title").unwrap_or_else(|| "video".to_string()),
        channel: text(value, "channel").or_else(|| text(value, "uploader")),
        seconds: number(value, "duration"),
        uploaded: text(value, "upload_date").and_then(|date| day(&date)),
        thumbnail: None,
        qualities,
        audio_bytes,
        subtitles,
        playlist: None,
    }
}

fn note(height: u32) -> &'static str {
    match height {
        4320.. => "8K",
        2160 => "4K",
        1440 => "1440p HD",
        1080 => "Full HD",
        720 => "HD",
        _ => "",
    }
}

/// "20261103" as "3 Nov 2026".
fn day(date: &str) -> Option<String> {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = date.get(4..6)?.parse::<usize>().ok()?;
    let day = date.get(6..8)?.parse::<u32>().ok()?;
    Some(format!("{day} {} {}", MONTHS.get(month.checked_sub(1)?)?, date.get(..4)?))
}

/// The videos of a playlist, or None when `value` is a video itself.
fn playlist_of(value: &Value) -> Option<Playlist> {
    let list = value.get("entries").and_then(Value::as_array)?;
    let mut entries: Vec<PlaylistEntry> = Vec::new();
    for entry in list {
        // An entry that was read in full has the media file as its `url`.
        let page = entry.get("formats").is_none().then(|| text(entry, "url")).flatten();
        let Some(url) = page
            .into_iter()
            .chain(text(entry, "webpage_url"))
            .find(|url| url.starts_with("http://") || url.starts_with("https://"))
        else {
            continue;
        };
        let title = text(entry, "title").unwrap_or_else(|| url.clone());
        // YouTube keeps these in the list, but there is nothing behind them.
        if matches!(title.as_str(), "[Private video]" | "[Deleted video]") {
            continue;
        }
        // shortcut: of several videos in one post only the first is offered, as they share
        // one link; carry the entry's number along when someone asks for the others.
        if entries.iter().any(|known| known.url == url) {
            continue;
        }
        entries.push(PlaylistEntry { url, title, seconds: number(entry, "duration") });
    }
    Some(Playlist {
        title: text(value, "title").unwrap_or_else(|| "Playlist".to_string()),
        entries,
    })
}

/// Whether a YouTube link names a playlist, and whether it names a video too.
fn youtube_parts(url: &str) -> (bool, bool) {
    let Some(host) = host_of(url) else {
        return (false, false);
    };
    if host != "youtu.be" && host != "youtube.com" && !host.ends_with(".youtube.com") {
        return (false, false);
    }
    let (address, query) = url.split_once('?').unwrap_or((url, ""));
    let query = query.split('#').next().unwrap_or("");
    let has = |name: &str| query.split('&').any(|pair| pair.len() > name.len() && pair.starts_with(name));
    let video = has("v=") || host == "youtu.be" || address.contains("/shorts/") || address.contains("/live/");
    (has("list="), video)
}

/// Reads a page. Blocking; runs on a worker thread. `stop` ends it within a second.
#[allow(dead_code)] // the video window calls it
pub fn read_page(url: &str, proxy: Option<&str>, stop: &AtomicBool) -> Result<VideoPage, String> {
    let url = url.trim();
    let tools = find_tools().ok_or_else(|| INSTALL_HINT.to_string())?;
    let (value, playlist) = read(&tools, url, proxy, stop)?;
    let mut page = page_of(&value);
    page.playlist = playlist.filter(|playlist| playlist.entries.len() > 1);
    if let Some(address) = thumbnail_of(&value) {
        page.thumbnail = thumbnail(address, tools.ffmpeg, proxy, stop);
    }
    if stop.load(Ordering::Relaxed) {
        return Err(STOPPED.to_string());
    }
    Ok(page)
}

/// The details of the video in a link, or of the first one of its playlist.
fn read(
    tools: &Tools,
    url: &str,
    proxy: Option<&str>,
    stop: &AtomicBool,
) -> Result<(Value, Option<Playlist>), String> {
    let (list, video) = youtube_parts(url);
    let flat = ["--yes-playlist", "--flat-playlist", "--playlist-end", PLAYLIST_LIMIT];
    if list && video {
        let playlist = dump(tools, url, proxy, &flat, stop);
        if stop.load(Ordering::Relaxed) {
            return Err(STOPPED.to_string());
        }
        // A playlist that can't be read doesn't stand in the way of the video.
        let value = dump(tools, url, proxy, &["--no-playlist"], stop)?;
        return Ok((value, playlist.ok().as_ref().and_then(playlist_of)));
    }
    let mut value = dump(tools, url, proxy, &flat, stop)?;
    let mut playlist = None;
    // A channel is a list of lists: its first tab is the one shown.
    for _ in 0..3 {
        let Some(found) = playlist_of(&value) else {
            return Ok((value, playlist));
        };
        let complete = value.get("entries").and_then(|entries| entries.get(0));
        if let Some(entry) = complete.filter(|entry| entry.get("formats").is_some()) {
            return Ok((entry.clone(), Some(found)));
        }
        let mut next = Err("There is no video in this playlist that can be read".to_string());
        // The first one may be gone or shut off while the others are fine.
        for entry in found.entries.iter().take(3) {
            next = dump(tools, &entry.url, proxy, &flat, stop);
            if next.is_ok() || stop.load(Ordering::Relaxed) {
                break;
            }
        }
        value = next?;
        playlist = Some(found);
    }
    Err("There is no video in this playlist that can be read".to_string())
}

/// The largest JPG up to 1280 wide, else the picture the page names itself.
fn thumbnail_of(value: &Value) -> Option<String> {
    let secure = |url: &String| url.starts_with("https://");
    value
        .get("thumbnails")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|picture| {
            let width = number(picture, "width").filter(|width| *width <= 1280)?;
            let url = text(picture, "url").filter(secure)?;
            let path = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
            (path.ends_with(".jpg") || path.ends_with(".jpeg")).then_some((width, url))
        })
        .max_by_key(|(width, _)| *width)
        .map(|(_, url)| url)
        .or_else(|| text(value, "thumbnail").filter(secure))
}

/// The picture as PNG. It is an extra, so nothing about it is an error.
fn thumbnail(url: String, ffmpeg: PathBuf, proxy: Option<&str>, stop: &AtomicBool) -> Option<Vec<u8>> {
    let proxy = proxy.map(str::to_string);
    let (send, receive) = mpsc::channel();
    // On a thread of its own, as a request can't be stopped; it ends by its timeout.
    thread::spawn(move || {
        let png = fetch_picture(&url, proxy.as_deref()).and_then(|picture| to_png(&ffmpeg, picture));
        let _ = send.send(png);
    });
    let started = Instant::now();
    while !stop.load(Ordering::Relaxed) && started.elapsed() < PICTURE_LIMIT {
        match receive.recv_timeout(Duration::from_millis(100)) {
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            result => return result.ok().flatten(),
        }
    }
    None
}

const PICTURE_LIMIT: Duration = Duration::from_secs(10);

fn fetch_picture(url: &str, proxy: Option<&str>) -> Option<Vec<u8>> {
    const MOST: u64 = 5 * 1024 * 1024;
    let mut builder = reqwest::blocking::Client::builder()
        .user_agent(super::USER_AGENT_VALUE)
        .timeout(PICTURE_LIMIT)
        .https_only(true);
    if let Some(proxy) = proxy.map(str::trim).filter(|proxy| !proxy.is_empty()) {
        builder = builder.proxy(reqwest::Proxy::all(proxy).ok()?);
    }
    let response = builder.build().ok()?.get(url).send().ok()?.error_for_status().ok()?;
    let mut picture = Vec::new();
    response.take(MOST + 1).read_to_end(&mut picture).ok()?;
    (picture.len() as u64 <= MOST).then_some(picture)
}

fn to_png(ffmpeg: &Path, picture: Vec<u8>) -> Option<Vec<u8>> {
    let mut child = command(ffmpeg)
        .stdin(Stdio::piped())
        // Only the pipe: a file that poses as a picture can't make ffmpeg open others.
        .args(["-loglevel", "error", "-protocol_whitelist", "pipe", "-i", "pipe:0"])
        .args(["-frames:v", "1", "-vf", "scale=min(640\\,iw):-1"])
        .args(["-c:v", "png", "-f", "image2pipe", "pipe:1"])
        .spawn()
        .ok()?;
    let input = child.stdin.take();
    thread::spawn(move || input.map(|mut input| input.write_all(&picture)));
    let output = child.wait_with_output().ok()?;
    (output.status.success() && !output.stdout.is_empty()).then_some(output.stdout)
}

/// Bytes this choice will take, when known: the share of the length for a part.
#[allow(dead_code)] // the video window calls it
pub fn estimate(page: &VideoPage, choice: &VideoChoice) -> Option<u64> {
    let bytes = match choice.audio {
        Some(AudioKind::M4a) => page.audio_bytes?,
        // Made anew at the best quality, about 245 kbit a second whatever the page has.
        Some(AudioKind::Mp3) => page.seconds? * 245_000 / 8,
        None => {
            let most = choice.height.unwrap_or(u32::MAX);
            page.qualities.iter().find(|quality| quality.height <= most)?.bytes?
        }
    };
    let Some((start, end)) = choice.part else {
        return Some(bytes);
    };
    let share = f64::from(end.checked_sub(start)?) / page.seconds.filter(|s| *s > 0)? as f64;
    Some((bytes as f64 * share.min(1.0)) as u64)
}

/// Size and name of a video page, for the New download dialog.
pub fn probe(url: &str, proxy: Option<&str>) -> Result<ProbeInfo, String> {
    let tools = find_tools().ok_or_else(|| INSTALL_HINT.to_string())?;
    let value = dump(&tools, url, proxy, &["--no-playlist"], &AtomicBool::new(false))?;
    let page = page_of(&value);
    let formats: Vec<FormatOption> = page
        .qualities
        .iter()
        .map(|quality| FormatOption {
            id: selector(quality.height),
            label: format!("{}p", quality.height),
            detail: quality
                .bytes
                .map(super::format_bytes)
                .unwrap_or_else(|| "size unknown".to_string()),
            total: quality.bytes,
        })
        .collect();
    Ok(ProbeInfo {
        total: formats.first().and_then(|format| format.total).or_else(|| size_of(&value)),
        ranges: false,
        suggested: Some(file_name(&page.title, None)),
        is_video: true,
        formats,
    })
}

/// Strips a media extension, so the name can end in the one the file will have.
fn stem_of(name: &str) -> &str {
    let lower = name.to_ascii_lowercase();
    [".mp4", ".mkv", ".webm", ".m4v", ".mov", ".avi", ".flv", ".mp3", ".m4a"]
        .iter()
        .find(|ext| lower.ends_with(*ext))
        .and_then(|ext| name.get(..name.len() - ext.len()))
        .unwrap_or(name)
}

/// The file's name for a title: the part that was taken, and the right ending.
pub(super) fn file_name(title: &str, choice: Option<&VideoChoice>) -> String {
    let name = sanitize_name(title);
    let mut name = stem_of(&name).trim_end().to_string();
    if let Some((start, end)) = choice.and_then(|choice| choice.part) {
        let clock = |seconds: u32| match (seconds / 3600, seconds / 60 % 60, seconds % 60) {
            (0, minutes, seconds) => format!("{minutes}.{seconds:02}"),
            (hours, minutes, seconds) => format!("{hours}.{minutes:02}.{seconds:02}"),
        };
        name += &format!(" ({}-{})", clock(start), clock(end));
    }
    let ending = choice.and_then(|choice| choice.audio).map_or("mp4", AudioKind::extension);
    format!("{name}.{ending}")
}

/// The picture and the sound of one download, which yt-dlp fetches one after the other,
/// counted as one.
#[derive(Default)]
struct Tracks {
    /// yt-dlp's name for each and its size.
    sizes: Vec<(String, Option<u64>)>,
    bytes: u64,
    share: f64,
}

impl Tracks {
    fn new(formats: &[Value]) -> Self {
        let track = |format| (text(format, "format_id").unwrap_or_default(), size_of(format));
        Self { sizes: formats.iter().map(track).collect(), ..Self::default() }
    }

    /// Bytes over all tracks and their total, 0 while one of them is unknown. The share
    /// never shrinks, though the totals yt-dlp reports are often guesses.
    fn update(&mut self, line: &str) -> Option<(u64, u64)> {
        let mut words = line.splitn(5, ' ');
        let mut count = || words.next()?.parse::<f64>().ok().and_then(whole);
        let done = count();
        let exact = count();
        let guess = count();
        // The queue works out the speed from the bytes, so the fourth is passed over.
        let _speed = count();
        let id = words.next()?;
        // Subtitles and pictures report here too, under no track's name.
        let at = self.sizes.iter().position(|(known, _)| known == id)?;
        if let Some(size) = exact.or(guess) {
            self.sizes[at].1 = Some(size);
        }
        let before: u64 = self.sizes.iter().take(at).filter_map(|(_, size)| *size).sum();
        self.bytes = self.bytes.max(before + done.unwrap_or(0));
        let Some(total) = self.sizes.iter().map(|(_, size)| *size).sum::<Option<u64>>() else {
            return Some((self.bytes, 0));
        };
        self.share = self.share.max(self.bytes as f64 / total.max(self.bytes).max(1) as f64);
        let total = if self.share > 0.0 { self.bytes as f64 / self.share } else { total as f64 };
        Some((self.bytes, (total as u64).max(self.bytes)))
    }
}

/// The folder one download works in, beside where the file will be. It goes away with
/// the download, however that ends.
struct Scratch(PathBuf);

impl Scratch {
    fn new(folder: &Path) -> Result<Self, String> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("{SCRATCH}{}-{}-{count}", std::process::id(), now_secs());
        let dir = folder.join(name);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        Ok(Self(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        // Windows keeps the files of a program that was just killed for a moment.
        for _ in 0..30 {
            let _ = std::fs::remove_dir_all(&self.0);
            if !self.0.exists() {
                return;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// Removes what downloads left behind when the app was closed under them. A day old, so
/// that it can't belong to another copy of the app.
fn clear_leftovers(folder: &Path) {
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    let ours = format!("{SCRATCH}{}-", std::process::id());
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let modified = entry.metadata().and_then(|metadata| metadata.modified());
        let age = modified.ok().and_then(|modified| modified.elapsed().ok());
        if name.starts_with(SCRATCH) && !name.starts_with(&ours) && age.is_some_and(|age| age > DAY) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

/// What to fetch and where to.
pub struct VideoJob {
    pub url: String,
    pub folder: PathBuf,
    pub requested: Option<String>,
    pub proxy: Option<String>,
    pub choice: Option<VideoChoice>,
    /// The selector a job from an earlier version was saved with.
    pub old_format: Option<String>,
}

fn run(
    tools: &Tools,
    job: &VideoJob,
    progress: &Progress,
    name_slot: &Mutex<Option<String>>,
) -> Result<(), String> {
    let choice = job.choice.as_ref();
    let part = choice.and_then(|choice| choice.part);
    if part.is_some_and(|(start, end)| end <= start) {
        return Err("The part has to end after it starts".to_string());
    }
    let mut name = file_name(job.requested.as_deref().unwrap_or("video"), choice);
    let show = |name: &str| {
        if let Ok(mut slot) = name_slot.lock() {
            *slot = Some(name.to_string());
        }
    };

    std::fs::create_dir_all(&job.folder)
        .map_err(|e| format!("could not create {}: {e}", job.folder.display()))?;
    clear_leftovers(&job.folder);
    let scratch = Scratch::new(&job.folder)?;

    let mut cmd = command(&tools.yt_dlp);
    cmd.args(download_args(tools, &job.url, job.proxy.as_deref(), choice, job.old_format.as_deref()))
        .current_dir(&scratch.0);
    let mut tracks = Tracks::default();
    let mut live = false;
    let mut produced = None;
    let (ended_well, stderr) = run_program(cmd, &progress.cancel, |line| {
        if let Some(line) = line.strip_prefix(PROGRESS) {
            // A part is cut by ffmpeg, which counts something else.
            if let Some((bytes, total)) = tracks.update(line).filter(|_| part.is_none()) {
                progress.bytes.store(bytes, Ordering::Relaxed);
                progress.total.store(total, Ordering::Relaxed);
            }
        } else if let Some(page) = line.strip_prefix(PAGE) {
            let page: Value = serde_json::from_str(page).unwrap_or_default();
            live = is_live(&page);
            if let (None, Some(title)) = (&job.requested, text(&page, "title")) {
                name = file_name(&title, choice);
            }
            show(&name);
            tracks = Tracks::new(&[page]);
        } else if let Some(formats) = line.strip_prefix(TRACKS) {
            if let Ok(formats) = serde_json::from_str::<Vec<Value>>(formats) {
                tracks = Tracks::new(&formats);
            }
        } else if let Some(file) = line.strip_prefix(FILE) {
            produced = serde_json::from_str::<PathBuf>(file).ok();
        }
        !live
    })?;
    if live {
        return Err(LIVE.to_string());
    }
    if !ended_well {
        return Err(failure(&stderr));
    }
    let mut made = produced
        .as_deref()
        .and_then(Path::file_name)
        .map(|name| scratch.0.join(name))
        .filter(|path| path.is_file())
        .ok_or("yt-dlp saved nothing")?;

    let wanted = choice.filter(|choice| choice.audio.is_none()).and_then(|choice| choice.subtitles.as_ref());
    let subtitles = wanted.and_then(|_| subtitle_file(&scratch.0));
    if let (Some(file), Some((start, end))) = (&subtitles, part) {
        let whole = std::fs::read(file).unwrap_or_default();
        std::fs::write(file, cut_subtitles(&String::from_utf8_lossy(&whole), start, end))
            .map_err(|e| format!("couldn't save the subtitles: {e}"))?;
    }

    if choice.and_then(|choice| choice.audio).is_none() {
        // A fast-start mp4 is what the original ends up with. If the remux cannot run,
        // what yt-dlp made is still a working file, under its own ending.
        let remuxed = scratch.0.join("done.mp4");
        let mut cmd = command(&tools.ffmpeg);
        cmd.args(["-y", "-loglevel", "error", "-i"]).arg(&made);
        let inside = subtitles.as_ref().filter(|_| wanted.is_some_and(|wanted| wanted.inside));
        match inside.filter(|_| part.is_some()) {
            Some(file) => cmd.arg("-i").arg(file).args(["-map", "0", "-map", "1", "-c", "copy", "-c:s", "mov_text"]),
            None => cmd.args(["-map", "0", "-c", "copy"]),
        };
        cmd.args(["-movflags", "+faststart"]).arg(&remuxed);
        if run_program(cmd, &progress.cancel, |_| true)?.0 {
            made = remuxed;
        } else if let Some(ending) = made.extension() {
            name = format!("{}.{}", stem_of(&name), ending.to_string_lossy());
        }
    }

    let unsaved = |e: std::io::Error| format!("couldn't save the video: {e}");
    let target = unique_path(&job.folder, &name);
    std::fs::rename(&made, &target).map_err(unsaved)?;
    if let (Some(file), Some(wanted)) = (subtitles, wanted.filter(|wanted| !wanted.inside)) {
        let beside = target.with_extension(format!("{}.srt", sanitize_name(&wanted.code)));
        let beside = beside.file_name().map(|name| name.to_string_lossy().to_string());
        let beside = unique_path(&job.folder, &beside.unwrap_or_default());
        std::fs::rename(file, beside).map_err(unsaved)?;
    }
    if let Some(name) = target.file_name() {
        show(&name.to_string_lossy());
    }
    if let Ok(metadata) = std::fs::metadata(&target) {
        progress.total.store(metadata.len(), Ordering::Relaxed);
        progress.bytes.store(metadata.len(), Ordering::Relaxed);
    }
    Ok(())
}

/// The lines of an srt file that are shown between two seconds, counted from the first.
fn cut_subtitles(srt: &str, start: u32, end: u32) -> String {
    let (start, end) = (u64::from(start) * 1000, u64::from(end) * 1000);
    let read = |time: &str| -> Option<u64> {
        let (clock, millis) = time.trim().split_once(',')?;
        let seconds = clock.split(':').try_fold(0u64, |sum, part| {
            sum.checked_mul(60)?.checked_add(part.parse().ok()?)
        })?;
        seconds.checked_mul(1000)?.checked_add(millis.parse().ok()?)
    };
    let write = |millis: u64| {
        let seconds = millis / 1000;
        format!(
            "{:02}:{:02}:{:02},{:03}",
            seconds / 3600,
            seconds / 60 % 60,
            seconds % 60,
            millis % 1000
        )
    };
    let mut kept = String::new();
    let mut count = 0;
    for block in srt.replace('\r', "").split("\n\n") {
        let Some((head, words)) = block.split_once(" --> ") else {
            continue;
        };
        let (until, words) = words.split_once('\n').unwrap_or((words, ""));
        let from = head.lines().last().and_then(read);
        let (Some(from), Some(until)) = (from, read(until)) else {
            continue;
        };
        if until <= start || from >= end {
            continue;
        }
        count += 1;
        let (from, until) = (from.max(start) - start, until.min(end) - start);
        kept += &format!("{count}\n{} --> {}\n{}\n\n", write(from), write(until), words.trim_end());
    }
    kept
}

fn subtitle_file(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "srt"))
}

/// Downloads a video page as one job, reporting yt-dlp's own progress.
pub fn supervisor(
    job: VideoJob,
    progress: Arc<Progress>,
    file_name_slot: Arc<Mutex<Option<String>>>,
) {
    let result = find_tools()
        .ok_or_else(|| INSTALL_HINT.to_string())
        .and_then(|tools| run(&tools, &job, &progress, &file_name_slot));
    if !progress.cancel.load(Ordering::Relaxed) {
        if let Err(message) = result {
            set_error(&progress, message);
        }
    }
    progress.finished.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tools() -> Tools {
        Tools {
            yt_dlp: "/tools/yt-dlp".into(),
            ffmpeg: "/tools/ffmpeg".into(),
            ffmpeg_dir: "/tools".into(),
            deno: None,
        }
    }

    fn args(choice: Option<&VideoChoice>, old_format: Option<&str>) -> Vec<String> {
        download_args(&tools(), "https://youtu.be/abc", None, choice, old_format)
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect()
    }

    /// Whether `wanted` stand next to each other in this order.
    fn holds(args: &[String], wanted: &[&str]) -> bool {
        args.windows(wanted.len()).any(|window| window == wanted)
    }

    fn sample() -> Value {
        json!({
            "title": "Sailing the north coast", "channel": "Harbour Notes", "duration": 1122.4,
            "upload_date": "20261103",
            "formats": [
                {"format_id":"sb0","ext":"mhtml","vcodec":"none","acodec":"none","height":180},
                {"format_id":"251","ext":"webm","vcodec":"none","acodec":"opus","filesize":4000000},
                {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a","filesize":3000000},
                {"format_id":"135","ext":"mp4","vcodec":"avc1","acodec":"none","height":480},
                {"format_id":"136","ext":"mp4","vcodec":"avc1","acodec":"none","height":720,"filesize_approx":20000000.5},
                {"format_id":"137","ext":"mp4","vcodec":"avc1","acodec":"none","height":1080,"filesize":50000000},
                {"format_id":"248","ext":"webm","vcodec":"vp9","acodec":"none","height":1080,"filesize":70000000},
                {"format_id":"313","ext":"webm","vcodec":"vp9","acodec":"none","height":2160,"filesize":300000000}
            ],
            "subtitles": {"live_chat":[{"ext":"json"}], "en":[{"ext":"vtt","name":"English"}], "bn":[{"ext":"vtt"}]},
            "automatic_captions": {"de":[{"ext":"vtt","name":"German"}]}
        })
    }

    #[test]
    fn video_pages_are_recognised_by_host() {
        assert!(is_video_url("https://www.youtube.com/watch?v=abc"));
        assert!(is_video_url("https://youtu.be/abc"));
        assert!(is_video_url("https://x.com/user/status/1"));
        assert!(is_video_url("https://archive.org/details/some-film"));
        assert!(!is_video_url("https://example.com/video.mp4"));
        assert!(!is_video_url("https://notyoutube.com/watch?v=abc"));
    }

    #[test]
    fn a_page_is_read_with_its_qualities_best_first() {
        let page = page_of(&sample());
        assert_eq!(page.title, "Sailing the north coast");
        assert_eq!(page.channel.as_deref(), Some("Harbour Notes"));
        assert_eq!(page.seconds, Some(1122));
        assert_eq!(page.uploaded.as_deref(), Some("3 Nov 2026"));
        assert_eq!(page.audio_bytes, Some(3_000_000));
        let rows: Vec<_> = page.qualities.iter().map(|q| (q.height, q.note, q.bytes)).collect();
        // The mp4 track counts where there is one, as it is the one fetched.
        assert_eq!(
            rows,
            [
                (2160, "4K", Some(303_000_000)),
                (1080, "Full HD", Some(53_000_000)),
                (720, "HD", Some(23_000_000)),
                (480, "", None),
            ]
        );
        let subtitles: Vec<_> =
            page.subtitles.iter().map(|s| (s.code.as_str(), s.name.as_str(), s.automatic)).collect();
        assert_eq!(subtitles, [("bn", "bn", false), ("en", "English", false), ("de", "German", true)]);
    }

    #[test]
    fn a_video_without_separate_sound_has_the_size_of_its_one_file() {
        let page = page_of(&json!({"title": "Clip", "formats": [
            {"format_id":"0","ext":"mp4","height":360,"filesize":900},
            {"format_id":"1","ext":"mp4","vcodec":"avc1","acodec":"mp4a","height":720,"filesize":2000}
        ]}));
        assert_eq!(page.audio_bytes, None);
        assert_eq!(page.qualities.iter().map(|q| q.bytes).collect::<Vec<_>>(), [Some(2000), Some(900)]);
        // Nothing usable at all is a page without qualities, not a panic.
        let empty = page_of(&json!({"formats": 3, "upload_date": "é03", "duration": 1e300, "subtitles": []}));
        assert_eq!((empty.title.as_str(), empty.seconds, empty.uploaded), ("video", None, None));
        assert!(empty.qualities.is_empty());
    }

    #[test]
    fn a_playlist_keeps_the_videos_that_can_be_fetched() {
        let playlist = playlist_of(&json!({"_type":"playlist","title":"Sailing","entries":[
            {"_type":"url","url":"https://www.youtube.com/watch?v=a","title":"One","duration":61.0},
            {"_type":"url","url":"https://www.youtube.com/watch?v=b","title":"[Private video]"},
            {"_type":"url","url":"https://www.youtube.com/watch?v=c","title":null,"duration":null},
            {"_type":"url","url":"c"},
            {"url":"https://cdn.test/1.mp4","webpage_url":"https://x.com/p/1","title":"Clip","formats":[]},
            {"url":"https://cdn.test/2.mp4","webpage_url":"https://x.com/p/1","title":"Clip 2","formats":[]}
        ]}))
        .expect("a playlist");
        let rows: Vec<_> = playlist.entries.iter().map(|e| (e.url.as_str(), e.title.as_str(), e.seconds)).collect();
        assert_eq!(playlist.title, "Sailing");
        assert_eq!(
            rows,
            [
                ("https://www.youtube.com/watch?v=a", "One", Some(61)),
                ("https://www.youtube.com/watch?v=c", "https://www.youtube.com/watch?v=c", None),
                ("https://x.com/p/1", "Clip", None),
            ]
        );
        assert!(playlist_of(&sample()).is_none());
    }

    #[test]
    fn youtube_links_tell_whether_they_name_a_playlist_and_a_video() {
        assert_eq!(youtube_parts("https://www.youtube.com/watch?v=a&list=PL1&index=2"), (true, true));
        assert_eq!(youtube_parts("https://youtu.be/a?list=PL1"), (true, true));
        assert_eq!(youtube_parts("https://music.youtube.com/playlist?list=PL1"), (true, false));
        assert_eq!(youtube_parts("https://www.youtube.com/watch?v=a#list=1"), (false, true));
        assert_eq!(youtube_parts("https://vimeo.com/1?list=2&v=3"), (false, false));
    }

    #[test]
    fn the_largest_jpg_up_to_1280_is_the_thumbnail() {
        let page = json!({"thumbnail":"https://i.test/x.webp","thumbnails":[
            {"url":"https://i.test/s.jpg","width":320},
            {"url":"https://i.test/m.jpg?sqp=1","width":1280},
            {"url":"https://i.test/l.jpg","width":1920},
            {"url":"http://i.test/plain.jpg","width":1000},
            {"url":"https://i.test/m.webp","width":1280},
            {"url":"https://i.test/guess.jpg"}
        ]});
        assert_eq!(thumbnail_of(&page).as_deref(), Some("https://i.test/m.jpg?sqp=1"));
        let one = json!({"thumbnail":"https://i.test/x.webp"});
        assert_eq!(thumbnail_of(&one).as_deref(), Some("https://i.test/x.webp"));
        assert_eq!(thumbnail_of(&json!({"thumbnail":"http://i.test/x.jpg"})), None);
    }

    #[test]
    fn an_estimate_follows_the_choice() {
        let page = page_of(&sample());
        let choice = VideoChoice::default();
        let height = |height| VideoChoice { height: Some(height), ..choice.clone() };
        assert_eq!(estimate(&page, &choice), Some(303_000_000));
        assert_eq!(estimate(&page, &height(1080)), Some(53_000_000));
        // A video without that height takes the next one below.
        assert_eq!(estimate(&page, &height(1440)), Some(53_000_000));
        assert_eq!(estimate(&page, &height(480)), None);
        let half = VideoChoice { part: Some((0, 561)), ..height(1080) };
        assert_eq!(estimate(&page, &half), Some(26_500_000));
        assert_eq!(estimate(&page, &VideoChoice { part: Some((9, 3)), ..height(1080) }), None);
        let sound = VideoChoice { audio: Some(AudioKind::M4a), ..choice.clone() };
        assert_eq!(estimate(&page, &sound), Some(3_000_000));
        assert_eq!(estimate(&VideoPage::default(), &choice), None);
    }

    #[test]
    fn every_download_carries_the_common_arguments() {
        let tools = Tools { deno: Some("/tools/deno".into()), ..tools() };
        let proxy = Some("socks5://10.0.0.1:1080");
        let args: Vec<String> = download_args(&tools, "-x", proxy, Some(&VideoChoice::default()), None)
            .iter()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert!(holds(&args, &["--concurrent-fragments", "8", "--embed-metadata", "--windows-filenames"]));
        assert!(holds(&args, &["--js-runtimes", "deno:/tools/deno"]));
        assert!(holds(&args, &["--proxy", "socks5://10.0.0.1:1080"]));
        assert!(holds(&args, &["-f", "bv*+ba[ext=m4a]/bv*+ba/b"]));
        // Whatever the link looks like, it is not an option.
        assert_eq!(&args[args.len() - 2..], ["--", "-x"]);
    }

    #[test]
    fn a_height_a_part_and_subtitles_become_arguments() {
        let subtitles = SubtitleChoice { code: "en".into(), automatic: false, inside: true };
        let choice = VideoChoice {
            height: Some(720),
            part: Some((130, 585)),
            subtitles: Some(subtitles.clone()),
            ..Default::default()
        };
        let made = args(Some(&choice), None);
        let format = &made[made.iter().position(|arg| arg == "-f").unwrap() + 1];
        assert!(format.ends_with(
            "/bv*[height<=720][ext=mp4]+ba[ext=m4a]/bv*[height<=720]+ba/b[height<=720]"
        ));
        assert!(format.starts_with("bv*[height=720][ext=mp4]+ba[ext=m4a]/"));
        assert!(holds(&made, &["--download-sections", "*130-585", "--force-keyframes-at-cuts"]));
        assert!(holds(&made, &["--write-subs", "--sub-langs", "en", "--convert-subs", "srt", "--"]));
        let whole = args(Some(&VideoChoice { part: None, ..choice }), None);
        assert!(holds(&whole, &["--convert-subs", "srt", "--embed-subs", "--"]));

        let beside = SubtitleChoice { automatic: true, inside: false, ..subtitles };
        let made = args(Some(&VideoChoice { subtitles: Some(beside), ..Default::default() }), None);
        assert!(holds(&made, &["--write-auto-subs", "--sub-langs", "en", "--convert-subs", "srt", "--"]));
        assert!(!made.iter().any(|arg| arg == "--download-sections" || arg == "--embed-subs"));
    }

    #[test]
    fn subtitles_of_a_part_start_with_the_part() {
        let srt = "1\n00:00:01,000 --> 00:00:05,000\nBefore\n\n\
                   2\r\n00:00:16,000 --> 00:00:19,500\r\nAcross\r\ntwo lines\r\n\r\n\
                   3\n00:00:20,250 --> 00:00:40,000\nPast the end\n\nnot subtitles\n\n\
                   4\n00:00:28,000 --> 00:00:29,000\nAfter\n";
        assert_eq!(
            cut_subtitles(srt, 18, 28),
            "1\n00:00:00,000 --> 00:00:01,500\nAcross\ntwo lines\n\n\
             2\n00:00:02,250 --> 00:00:10,000\nPast the end\n\n"
        );
    }

    #[test]
    fn sound_only_leaves_the_picture_out() {
        let subtitles = SubtitleChoice { code: "en".into(), automatic: false, inside: false };
        let choice = VideoChoice {
            audio: Some(AudioKind::Mp3),
            subtitles: Some(subtitles),
            ..Default::default()
        };
        let made = args(Some(&choice), None);
        assert!(holds(&made, &[
            "-x", "--audio-format", "mp3", "--audio-quality", "0",
            "--embed-thumbnail", "--convert-thumbnails", "jpg", "--",
        ]));
        assert!(!made.iter().any(|arg| arg == "--merge-output-format"));
    }

    #[test]
    fn a_job_from_an_earlier_version_keeps_its_format() {
        assert!(holds(&args(None, Some("best[height<=480]")), &["-f", "best[height<=480]"]));
        assert!(holds(&args(None, None), &["-f", FORMAT]));
    }

    #[test]
    fn the_name_says_what_was_taken() {
        let part = |start, end, audio| VideoChoice { part: Some((start, end)), audio, ..Default::default() };
        assert_eq!(file_name("Sailing: north", None), "Sailing_ north.mp4");
        assert_eq!(file_name("Talk 1.2.webm", None), "Talk 1.2.mp4");
        assert_eq!(file_name("Talk", Some(&part(130, 585, None))), "Talk (2.10-9.45).mp4");
        assert_eq!(
            file_name("Talk.mp4", Some(&part(5, 3725, Some(AudioKind::M4a)))),
            "Talk (0.05-1.02.05).m4a"
        );
    }

    #[test]
    fn picture_and_sound_count_as_one_and_the_bar_never_goes_back() {
        let mut tracks = Tracks::new(&[
            json!({"format_id":"137","filesize":1000}),
            json!({"format_id":"140 drc","filesize_approx":100.0}),
        ]);
        assert_eq!(tracks.update("500 1000 NA 12.5 137"), Some((500, 1100)));
        assert_eq!(tracks.update("20 40 NA NA NA"), None);
        assert_eq!(tracks.update("1000 1000 NA NA 137"), Some((1000, 1100)));
        // The sound turns out larger than announced: the share stays where it was.
        let (bytes, total) = tracks.update("1 NA 400.7 NA 140 drc").unwrap();
        assert!(bytes as f64 / total as f64 >= 1000.0 / 1100.0);
        assert_eq!(tracks.update("400 400 NA NA 140 drc"), Some((1400, 1400)));
        assert_eq!(tracks.update("what is this"), None);

        let mut unknown = Tracks::new(&[json!({"format_id":"v"}), json!({"format_id":"a"})]);
        assert_eq!(unknown.update("5 10 NA NA v"), Some((5, 0)));
    }

    #[test]
    fn common_reasons_are_said_in_plain_words() {
        let said = |text: &str| failure(text.as_bytes());
        assert!(said("ERROR: [youtube] a: Private video. Sign in if you've been granted access").contains("private"));
        assert!(said("ERROR: [youtube] a: Video unavailable. This video has been removed by the uploader").contains("removed"));
        assert!(said("ERROR: [youtube] a: Sign in to confirm your age. This video may be inappropriate").contains("age check"));
        assert!(said("ERROR: [youtube] a: Sign in to confirm you’re not a bot. Use --cookies").contains("robot"));
        assert!(said("ERROR: [youtube] a: Video unavailable. The uploader has not made this video available in your country").contains("country"));
        assert!(said("ERROR: [youtube] a: This live event will begin in 3 hours").contains("hasn't started"));
        assert!(said("ERROR: [x] a: Unable to extract data; please report this issue. Confirm you are on the latest version using  yt-dlp -U").contains("Update in Settings"));
        assert_eq!(said("ERROR: [x] a: Something else: 3\nWARNING: more"), "Something else: 3");
        assert_eq!(said("\n"), "yt-dlp stopped early");
    }

    /// A stand-in for yt-dlp. Written by a program of its own, as a file this process
    /// has open for writing can't be started.
    #[cfg(unix)]
    fn stand_in(name: &str, script: &str) -> (PathBuf, Tools) {
        let dir = std::env::temp_dir().join(format!("pookye-video-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("yt-dlp");
        let written = Command::new("sh")
            .args(["-c", "printf '%s' \"$1\" > \"$2\" && chmod +x \"$2\"", "sh", script])
            .arg(&program)
            .status()
            .unwrap();
        assert!(written.success());
        let folder = dir.join("downloads");
        std::fs::create_dir_all(&folder).unwrap();
        (folder, Tools { yt_dlp: program, ffmpeg: "/none/ffmpeg".into(), ..tools() })
    }

    #[cfg(unix)]
    fn job(folder: &Path, choice: VideoChoice) -> VideoJob {
        VideoJob {
            url: "https://youtu.be/abc".into(),
            folder: folder.into(),
            requested: None,
            proxy: None,
            choice: Some(choice),
            old_format: None,
        }
    }

    #[cfg(unix)]
    fn names(folder: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(folder)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    #[cfg(unix)]
    #[test]
    fn a_finished_video_lands_under_its_title_with_its_subtitles_beside_it() {
        let (folder, tools) = stand_in(
            "finished",
            "#!/bin/sh\n\
             echo 'pookye-page {\"title\": \"100% sea\", \"format_id\": \"0\", \"filesize\": 6}'\n\
             echo 'pookye-tracks NA'\n\
             echo 'pookye-progress 3 6 NA NA 0'\n\
             printf 'video!' > video.mp4; echo text > video.en.srt\n\
             echo 'pookye-file \"video.mp4\"'\n",
        );
        std::fs::write(folder.join("100% sea.mp4"), "older").unwrap();
        let subtitles = SubtitleChoice { code: "en".into(), automatic: false, inside: false };
        let choice = VideoChoice { subtitles: Some(subtitles), ..Default::default() };
        let progress = Progress::new();
        let slot = Mutex::new(None);
        let missing = run(&tools, &job(&folder, choice.clone()), &progress, &slot);
        assert_eq!(missing, Err(INSTALL_HINT.to_string()));
        assert_eq!(names(&folder), ["100% sea.mp4"], "a missing ffmpeg leaves nothing behind");

        let tools = Tools { ffmpeg: "/bin/false".into(), ..tools };
        run(&tools, &job(&folder, choice), &progress, &slot).unwrap();
        assert_eq!(names(&folder), ["100% sea (1).en.srt", "100% sea (1).mp4", "100% sea.mp4"]);
        assert_eq!(slot.lock().unwrap().as_deref(), Some("100% sea (1).mp4"));
        assert_eq!((progress.bytes(), progress.total()), (6, 6));
        let _ = std::fs::remove_dir_all(folder.parent().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_or_stopped_download_leaves_no_folder_behind() {
        let (folder, tools) = stand_in(
            "failed",
            "#!/bin/sh\necho half > video.mp4.part\n\
             echo 'ERROR: [youtube] abc: Private video. Sign in' >&2\nexit 1\n",
        );
        let slot = Mutex::new(None);
        let failed = run(&tools, &job(&folder, VideoChoice::default()), &Progress::new(), &slot);
        assert!(failed.unwrap_err().contains("private"));
        assert!(names(&folder).is_empty());
        let _ = std::fs::remove_dir_all(folder.parent().unwrap());

        let (folder, tools) = stand_in(
            "live",
            "#!/bin/sh\necho 'pookye-page {\"title\": \"Now\", \"is_live\": true}'\nexec sleep 30\n",
        );
        let live = run(&tools, &job(&folder, VideoChoice::default()), &Progress::new(), &slot);
        assert_eq!(live, Err(LIVE.to_string()));
        assert!(names(&folder).is_empty());
        let _ = std::fs::remove_dir_all(folder.parent().unwrap());

        let (folder, tools) =
            stand_in("stopped", "#!/bin/sh\necho half > video.mp4.part\nexec sleep 30\n");
        let progress = Progress::new();
        let started = Instant::now();
        thread::scope(|scope| {
            let running = scope.spawn(|| run(&tools, &job(&folder, VideoChoice::default()), &progress, &slot));
            thread::sleep(Duration::from_millis(300));
            progress.cancel.store(true, Ordering::Relaxed);
            assert_eq!(running.join().unwrap(), Err(STOPPED.to_string()));
        });
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(names(&folder).is_empty());
        let _ = std::fs::remove_dir_all(folder.parent().unwrap());
    }
}
