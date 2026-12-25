//! What reaches the app from outside: a program argument, a second copy, or a
//! click in Windows on a magnet link or a torrent file.
//!
//! All of it comes from strangers, so every value goes through `check`, in the
//! copy that got it and again in the one that opens it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::engine::torrent::{is_magnet, MAX_TORRENT};

/// Something to open, already checked, waiting for its window in `App::opened`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Opened {
    Magnet(String),
    TorrentFile(PathBuf),
    /// An `http://` or `https://` link.
    Link(String),
}

impl Opened {
    /// The value as another copy gets it.
    pub(crate) fn text(&self) -> std::borrow::Cow<'_, str> {
        match self {
            Opened::Magnet(link) | Opened::Link(link) => link.into(),
            Opened::TorrentFile(path) => path.to_string_lossy(),
        }
    }
}

/// What the program was started with, if it is something to open.
pub(crate) fn from_args(mut args: impl Iterator<Item = OsString>) -> Option<Opened> {
    let first = args.nth(1)?;
    let first = first.to_str()?;
    // Typed in a terminal, a path starts at the folder the terminal is in.
    check(first).or_else(|| {
        let plain = !first.contains(['/', '\\', ':']) && !first.is_empty();
        let path = std::env::current_dir().ok()?.join(first);
        plain.then(|| check(path.to_str()?)).flatten()
    })
}

/// Recognises a value from outside. `None` for everything that is not opened.
pub(crate) fn check(text: &str) -> Option<Opened> {
    let text = text.trim();
    if text.contains(|c: char| c.is_control() || c == '"') {
        return None;
    }
    if is_magnet(text) {
        return Some(Opened::Magnet(text.to_string()));
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(Opened::Link(text.to_string()));
    }
    let path = Path::new(text);
    let local = if cfg!(windows) {
        is_local_torrent(text)
    } else {
        path.is_absolute() && !text.contains("..")
    };
    (local && is_torrent_file(path)).then(|| Opened::TorrentFile(path.to_path_buf()))
}

/// Whether this is a torrent file that can be opened.
pub(crate) fn is_torrent_file(path: &Path) -> bool {
    path.extension().is_some_and(|ending| ending.eq_ignore_ascii_case("torrent"))
        && std::fs::symlink_metadata(path)
            .is_ok_and(|file| file.is_file() && (1..MAX_TORRENT).contains(&file.len()))
}

/// A `.torrent` path on a drive of this PC, judged by its text alone: only
/// looking at a file on another computer can hand it the Windows login.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_local_torrent(text: &str) -> bool {
    let separator = |c: char| c == '\\' || c == '/';
    let mut start = text.chars();
    let drive = start.next().is_some_and(|c| c.is_ascii_alphabetic())
        && start.next() == Some(':')
        && start.next().is_some_and(separator);
    let rest = start.as_str();
    drive
        && rest.to_ascii_lowercase().ends_with(".torrent")
        && !rest.contains([':', '*', '?', '"', '<', '>', '|'])
        && rest.split(separator).all(|part| {
            let part = part.trim_end_matches(' ');
            !part.is_empty() && part != "." && part != ".."
        })
}

/// One registry value under HKEY_CURRENT_USER. An empty name is the key's default.
#[derive(Debug, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
struct Entry {
    key: &'static str,
    name: &'static str,
    data: String,
}

const MAGNET_COMMAND: &str = r"Software\Classes\magnet\shell\open\command";
const OWN_COMMAND: &str = r"Software\Classes\Pookye.Magnet\shell\open\command";

#[cfg_attr(not(windows), allow(dead_code))]
fn command(exe: &str) -> String {
    format!("\"{exe}\" \"%1\"")
}

