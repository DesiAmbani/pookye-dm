//! Newer versions of the app: asking GitHub, downloading the installer, starting it.
//!
//! A program that is downloaded and started, so nothing in GitHub's answer is used as an
//! address: the addresses are built here from a version that was read strictly, and only
//! https is followed. The installer starts only while its SHA-256 is the one the same
//! release lists, and anything else is deleted.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use serde::Deserialize;

use crate::engine::tools::{hash_file, listed_hash};
use crate::engine::{CHUNK, USER_AGENT_VALUE, VERSION};

const RELEASES_API: &str = "https://api.github.com/repos/DesiAmbani/pookye-dm/releases";
const RELEASES: &str = "https://github.com/DesiAmbani/pookye-dm/releases";
const SUMS: &str = "SHA256SUMS";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
/// Far above what each of them is.
const MAX_ANSWER: u64 = 4 * 1024 * 1024;
const MAX_INSTALLER: u64 = 300 * 1024 * 1024;

/// A version as semver orders it: a prerelease comes before the version it leads to.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Version {
    numbers: [u64; 3],
    stable: bool,
    pre: Vec<Part>,
}

#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Part {
    Number(u64),
    Word(String),
}

/// Reads `1.2.3` or `1.2.3-alpha.4` and nothing else, so it is safe inside an address.
fn version(text: &str) -> Option<Version> {
    let number = |part: &str| {
        let plain = !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit());
        plain.then(|| part.parse().ok()).flatten()
    };
    let (core, pre) = match text.split_once('-') {
        Some((core, pre)) => (core, Some(pre)),
        None => (text, None),
    };
    let mut parts = core.split('.');
    let numbers = [number(parts.next()?)?, number(parts.next()?)?, number(parts.next()?)?];
    if parts.next().is_some() {
        return None;
    }
    let pre = match pre {
        None => Vec::new(),
        Some(pre) => pre
            .split('.')
            .map(|part| {
                let word = !part.is_empty()
                    && part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
                number(part)
                    .map(Part::Number)
                    .or_else(|| word.then(|| Part::Word(part.to_string())))
            })
            .collect::<Option<_>>()?,
    };
    Some(Version { numbers, stable: pre.is_empty(), pre })
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
}

/// GitHub's answer for one release, or for a list of them.
#[derive(Deserialize)]
#[serde(untagged)]
enum Answer {
    Many(Vec<Release>),
    One(Box<Release>),
}

fn installer_name(version: &str) -> String {
    format!("PookyeDM-setup-{version}.exe")
}

/// The newest version in GitHub's answer this one can move to. `Err` when it can't be read.
fn newer(answer: &str, current: &str) -> Result<Option<String>, ()> {
    let current = version(current).ok_or(())?;
    let releases = match serde_json::from_str(answer).map_err(|_| ())? {
        Answer::Many(releases) => releases,
        Answer::One(release) => vec![*release],
    };
    let best = releases
        .iter()
        .filter(|release| !release.draft)
        .filter_map(|release| {
            let name = release.tag_name.strip_prefix('v')?;
            let found = version(name)?;
            let has = |file: &str| release.assets.iter().any(|asset| asset.name == file);
            let fits = !current.stable || (found.stable && !release.prerelease);
            (fits && found > current && has(&installer_name(name)) && has(SUMS))
                .then_some((found, name))
        })
        .max();
    Ok(best.map(|(_, name)| name.to_string()))
}

#[derive(Clone, PartialEq, Debug)]
pub(crate) enum State {
    Idle,
    Checking,
    /// The button's answer: there is nothing newer.
    Newest,
    Ready(String),
    /// The version, and how much of it has arrived, from 0 to 1.
    Downloading(String, f32),
    Downloaded(Installer),
    /// The reason, and the version to try again if one is known.
    Failed(String, Option<String>),
}

/// A checked installer that waits to be started.
#[derive(Clone, PartialEq, Debug)]
pub(crate) struct Installer {
    pub version: String,
    path: PathBuf,
    hash: String,
}

pub(crate) struct Updates {
    state: Arc<Mutex<State>>,
    checked: Option<Instant>,
    /// Whether the arrival of the installer was already acted on.
    arrived: bool,
}

