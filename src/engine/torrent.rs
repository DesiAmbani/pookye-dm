//! Torrents: aria2 does the BitTorrent work, as a separate program with one process per
//! torrent, controlled over its local interface.
//!
//! A torrent's names come from strangers. One that names anything but plain files inside
//! its own folder is refused, and aria2 writes into a work folder of its own, so it never
//! meets a file that was there already.

use std::fs;
use std::io;
use std::net::{IpAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use ring::digest;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

use super::download::{
    is_plain_name, move_unique, move_unique_folder, sanitize_name, set_error,
};
use super::tools::{command, kill, path as tool_path, Tool};
use super::{Job, Limiter, Progress};

/// The largest torrent file that is opened.
pub(crate) const MAX_TORRENT: u64 = 20 * 1024 * 1024;
const MAX_FILES: usize = 50_000;
/// How the name of a work folder starts. The torrent's own hash follows.
const SCRATCH: &str = ".pookye-torrent-";
/// How long a magnet link may look before the person hears that nobody answered.
const LOOK_FOR: Duration = Duration::from_secs(180);
const POLL: Duration = Duration::from_millis(500);
/// Shared with others while a torrent runs, at most.
const SHARE: u64 = 1024 * 1024;
pub const NEEDS_ARIA2: &str = "Torrents need aria2. Install it in Settings, under Tools";
pub const NO_PROXY: &str =
    "Torrents can't go through your proxy. Turn it off in Settings to use them";

#[derive(Clone, Debug, PartialEq)]
pub struct TorrentInfo {
    pub name: String,
    pub files: Vec<TorrentFile>,
    pub total: u64,
    /// The hash that names this torrent, as 40 hex digits.
    hash: String,
    /// It holds a folder, though maybe with only one file in it.
    folder: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TorrentFile {
    /// As aria2 counts, from 1. There can be gaps.
    pub index: usize,
    /// Inside the torrent's own folder, with `/` between the parts.
    pub path: String,
    pub bytes: u64,
}

/// What to download. It travels in `RequestContext::torrent`; with it, the link of a job
/// is only there to be shown and copied.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TorrentChoice {
    /// The app's own copy, made by `keep`.
    pub file: PathBuf,
    /// The `index` of each ticked file; empty means all.
    pub files: Vec<usize>,
}

/// Whether a text is a magnet link aria2 can follow: one with a whole hash.
pub fn is_magnet(text: &str) -> bool {
    let Some((scheme, query)) = text.split_once("?") else { return false };
    scheme.eq_ignore_ascii_case("magnet:")
        && !text.contains(|c: char| c.is_control() || c.is_whitespace() || c == '"')
        && query.split('&').any(|part| {
            let Some((name, value)) = part.split_once('=') else { return false };
            let hash = value.get(..9).filter(|urn| urn.eq_ignore_ascii_case("urn:btih:"));
            let hash = hash.and_then(|_| value.get(9..)).unwrap_or_default().as_bytes();
            name.eq_ignore_ascii_case("xt")
                && match hash.len() {
                    40 => hash.iter().all(u8::is_ascii_hexdigit),
                    32 => hash.iter().all(|c| c.is_ascii_alphabetic() || (b'2'..=b'7').contains(c)),
                    _ => false,
                }
        })
}

/// One value of a torrent file. Text stays bytes, as nobody promises an encoding.
enum Value<'a> {
    Number(i64),
    Text(&'a [u8]),
    List(Vec<Value<'a>>),
    Dict(Vec<(&'a [u8], Value<'a>)>),
}

impl<'a> Value<'a> {
    /// The last of a name that is given twice, as aria2 does: with another choice a
    /// torrent could show one thing and download another.
    fn get(&self, key: &str) -> Option<&Value<'a>> {
        let Value::Dict(entries) = self else { return None };
        entries.iter().rev().find(|(name, _)| *name == key.as_bytes()).map(|(_, value)| value)
    }

    fn text(&self) -> Option<&'a [u8]> {
        match self {
            Value::Text(text) => Some(text),
            _ => None,
        }
    }

    fn list(&self) -> Option<&[Value<'a>]> {
        match self {
            Value::List(list) => Some(list),
            _ => None,
        }
    }

    fn size(&self) -> Option<u64> {
        match self {
            Value::Number(number) => u64::try_from(*number).ok(),
            _ => None,
        }
    }
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
    /// How many more values it may make: a file of 20 MB could hold 10 million.
    left: usize,
    /// Where the `info` part of the outer dictionary is, which the hash is made from.
    info: Option<(usize, usize)>,
}