/// The values that are only ever Pookye's.
#[cfg_attr(not(windows), allow(dead_code))]
fn own_entries(exe: &str) -> Vec<Entry> {
    const APP: &str = "Pookye Download Manager";
    let icon = format!("\"{exe}\",0");
    let open = command(exe);
    let entry = |key, name, data: &str| Entry { key, name, data: data.to_string() };
    vec![
        entry(r"Software\Classes\Pookye.Torrent", "", "Torrent file"),
        entry(r"Software\Classes\Pookye.Torrent\DefaultIcon", "", &icon),
        entry(r"Software\Classes\Pookye.Torrent\shell\open\command", "", &open),
        entry(r"Software\Classes\Pookye.Magnet", "", "Magnet link"),
        entry(r"Software\Classes\Pookye.Magnet", "URL Protocol", ""),
        entry(r"Software\Classes\Pookye.Magnet\DefaultIcon", "", &icon),
        entry(OWN_COMMAND, "", &open),
        entry(r"Software\Classes\.torrent\OpenWithProgids", "Pookye.Torrent", ""),
        entry(r"Software\Pookye Download Manager\Capabilities", "ApplicationName", APP),
        entry(
            r"Software\Pookye Download Manager\Capabilities",
            "ApplicationDescription",
            "Downloads files, videos and torrents",
        ),
        entry(r"Software\Pookye Download Manager\Capabilities", "ApplicationIcon", &icon),
        entry(
            r"Software\Pookye Download Manager\Capabilities\FileAssociations",
            ".torrent",
            "Pookye.Torrent",
        ),
        entry(
            r"Software\Pookye Download Manager\Capabilities\URLAssociations",
            "magnet",
            "Pookye.Magnet",
        ),
        entry(
            r"Software\RegisteredApplications",
            APP,
            r"Software\Pookye Download Manager\Capabilities",
        ),
    ]
}

/// What makes `magnet` a protocol at all, for a PC where no program did yet.
#[cfg_attr(not(windows), allow(dead_code))]
fn magnet_entries(exe: &str) -> Vec<Entry> {
    let entry = |key, name, data: &str| Entry { key, name, data: data.to_string() };
    vec![
        entry(r"Software\Classes\magnet", "", "URL:magnet"),
        entry(r"Software\Classes\magnet", "URL Protocol", ""),
        entry(MAGNET_COMMAND, "", &command(exe)),
    ]
}

/// Whether the command that opens magnet links now is one this app wrote.
/// `stored` is the one from the last switch-on, before the program was moved.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_ours(current: &str, stored: Option<&str>, command: &str) -> bool {
    current == command || stored == Some(current)
}

/// What switching off removes: whole keys, and single values in shared ones.
#[cfg_attr(not(windows), allow(dead_code))]
const OWN_TREES: [&str; 3] = [
    r"Software\Classes\Pookye.Torrent",
    r"Software\Classes\Pookye.Magnet",
    r"Software\Pookye Download Manager",
];
#[cfg_attr(not(windows), allow(dead_code))]
const OWN_VALUES: [(&str, &str); 2] = [
    (r"Software\Classes\.torrent\OpenWithProgids", "Pookye.Torrent"),
    (r"Software\RegisteredApplications", "Pookye Download Manager"),
];

/// Tells Windows that this program opens magnet links and torrent files, or takes that
/// back. A program that has them already keeps them: `true` when the person has to choose
/// Pookye in Windows' own settings.
#[cfg(not(windows))]
pub(crate) fn register(_on: bool) -> Result<bool, String> {
    Ok(false)
}

#[cfg(windows)]
pub(crate) fn register(on: bool) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let exe = exe.to_str().ok_or("This folder's name can't be written down for Windows")?;
    let stored = registry::read(registry::USER, OWN_COMMAND);
    let ours = |current: &str| is_ours(current, stored.as_deref(), &command(exe));
    let current = registry::read(registry::USER, MAGNET_COMMAND);
    let mut taken = false;
    if on {
        // Also what was installed for everybody on this PC.
        let all = registry::read(registry::ALL_CLASSES, r"magnet\shell\open\command");
        taken = all.is_some_and(|all| !all.is_empty() && !ours(&all));
        let shared = if taken { Vec::new() } else { magnet_entries(exe) };
        for entry in own_entries(exe).iter().chain(&shared) {
            registry::write(entry)?;
        }
    } else {
        if current.is_some_and(|current| ours(&current)) {
            registry::remove_tree(r"Software\Classes\magnet");
        }
        OWN_TREES.iter().for_each(|tree| registry::remove_tree(tree));
        OWN_VALUES.iter().for_each(|(key, name)| registry::remove_value(key, name));
    }
    registry::changed();
    Ok(taken)
}

