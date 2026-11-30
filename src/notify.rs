//! The card shown when a download ends while the window is in the tray.
//!
//! Windows' own balloons take their colours from the system theme, so this is a
//! small window of our own: the flat card surface, a hairline, a bright pink bar
//! for a finished download and the warm amber for a failed one, painted with GDI
//! in the same palette the interface uses. It sits in the corner of the work
//! area, never takes the keyboard, closes itself after a few seconds and brings
//! the window back when clicked.
//!
//! The card lives on its own thread with its own message pump, so it does not
//! depend on eframe's event loop; [`Notifier::show`] hands it a notice and
//! returns at once.

use std::sync::Mutex;

/// What to put on the next card.
struct Notice {
    title: String,
    body: String,
    bad: bool,
}

/// Notices waiting to be shown. The newest one wins the screen.
static QUEUE: Mutex<Vec<Notice>> = Mutex::new(Vec::new());

#[cfg(windows)]
pub use win::Notifier;

/// Nothing to show on a platform without the tray window.
#[cfg(not(windows))]
pub struct Notifier;

#[cfg(not(windows))]
impl Notifier {
    pub fn new() -> Self {
        Self
    }

    pub fn show(&self, _title: &str, _body: &str, _bad: bool) {}
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    use std::ptr;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use std::sync::mpsc::{channel, Sender};

    use crate::brand;
    use crate::winmsg::{DispatchMessageW, GetMessageW, Msg, TranslateMessage};

    use super::{Notice, QUEUE};

    type Handle = isize;
    type WndProc = unsafe extern "system" fn(Handle, u32, usize, isize) -> isize;

    const WM_PAINT: u32 = 0x000F;
    const WM_DESTROY: u32 = 0x0002;
    const WM_TIMER: u32 = 0x0113;
    const WM_ERASEBKGND: u32 = 0x0014;
    const WM_LBUTTONUP: u32 = 0x0202;
    const WM_APP_NOTICE: u32 = 0x8000 + 2;

    const WS_POPUP: u32 = 0x8000_0000;
    const WS_EX_TOPMOST: u32 = 0x0000_0008;
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const SW_SHOWNOACTIVATE: i32 = 4;

    const SPI_GETWORKAREA: u32 = 0x0030;

    const TRANSPARENT: i32 = 1;
    const DEFAULT_CHARSET: u32 = 1;
    const CLEARTYPE_QUALITY: u32 = 5;
    const FW_NORMAL: i32 = 400;
    const FW_SEMIBOLD: i32 = 600;

    const DT_LEFT: u32 = 0x0000;
    const DT_SINGLELINE: u32 = 0x0020;
    const DT_WORDBREAK: u32 = 0x0010;
    const DT_NOPREFIX: u32 = 0x0800;
    const DT_END_ELLIPSIS: u32 = 0x8000;

    /// The card: one flat rectangle, sized for a title and two lines of body.
    const WIDTH: i32 = 380;
    const HEIGHT: i32 = 100;
    const MARGIN: i32 = 18;
    /// How long a card stays up before it closes itself.
    const LINGER_MS: u32 = 7000;

    /// The card currently on screen, so a newer notice can replace it.
    static CARD: AtomicIsize = AtomicIsize::new(0);
    /// What the card on screen says.
    static CURRENT: std::sync::Mutex<Option<Notice>> = std::sync::Mutex::new(None);

    #[repr(C)]
    struct WndClassW {
        style: u32,
        wnd_proc: Option<WndProc>,
        class_extra: i32,
        window_extra: i32,
        instance: Handle,
        icon: Handle,
        cursor: Handle,
        background: Handle,
        menu_name: *const u16,
        class_name: *const u16,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    /// PAINTSTRUCT, as laid out by `winuser.h` on a 64-bit build.
    #[repr(C)]
    struct PaintStruct {
        hdc: Handle,
        erase: i32,
        paint: Rect,
        restore: i32,
        inc_update: i32,
        reserved: [u8; 32],
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
        fn RegisterClassW(class: *const WndClassW) -> u16;
        fn CreateWindowExW(
            ex_style: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Handle,
            menu: Handle,
            instance: Handle,
            param: *mut c_void,
        ) -> Handle;
        fn DefWindowProcW(hwnd: Handle, msg: u32, wparam: usize, lparam: isize) -> isize;
        fn DestroyWindow(hwnd: Handle) -> i32;
        fn ShowWindow(hwnd: Handle, command: i32) -> i32;
        fn PostMessageW(hwnd: Handle, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn SetTimer(hwnd: Handle, id: usize, millis: u32, callback: *const c_void) -> usize;
        fn GetClientRect(hwnd: Handle, rect: *mut Rect) -> i32;
        fn BeginPaint(hwnd: Handle, paint: *mut PaintStruct) -> Handle;
        fn EndPaint(hwnd: Handle, paint: *const PaintStruct) -> i32;
        fn SystemParametersInfoW(action: u32, param: u32, data: *mut c_void, update: u32) -> i32;
        fn FillRect(hdc: Handle, rect: *const Rect, brush: Handle) -> i32;
        fn FrameRect(hdc: Handle, rect: *const Rect, brush: Handle) -> i32;
        fn SetBkMode(hdc: Handle, mode: i32) -> i32;
        fn SetTextColor(hdc: Handle, color: u32) -> u32;
        fn DrawTextW(hdc: Handle, text: *const u16, len: i32, rect: *mut Rect, format: u32) -> i32;
    }

