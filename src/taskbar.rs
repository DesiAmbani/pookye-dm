//! Aggregate progress on the window's taskbar button.
//!
//! Windows draws the taskbar button itself; an app only tells it how far along
//! it is through `ITaskbarList3`. The interface is reached the same way the tray
//! is: a small block of Win32/COM declarations and no crate.
//!
//! The value shown is the whole batch: bytes written over the bytes of every
//! unfinished download whose size the server gave. With nothing running the
//! button is cleared rather than left at zero, so a finished queue looks finished.

/// The COM interface is only created on Windows; elsewhere every call is a no-op.
pub struct TaskbarProgress {
    /// The window the last value was set on, so clearing needs no handle.
    hwnd: isize,
    /// The last value sent, so an unchanged queue costs no COM calls.
    last: Option<(u32, bool)>,
    #[cfg(windows)]
    bar: Option<win::Bar>,
}

impl TaskbarProgress {
    pub fn new() -> Self {
        Self {
            hwnd: 0,
            last: None,
            #[cfg(windows)]
            bar: win::Bar::new(),
        }
    }

    /// Shows `done` of `total` on the button, or leaves it alone when the same
    /// percentage is already up. `paused` turns it amber.
    pub fn set(&mut self, hwnd: isize, done: u64, total: u64, paused: bool) {
        if hwnd == 0 {
            return;
        }
        if total == 0 {
            self.clear();
            return;
        }
        self.hwnd = hwnd;
        let done = done.min(total);
        let mille = ((done as u128 * 1000) / total as u128) as u32;
        let key = (mille, paused);
        if self.last == Some(key) {
            return;
        }
        self.last = Some(key);
        #[cfg(windows)]
        if let Some(bar) = self.bar.as_mut() {
            bar.paint(hwnd, done, total, paused);
        }
    }

    /// Takes the progress off the button: nothing is running any more.
    pub fn clear(&mut self) {
        if self.last.is_none() || self.hwnd == 0 {
            self.last = None;
            return;
        }
        self.last = None;
        #[cfg(windows)]
        if let Some(bar) = self.bar.as_mut() {
            bar.clear(self.hwnd);
        }
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::mem::transmute;
    use std::ptr;

    type Handle = isize;
    type Hr = i32;

    /// S_OK; S_FALSE means this thread's apartment was already open, so it is
    /// not ours to close.
    const S_OK: Hr = 0;
    const CLSCTX_INPROC_SERVER: u32 = 1;
    const COINIT_APARTMENTTHREADED: u32 = 2;

    /// No bar at all.
    const TBPF_NOPROGRESS: u32 = 0;
    /// A green (here: the system accent) bar that fills with the batch.
    const TBPF_NORMAL: u32 = 2;
    /// The same bar in the paused colour.
    const TBPF_PAUSED: u32 = 8;

    #[repr(C)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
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
        fn CoUninitialize();
    }

    /// CLSID_TaskbarList.
    const CLSID_TASKBAR_LIST: Guid = Guid {
        data1: 0x56FD_F344,
        data2: 0xFD6D,
        data3: 0x11D0,
        data4: [0x95, 0x8A, 0x00, 0x60, 0x97, 0xC9, 0xA0, 0x90],
    };

    /// IID_ITaskbarList3, whose SetProgress calls are the only ones used.
    const IID_TASKBAR_LIST_3: Guid = Guid {
        data1: 0xEA1A_FB91,
        data2: 0x9E28,
        data3: 0x4B86,
        data4: [0x90, 0xE9, 0x9E, 0x9F, 0x8A, 0x5E, 0xEF, 0xAF],
    };

    /// The start of the `ITaskbarList3` vtable. Only the slots up to
    /// `SetProgressState` are named; every entry is a function pointer of the
    /// width of a pointer, so the indices still line up.
    #[repr(C)]
    struct Vtbl {
        query_interface: usize,
        add_ref: usize,
        release: usize,
        hr_init: usize,
        add_tab: usize,
        delete_tab: usize,
        activate_tab: usize,
        set_active_alt: usize,
        mark_fullscreen: usize,
        set_progress_value: usize,
        set_progress_state: usize,
    }

    type HrInit = unsafe extern "system" fn(*mut c_void) -> Hr;
    type SetProgressValue = unsafe extern "system" fn(*mut c_void, Handle, u64, u64) -> Hr;
    type SetProgressState = unsafe extern "system" fn(*mut c_void, Handle, u32) -> Hr;
    type Release = unsafe extern "system" fn(*mut c_void) -> u32;

    /// The shell's taskbar list, with the apartment it was created in.
    pub struct Bar {
        ptr: *mut c_void,
        /// True when this thread's COM apartment was opened here, so it is the
        /// one that has to close it again.
        owned: bool,
    }

    impl Bar {
        pub fn new() -> Option<Self> {
            unsafe {
                let opened = CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED);
                // S_FALSE means the apartment was already open on this thread.
                let owned = opened == S_OK;
                if opened < 0 {
                    return None;
                }
                let mut ptr = ptr::null_mut();
                let created = CoCreateInstance(
                    &CLSID_TASKBAR_LIST,
                    ptr::null_mut(),
                    CLSCTX_INPROC_SERVER,
                    &IID_TASKBAR_LIST_3,
                    &mut ptr,
                );
                if created != 0 || ptr.is_null() {
                    if owned {
                        CoUninitialize();
                    }
                    return None;
                }
                let bar = Self { ptr, owned };
                if bar.init() != 0 {
                    // HrInit failing means the shell is not ready for the list;
                    // dropping it releases the interface and the apartment.
                    return None;
                }
                Some(bar)
            }
        }

        unsafe fn vtable(&self) -> *const Vtbl {
            *(self.ptr as *const *const Vtbl)
        }

        unsafe fn init(&self) -> Hr {
            let call: HrInit = transmute((*self.vtable()).hr_init);
            call(self.ptr)
        }

        pub fn paint(&mut self, hwnd: Handle, done: u64, total: u64, paused: bool) {
            unsafe {
                let vtable = self.vtable();
                let state: SetProgressState = transmute((*vtable).set_progress_state);
                let value: SetProgressValue = transmute((*vtable).set_progress_value);
                let _ = state(self.ptr, hwnd, if paused { TBPF_PAUSED } else { TBPF_NORMAL });
                let _ = value(self.ptr, hwnd, done, total);
            }
        }

        pub fn clear(&mut self, hwnd: Handle) {
            unsafe {
                let vtable = self.vtable();
                let state: SetProgressState = transmute((*vtable).set_progress_state);
                let _ = state(self.ptr, hwnd, TBPF_NOPROGRESS);
            }
        }
    }

    impl Drop for Bar {
        fn drop(&mut self) {
            unsafe {
                let vtable = self.vtable();
                let release: Release = transmute((*vtable).release);
                release(self.ptr);
                if self.owned {
                    CoUninitialize();
                }
            }
        }
    }

}