impl<'a> Reader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Reader { data, at: 0, left: 2_000_000, info: None }
    }

    /// The bytes up to `end`, and moves past it. No number is longer than 20 digits.
    fn until(&mut self, end: u8) -> Option<&'a str> {
        let rest = self.data.get(self.at..)?;
        let length = rest.iter().take(21).position(|byte| *byte == end)?;
        self.at += length + 1;
        std::str::from_utf8(&rest[..length]).ok()
    }

    fn string(&mut self) -> Option<&'a [u8]> {
        let length: usize = self.until(b':')?.parse().ok()?;
        let end = self.at.checked_add(length)?;
        let text = self.data.get(self.at..end)?;
        self.at = end;
        Some(text)
    }

    fn value(&mut self, depth: usize) -> Option<Value<'a>> {
        self.left = self.left.checked_sub(1)?;
        if depth > 32 {
            return None;
        }
        match *self.data.get(self.at)? {
            b'i' => {
                self.at += 1;
                Some(Value::Number(self.until(b'e')?.parse().ok()?))
            }
            b'l' => {
                self.at += 1;
                let mut list = Vec::new();
                while *self.data.get(self.at)? != b'e' {
                    list.push(self.value(depth + 1)?);
                }
                self.at += 1;
                Some(Value::List(list))
            }
            b'd' => {
                self.at += 1;
                let mut entries: Vec<(&[u8], Value)> = Vec::new();
                while *self.data.get(self.at)? != b'e' {
                    let name = self.string()?;
                    let start = self.at;
                    let value = self.value(depth + 1)?;
                    if depth == 0 && name == b"info" {
                        // Two would let this app and aria2 look at different ones.
                        if self.info.replace((start, self.at)).is_some() {
                            return None;
                        }
                    }
                    entries.push((name, value));
                }
                self.at += 1;
                Some(Value::Dict(entries))
            }
            _ => Some(Value::Text(self.string()?)),
        }
    }
}

/// Reads a .torrent file's bytes. Pure and quick.
pub fn read_file(bytes: &[u8]) -> Result<TorrentInfo, String> {
    let damaged = || "This torrent file is damaged".to_string();
    if bytes.len() as u64 > MAX_TORRENT {
        return Err("This torrent file is too large".to_string());
    }
    let mut reader = Reader::new(bytes);
    let all = reader.value(0).ok_or_else(damaged)?;
    let (start, end) = reader.info.ok_or_else(damaged)?;
    let info = all.get("info").ok_or_else(damaged)?;
    let Some(pieces) = info.get("pieces").and_then(Value::text) else {
        return Err(if info.get("meta version").is_some() {
            "This newer kind of torrent (version 2) can't be opened yet".to_string()
        } else {
            damaged()
        });
    };

    // Shown as they can be; aria2 decides what an odd encoding becomes on the disk.
    let part = |value: &Value| -> Result<String, String> {
        let text = String::from_utf8_lossy(value.text().ok_or_else(damaged)?).into_owned();
        // The rules of Windows, everywhere: what is odd there is no loss here.
        if is_plain_name(&text) {
            Ok(text)
        } else {
            Err("This torrent has file names that Windows doesn't allow, so it was not opened"
                .to_string())
        }
    };
    let name = part(info.get("name.utf-8").or_else(|| info.get("name")).ok_or_else(damaged)?)?;
    let mut total = 0u64;
    let mut wanted = Vec::new();
    let folder = info.get("files").is_some();
    if folder {
        let files = info.get("files").and_then(Value::list).ok_or_else(damaged)?;
        if files.is_empty() {
            return Err(damaged());
        }
        if files.len() > MAX_FILES {
            return Err(format!("This torrent has more than {MAX_FILES} files"));
        }
        for (at, file) in files.iter().enumerate() {
            let bytes = file.get("length").and_then(Value::size).ok_or_else(damaged)?;
            total = total.checked_add(bytes).ok_or_else(damaged)?;
            let parts = file.get("path.utf-8").or_else(|| file.get("path"));
            let parts = parts.and_then(Value::list).filter(|parts| !parts.is_empty());
            let parts = parts.ok_or_else(damaged)?;
            // Filler that only lines up the pieces is not offered.
            let filler = file.get("attr").and_then(Value::text).is_some_and(|a| a.contains(&b'p'));
            let path = parts.iter().map(part).collect::<Result<Vec<_>, _>>()?.join("/");
            if !filler {
                wanted.push(TorrentFile { index: at + 1, path, bytes });
            }
        }
    } else {
        total = info.get("length").and_then(Value::size).ok_or_else(damaged)?;
        wanted.push(TorrentFile { index: 1, path: name.clone(), bytes: total });
    }
    let piece = info.get("piece length").and_then(Value::size).filter(|size| *size > 0);
    let piece = piece.ok_or_else(damaged)?;
    if pieces.len() % 20 != 0 || total.div_ceil(piece) != pieces.len() as u64 / 20 || total == 0 {
        return Err(damaged());
    }
    let hash = digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, &bytes[start..end]);
    Ok(TorrentInfo {
        name,
        total: wanted.iter().map(|file| file.bytes).sum(),
        files: wanted,
        hash: hex(hash.as_ref()),
        folder,
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_kept(file: &Path) -> Result<TorrentInfo, String> {
    let gone = |_| "The torrent's own data is gone. Open the torrent again".to_string();
    read_file(&fs::read(file).map_err(gone)?)
}

/// Where the app keeps the torrents of its queue.
fn kept_folder() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("pookye-kept-{}", std::process::id()));
    }
    crate::store::config_dir().join("torrents")
}

