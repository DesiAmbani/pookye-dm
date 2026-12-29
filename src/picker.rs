//! The system's own dialogs for choosing a file or a folder.
//!
//! A dialog blocks the thread it is opened on until it is answered, so each one
//! gets a thread of its own and the interface keeps drawing meanwhile. The answer
//! arrives on the channel: a path, or None when the person closed the dialog.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};

/// Asks for one file. `owner` is the window the dialog belongs to, 0 for none.
pub fn pick_file(owner: isize, start: &Path) -> Receiver<Option<PathBuf>> {
    ask(owner, start, imp::file)
}

/// Asks for a folder.
pub fn pick_folder(owner: isize, start: &Path) -> Receiver<Option<PathBuf>> {
    ask(owner, start, imp::folder)
}

fn ask(
    owner: isize,
    start: &Path,
    dialog: fn(isize, &Path) -> Option<PathBuf>,
) -> Receiver<Option<PathBuf>> {
    let (tx, rx) = channel();
    let start = start.to_path_buf();
    std::thread::spawn(move || {
        let _ = tx.send(dialog(owner, &start));
    });
    rx
}

/// The app is for Windows; elsewhere every dialog counts as closed.
#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    pub fn file(_owner: isize, _start: &Path) -> Option<PathBuf> {
        None
    }

    pub fn folder(_owner: isize, _start: &Path) -> Option<PathBuf> {
        None
    }
}

#[cfg(windows)]
mod imp {
    use std::ffi::{c_void, OsString};
    use std::mem::{offset_of, size_of, transmute};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::ptr;

    type Handle = isize;
    type Hr = i32;

    const COINIT_APARTMENTTHREADED: u32 = 2;
    const CLSCTX_INPROC_SERVER: u32 = 1;

    /// OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_HIDEREADONLY
    /// | OFN_NOCHANGEDIR: the current style, only files that exist, no "open as
    /// read-only" box, and the app's own working folder stays as it is.
    const FILE_FLAGS: u32 = 0x0008_0000 | 0x1000 | 0x0800 | 0x0004 | 0x0008;

    const FOS_NOCHANGEDIR: u32 = 0x0008;
    const FOS_PICKFOLDERS: u32 = 0x0020;
    /// Real folders only, not places like Control Panel that have no path.
    const FOS_FORCEFILESYSTEM: u32 = 0x0040;
    const SIGDN_FILESYSPATH: u32 = 0x8005_8000;

    /// OPENFILENAMEW as laid out by `commdlg.h` on a 64-bit build.
    #[repr(C)]
    struct OpenFileName {
        size: u32,
        owner: Handle,
        instance: Handle,
        filter: *const u16,
        custom_filter: *mut u16,
        max_custom_filter: u32,
        filter_index: u32,
        file: *mut u16,
        max_file: u32,
        file_title: *mut u16,
        max_file_title: u32,
        initial_dir: *const u16,
        title: *const u16,
        flags: u32,
        file_offset: u16,
        file_extension: u16,
        default_extension: *const u16,
        custom_data: isize,
        hook: usize,
        template_name: *const u16,
        reserved: *mut c_void,
        reserved2: u32,
        flags_ex: u32,
    }

