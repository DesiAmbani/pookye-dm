//! The Win32 message pump shared by the tray thread and the notification card.
//!
//! Both own a hidden window on a thread of their own and pump it; declaring the
//! same three entry points twice makes the linker right but the compiler uneasy,
//! since the two `MSG` layouts are distinct types. One declaration serves both.

#[repr(C)]
#[derive(Default)]
pub struct Msg {
    pub hwnd: isize,
    pub message: u32,
    pub wparam: usize,
    pub lparam: isize,
    pub time: u32,
    pub x: i32,
    pub y: i32,
}

#[link(name = "user32")]
extern "system" {
    pub fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    pub fn TranslateMessage(msg: *const Msg) -> i32;
    pub fn DispatchMessageW(msg: *const Msg) -> isize;
}
