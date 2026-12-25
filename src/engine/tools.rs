//! The other people's programs Pookye uses: installing them and finding them.
//!
//! yt-dlp, ffmpeg, Deno and MuPDF are downloaded from their makers when they are
//! first needed. Each download lands in a folder of its own that `path` never looks
//! in, and only moves into place once its SHA-256 matches and it has started.

use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use reqwest::blocking::Client;
use reqwest::header::RANGE;
use ring::digest::{Context, SHA256};

use super::{CHUNK, USER_AGENT_VALUE};

/// The reason an install that was stopped ends with.
const STOPPED: &str = "Stopped";
/// No list of fingerprints is near this size, and no tool is near the other.
const MAX_LIST: usize = 1024 * 1024;
const MAX_DOWNLOAD: u64 = 1024 * 1024 * 1024;
/// How often a wait looks whether it should stop.
const TICK: Duration = Duration::from_millis(50);
/// The first start of a program can be slow while Windows scans it.
const START_LIMIT: Duration = Duration::from_secs(60);
const UNPACK_LIMIT: Duration = Duration::from_secs(600);
/// How long something that holds a new file is waited for.
const PATIENCE: Duration = Duration::from_millis(if cfg!(test) { 1000 } else { 5000 });

// Deno is first asked for by the YouTube window.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    YtDlp,
    Ffmpeg,
    Deno,
    Mupdf,
    Aria2,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::Ffmpeg => "ffmpeg",
            Tool::Deno => "Deno",
            Tool::Mupdf => "MuPDF",
            Tool::Aria2 => "aria2",
        }
    }

    /// The size of the download.
    pub fn megabytes(self) -> u32 {
        match self {
            Tool::YtDlp => 23,
            Tool::Ffmpeg => 91,
            Tool::Deno => 42,
            Tool::Mupdf => 31,
            Tool::Aria2 => 3,
        }
    }

    /// Its program without `.exe`, also the name of its folder.
    fn program(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::Ffmpeg => "ffmpeg",
            Tool::Deno => "deno",
            Tool::Mupdf => "mutool",
            Tool::Aria2 => "aria2c",
        }
    }
}

/// Where a tool comes from and how its download is checked.
struct Source {
    url: String,
    /// Only these bytes of it, first and last.
    range: Option<(u64, u64)>,
    check: Check,
    holds: Holds,
    program: &'static str,
}

enum Check {
    /// The download's SHA-256 is in the list at this address.
    Listed(String),
    /// The program itself has this SHA-256, whatever it arrived in.
    Program(String),
}

enum Holds {
    /// The program itself.
    Program,
    /// A zip, of which only the program is kept.
    Zip,
    /// A zip, of which this folder is kept whole: the program needs what is beside it.
    ZipFolder(&'static str),
}

fn source(tool: Tool) -> Source {
    let listed = |url: &str, list: &str, holds, program| Source {
        url: url.to_string(),
        range: None,
        check: Check::Listed(list.to_string()),
        holds,
        program,
    };
    match tool {
        Tool::YtDlp => listed(
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe",
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/SHA2-256SUMS",
            Holds::Program,
            "yt-dlp.exe",
        ),
        Tool::Ffmpeg => listed(
            "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl-shared.zip",
            "https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/checksums.sha256",
            Holds::ZipFolder("ffmpeg-master-latest-win64-gpl-shared/bin"),
            "ffmpeg.exe",
        ),
        Tool::Deno => listed(
            "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip",
            "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip.sha256sum",
            Holds::Zip,
            "deno.exe",
        ),
        // One entry of the zip: the rest of it is not needed.
        Tool::Mupdf => Source {
            url: "https://github.com/ArtifexSoftware/mupdf-downloads/releases/download/1.27.0/mupdf-1.27.0-windows.zip".to_string(),
            range: Some((61_178_038, 93_471_867)),
            check: Check::Program(
                "2a2520e7e39f79d39b86faef8e47cdd865c67f11c8d071d4acbe5baa43281d73".to_string(),
            ),
            holds: Holds::Zip,
            program: "mutool.exe",
        },
        Tool::Aria2 => Source {
            url: "https://github.com/aria2/aria2/releases/download/release-1.37.0/aria2-1.37.0-win-64bit-build1.zip".to_string(),
            range: None,
            check: Check::Program(
                "be2099c214f63a3cb4954b09a0becd6e2e34660b886d4c898d260febfe9d70c2".to_string(),
            ),
            holds: Holds::Zip,
            program: "aria2c.exe",
        },
    }
}

/// The app's own folder for tools, or None when this user has no such place.
fn own_folder() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("PookyeDM").join("tools"))
}

/// Where a usable copy is: the app's own folder, then `tools` beside the app, then PATH.
pub fn path(tool: Tool) -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join("tools")));
    let search = std::env::var_os("PATH").unwrap_or_default();
    look(tool, own_folder(), beside, &search)
}