/// Keeps the torrent's own data beside the queue, so a restart needs no network for it.
pub fn keep(bytes: &[u8]) -> Result<PathBuf, String> {
    let hash = read_file(bytes)?.hash;
    let folder = kept_folder();
    let file = folder.join(format!("{hash}.torrent"));
    // A running aria2 may be reading it.
    if fs::read(&file).is_ok_and(|had| had == bytes) {
        return Ok(file);
    }
    let new = folder.join(format!("{hash}.new"));
    fs::create_dir_all(&folder)
        .and_then(|()| fs::write(&new, bytes))
        .and_then(|()| fs::rename(&new, &file))
        .map_err(|error| format!("Couldn't keep the torrent: {error}"))?;
    Ok(file)
}

/// Removes kept torrents that no job in the queue needs.
pub(super) fn forget_all_but(used: &[&TorrentChoice]) {
    for entry in fs::read_dir(kept_folder()).into_iter().flatten().flatten() {
        let path = entry.path();
        let ending = path.extension().and_then(|ending| ending.to_str()).unwrap_or_default();
        // The settings files are from an app that was killed.
        if matches!(ending, "torrent" | "conf") && !used.iter().any(|choice| choice.file == path) {
            let _ = fs::remove_file(path);
        }
    }
}

fn random(count: usize) -> Result<String, String> {
    let mut bytes = vec![0; count];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| "Windows gave no random numbers".to_string())?;
    Ok(hex(&bytes))
}

/// What every start of aria2 has in common, as lines of its settings file.
fn common_lines(binds: &[IpAddr]) -> Vec<String> {
    let mut lines: Vec<String> = [
        "quiet=true",
        "file-allocation=none",
        "follow-torrent=false",
        "seed-time=0",
        "max-connection-per-server=8",
        // It writes into a folder of its own, so this never reaches anybody's file.
        "continue=true",
        "allow-overwrite=true",
        "auto-file-renaming=false",
        "bt-remove-unselected-file=true",
        "auto-save-interval=10",
    ]
    .map(String::from)
    .into();
    lines.push(format!("stop-with-process={}", std::process::id()));
    if cfg!(test) {
        // Tests stay on this machine.
        lines.extend(["enable-dht=false", "bt-enable-lpd=false"].map(String::from));
    } else {
        lines.push("enable-dht=true".to_string());
        // The search on the local network goes out everywhere, whatever was chosen.
        lines.push(format!("bt-enable-lpd={}", binds.is_empty()));
        // Where the search for people starts the first time; later the file knows more.
        lines.push("dht-entry-point=router.bittorrent.com:6881".to_string());
        lines.push(format!("dht-file-path={}", kept_folder().join("dht.dat").display()));
    }
    // Only through the chosen networks, also when one of them drops.
    let addresses: Vec<String> = binds.iter().map(IpAddr::to_string).collect();
    match addresses.len() {
        0 => {}
        1 => lines.push(format!("interface={}", addresses[0])),
        _ => lines.push(format!("multiple-interface={}", addresses.join(","))),
    }
    if !addresses.is_empty() {
        lines.push("disable-ipv6=true".to_string());
    }
    lines
}

