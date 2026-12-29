//! Path helpers: host names, reveal in folder, open a file.

use super::prelude::*;

/// The site a download came from, for its row.
pub(crate) fn host_of(url: &str) -> String {
    if url.starts_with("magnet:") || !url.contains("://") {
        return "Torrent".to_string();
    }
    let without_scheme = url.split("://").nth(1).unwrap_or(url);
    without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme)
        .to_string()
}

/// Explorer reads its own command line: a comma ends the path unless the path is
/// quoted, and the switch must stay outside the quotes. A path can't hold a quote.
#[cfg(any(windows, test))]
fn select_argument(path: &Path) -> std::ffi::OsString {
    let mut argument = std::ffi::OsString::from("/select,\"");
    argument.push(path);
    argument.push("\"");
    argument
}

#[cfg(windows)]
#[link(name = "shell32")]
extern "system" {
    fn ShellExecuteW(
        owner: isize,
        verb: *const u16,
        file: *const u16,
        parameters: *const u16,
        folder: *const u16,
        show: i32,
    ) -> isize;
}

#[cfg(windows)]
#[link(name = "ole32")]
extern "system" {
    fn CoInitializeEx(reserved: *mut std::ffi::c_void, model: u32) -> i32;
    fn CoUninitialize();
}

/// Opens a file or folder as a double click would. The path is handed over as it
/// is, never as a command line: a site may name a file `a&calc.pdf`.
#[cfg(windows)]
fn shell_open(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    const APARTMENT_THREADED: u32 = 0x2;
    const DISABLE_OLE1DDE: u32 = 0x4;
    const SW_SHOWNORMAL: i32 = 1;
    const SE_ERR_NOASSOC: isize = 31;
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // Windows may ask about the file first, and this waits for the answer.
    std::thread::spawn(move || {
        let none = std::ptr::null();
        unsafe {
            // Shell extensions need COM on the thread that calls them.
            let ready = CoInitializeEx(std::ptr::null_mut(), APARTMENT_THREADED | DISABLE_OLE1DDE);
            // No program for this type: let the person choose one.
            for verb in ["open\0", "openas\0"] {
                let verb: Vec<u16> = verb.encode_utf16().collect();
                let result =
                    ShellExecuteW(0, verb.as_ptr(), path.as_ptr(), none, none, SW_SHOWNORMAL);
                if result != SE_ERR_NOASSOC {
                    break;
                }
            }
            if ready >= 0 {
                CoUninitialize();
            }
        }
    });
}

/// Opens the page of Windows' settings where the person picks a program for each kind of
/// file and link.
pub(crate) fn open_default_apps() {
    #[cfg(windows)]
    shell_open(Path::new("ms-settings:defaultapps"));
}

pub(crate) fn show_in_folder(path: &Path) {
    if path.exists() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // By its full path: a bare name is looked for beside the app first, where a
            // download could have put another `explorer.exe`.
            let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
            let _ = std::process::Command::new(Path::new(&windows).join("explorer.exe"))
                .raw_arg(select_argument(path))
                .spawn();
        }
        #[cfg(target_os = "macos")]
        {
            let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            if let Some(folder) = path.parent() {
                let _ = std::process::Command::new("xdg-open").arg(folder).spawn();
            }
        }
    } else if let Some(folder) = path.parent() {
        let folder = folder.to_path_buf();
        if folder.exists() {
            #[cfg(windows)]
            shell_open(&folder);
            #[cfg(target_os = "macos")]
            {
                let _ = std::process::Command::new("open").arg(&folder).spawn();
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            {
                let _ = std::process::Command::new("xdg-open").arg(&folder).spawn();
            }
        }
    }
}

pub(crate) fn open_file(path: &Path) {
    if !path.exists() {
        return;
    }
    #[cfg(windows)]
    shell_open(path);
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(path).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explorer_gets_the_path_in_quotes_and_the_switch_outside_them() {
        let path = Path::new(r"C:\My files\a, b&calc.pdf");
        assert_eq!(select_argument(path), r#"/select,"C:\My files\a, b&calc.pdf""#);
    }
}