    const _: () = assert!(
        size_of::<OpenFileName>() == 152
            && offset_of!(OpenFileName, file) == 48
            && offset_of!(OpenFileName, initial_dir) == 80
            && offset_of!(OpenFileName, flags) == 96
    );

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_FILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xDC1C_5A9C,
        data2: 0xE88A,
        data3: 0x4DDE,
        data4: [0xA5, 0xA1, 0x60, 0xF8, 0x2A, 0x20, 0xAE, 0xF7],
    };

    const IID_FILE_OPEN_DIALOG: Guid = Guid {
        data1: 0xD57C_7288,
        data2: 0xD4AD,
        data3: 0x4768,
        data4: [0xBE, 0x02, 0x9D, 0x96, 0x95, 0x32, 0xD9, 0x60],
    };

    const IID_SHELL_ITEM: Guid = Guid {
        data1: 0x4382_6D1E,
        data2: 0xE718,
        data3: 0x42EE,
        data4: [0xBC, 0x55, 0xA1, 0xE2, 0x61, 0xC3, 0x7B, 0xFE],
    };

    // Places in the vtables, counted from `QueryInterface` at 0.
    const RELEASE: usize = 2;
    const DIALOG_SHOW: usize = 3;
    const DIALOG_SET_OPTIONS: usize = 9;
    const DIALOG_GET_OPTIONS: usize = 10;
    const DIALOG_SET_FOLDER: usize = 12;
    const DIALOG_SET_TITLE: usize = 17;
    const DIALOG_GET_RESULT: usize = 20;
    const ITEM_GET_DISPLAY_NAME: usize = 5;

    #[link(name = "comdlg32")]
    extern "system" {
        fn GetOpenFileNameW(dialog: *mut OpenFileName) -> i32;
    }

    #[link(name = "shell32")]
    extern "system" {
        fn SHCreateItemFromParsingName(
            path: *const u16,
            bind: *mut c_void,
            interface: *const Guid,
            out: *mut *mut c_void,
        ) -> Hr;
    }

    #[link(name = "ole32")]
    extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, mode: u32) -> Hr;
        fn CoCreateInstance(
            class: *const Guid,
            outer: *mut c_void,
            context: u32,
            interface: *const Guid,
            out: *mut *mut c_void,
        ) -> Hr;
        fn CoTaskMemFree(memory: *mut c_void);
        fn CoUninitialize();
    }

    /// COM on this thread, closed again when dropped.
    struct Com;

    impl Com {
        fn start() -> Option<Self> {
            let opened = unsafe { CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED) };
            (opened >= 0).then_some(Self)
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }

    /// A COM object, released when dropped.
    struct Object(*mut c_void);

    impl Object {
        /// The function at this place in the object's vtable.
        unsafe fn slot(&self, index: usize) -> usize {
            *(*(self.0 as *const *const usize)).add(index)
        }
    }

    impl Drop for Object {
        fn drop(&mut self) {
            type Release = unsafe extern "system" fn(*mut c_void) -> u32;
            unsafe {
                let release: Release = transmute(self.slot(RELEASE));
                release(self.0);
            }
        }
    }

    fn wide(text: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
        text.as_ref().encode_wide().chain(std::iter::once(0)).collect()
    }

    fn path_of(units: &[u16]) -> Option<PathBuf> {
        let end = units.iter().position(|unit| *unit == 0)?;
        let text = units.get(..end).filter(|text| !text.is_empty())?;
        Some(PathBuf::from(OsString::from_wide(text)))
    }

    pub fn file(owner: isize, start: &Path) -> Option<PathBuf> {
        // Shell extensions inside the dialog expect COM on its thread.
        let _com = Com::start()?;
        let title = wide("Choose a file to convert");
        let start = wide(start);
        // The longest path Windows knows.
        let mut chosen = vec![0_u16; 32_768];
        unsafe {
            let mut dialog = std::mem::zeroed::<OpenFileName>();
            dialog.size = size_of::<OpenFileName>() as u32;
            dialog.owner = owner;
            dialog.file = chosen.as_mut_ptr();
            dialog.max_file = chosen.len() as u32;
            dialog.initial_dir = start.as_ptr();
            dialog.title = title.as_ptr();
            dialog.flags = FILE_FLAGS;
            if GetOpenFileNameW(&mut dialog) == 0 {
                return None;
            }
        }
        path_of(&chosen)
    }

    pub fn folder(owner: isize, start: &Path) -> Option<PathBuf> {
        type Show = unsafe extern "system" fn(*mut c_void, Handle) -> Hr;
        type GetOptions = unsafe extern "system" fn(*mut c_void, *mut u32) -> Hr;
        type SetOptions = unsafe extern "system" fn(*mut c_void, u32) -> Hr;
        type SetFolder = unsafe extern "system" fn(*mut c_void, *mut c_void) -> Hr;
        type SetTitle = unsafe extern "system" fn(*mut c_void, *const u16) -> Hr;
        type GetResult = unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> Hr;
        type GetDisplayName = unsafe extern "system" fn(*mut c_void, u32, *mut *mut u16) -> Hr;

        // Declared first, so it is dropped last: the objects go before COM does.
        let _com = Com::start()?;
        unsafe {
            let mut made = ptr::null_mut();
            let result = CoCreateInstance(
                &CLSID_FILE_OPEN_DIALOG,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_FILE_OPEN_DIALOG,
                &mut made,
            );
            if result < 0 || made.is_null() {
                return None;
            }
            let dialog = Object(made);

            let mut options = 0;
            let get_options: GetOptions = transmute(dialog.slot(DIALOG_GET_OPTIONS));
            let set_options: SetOptions = transmute(dialog.slot(DIALOG_SET_OPTIONS));
            get_options(dialog.0, &mut options);
            let wanted = options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR;
            // Without the option this would be a dialog for files.
            if set_options(dialog.0, wanted) < 0 {
                return None;
            }

            let title = wide("Choose a folder");
            let set_title: SetTitle = transmute(dialog.slot(DIALOG_SET_TITLE));
            set_title(dialog.0, title.as_ptr());

            // A folder that isn't there leaves the dialog where it was last time.
            let mut made = ptr::null_mut();
            let from = wide(start);
            let found = SHCreateItemFromParsingName(
                from.as_ptr(),
                ptr::null_mut(),
                &IID_SHELL_ITEM,
                &mut made,
            );
            if found >= 0 && !made.is_null() {
                let item = Object(made);
                let set_folder: SetFolder = transmute(dialog.slot(DIALOG_SET_FOLDER));
                set_folder(dialog.0, item.0);
            }

            let show: Show = transmute(dialog.slot(DIALOG_SHOW));
            // Closing the dialog is an error code here.
            if show(dialog.0, owner) < 0 {
                return None;
            }

            let mut made = ptr::null_mut();
            let get_result: GetResult = transmute(dialog.slot(DIALOG_GET_RESULT));
            if get_result(dialog.0, &mut made) < 0 || made.is_null() {
                return None;
            }
            let item = Object(made);
            let mut name: *mut u16 = ptr::null_mut();
            let get_name: GetDisplayName = transmute(item.slot(ITEM_GET_DISPLAY_NAME));
            if get_name(item.0, SIGDN_FILESYSPATH, &mut name) < 0 || name.is_null() {
                return None;
            }
            let mut length = 0;
            while *name.add(length) != 0 {
                length += 1;
            }
            let path = path_of(std::slice::from_raw_parts(name, length + 1));
            CoTaskMemFree(name as *mut c_void);
            path
        }
    }
}