    #[link(name = "gdi32")]
    extern "system" {
        fn CreateSolidBrush(color: u32) -> Handle;
        fn CreateFontW(
            height: i32,
            width: i32,
            escapement: i32,
            orientation: i32,
            weight: i32,
            italic: u32,
            underline: u32,
            strike_out: u32,
            charset: u32,
            out_precision: u32,
            clip_precision: u32,
            quality: u32,
            pitch_and_family: u32,
            face: *const u16,
        ) -> Handle;
        fn SelectObject(hdc: Handle, object: Handle);
        fn DeleteObject(object: Handle) -> i32;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Text for `DrawTextW`, which is told its length and needs no terminator.
    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().collect()
    }

    /// A palette colour as a `COLORREF`: 0x00BBGGRR.
    fn color(value: egui::Color32) -> u32 {
        value.r() as u32 | (value.g() as u32) << 8 | (value.b() as u32) << 16
    }

    /// The card window, painted in the brand palette.
    pub struct Notifier {
        hwnd: Handle,
    }

    impl Notifier {
        pub fn new() -> Self {
            Self {
                hwnd: unsafe { start() },
            }
        }

        /// Hands a notice to the card thread. A card already on screen is
        /// replaced, so the newest news is the one that stays up.
        pub fn show(&self, title: &str, body: &str, bad: bool) {
            if self.hwnd == 0 {
                return;
            }
            if let Ok(mut queue) = QUEUE.lock() {
                if queue.len() >= 4 {
                    queue.remove(0);
                }
                queue.push(Notice {
                    title: title.to_string(),
                    body: body.to_string(),
                    bad,
                });
            }
            unsafe {
                PostMessageW(self.hwnd, WM_APP_NOTICE, 0, 0);
            }
        }
    }

    /// Starts the card thread and waits for its sink window to exist.
    unsafe fn start() -> Handle {
        let (tx, rx) = channel();
        let spawned = std::thread::Builder::new()
            .name("pookye-notice".to_string())
            .spawn(move || unsafe { run(tx) });
        if spawned.is_err() {
            return 0;
        }
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap_or(0)
    }

    unsafe fn register(name: &str, proc_: WndProc) -> bool {
        let class_name = wide(name);
        let class = WndClassW {
            style: 0,
            wnd_proc: Some(proc_),
            class_extra: 0,
            window_extra: 0,
            instance: GetModuleHandleW(ptr::null()),
            icon: 0,
            cursor: 0,
            background: 0,
            menu_name: ptr::null(),
            class_name: class_name.as_ptr(),
        };
        RegisterClassW(&class) != 0
    }

    unsafe fn run(tx: Sender<Handle>) {
        if !register("PookyeNoticeSink", sink_proc) || !register("PookyeNoticeCard", card_proc) {
            eprintln!("pookye notify: the window classes could not be registered");
            let _ = tx.send(0);
            return;
        }
        let class = wide("PookyeNoticeSink");
        let name = wide("PookyeNoticeSink");
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            class.as_ptr(),
            name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            GetModuleHandleW(ptr::null()),
            ptr::null_mut(),
        );
        if hwnd == 0 {
            eprintln!("pookye notify: the sink window could not be created");
            let _ = tx.send(0);
            return;
        }
        let _ = tx.send(hwnd);