/// What `finish` starts once the app has closed.
static NEXT: Mutex<Option<Installer>> = Mutex::new(None);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Updates {
    pub(crate) fn new() -> Self {
        // The installer that brought this version, or what a crash left.
        clear();
        Self { state: Arc::new(Mutex::new(State::Idle)), checked: None, arrived: false }
    }

    pub(crate) fn state(&self) -> State {
        lock(&self.state).clone()
    }

    /// The daily check. Only a newer version is ever shown from it.
    /// shortcut: also asks at every start, as nothing records the last time; store it if
    /// GitHub's limit of 60 an hour for one address ever matters.
    pub(crate) fn check_daily(&mut self, proxy: Option<String>) {
        if self.checked.is_none_or(|at| at.elapsed() >= DAY) {
            self.check(proxy, true);
        }
    }

    pub(crate) fn check_now(&mut self, proxy: Option<String>) {
        *lock(&self.state) = State::Checking;
        self.check(proxy, false);
    }

    fn check(&mut self, proxy: Option<String>, quiet: bool) {
        self.checked = Some(Instant::now());
        let state = self.state.clone();
        thread::spawn(move || {
            let found = ask(proxy.as_deref());
            let mut state = lock(&state);
            if matches!(*state, State::Downloading(..) | State::Downloaded(_)) {
                return;
            }
            match found {
                Ok(Some(version)) => *state = State::Ready(version),
                _ if quiet => {}
                Ok(None) => *state = State::Newest,
                Err(reason) => *state = State::Failed(reason, None),
            }
        });
    }

    pub(crate) fn download(&mut self, version: String, proxy: Option<String>) {
        *lock(&self.state) = State::Downloading(version.clone(), 0.0);
        self.arrived = false;
        let state = self.state.clone();
        thread::spawn(move || {
            let base = format!("{RELEASES}/download/v{version}");
            let result = folder()
                .ok_or_else(|| "This user has no folder for the update".to_string())
                .and_then(|folder| {
                    let client = client(proxy.as_deref())?;
                    fetch(&client, &base, &version, &folder, |part| {
                        *lock(&state) = State::Downloading(version.clone(), part);
                    })
                });
            *lock(&state) = match result {
                Ok(installer) => State::Downloaded(installer),
                Err(reason) => State::Failed(reason, Some(version)),
            };
        });
    }

    /// True once, when the installer has arrived and passed its check.
    pub(crate) fn just_arrived(&mut self) -> bool {
        !self.arrived && {
            self.arrived = matches!(*lock(&self.state), State::Downloaded(_));
            self.arrived
        }
    }

    /// Has the installer started when the app has closed. False when there is none.
    pub(crate) fn install_on_exit(&self) -> bool {
        let State::Downloaded(installer) = self.state() else {
            return false;
        };
        *lock(&NEXT) = Some(installer);
        true
    }
}

/// The last thing the app does: starts the installer that was asked for, and leaves no
/// other one behind.
pub(crate) fn finish() {
    let Some(installer) = lock(&NEXT).take() else {
        clear();
        return;
    };
    if start(&installer).is_err() {
        clear();
        // The person expects the app back after an update.
        if let Ok(app) = std::env::current_exe() {
            let _ = Command::new(app).spawn();
        }
    }
}

fn start(installer: &Installer) -> Result<(), ()> {
    // Checked again: it may have waited on the disk for days.
    if !hash_file(&installer.path).is_ok_and(|hash| hash == installer.hash) {
        return Err(());
    }
    Command::new(&installer.path)
        .args(["/SILENT", "/NORESTART"])
        .spawn()
        .map(drop)
        .map_err(drop)
}

/// Whether the installer put this copy here. A portable one has no uninstaller beside it.
pub(crate) fn installed() -> bool {
    beside("unins000.exe").is_some()
}

/// The browser extension that came with the app.
pub(crate) fn extension() -> Option<PathBuf> {
    beside("extension")
}

fn beside(name: &str) -> Option<PathBuf> {
    let path = std::env::current_exe().ok()?.parent()?.join(name);
    path.exists().then_some(path)
}

pub(crate) fn release_page(version: &str) -> String {
    format!("{RELEASES}/tag/v{version}")
}

/// A folder of its own: Windows loads a DLL that lies beside a program.
fn folder() -> Option<PathBuf> {
    dirs::data_local_dir().map(|dir| dir.join("PookyeDM").join("update"))
}

fn clear() {
    if let Some(folder) = folder() {
        let _ = fs::remove_dir_all(folder);
    }
}

