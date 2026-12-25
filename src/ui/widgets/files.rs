//! Path helpers: host names, reveal in folder, open a file.

use super::prelude::*;

pub(crate) fn host_of(url: &str) -> String {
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
    let path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // Windows may ask about the file first, and this waits for the answer.
    std::thread::spawn(move || {
        let verb: Vec<u16> = "open\0".encode_utf16().collect();
        let none = std::ptr::null();
        unsafe {
            // Shell extensions need COM on the thread that calls them.
            let ready = CoInitializeEx(std::ptr::null_mut(), APARTMENT_THREADED | DISABLE_OLE1DDE);
            ShellExecuteW(0, verb.as_ptr(), path.as_ptr(), none, none, SW_SHOWNORMAL);
            if ready >= 0 {
                CoUninitialize();
            }
        }
    });
}

pub(crate) fn show_in_folder(path: &Path) {
    if path.exists() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let _ = std::process::Command::new("explorer")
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