        let mut msg = std::mem::zeroed::<Msg>();
        while GetMessageW(&mut msg, 0, 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe extern "system" fn sink_proc(
        hwnd: Handle,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if msg == WM_APP_NOTICE {
            open_card();
            return 0;
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }

    /// Puts the newest notice in the corner of the work area.
    unsafe fn open_card() {
        let Some(notice) = QUEUE.lock().ok().and_then(|mut queue| queue.pop()) else {
            return;
        };
        // A card already up is replaced rather than stacked, so two downloads
        // finishing together do not leave one card hidden behind another.
        let old = CARD.swap(0, Ordering::Relaxed);
        if old != 0 {
            DestroyWindow(old);
        }
        if let Ok(mut current) = CURRENT.lock() {
            *current = Some(notice);
        }

        let mut work = Rect::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            &mut work as *mut Rect as *mut c_void,
            0,
        ) == 0
        {
            work = Rect {
                left: 0,
                top: 0,
                right: 1280,
                bottom: 1024,
            };
        }
        let x = work.right - WIDTH - MARGIN;
        let y = work.bottom - HEIGHT - MARGIN;

        let class = wide("PookyeNoticeCard");
        let card = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class.as_ptr(),
            ptr::null(),
            WS_POPUP,
            x,
            y,
            WIDTH,
            HEIGHT,
            0,
            0,
            GetModuleHandleW(ptr::null()),
            ptr::null_mut(),
        );
        if card == 0 {
            return;
        }
        CARD.store(card, Ordering::Relaxed);
        ShowWindow(card, SW_SHOWNOACTIVATE);
        SetTimer(card, 1, LINGER_MS, ptr::null());
    }

    unsafe extern "system" fn card_proc(
        hwnd: Handle,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        match msg {
            WM_PAINT => {
                paint(hwnd);
                0
            }
            // The card is drawn in one pass, so the default erase would only flicker.
            WM_ERASEBKGND => 1,
            WM_LBUTTONUP => {
                crate::tray::request_show();
                DestroyWindow(hwnd);
                0
            }
            WM_TIMER => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                if CARD.load(Ordering::Relaxed) == hwnd {
                    CARD.store(0, Ordering::Relaxed);
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    /// Draws the card: surface, hairline, accent bar, then three lines of text.
    unsafe fn paint(hwnd: Handle) {
        let mut paint_struct = std::mem::zeroed::<PaintStruct>();
        let hdc = BeginPaint(hwnd, &mut paint_struct);
        if hdc == 0 {
            return;
        }
        let mut rect = Rect::default();
        GetClientRect(hwnd, &mut rect);

        let (title, body, bad) = CURRENT
            .lock()
            .ok()
            .and_then(|current| {
                current
                    .as_ref()
                    .map(|notice| (notice.title.clone(), notice.body.clone(), notice.bad))
            })
            .unwrap_or_default();

        let surface = CreateSolidBrush(color(brand::SURFACE));
        FillRect(hdc, &rect, surface);
        DeleteObject(surface);

        let hairline = CreateSolidBrush(color(brand::hairline()));
        FrameRect(hdc, &rect, hairline);
        DeleteObject(hairline);

        // The one colour that carries the news: bright pink for a finished file,
        // the amber the interface already uses for a file that went missing.
        let bar = Rect {
            left: 0,
            top: 0,
            right: 4,
            bottom: rect.bottom,
        };
        let accent = CreateSolidBrush(color(if bad { brand::WARN } else { brand::ACCENT }));
        FillRect(hdc, &bar, accent);
        DeleteObject(accent);

        let face = wide("Segoe UI");
        let title_font = CreateFontW(
            -18,
            0,
            0,
            0,
            FW_SEMIBOLD,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            0,
            0,
            CLEARTYPE_QUALITY,
            0,
            face.as_ptr(),
        );
        let body_font = CreateFontW(
            -14, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0,
            face.as_ptr(),
        );
        let hint_font = CreateFontW(
            -12, 0, 0, 0, FW_NORMAL, 0, 0, 0, DEFAULT_CHARSET, 0, 0, CLEARTYPE_QUALITY, 0,
            face.as_ptr(),
        );

        SetBkMode(hdc, TRANSPARENT);

        SelectObject(hdc, title_font);
        SetTextColor(hdc, color(brand::INK));
        let mut title_rect = Rect {
            left: 20,
            top: 13,
            right: rect.right - 16,
            bottom: 36,
        };
        let text = units(&title);
        DrawTextW(
            hdc,
            text.as_ptr(),
            text.len() as i32,
            &mut title_rect,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        SelectObject(hdc, body_font);
        SetTextColor(hdc, color(brand::MUTED));
        let mut body_rect = Rect {
            left: 20,
            top: 37,
            right: rect.right - 16,
            bottom: 72,
        };
        let text = units(&body);
        DrawTextW(
            hdc,
            text.as_ptr(),
            text.len() as i32,
            &mut body_rect,
            DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        SelectObject(hdc, hint_font);
        SetTextColor(hdc, color(brand::DIM));
        let mut hint_rect = Rect {
            left: 20,
            top: 72,
            right: rect.right - 16,
            bottom: 92,
        };
        let text = units("Click to open Pookye Download Manager");
        DrawTextW(
            hdc,
            text.as_ptr(),
            text.len() as i32,
            &mut hint_rect,
            DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
        );

        DeleteObject(title_font);
        DeleteObject(body_font);
        DeleteObject(hint_font);
        EndPaint(hwnd, &paint_struct);
    }
}