/// `1-3,7` for the files 1, 2, 3 and 7.
fn picked(files: &[usize]) -> String {
    let mut sorted = files.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for file in sorted {
        match spans.last_mut() {
            Some((_, last)) if *last + 1 == file => *last = file,
            _ => spans.push((file, file)),
        }
    }
    let span = |(first, last): &(usize, usize)| match first == last {
        true => first.to_string(),
        false => format!("{first}-{last}"),
    };
    spans.iter().map(span).collect::<Vec<_>>().join(",")
}

/// aria2 while it runs, with its settings file. Both are gone when this is dropped.
struct Aria2 {
    child: Child,
    settings: PathBuf,
}

impl Aria2 {
    fn start(folder: &Path, lines: &[String], what: &std::ffi::OsStr) -> Result<Self, String> {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let program = tool_path(Tool::Aria2).ok_or(NEEDS_ARIA2)?;
        // In the person's own folder, since it can hold the word that controls aria2.
        let own = kept_folder();
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let settings = own.join(format!("aria2-{}-{count}.conf", std::process::id()));
        fs::create_dir_all(&own)
            .and_then(|()| fs::write(&settings, lines.join("\n") + "\n"))
            .map_err(|error| format!("Couldn't start aria2: {error}"))?;
        let mut option = std::ffi::OsString::from("--conf-path=");
        option.push(&settings);
        let mut dir = std::ffi::OsString::from("--dir=");
        dir.push(folder);
        let mut cmd: Command = command(&program);
        // Nobody reads what it says, and a full pipe would stop it.
        cmd.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        match cmd.arg(option).arg(dir).arg("--").arg(what).spawn() {
            Ok(child) => Ok(Self { child, settings }),
            Err(error) => {
                let _ = fs::remove_file(settings);
                Err(format!("Couldn't start aria2: {error}"))
            }
        }
    }

    fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Aria2 {
    fn drop(&mut self) {
        if !self.ended() {
            kill(self.child.id());
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        let _ = fs::remove_file(&self.settings);
    }
}

/// Fetches what a magnet link describes. Blocking; `stop` ends it within a second.
pub fn read_magnet(
    link: &str,
    binds: &[IpAddr],
    stop: &AtomicBool,
) -> Result<(TorrentInfo, Vec<u8>), String> {
    if !is_magnet(link) {
        return Err("This magnet link isn't complete".to_string());
    }
    let folder = std::env::temp_dir().join(format!("pookye-magnet-{}", random(8)?));
    fs::create_dir(&folder).map_err(|error| format!("Couldn't start looking: {error}"))?;
    let result = look(link, binds, stop, &folder);
    remove_folder(&folder);
    result
}

fn look(
    link: &str,
    binds: &[IpAddr],
    stop: &AtomicBool,
    folder: &Path,
) -> Result<(TorrentInfo, Vec<u8>), String> {
    let mut lines = common_lines(binds);
    lines.push("bt-metadata-only=true".to_string());
    lines.push("bt-save-metadata=true".to_string());
    let mut aria2 = Aria2::start(folder, &lines, link.as_ref())?;
    let started = Instant::now();
    while !aria2.ended() {
        if stop.load(Ordering::Relaxed) {
            return Err("Stopped".to_string());
        }
        if started.elapsed() > LOOK_FOR {
            return Err("Nobody who has this could be found. Try again later".to_string());
        }
        thread::sleep(Duration::from_millis(100));
    }
    let made = fs::read_dir(folder).into_iter().flatten().flatten().map(|entry| entry.path());
    let mut made = made.filter(|path| path.extension().is_some_and(|ending| ending == "torrent"));
    let made = made.next().ok_or("This magnet link could not be followed")?;
    let data = fs::read(made).map_err(|error| format!("Couldn't read the torrent: {error}"))?;
    Ok((read_file(&data)?, data))
}

/// What to fetch and where to.
pub(super) struct TorrentJob {
    pub choice: TorrentChoice,
    pub folder: PathBuf,
    pub binds: Vec<IpAddr>,
    pub proxy: bool,
}

/// Runs one torrent to its end, as `download::supervisor` does for a file.
pub(super) fn supervisor(
    job: TorrentJob,
    progress: Arc<Progress>,
    name_slot: Arc<Mutex<Option<String>>>,
    limiter: Arc<Limiter>,
) {
    let result = run(&job, &progress, &limiter);
    progress.people.store(0, Ordering::Relaxed);
    progress.sharing.store(0, Ordering::Relaxed);
    match result {
        Ok(Some(path)) => {
            if let (Ok(mut slot), Some(name)) = (name_slot.lock(), path.file_name()) {
                *slot = Some(name.to_string_lossy().to_string());
            }
        }
        // Stopped by the person.
        Ok(None) => {}
        Err(reason) => set_error(&progress, reason),
    }
    progress.finished.store(true, Ordering::Release);
}

/// The folder aria2 works in for this torrent. The same after a restart, so it carries on.
fn scratch(folder: &Path, hash: &str) -> PathBuf {
    folder.join(format!("{SCRATCH}{hash}"))
}

/// A work folder that is in use. An aria2 that was just stopped needs a moment to leave.
struct Claim(PathBuf);

static CLAIMED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

impl Claim {
    /// Waits until nobody else has it. None when `give_up` says so first.
    fn new(dir: &Path, give_up: impl Fn() -> bool) -> Option<Self> {
        loop {
            {
                let mut claimed = CLAIMED.lock().unwrap_or_else(PoisonError::into_inner);
                if !claimed.iter().any(|other| other == dir) {
                    claimed.push(dir.to_path_buf());
                    return Some(Self(dir.to_path_buf()));
                }
            }
            if give_up() {
                return None;
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        CLAIMED.lock().unwrap_or_else(PoisonError::into_inner).retain(|dir| *dir != self.0);
    }
}

/// The work folder of a job, to be deleted with it.
pub(super) fn leftovers(choice: &TorrentChoice, folder: &Path) -> Option<PathBuf> {
    Some(scratch(folder, &read_kept(&choice.file).ok()?.hash))
}

/// Removes a work folder, or a finished torrent's files and the folders that are empty then. Anything the
/// person put beside them stays.
pub(super) fn remove_made(choice: &TorrentChoice, made: &Path) {
    if made.file_name().is_some_and(|name| name.to_string_lossy().starts_with(SCRATCH)) {
        let started = Instant::now();
        let _claim = Claim::new(made, || started.elapsed() > Duration::from_secs(10));
        return remove_folder(made);
    }
    let Ok(info) = read_kept(&choice.file) else { return };
    if !info.folder {
        let _ = fs::remove_file(made);
        return;
    }
    let mut folders = vec![made.to_path_buf()];
    for file in &info.files {
        let path = made.join(&file.path);
        let _ = fs::remove_file(&path);
        let above = path.ancestors().skip(1).take_while(|folder| *folder != made);
        folders.extend(above.map(Path::to_path_buf));
    }
    // The deepest first; one that still holds something is left alone.
    folders.sort_by_key(|folder| std::cmp::Reverse(folder.components().count()));
    folders.dedup();
    for folder in folders {
        let _ = fs::remove_dir(folder);
    }
}

/// Windows keeps the files of a program that was just killed for a moment.
fn remove_folder(folder: &Path) {
    for _ in 0..30 {
        if fs::remove_dir_all(folder).is_ok() || !folder.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

fn cannot_save(error: io::Error) -> String {
    match error.kind() {
        io::ErrorKind::StorageFull => "The disk is full".to_string(),
        _ => format!("Can't save in this folder: {error}"),
    }
}

/// Fetches the torrent, and gives what it made its place. `None` when it was stopped.
fn run(job: &TorrentJob, progress: &Progress, limiter: &Limiter) -> Result<Option<PathBuf>, String> {
    if job.proxy {
        // Going around it would show the person's address to strangers.
        return Err(NO_PROXY.to_string());
    }
    let info = read_kept(&job.choice.file)?;
    let all = job.choice.files.is_empty();
    let chosen = info.files.iter().filter(|file| all || job.choice.files.contains(&file.index));
    let total: u64 = chosen.map(|file| file.bytes).sum();
    progress.total.store(total, Ordering::Relaxed);
    let dir = scratch(&job.folder, &info.hash);
    let stopped = || progress.cancel.load(Ordering::Relaxed);
    let Some(_claim) = Claim::new(&dir, stopped) else { return Ok(None) };
    fs::create_dir_all(&dir).map_err(cannot_save)?;

    while !fetch(job, &info, total, &dir, progress, limiter)? {
        if progress.cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        // Paused. aria2 is gone meanwhile, and carries on from its notes afterwards.
        while progress.pause.load(Ordering::Relaxed) && !progress.cancel.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(100));
        }
    }
    let made = place(&info, &dir, &job.folder)?;
    remove_folder(&dir);
    progress.bytes.store(total, Ordering::Relaxed);
    Ok(Some(made))
}

/// Moves what aria2 made out of the work folder. It is looked for rather than guessed,
/// since aria2 writes names in an unknown encoding its own way.
fn place(info: &TorrentInfo, dir: &Path, folder: &Path) -> Result<PathBuf, String> {
    let entries = fs::read_dir(dir).map_err(cannot_save)?.flatten().map(|entry| entry.path());
    let made = entries
        .filter(|path| path.extension().map_or(true, |ending| ending != "aria2"))
        .find(|path| path.is_dir() == info.folder)
        .ok_or("aria2 saved nothing")?;
    // Windows allows fewer characters than a torrent.
    let name = sanitize_name(&info.name);
    if info.folder {
        move_unique_folder(&made, folder, &name)
    } else {
        move_unique(&made, folder, &name)
    }
    .map_err(cannot_save)
}

/// One start of aria2. True when everything has arrived, false when the person paused or
/// stopped it.
fn fetch(
    job: &TorrentJob,
    info: &TorrentInfo,
    total: u64,
    dir: &Path,
    progress: &Progress,
    limiter: &Limiter,
) -> Result<bool, String> {
    let secret = random(16)?;
    let gid = random(8)?;
    let port = TcpListener::bind("127.0.0.1:0")
        .and_then(|listener| listener.local_addr())
        .map_err(|error| format!("Couldn't start aria2: {error}"))?
        .port();
    let mut lines = common_lines(&job.binds);
    lines.extend([
        "enable-rpc=true".to_string(),
        "rpc-listen-all=false".to_string(),
        format!("rpc-listen-port={port}"),
        format!("rpc-secret={secret}"),
        format!("gid={gid}"),
    ]);
    // Named one by one also when all are wanted, or it would keep the filler too.
    let filler = info.files.last().is_some_and(|file| file.index != info.files.len());
    if info.folder && (filler || !job.choice.files.is_empty()) {
        let all: Vec<usize> = info.files.iter().map(|file| file.index).collect();
        let chosen = if job.choice.files.is_empty() { &all } else { &job.choice.files };
        lines.push(format!("select-file={}", picked(chosen)));
    }
    let mut limit = limiter.rate();
    lines.extend(limits(limit).map(|(name, value)| format!("{name}={value}")));
    let mut aria2 = Aria2::start(dir, &lines, job.choice.file.as_os_str())?;
    let remote = Remote::new(port, secret)?;

    let started = Instant::now();
    let mut answered = None;
    loop {
        let paused = progress.pause.load(Ordering::Relaxed);
        if paused || progress.cancel.load(Ordering::Relaxed) {
            progress.people.store(0, Ordering::Relaxed);
            progress.sharing.store(0, Ordering::Relaxed);
            remote.close(&mut aria2);
            return Ok(false);
        }
        if aria2.ended() {
            // It refuses to start on a network that is not there, which is how it should be.
            return Err(if answered.is_none() && !job.binds.is_empty() {
                "A network this torrent was started on isn't connected. Connect it, or add \
                 the torrent again"
            } else {
                "aria2 stopped by itself. Try again"
            }
            .to_string());
        }
        let rate = limiter.rate();
        if rate != limit {
            let limits: serde_json::Map<String, Json> =
                limits(rate).map(|(name, value)| (name.to_string(), json!(value))).into_iter().collect();
            if remote.ask("aria2.changeGlobalOption", json!([limits])).is_some() {
                limit = rate;
            }
        }
        let keys = json!(["status", "completedLength", "totalLength", "uploadSpeed", "connections", "errorCode"]);
        match remote.ask("aria2.tellStatus", json!([gid, keys])) {
            Some(status) => {
                answered = Some(Instant::now());
                let number = |key: &str| -> u64 {
                    status[key].as_str().and_then(|text| text.parse().ok()).unwrap_or(0)
                };
                // aria2 counts whole pieces, also the ends that lie in files nobody ticked.
                let part = number("completedLength") as f64 / number("totalLength").max(1) as f64;
                let bytes = (part.min(1.0) * total as f64) as u64;
                progress.bytes.store(bytes, Ordering::Relaxed);
                progress.people.store(number("connections") as u32, Ordering::Relaxed);
                progress.sharing.store(number("uploadSpeed"), Ordering::Relaxed);
                match status["status"].as_str() {
                    Some("complete") => {
                        remote.close(&mut aria2);
                        return Ok(true);
                    }
                    Some("error") => {
                        remote.close(&mut aria2);
                        return Err(reason(number("errorCode")));
                    }
                    _ => {}
                }
            }
            // It may check what it has first, which takes a while for a large torrent.
            None if answered.unwrap_or(started).elapsed() > Duration::from_secs(60) => {
                return Err("aria2 doesn't answer. Try again".to_string());
            }
            None => {}
        }
        thread::sleep(if answered.is_some() { POLL } else { Duration::from_millis(100) });
    }
}

/// How fast it may fetch and share, from the app's limit; 0 is none.
/// shortcut: two torrents at once get the limit each; share it if that matters.
fn limits(rate: u64) -> [(&'static str, String); 2] {
    let share = if rate == 0 { SHARE } else { SHARE.min(rate / 4).max(1024) };
    [
        ("max-overall-download-limit", rate.to_string()),
        ("max-overall-upload-limit", share.to_string()),
    ]
}

/// aria2's reasons, in plain words.
fn reason(code: u64) -> String {
    match code {
        9 => "The disk is full".to_string(),
        14..=18 => "Can't save in this folder".to_string(),
        26 => "This torrent file is damaged".to_string(),
        code => format!("aria2 stopped with error {code}. Try again"),
    }
}

/// aria2's local interface.
struct Remote {
    client: reqwest::blocking::Client,
    url: String,
    secret: String,
}

impl Remote {
    fn new(port: u16, secret: String) -> Result<Self, String> {
        let client = reqwest::blocking::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .build()
            .map_err(|_| "Couldn't talk to aria2".to_string())?;
        Ok(Self { client, url: format!("http://127.0.0.1:{port}/jsonrpc"), secret })
    }

    fn ask(&self, method: &str, with: Json) -> Option<Json> {
        let mut params = vec![json!(format!("token:{}", self.secret))];
        params.extend(with.as_array().into_iter().flatten().cloned());
        let body = json!({ "jsonrpc": "2.0", "id": "1", "method": method, "params": params });
        let answer = self.client.post(&self.url).body(body.to_string()).send().ok()?;
        let mut answer: Json = serde_json::from_str(&answer.text().ok()?).ok()?;
        Some(answer.get_mut("result")?.take())
    }

    /// Lets it write its notes and leave. It is killed when that takes too long.
    fn close(&self, aria2: &mut Aria2) {
        self.ask("aria2.forceShutdown", json!([]));
        let asked = Instant::now();
        while !aria2.ended() && asked.elapsed() < Duration::from_secs(3) {
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Job {
    pub fn is_torrent(&self) -> bool {
        self.context.torrent.is_some()
    }

    /// People connected and bytes per second out, for the row; None when the job is no
    /// torrent.
    pub fn swarm(&self) -> Option<(u32, f64)> {
        self.is_torrent().then(|| {
            (
                self.progress.people.load(Ordering::Relaxed),
                self.progress.sharing.load(Ordering::Relaxed) as f64,
            )
        })
    }
}

#[cfg(test)]
mod tests;