fn client(proxy: Option<&str>) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(USER_AGENT_VALUE)
        // Redirects included.
        .https_only(true)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60));
    if let Some(proxy) = proxy {
        let proxy = reqwest::Proxy::all(proxy).map_err(|_| "That proxy can't be used")?;
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(|_| "The connection couldn't be prepared".to_string())
}

fn ask(proxy: Option<&str>) -> Result<Option<String>, String> {
    // "latest" never names a prerelease, so an alpha looks through the list instead.
    let stable = version(VERSION).is_some_and(|version| version.stable);
    let url = match stable {
        true => format!("{RELEASES_API}/latest"),
        false => format!("{RELEASES_API}?per_page=20"),
    };
    let response = client(proxy)?
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|_| "GitHub couldn't be reached, check your connection")?;
    match response.status().as_u16() {
        200 => {}
        404 => return Err("No version has been released yet".to_string()),
        403 | 429 => return Err("GitHub is busy, try again in an hour".to_string()),
        status => return Err(format!("GitHub answered HTTP {status}, try again later")),
    }
    let answer = text(response)?;
    newer(&answer, VERSION).map_err(|()| "GitHub's answer couldn't be read".to_string())
}

fn text(response: Response) -> Result<String, String> {
    let mut text = String::new();
    response
        .take(MAX_ANSWER)
        .read_to_string(&mut text)
        .map_err(|_| "The answer was cut off, try again")?;
    Ok(text)
}

/// Downloads the installer of a version into `folder` and checks it. After a failure the
/// folder is gone.
fn fetch(
    client: &Client,
    base: &str,
    version: &str,
    folder: &Path,
    progress: impl FnMut(f32),
) -> Result<Installer, String> {
    let _ = fs::remove_dir_all(folder);
    let result = fetch_into(client, base, version, folder, progress);
    if result.is_err() {
        let _ = fs::remove_dir_all(folder);
    }
    result
}