fn look(
    tool: Tool,
    own: Option<PathBuf>,
    beside: Option<PathBuf>,
    search: &OsStr,
) -> Option<PathBuf> {
    let program = format!("{}{}", tool.program(), std::env::consts::EXE_SUFFIX);
    own.map(|dir| dir.join(tool.program()))
        .into_iter()
        .chain(beside)
        // A relative entry means whatever folder the app was started from.
        .chain(std::env::split_paths(search).filter(|dir| dir.is_absolute()))
        .map(|dir| dir.join(&program))
        .find(|path| path.is_file())
}

/// First line the program prints about its version, or None when it does not run.
#[allow(dead_code)] // The Settings page shows it.
pub fn version(tool: Tool) -> Option<String> {
    version_of(tool, &path(tool)?, &AtomicBool::new(false))
}

fn version_of(tool: Tool, program: &Path, stop: &AtomicBool) -> Option<String> {
    let flag = match tool {
        Tool::YtDlp | Tool::Deno | Tool::Aria2 => "--version",
        Tool::Ffmpeg => "-version",
        Tool::Mupdf => "-v",
    };
    let mut child = patiently(stop, || command(program).arg(flag).spawn()).ok()?;
    if !succeeds(&mut child, START_LIMIT, stop) {
        return None;
    }
    // MuPDF answers on stderr. shortcut: read after the program ends, so an answer larger
    // than the pipe (64 KB) counts as not starting; read on a thread if a tool ever says more.
    let mut text = Vec::new();
    child.stdout.take()?.read_to_end(&mut text).ok()?;
    child.stderr.take()?.read_to_end(&mut text).ok()?;
    String::from_utf8_lossy(&text)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

/// A child process that never flashes a console window.
pub(crate) fn command(program: &Path) -> Command {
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

/// One of Windows' own programs, by full path so that no other one is started.
#[cfg(windows)]
fn system_program(name: &str) -> PathBuf {
    let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
    PathBuf::from(windows).join("System32").join(name)
}

pub(crate) fn kill(pid: u32) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = Command::new(system_program("taskkill.exe"))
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

/// Waits for a program to end well. Kills it when it takes too long or `stop` is set.
fn succeeds(child: &mut Child, limit: Duration, stop: &AtomicBool) -> bool {
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if !stop.load(Ordering::Relaxed) && started.elapsed() < limit => {
                thread::sleep(TICK);
            }
            _ => {
                kill(child.id());
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// An install on its way. It ends with `Err("Stopped")` after `stop`.
pub struct Installing {
    state: Mutex<State>,
    stop: AtomicBool,
}

struct State {
    tool: Option<Tool>,
    /// How much of `tool` has arrived, from 0 to 1.
    part: f32,
    /// Megabytes of the tools before it, and of all of them.
    before: u32,
    all: u32,
    result: Option<Result<(), String>>,
}

impl Installing {
    /// The one being fetched now.
    pub fn tool(&self) -> Option<Tool> {
        self.state().tool
    }

    /// Over all requested tools, by size.
    pub fn fraction(&self) -> f32 {
        let state = self.state();
        let now = state.tool.map_or(0.0, |tool| tool.megabytes() as f32 * state.part);
        (state.before as f32 + now) / state.all.max(1) as f32
    }

    /// None while running.
    pub fn result(&self) -> Option<Result<(), String>> {
        self.state().result.clone()
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Installing {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn go_on(&self) -> Result<(), String> {
        if self.stop.load(Ordering::Relaxed) {
            return Err(STOPPED.to_string());
        }
        Ok(())
    }
}

/// Installs the given tools one after the other on its own thread.
pub fn install(tools: &[Tool], proxy: Option<String>) -> Arc<Installing> {
    let jobs = tools.iter().map(|tool| (*tool, source(*tool))).collect();
    install_into(own_folder(), jobs, proxy, true)
}

fn install_into(
    folder: Option<PathBuf>,
    jobs: Vec<(Tool, Source)>,
    proxy: Option<String>,
    https_only: bool,
) -> Arc<Installing> {
    let installing = Arc::new(Installing {
        state: Mutex::new(State {
            tool: jobs.first().map(|(tool, _)| *tool),
            part: 0.0,
            before: 0,
            all: jobs.iter().map(|(tool, _)| tool.megabytes()).sum(),
            result: None,
        }),
        stop: AtomicBool::new(false),
    });
    let shared = installing.clone();
    thread::spawn(move || {
        let result = client(proxy.as_deref(), https_only)
            .and_then(|client| install_all(folder, &jobs, &client, &shared));
        let mut state = shared.state();
        state.tool = None;
        state.result = Some(result);
    });
    installing
}

/// `https_only` also refuses a redirect to a plain http address.
fn client(proxy: Option<&str>, https_only: bool) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(USER_AGENT_VALUE)
        .https_only(https_only)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120));
    if let Some(proxy) = proxy.map(str::trim).filter(|proxy| !proxy.is_empty()) {
        let proxy = reqwest::Proxy::all(proxy)
            .map_err(|e| format!("That proxy couldn't be used: {e}"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| format!("Couldn't start the HTTP client: {e}"))
}

fn install_all(
    folder: Option<PathBuf>,
    jobs: &[(Tool, Source)],
    client: &Client,
    installing: &Installing,
) -> Result<(), String> {
    let folder = folder.ok_or("This user has no folder where programs can be kept")?;
    fs::create_dir_all(&folder).map_err(|e| format!("Couldn't create {}: {e}", folder.display()))?;
    clear_leftovers(&folder);
    for (tool, source) in jobs {
        {
            let mut state = installing.state();
            state.tool = Some(*tool);
            state.part = 0.0;
        }
        install_one(*tool, source, &folder, client, installing)?;
        let mut state = installing.state();
        state.tool = None;
        state.before += tool.megabytes();
    }
    Ok(())
}

const WORK_PREFIX: &str = "new-";

/// The folder one install works in. It is new, so no other install (nor another copy of
/// the app) writes there between the check and the move, and it goes away with the install.
struct Work {
    dir: PathBuf,
    /// Where the finished tool goes.
    place: PathBuf,
}

impl Work {
    fn new(folder: &Path, tool: Tool) -> io::Result<Self> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let name = format!("{WORK_PREFIX}{}-{}", std::process::id(), now.as_nanos());
        let dir = folder.join(name);
        fs::create_dir(&dir)?;
        Ok(Self {
            dir,
            place: folder.join(tool.program()),
        })
    }

    /// Where the tool from before waits while the new one moves in.
    fn old(&self) -> PathBuf {
        self.dir.join("old")
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        // Neither the new tool nor the old one could be moved in: this is the last copy.
        if self.old().exists() && !self.place.exists() {
            return;
        }
        let _ = patiently(&AtomicBool::new(false), || match fs::remove_dir_all(&self.dir) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        });
    }
}

/// Removes what installs left when the app was closed under them. A day old, so that
/// it can't belong to another copy of the app that is installing now.
fn clear_leftovers(folder: &Path) {
    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let age = entry
            .metadata()
            .and_then(|metadata| metadata.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok());
        if entry.file_name().to_string_lossy().starts_with(WORK_PREFIX)
            && age.is_some_and(|age| age > DAY)
        {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn install_one(
    tool: Tool,
    source: &Source,
    folder: &Path,
    client: &Client,
    installing: &Installing,
) -> Result<(), String> {
    let name = tool.name();
    let unsaved = |e: io::Error| format!("Couldn't save {name}: {e}");
    let changed = || format!("{name} doesn't match its published fingerprint, so it was not installed");
    let work = Work::new(folder, tool).map_err(unsaved)?;
    let download = work.dir.join("download");
    let unpacked = work.dir.join("unpacked");
    let ready = work.dir.join("ready");
    let program = ready.join(source.program);
    let pinned = matches!(source.check, Check::Program(_));

    match &source.check {
        Check::Listed(list) => {
            let arrives_right = || {
                let wanted = fetch_listed_hash(tool, source, list, client, installing)?;
                fetch_file(tool, source, &download, client, installing)?;
                Ok::<_, String>(hash_file(&download).map_err(unsaved)? == wanted)
            };
            // A new release can come out between the two answers.
            if !arrives_right()? && !arrives_right()? {
                return Err(changed());
            }
        }
        Check::Program(_) => fetch_file(tool, source, &download, client, installing)?,
    }

    if !matches!(source.holds, Holds::Program) {
        fs::create_dir(&unpacked).map_err(unsaved)?;
        let whole = unpack(&unpacked, &installing.stop)
            .map_err(|e| format!("Couldn't unpack {name}: {e}"))?;
        installing.go_on()?;
        // A slice of a zip always ends in an error, and the program's own hash decides.
        if !whole && !pinned {
            return Err(format!("Couldn't unpack {name}, the disk may be full"));
        }
    }
    match source.holds {
        Holds::ZipFolder(inside) => rename(&unpacked.join(inside), &ready).map_err(unsaved)?,
        // Alone in a new folder: Windows loads a DLL that lies beside a program, and
        // nothing has checked what else the zip held.
        Holds::Program | Holds::Zip => {
            let found = match source.holds {
                Holds::Program => download,
                _ => unpacked.join(source.program),
            };
            fs::create_dir(&ready).map_err(unsaved)?;
            match rename(&found, &program) {
                Err(e) if pinned && e.kind() == io::ErrorKind::NotFound => return Err(changed()),
                moved => moved.map_err(unsaved)?,
            }
        }
    }
    if let Check::Program(wanted) = &source.check {
        let plain = fs::symlink_metadata(&program).is_ok_and(|found| found.is_file());
        if !plain || hash_file(&program).map_err(unsaved)? != *wanted {
            return Err(changed());
        }
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).map_err(unsaved)?;
    }
    // Started before the move, so a tool that worked is never traded for one that doesn't.
    let starts = version_of(tool, &program, &installing.stop).is_some();
    installing.go_on()?;
    if !starts {
        return Err(format!("{name} was downloaded but doesn't start on this PC"));
    }
    swap(tool, &ready, &work.place, &work.old())
}

/// Passes an answer's bytes to `take` as they arrive, with the size it announced. The
/// request has a thread of its own, so stopping never waits for a site that is silent.
fn fetch(
    tool: Tool,
    url: &str,
    range: Option<(u64, u64)>,
    client: &Client,
    installing: &Installing,
    mut take: impl FnMut(&[u8], Option<u64>) -> Result<(), String>,
) -> Result<(), String> {
    let name = tool.name();
    let mut request = client.get(url);
    if let Some((first, last)) = range {
        request = request.header(RANGE, format!("bytes={first}-{last}"));
    }
    let (sender, blocks) = mpsc::sync_channel::<Result<(Vec<u8>, Option<u64>), String>>(4);
    thread::spawn(move || {
        let mut response = match request.send() {
            Ok(response) => response,
            Err(e) => {
                let _ = sender.send(Err(format!("Couldn't download {name}: {}", e.without_url())));
                return;
            }
        };
        if !matches!(response.status().as_u16(), 200 | 206) {
            let status = response.status().as_u16();
            let _ = sender.send(Err(format!("Couldn't download {name}: the site answered HTTP {status}")));
            return;
        }
        let size = response.content_length();
        let mut block = vec![0; CHUNK];
        loop {
            let next = match response.read(&mut block) {
                Ok(0) => return,
                Ok(read) => Ok((block[..read].to_vec(), size)),
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => Err(format!("The download of {name} was cut off, try again")),
            };
            // Nobody listens any more after a stop or a failure.
            if sender.send(next).is_err() {
                return;
            }
        }
    });
    loop {
        installing.go_on()?;
        match blocks.recv_timeout(TICK) {
            Ok(block) => {
                let (block, size) = block?;
                take(&block, size)?;
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

fn fetch_listed_hash(
    tool: Tool,
    source: &Source,
    list: &str,
    client: &Client,
    installing: &Installing,
) -> Result<String, String> {
    let missing = || format!("The fingerprint of {} could not be found", tool.name());
    let mut text = Vec::new();
    fetch(tool, list, None, client, installing, |block, _| {
        if text.len() + block.len() > MAX_LIST {
            return Err(missing());
        }
        text.extend_from_slice(block);
        Ok(())
    })?;
    let file = source.url.rsplit('/').next().unwrap_or_default();
    listed_hash(&String::from_utf8_lossy(&text), file).ok_or_else(missing)
}

fn fetch_file(
    tool: Tool,
    source: &Source,
    target: &Path,
    client: &Client,
    installing: &Installing,
) -> Result<(), String> {
    let unsaved = |e: io::Error| format!("Couldn't save {}: {e}", tool.name());
    let mut file = File::create(target).map_err(unsaved)?;
    let mut done = 0;
    fetch(tool, &source.url, source.range, client, installing, |block, size| {
        done += block.len() as u64;
        if done > MAX_DOWNLOAD {
            return Err(format!("The download of {} is far larger than it should be", tool.name()));
        }
        file.write_all(block).map_err(unsaved)?;
        let size = size.unwrap_or(u64::from(tool.megabytes()) * 1024 * 1024);
        installing.state().part = (done as f32 / size.max(1) as f32).min(1.0);
        Ok(())
    })
}

/// The SHA-256 a list gives for a file, in lower case. Lists come as
/// `<hash>  <file>` lines, or as PowerShell's `Hash : <hash>` for a single file.
pub(crate) fn listed_hash(list: &str, file: &str) -> Option<String> {
    list.lines()
        .filter_map(|line| match line.split_once(':') {
            Some((key, hash)) if key.trim() == "Hash" => Some(hash.trim()),
            _ => {
                let (hash, name) = line.trim().split_once("  ")?;
                (name == file).then_some(hash)
            }
        })
        .find(|hash| hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase)
}

/// The SHA-256 of a file as it is on the disk, in lower case.
pub(crate) fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut context = Context::new(&SHA256);
    let mut block = vec![0; CHUNK];
    loop {
        match file.read(&mut block) {
            Ok(0) => break,
            Ok(read) => context.update(&block[..read]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    let digest = context.finish();
    Ok(digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

/// Unpacks the file `download` that lies beside the empty folder `into`. False when the
/// unpacking ended in an error.
fn unpack(into: &Path, stop: &AtomicBool) -> Result<bool, String> {
    #[cfg(windows)]
    let tar = system_program("tar.exe");
    #[cfg(not(windows))]
    let tar = PathBuf::from("bsdtar");
    let mut child = command(&tar)
        .args(["-xf", "../download"])
        // Relative names, as tar.exe loses letters of a user name outside the PC's language.
        .current_dir(into)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{} doesn't start: {e}", tar.display()))?;
    Ok(succeeds(&mut child, UNPACK_LIMIT, stop))
}

/// Tries again for a while: a new file can be held for a moment, by a virus scanner on
/// Windows or by another program that is just starting on Linux.
fn patiently<T>(stop: &AtomicBool, mut attempt: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let started = Instant::now();
    loop {
        match attempt() {
            Err(e)
                if e.kind() != io::ErrorKind::NotFound
                    && !stop.load(Ordering::Relaxed)
                    && started.elapsed() < PATIENCE =>
            {
                thread::sleep(TICK);
            }
            done => return done,
        }
    }
}

fn rename(from: &Path, to: &Path) -> io::Result<()> {
    patiently(&AtomicBool::new(false), || fs::rename(from, to))
}

/// Moves a finished tool to its place, with the old one put aside first.
fn swap(tool: Tool, ready: &Path, place: &Path, aside: &Path) -> Result<(), String> {
    // Moved, not deleted: deleting a tool that is in use would take half of it away.
    let had_one = place.exists();
    if had_one {
        rename(place, aside).map_err(|_| {
            format!("Close other downloads or conversions that use {}, then try again", tool.name())
        })?;
    }
    rename(ready, place).map_err(|e| {
        if had_one {
            let _ = rename(aside, place);
        }
        format!("Couldn't save {}: {e}", tool.name())
    })
}

#[cfg(test)]
mod tests {
    use super::super::testsite::{sample, site, Ask, Reply, Site};
    use super::*;

    const FAST: fn(std::net::Ipv4Addr) -> f64 = |_| 1e12;

    /// An empty folder that goes away with the test.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("pookye-tools-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).expect("a folder");
            Self(dir)
        }

        /// Writes a file, with the folders above it.
        fn put(&self, name: &str, body: &[u8]) -> PathBuf {
            let path = self.0.join(name);
            fs::create_dir_all(path.parent().expect("a folder above")).expect("a folder");
            fs::write(&path, body).expect("a file");
            path
        }

        /// Every file and folder inside, with what the files hold.
        fn contents(&self) -> Vec<(String, Vec<u8>)> {
            fn walk(root: &Path, dir: &Path, found: &mut Vec<(String, Vec<u8>)>) {
                for entry in fs::read_dir(dir).expect("a folder").flatten() {
                    let path = entry.path();
                    let name = path.strip_prefix(root).expect("inside").to_string_lossy();
                    found.push((name.replace('\\', "/"), fs::read(&path).unwrap_or_default()));
                    if path.is_dir() {
                        walk(root, &path, found);
                    }
                }
            }
            let mut found = Vec::new();
            walk(&self.0, &self.0, &mut found);
            found.sort();
            found
        }

        fn names(&self) -> Vec<String> {
            self.contents().into_iter().map(|(name, _)| name).collect()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn hash_of(data: &[u8]) -> String {
        let digest = ring::digest::digest(&SHA256, data);
        digest.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
    }

    fn serve(data: &[u8], reply: impl Fn(&Ask) -> Reply + Send + Sync + 'static) -> Site {
        site(data.to_vec(), FAST, reply)
    }

    /// A site with the list that names `data` as the test site's one file.
    fn list_for(data: &[u8]) -> Site {
        serve(format!("{}  file.bin\n", hash_of(data)).as_bytes(), |_| Reply::Whole)
    }

    fn listed(list: &Site, file: &Site, holds: Holds) -> Source {
        Source {
            url: file.url.clone(),
            range: None,
            check: Check::Listed(list.url.clone()),
            holds,
            program: "tool.exe",
        }
    }

    fn begin(folder: &Folder, source: Source) -> Arc<Installing> {
        install_into(Some(folder.0.clone()), vec![(Tool::YtDlp, source)], None, false)
    }

    fn end(installing: &Installing) -> Result<(), String> {
        let limit = Instant::now() + Duration::from_secs(20);
        loop {
            if let Some(result) = installing.result() {
                return result;
            }
            assert!(Instant::now() < limit, "the install never ended");
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Stops an install and checks that it ends at once.
    fn stop_now(installing: &Installing) {
        installing.stop();
        let asked = Instant::now();
        assert_eq!(end(installing), Err(STOPPED.to_string()));
        assert!(asked.elapsed() < Duration::from_secs(1), "{:?}", asked.elapsed());
    }

    #[test]
    fn a_checksum_is_found_in_every_format() {
        let (one, two) = ("1a".repeat(32), "2b".repeat(32));
        let list = format!("{two}  yt-dlp_x86.exe\r\n{one}  yt-dlp.exe\r\n{two}  yt-dlp.exe.old\r\n");
        assert_eq!(listed_hash(&list, "yt-dlp.exe"), Some(one.clone()));
        assert_eq!(listed_hash(&list, "yt-dlp_x86.exe"), Some(two.clone()));
        assert_eq!(listed_hash(&list, "yt-dlp"), None);

        let shell = format!(
            "\r\nAlgorithm : SHA256\r\nHash      : {}\r\nPath      : C:\\a\\deno.zip\r\n\r\n",
            one.to_uppercase()
        );
        assert_eq!(listed_hash(&shell, "deno.zip"), Some(one.clone()));

        assert_eq!(listed_hash("", "deno.zip"), None);
        assert_eq!(listed_hash("<html>Not found</html>", "deno.zip"), None);
        assert_eq!(listed_hash("Hash : 1a2b", "deno.zip"), None);
        assert_eq!(listed_hash(&format!("{}  deno.zip", &one[1..]), "deno.zip"), None);
        assert_eq!(listed_hash(&format!("{}g  deno.zip", &one[1..]), "deno.zip"), None);
    }

    #[test]
    fn the_apps_own_copy_comes_first() {
        let folder = Folder::new("order");
        let name = format!("ffmpeg{}", std::env::consts::EXE_SUFFIX);
        let own = folder.put(&format!("own/ffmpeg/{name}"), b"");
        let beside = folder.put(&format!("beside/{name}"), b"");
        let searched = folder.put(&format!("path/{name}"), b"");
        // A relative entry would find programs in whatever folder the app was started from.
        let search = std::env::join_paths(["".into(), folder.0.join("none"), folder.0.join("path")])
            .expect("a search path");
        let find = || {
            look(
                Tool::Ffmpeg,
                Some(folder.0.join("own")),
                Some(folder.0.join("beside")),
                &search,
            )
        };

        assert_eq!(find(), Some(own.clone()));
        fs::remove_file(own).expect("removed");
        assert_eq!(find(), Some(beside.clone()));
        fs::remove_file(beside).expect("removed");
        assert_eq!(find(), Some(searched.clone()));
        fs::remove_file(searched).expect("removed");
        assert_eq!(find(), None);
    }

    #[test]
    fn stopping_an_install_leaves_nothing_behind() {
        let data = sample(1024 * 1024);
        let list = list_for(&data);
        let slow = site(data.clone(), |_| 200_000.0, |_| Reply::Whole);
        let folder = Folder::new("stop");
        let installing = begin(&folder, listed(&list, &slow, Holds::Program));
        while installing.fraction() == 0.0 {
            assert_eq!(installing.result(), None);
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(installing.tool(), Some(Tool::YtDlp));
        assert!(!folder.names().is_empty(), "the download is on its way");
        stop_now(&installing);
        assert_eq!(folder.names(), Vec::<String>::new());

        // A site that accepts the connection and then says nothing.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let mut source = listed(&list, &slow, Holds::Program);
        source.url = format!("http://{}/file.bin", silent.local_addr().expect("an address"));
        let installing = begin(&folder, source);
        let _connection = silent.accept().expect("the request");
        stop_now(&installing);
        assert_eq!(folder.names(), Vec::<String>::new());
    }

    #[test]
    fn a_real_install_refuses_plain_http() {
        for tool in [Tool::YtDlp, Tool::Ffmpeg, Tool::Deno, Tool::Mupdf, Tool::Aria2] {
            let source = source(tool);
            assert!(source.url.starts_with("https://"));
            assert!(!matches!(source.check, Check::Listed(list) if !list.starts_with("https://")));
        }
        let data = sample(100);
        let (list, file) = (list_for(&data), serve(&data, |_| Reply::Whole));
        let folder = Folder::new("plain");
        let jobs = vec![(Tool::YtDlp, listed(&list, &file, Holds::Program))];
        assert!(end(&install_into(Some(folder.0.clone()), jobs, None, true)).is_err());
        assert_eq!(list.hits.load(Ordering::SeqCst), 0);
        assert_eq!(file.hits.load(Ordering::SeqCst), 0);
        assert_eq!(folder.names(), Vec::<String>::new());
    }

    #[test]
    fn the_last_copy_of_a_tool_is_never_deleted() {
        let folder = Folder::new("last");
        let work = Work::new(&folder.0, Tool::Ffmpeg).expect("a work folder");
        let old = work.old();
        fs::create_dir(&old).expect("the old tool");
        drop(work);
        assert!(old.exists(), "nothing is in place, so the old copy stays");

        let work = Work::new(&folder.0, Tool::Ffmpeg).expect("a work folder");
        let old = work.old();
        fs::create_dir(&old).expect("the old tool");
        fs::create_dir(folder.0.join("ffmpeg")).expect("the new tool");
        drop(work);
        assert!(!old.exists(), "the new copy is in place");
    }

    #[test]
    fn a_tool_that_cannot_be_moved_stays_as_it_was() {
        let folder = Folder::new("busy");
        folder.put("place/tool.exe", b"old");
        folder.put("ready/tool.exe", b"new");
        let before = folder.contents();
        let at = |name: &str| folder.0.join(name);

        // Windows refuses to move a program that is running; here the way is missing.
        assert_eq!(
            swap(Tool::Ffmpeg, &at("ready"), &at("place"), &at("none/aside")),
            Err("Close other downloads or conversions that use ffmpeg, then try again".to_string())
        );
        assert_eq!(folder.contents(), before);

        assert!(swap(Tool::Ffmpeg, &at("none"), &at("place"), &at("aside")).is_err());
        assert_eq!(folder.contents(), before);
    }

    // These start what they install, and a shell script is the smallest program there is.
    #[cfg(unix)]
    mod started {
        use super::*;

        const SCRIPT: &[u8] = b"#!/bin/sh\necho 1.0\n";

        /// False, with a note, on a machine that cannot unpack.
        fn can_unpack() -> bool {
            let found = Command::new("bsdtar").arg("--version").output().is_ok();
            if !found {
                println!("skipped: bsdtar is not installed");
            }
            found
        }

        /// An uncompressed zip, and where each file's entry starts and the index after them.
        /// Made by hand as bsdtar's own zips leave out the sizes a slice needs.
        fn zip(files: &[(&str, &[u8])]) -> (Vec<u8>, Vec<u64>) {
            fn crc32(data: &[u8]) -> u32 {
                !data.iter().fold(!0u32, |crc, byte| {
                    (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
                        (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
                    })
                })
            }
            let (mut zip, mut index, mut starts) = (Vec::new(), Vec::new(), Vec::new());
            for (name, data) in files {
                let start = zip.len() as u32;
                let size = (data.len() as u32).to_le_bytes();
                // Version, flags, method, time and date, checksum, both sizes, name length, extra.
                let mut about = vec![20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0];
                about.extend(crc32(data).to_le_bytes());
                about.extend([size, size].concat());
                about.extend([name.len() as u8, 0, 0, 0]);
                zip.extend([b"PK\x03\x04", &about[..], name.as_bytes(), data].concat());
                index.extend([b"PK\x01\x02\x14\x00", &about[..], &[0; 10]].concat());
                index.extend(start.to_le_bytes());
                index.extend(name.as_bytes());
                starts.push(u64::from(start));
            }
            starts.push(zip.len() as u64);
            let mut end = b"PK\x05\x06\0\0\0\0".to_vec();
            end.extend([files.len() as u8, 0, files.len() as u8, 0]);
            end.extend((index.len() as u32).to_le_bytes());
            end.extend((zip.len() as u32).to_le_bytes());
            end.extend([0, 0]);
            zip.extend(index);
            zip.extend(end);
            (zip, starts)
        }

        #[test]
        fn a_tool_is_installed_only_when_its_fingerprint_matches() {
            let folder = Folder::new("match");
            folder.put("yt-dlp/old.txt", b"old");
            let before = folder.contents();
            let list = list_for(SCRIPT);

            // Another file than the list names, twice.
            let wrong = serve(b"#!/bin/sh\necho 2.0\n", |_| Reply::Whole);
            let reason = end(&begin(&folder, listed(&list, &wrong, Holds::Program)));
            assert!(reason.is_err_and(|reason| reason.contains("fingerprint")));
            assert_eq!(folder.contents(), before);
            assert_eq!(wrong.hits.load(Ordering::SeqCst), 2, "both are fetched once more");
            assert_eq!(list.hits.load(Ordering::SeqCst), 2, "both are fetched once more");

            // Cut off, and never announced as such by a length.
            for cut in [Reply::WholeCut as fn(u64) -> Reply, Reply::ChunkedCut] {
                let short = serve(SCRIPT, move |_| cut(5));
                assert!(end(&begin(&folder, listed(&list, &short, Holds::Program))).is_err());
                assert_eq!(folder.contents(), before);
            }

            // An error page, for the file and for the list.
            let right = serve(SCRIPT, |_| Reply::Whole);
            let gone = serve(SCRIPT, |_| Reply::Refuse(404));
            for (list, file) in [(&list, &gone), (&gone, &right)] {
                let reason = end(&begin(&folder, listed(list, file, Holds::Program)));
                assert!(reason.is_err_and(|reason| reason.contains("404")));
                assert_eq!(folder.contents(), before);
            }

            let installing = begin(&folder, listed(&list, &right, Holds::Program));
            assert_eq!(end(&installing), Ok(()));
            assert_eq!(installing.fraction(), 1.0);
            assert_eq!(installing.tool(), None);
            assert_eq!(folder.names(), ["yt-dlp", "yt-dlp/tool.exe"]);
            assert_eq!(fs::read(folder.0.join("yt-dlp/tool.exe")).expect("the tool"), SCRIPT);
        }

        #[test]
        fn only_old_leftovers_are_removed() {
            let folder = Folder::new("leftovers");
            for name in ["new-1-1", "new-2-2", "yt-dlp"] {
                folder.put(&format!("{name}/download"), b"");
            }
            let two_days_ago = SystemTime::now() - Duration::from_secs(2 * 24 * 60 * 60);
            for name in ["new-1-1", "yt-dlp"] {
                let dir = File::open(folder.0.join(name)).expect("a folder");
                dir.set_modified(two_days_ago).expect("an old folder");
            }
            clear_leftovers(&folder.0);
            assert_eq!(folder.names(), ["new-2-2", "new-2-2/download", "yt-dlp", "yt-dlp/download"]);
        }

        #[test]
        fn a_release_between_the_list_and_the_file_is_fetched_again() {
            let folder = Folder::new("release");
            let list = list_for(SCRIPT);
            let file = serve(SCRIPT, |ask| match ask.hit {
                0 => Reply::Chunked(b"the version before".to_vec()),
                _ => Reply::Whole,
            });
            assert_eq!(end(&begin(&folder, listed(&list, &file, Holds::Program))), Ok(()));
            assert_eq!(folder.names(), ["yt-dlp", "yt-dlp/tool.exe"]);
        }

        #[test]
        fn a_tool_that_does_not_start_is_not_kept() {
            let folder = Folder::new("dud");
            folder.put("yt-dlp/old.txt", b"old");
            let before = folder.contents();
            for dud in [&b"MZ not a program"[..], b"#!/bin/sh\necho broken\nexit 1\n"] {
                let (list, file) = (list_for(dud), serve(dud, |_| Reply::Whole));
                assert_eq!(
                    end(&begin(&folder, listed(&list, &file, Holds::Program))),
                    Err("yt-dlp was downloaded but doesn't start on this PC".to_string())
                );
                assert_eq!(folder.contents(), before);
            }

            // One that hangs can still be stopped.
            let hang = b"#!/bin/sh\necho > started\nexec sleep 30\n";
            let hang = String::from_utf8_lossy(hang).replace("started", &folder.0.join("started").to_string_lossy());
            let (list, file) = (list_for(hang.as_bytes()), serve(hang.as_bytes(), |_| Reply::Whole));
            let installing = begin(&folder, listed(&list, &file, Holds::Program));
            while !folder.0.join("started").exists() {
                assert_eq!(installing.result(), None);
                thread::sleep(Duration::from_millis(5));
            }
            stop_now(&installing);
            fs::remove_file(folder.0.join("started")).expect("removed");
            assert_eq!(folder.contents(), before);
        }

        #[test]
        fn a_slice_of_a_zip_is_enough() {
            if !can_unpack() {
                return;
            }
            let (zip, starts) = zip(&[("other.dll", b"not checked by anyone"), ("tool.exe", SCRIPT)]);
            let (first, last) = (starts[1], starts[2] - 1);
            let ranged = |file: &Site, hash: String| Source {
                url: file.url.clone(),
                range: Some((first, last)),
                check: Check::Program(hash),
                holds: Holds::Zip,
                program: "tool.exe",
            };

            let part = serve(&zip, |ask| {
                assert!(ask.range.is_some(), "only the slice is asked for");
                Reply::Part
            });
            // The whole zip is fine too, but only the checked program may be kept.
            let whole = serve(&zip, |_| Reply::Whole);
            for (file, size) in [(&part, last + 1 - first), (&whole, zip.len() as u64)] {
                let folder = Folder::new("slice");
                assert_eq!(end(&begin(&folder, ranged(file, hash_of(SCRIPT)))), Ok(()));
                assert_eq!(folder.names(), ["yt-dlp", "yt-dlp/tool.exe"]);
                assert_eq!(file.sent.load(Ordering::SeqCst), size);

                let folder = Folder::new("slice");
                assert!(end(&begin(&folder, ranged(file, hash_of(b"other")))).is_err());
                assert_eq!(folder.names(), Vec::<String>::new());
            }
        }

        #[test]
        fn a_program_keeps_the_files_it_needs_beside_it() {
            if !can_unpack() {
                return;
            }
            let (zip, _) = zip(&[
                ("build/readme.txt", b"left out"),
                ("build/bin/tool.exe", SCRIPT),
                ("build/bin/codec.dll", b"needed"),
            ]);
            let folder = Folder::new("folder");
            let (list, file) = (list_for(&zip), serve(&zip, |_| Reply::Whole));
            let source = listed(&list, &file, Holds::ZipFolder("build/bin"));
            assert_eq!(end(&begin(&folder, source)), Ok(()));
            assert_eq!(folder.names(), ["yt-dlp", "yt-dlp/codec.dll", "yt-dlp/tool.exe"]);
        }
    }
}