#[cfg(windows)]
mod registry {
    use super::Entry;

    type Key = isize;
    /// HKEY_CURRENT_USER and HKEY_CLASSES_ROOT.
    pub const USER: Key = 0x8000_0001_u32 as i32 as isize;
    pub const ALL_CLASSES: Key = 0x8000_0000_u32 as i32 as isize;
    const REG_SZ: u32 = 1;
    const RRF_RT_REG_SZ: u32 = 2;
    const SHCNE_ASSOCCHANGED: i32 = 0x0800_0000;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegSetKeyValueW(
            key: Key,
            subkey: *const u16,
            name: *const u16,
            kind: u32,
            data: *const u16,
            bytes: u32,
        ) -> i32;
        fn RegGetValueW(
            key: Key,
            subkey: *const u16,
            name: *const u16,
            flags: u32,
            kind: *mut u32,
            data: *mut u16,
            bytes: *mut u32,
        ) -> i32;
        fn RegDeleteTreeW(key: Key, subkey: *const u16) -> i32;
        fn RegDeleteKeyValueW(key: Key, subkey: *const u16, name: *const u16) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHChangeNotify(
            event: i32,
            flags: u32,
            one: *const std::ffi::c_void,
            two: *const std::ffi::c_void,
        );
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    pub fn write(entry: &Entry) -> Result<(), String> {
        let data = wide(&entry.data);
        let (key, name) = (wide(entry.key), wide(entry.name));
        let bytes = (data.len() * 2) as u32;
        let code = unsafe {
            RegSetKeyValueW(USER, key.as_ptr(), name.as_ptr(), REG_SZ, data.as_ptr(), bytes)
        };
        if code == 0 {
            Ok(())
        } else {
            let error = std::io::Error::from_raw_os_error(code);
            Err(format!("Windows didn't accept the setting: {error}"))
        }
    }

    /// The default value of a key.
    pub fn read(root: Key, key: &str) -> Option<String> {
        let (key, name) = (wide(key), wide(""));
        let mut data = vec![0u16; 2048];
        let mut bytes = (data.len() * 2) as u32;
        let code = unsafe {
            RegGetValueW(
                root,
                key.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_SZ,
                std::ptr::null_mut(),
                data.as_mut_ptr(),
                &mut bytes,
            )
        };
        (code == 0).then(|| {
            let end = data.iter().position(|unit| *unit == 0).unwrap_or(data.len());
            String::from_utf16_lossy(&data[..end])
        })
    }

    pub fn remove_tree(key: &str) {
        unsafe { RegDeleteTreeW(USER, wide(key).as_ptr()) };
    }

    pub fn remove_value(key: &str, name: &str) {
        unsafe { RegDeleteKeyValueW(USER, wide(key).as_ptr(), wide(name).as_ptr()) };
    }