fn fetch_into(
    client: &Client,
    base: &str,
    version: &str,
    folder: &Path,
    mut progress: impl FnMut(f32),
) -> Result<Installer, String> {
    let get = |file: &str| {
        let response = client
            .get(format!("{base}/{file}"))
            .send()
            .map_err(|_| "The update couldn't be downloaded, check your connection".to_string())?;
        match response.status().as_u16() {
            200 => Ok(response),
            status => Err(format!("The update couldn't be downloaded: HTTP {status}")),
        }
    };
    let unsaved = |error: std::io::Error| format!("The update couldn't be saved: {error}");
    let name = installer_name(version);
    let hash = listed_hash(&text(get(SUMS)?)?, &name)
        .ok_or("The update has no published fingerprint, so it was not installed")?;

    let mut response = get(&name)?;
    let size = response.content_length();
    fs::create_dir_all(folder).map_err(unsaved)?;
    // It becomes a program only after the check.
    let download = folder.join("download");
    let mut file = File::create(&download).map_err(unsaved)?;
    let mut block = vec![0; CHUNK];
    let mut done = 0;
    loop {
        let read = match response.read(&mut block) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return Err("The download was cut off, try again".to_string()),
        };
        done += read as u64;
        if done > MAX_INSTALLER {
            return Err("The update is far larger than it should be".to_string());
        }
        file.write_all(&block[..read]).map_err(unsaved)?;
        if let Some(size) = size {
            progress((done as f32 / size.max(1) as f32).min(1.0));
        }
    }
    drop(file);
    if hash_file(&download).map_err(unsaved)? != hash {
        return Err(
            "The update doesn't match its published fingerprint, so it was not installed".to_string(),
        );
    }
    let path = folder.join(name);
    fs::rename(&download, &path).map_err(unsaved)?;
    Ok(Installer { version: version.to_string(), path, hash })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::testsite::{sample, site, Reply, Site};

    #[test]
    fn versions_are_ordered_as_semver_says() {
        let order = [
            "0.1.0-alpha", "0.1.0-alpha.2", "0.1.0-alpha.10", "0.1.0-alpha.x", "0.1.0-beta",
            "0.1.0", "0.1.9", "0.1.10", "0.2.0-alpha.1", "0.2.0", "1.0.0",
        ];
        for pair in order.windows(2) {
            assert!(version(pair[0]).unwrap() < version(pair[1]).unwrap(), "{pair:?}");
        }
    }

    #[test]
    fn only_a_plain_version_is_read() {
        for text in [
            "", "1", "1.2", "1.2.3.4", "1.2.x", "+1.2.3", "1.2.3-", "1.2.3-a..b", "1.2.3-../../x",
            "1.2.3-a/b", "1.2.3?x", "1.2.3 ", "99999999999999999999.0.0", "v1.2.3",
        ] {
            assert_eq!(version(text), None, "{text:?}");
        }
        assert!(version(VERSION).is_some());
    }

    fn release(tag: &str, marks: &str) -> String {
        let name = tag.trim_start_matches('v');
        format!(
            r#"{{"tag_name":"{tag}"{marks},"assets":[{{"name":"PookyeDM-setup-{name}.exe","size":1}},{{"name":"SHA256SUMS"}}]}}"#
        )
    }

    #[test]
    fn a_newer_release_is_offered_and_nothing_else() {
        let found = |answer: &str, current| newer(answer, current).unwrap();
        let next = release("v0.2.0", "");
        assert_eq!(found(&next, "0.1.0").as_deref(), Some("0.2.0"));
        assert_eq!(found(&next, "0.1.0-alpha.2").as_deref(), Some("0.2.0"));
        assert_eq!(found(&next, "0.2.0"), None);
        assert_eq!(found(&next, "0.3.0"), None);
        assert_eq!(found(&release("v0.2.0", r#","draft":true"#), "0.1.0"), None);
        assert_eq!(found(&release("v0.2.0/../x", ""), "0.1.0"), None);
        // Without its files it can't be installed.
        assert_eq!(found(r#"{"tag_name":"v0.2.0","assets":[]}"#, "0.1.0"), None);
    }

    #[test]
    fn a_prerelease_is_offered_only_to_a_prerelease() {
        let marked = release("v0.2.0", r#","prerelease":true"#);
        let named = release("v0.2.0-alpha.1", "");
        for answer in [&marked, &named] {
            assert_eq!(newer(answer, "0.1.0"), Ok(None));
            assert!(newer(answer, "0.1.0-alpha.2").unwrap().is_some());
        }
        let list = format!(
            "[{},{},{}]",
            release("v0.1.0-alpha.9", ""),
            release("v0.1.0-alpha.10", ""),
            release("v0.1.0-alpha.3", "")
        );
        assert_eq!(newer(&list, "0.1.0-alpha.2"), Ok(Some("0.1.0-alpha.10".to_string())));
        assert_eq!(newer("[]", "0.1.0-alpha.2"), Ok(None));
        assert_eq!(newer("<html>", "0.1.0"), Err(()));
    }

    /// A release whose list gives `hash`, and an empty folder for the download.
    fn published(name: &str, data: &[u8], hash: &str) -> (Site, PathBuf) {
        let list = format!("{hash}  PookyeDM-setup-0.2.0.exe\n{}  other.zip\n", "0".repeat(64));
        let site = site(data.to_vec(), |_| 1e12, move |ask| match ask.hit {
            0 => Reply::Chunked(list.clone().into_bytes()),
            _ => Reply::Whole,
        });
        let folder =
            std::env::temp_dir().join(format!("pookye-update-{}-{name}", std::process::id()));
        (site, folder)
    }

    fn hash_of(data: &[u8]) -> String {
        let hash = ring::digest::digest(&ring::digest::SHA256, data);
        hash.as_ref().iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn a_matching_installer_is_kept_and_checked_again_before_it_starts() {
        let data = sample(200_000);
        let (site, folder) = published("good", &data, &hash_of(&data));
        let mut last = 0.0;
        let got =
            fetch(&Client::new(), &site.url, "0.2.0", &folder, |part| last = part).unwrap();
        assert_eq!(last, 1.0);
        assert_eq!(fs::read(&got.path).unwrap(), data);
        assert!(got.path.ends_with("PookyeDM-setup-0.2.0.exe"));
        fs::write(&got.path, "changed since").unwrap();
        assert_eq!(start(&got), Err(()));
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_installer_that_does_not_match_is_not_kept() {
        let data = sample(200_000);
        for (name, hash) in [("other", "0".repeat(64)), ("unlisted", "none".to_string())] {
            let (site, folder) = published(name, &data, &hash);
            let result = fetch(&Client::new(), &site.url, "0.2.0", &folder, |_| {});
            assert!(result.unwrap_err().contains("fingerprint"));
            assert!(!folder.exists());
        }
    }

    #[test]
    fn plain_http_is_never_used() {
        let (site, _) = published("http", b"x", "");
        assert!(client(None).unwrap().get(&site.url).send().is_err());
        assert_eq!(site.hits.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
}