    /// Has Windows look at the choices again.
    pub fn changed() {
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, 0, std::ptr::null(), std::ptr::null()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: &str = "0123456789abcdef0123456789ABCDEF01234567";

    /// A file made for one test, in a folder of its own.
    fn file(name: &str, bytes: u64) -> PathBuf {
        let folder = std::env::temp_dir().join(format!("pookye-handover-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join(name);
        std::fs::File::create(&path).unwrap().set_len(bytes).unwrap();
        path
    }

    fn args(first: &str) -> impl Iterator<Item = OsString> {
        vec![OsString::from("pookye-dm.exe"), OsString::from(first), OsString::from("--more")]
            .into_iter()
    }

    #[test]
    fn magnet_links_need_a_whole_hash() {
        for good in [
            format!("magnet:?xt=urn:btih:{HASH}"),
            format!("MAGNET:?dn=A%20name&xt=urn:btih:{HASH}&tr=udp://tracker.example:80"),
            "magnet:?xt=urn:btih:ABCDEFGHIJKLMNOPQRSTUVWXYZ234567&dn=x".to_string(),
        ] {
            assert!(is_magnet(&good), "{good}");
            assert_eq!(check(&format!(" {good}\r\n")), Some(Opened::Magnet(good)));
        }
        for bad in [
            "",
            "magnet:",
            "magnet:?xt=urn:btih:",
            "magnet:?xt=urn:btih:0123",
            "magnet:?xt=urn:btih:é123456789abcdef0123456789abcdef0123456",
            "magnet:?xt=urn:btih:ABCDEFGHIJKLMNOPQRSTUVWXYZ234501",
            "magnet:?xt=urn:sha1:0123456789abcdef0123456789abcdef01234567",
            "magnét:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
        ] {
            assert!(!is_magnet(bad), "{bad}");
            assert_eq!(check(bad), None, "{bad}");
        }
    }

    #[test]
    fn quotes_and_control_characters_are_refused() {
        for bad in [
            format!("magnet:?xt=urn:btih:{HASH}&dn=\" --other"),
            format!("magnet:?xt=urn:btih:{HASH}\nx"),
            "https://example.com/\"a".to_string(),
            "https://example.com/\0a".to_string(),
        ] {
            assert_eq!(check(&bad), None, "{bad}");
        }
    }

    #[test]
    fn only_web_links_count_as_links() {
        let link = "https://example.com/file.bin?a=1";
        assert_eq!(check(link), Some(Opened::Link(link.to_string())));
        for bad in ["ftp://example.com/x", "file:///C:/x.torrent", "javascript:alert(1)", "--help", "/?"] {
            assert_eq!(check(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_plain_paths_on_a_drive_are_looked_at() {
        for good in [r"C:\Users\a b\x.torrent", "d:/x.TORRENT", r"C:\a..b\été & co.torrent"] {
            assert!(is_local_torrent(good), "{good}");
        }
        for bad in [
            r"\\server\share\x.torrent",
            "//server/share/x.torrent",
            r"\/server\share\x.torrent",
            r"/\server\share\x.torrent",
            r"\\?\UNC\server\share\x.torrent",
            r"\\?\C:\x.torrent",
            r"\\.\C:\x.torrent",
            r"\??\UNC\server\share\x.torrent",
            r"C:\\server\x.torrent",
            r"C:\a\..\x.torrent",
            "C:/a/../x.torrent",
            r"C:\a\.. \x.torrent",
            r"C:x.torrent",
            r"x.torrent",
            r"C:\x.exe:y.torrent",
            r"C:\x*.torrent",
            r"C:\x.torrent.exe",
            r"C:\x.torrent.",
            r"C:\.torrent\",
            r"C:\",
            "C:",
            "",
        ] {
            assert!(!is_local_torrent(bad), "{bad}");
        }
    }

    #[test]
    fn a_torrent_file_must_exist_and_be_small() {
        let good = file("good.torrent", 100);
        assert_eq!(check(good.to_str().unwrap()), Some(Opened::TorrentFile(good.clone())));
        assert!(is_torrent_file(&good));

        let folder = good.parent().unwrap();
        std::fs::create_dir_all(folder.join("folder.torrent")).unwrap();
        let other = [
            file("big.torrent", MAX_TORRENT),
            file("empty.torrent", 0),
            file("good.txt", 100),
            folder.join("missing.torrent"),
            folder.join("folder.torrent"),
        ];
        for bad in &other {
            assert_eq!(check(bad.to_str().unwrap()), None, "{bad:?}");
            assert!(!is_torrent_file(bad), "{bad:?}");
        }
        #[cfg(unix)]
        {
            let link = folder.join("link.torrent");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(&good, &link).unwrap();
            assert_eq!(check(link.to_str().unwrap()), None);
        }
    }

    #[test]
    fn only_the_first_argument_counts() {
        let magnet = format!("magnet:?xt=urn:btih:{HASH}");
        assert_eq!(from_args(args(&magnet)), Some(Opened::Magnet(magnet)));
        assert_eq!(from_args(args("--minimized")), None);
        assert_eq!(from_args(args("")), None);
        assert_eq!(from_args(args(r"\\server\share\x.torrent")), None);
        assert_eq!(from_args(std::iter::empty()), None);

        // Typed in a terminal, a path starts at the folder the terminal is in.
        let name = format!("pookye-handover-{}.torrent", std::process::id());
        let full = std::env::current_dir().unwrap().join(&name);
        std::fs::write(&full, "d").unwrap();
        let opened = from_args(args(&name));
        std::fs::remove_file(&full).unwrap();
        assert_eq!(opened, Some(Opened::TorrentFile(full)));
    }

    #[test]
    fn the_command_quotes_the_program_and_the_value() {
        assert_eq!(
            command(r"C:\Program Files\Pookye\pookye-dm.exe"),
            r#""C:\Program Files\Pookye\pookye-dm.exe" "%1""#
        );
    }

    #[test]
    fn the_registry_gets_these_values_and_no_others() {
        let exe = r"C:\Pookye\pookye-dm.exe";
        let open = r#""C:\Pookye\pookye-dm.exe" "%1""#;
        let icon = r#""C:\Pookye\pookye-dm.exe",0"#;
        let list = |entries: Vec<Entry>| -> Vec<(String, String)> {
            entries
                .into_iter()
                .map(|entry| (format!("{}|{}", entry.key, entry.name), entry.data))
                .collect()
        };
        let pair = |place: &str, data: &str| (place.to_string(), data.to_string());
        assert_eq!(
            list(own_entries(exe)),
            [
                pair(r"Software\Classes\Pookye.Torrent|", "Torrent file"),
                pair(r"Software\Classes\Pookye.Torrent\DefaultIcon|", icon),
                pair(r"Software\Classes\Pookye.Torrent\shell\open\command|", open),
                pair(r"Software\Classes\Pookye.Magnet|", "Magnet link"),
                pair(r"Software\Classes\Pookye.Magnet|URL Protocol", ""),
                pair(r"Software\Classes\Pookye.Magnet\DefaultIcon|", icon),
                pair(r"Software\Classes\Pookye.Magnet\shell\open\command|", open),
                pair(r"Software\Classes\.torrent\OpenWithProgids|Pookye.Torrent", ""),
                pair(r"Software\Pookye Download Manager\Capabilities|ApplicationName", "Pookye Download Manager"),
                pair(
                    r"Software\Pookye Download Manager\Capabilities|ApplicationDescription",
                    "Downloads files, videos and torrents",
                ),
                pair(r"Software\Pookye Download Manager\Capabilities|ApplicationIcon", icon),
                pair(r"Software\Pookye Download Manager\Capabilities\FileAssociations|.torrent", "Pookye.Torrent"),
                pair(r"Software\Pookye Download Manager\Capabilities\URLAssociations|magnet", "Pookye.Magnet"),
                pair(
                    r"Software\RegisteredApplications|Pookye Download Manager",
                    r"Software\Pookye Download Manager\Capabilities",
                ),
            ]
        );
        assert_eq!(
            list(magnet_entries(exe)),
            [
                pair(r"Software\Classes\magnet|", "URL:magnet"),
                pair(r"Software\Classes\magnet|URL Protocol", ""),
                pair(r"Software\Classes\magnet\shell\open\command|", open),
            ]
        );
    }

    #[test]
    fn switching_off_reaches_every_own_value_and_nothing_shared() {
        for entry in own_entries("x") {
            let in_tree = OWN_TREES
                .iter()
                .any(|tree| entry.key == *tree || entry.key.starts_with(&format!("{tree}\\")));
            assert!(in_tree || OWN_VALUES.contains(&(entry.key, entry.name)), "{entry:?}");
        }
        for tree in OWN_TREES {
            assert!(tree.contains("Pookye"), "{tree}");
        }
        for (_, name) in OWN_VALUES {
            assert!(name.contains("Pookye"), "{name}");
        }
    }

    #[test]
    fn another_programs_magnet_links_are_left_alone() {
        let ours = command(r"C:\New\pookye-dm.exe");
        let moved = command(r"C:\Old\pookye-dm.exe");
        let other = r#""C:\Other\other.exe" "%1""#;
        assert!(is_ours(&ours, None, &ours));
        assert!(is_ours(&moved, Some(&moved), &ours));
        assert!(!is_ours(other, None, &ours));
        assert!(!is_ours(other, Some(&moved), &ours));
    }
}
