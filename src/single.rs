//! One copy at a time. The first copy holds a named mutex until it ends; a later
//! one asks it, over the local API, to bring its window forward.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use crate::api;
use crate::handover::Opened;

/// How long one step may take; this runs before the window exists.
const PATIENCE: Duration = Duration::from_millis(300);

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        attributes: *const std::ffi::c_void,
        initial_owner: i32,
        name: *const u16,
    ) -> isize;
    fn CloseHandle(handle: isize) -> i32;
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn AllowSetForegroundWindow(process: u32) -> i32;
}

/// Whether this is the only copy. The mutex is kept until the process ends.
#[cfg(windows)]
pub fn claim() -> bool {
    const ERROR_ALREADY_EXISTS: i32 = 183;
    let name: Vec<u16> = "Local\\PookyeDownloadManager\0".encode_utf16().collect();
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
    // Read before any other call can overwrite it.
    let error = std::io::Error::last_os_error().raw_os_error();
    // Without a handle there is no telling, and a second copy is better than none.
    if handle == 0 || error != Some(ERROR_ALREADY_EXISTS) {
        return true;
    }
    unsafe { CloseHandle(handle) };
    false
}

#[cfg(not(windows))]
pub fn claim() -> bool {
    true
}

/// Asks the running copy to bring its window forward, and to open what this one
/// was started with. `false` if none answered.
pub(crate) fn ask_to_show(open: Option<&Opened>) -> bool {
    // Windows lets only the program just opened take the foreground, so it is passed on.
    #[cfg(windows)]
    unsafe {
        AllowSetForegroundWindow(u32::MAX);
    }
    ask(&api::PORTS, open)
}

/// Any local program may hold one of these ports, so it says who it is first.
pub(crate) fn ask(ports: &[u16], open: Option<&Opened>) -> bool {
    let body = open.map_or(String::new(), |open| {
        serde_json::json!({ "open": open.text() }).to_string()
    });
    ports.iter().any(|&port| {
        call(port, "GET /ping", "").map_or(false, |answer| answer["app"] == "pookye")
            && call(port, "POST /show", &body).map_or(false, |answer| answer["ok"] == true)
    })
}

/// Sends one request and returns the JSON of a 200 answer.
fn call(port: u16, line: &str, body: &str) -> Option<serde_json::Value> {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = TcpStream::connect_timeout(&address, PATIENCE).ok()?;
    stream.set_read_timeout(Some(PATIENCE)).ok()?;
    stream.set_write_timeout(Some(PATIENCE)).ok()?;
    let request = format!(
        "{line} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).ok()?;

    // The timeout covers one read; the deadline stops a program that trickles.
    let deadline = Instant::now() + PATIENCE;
    let mut stream = stream.take(16 * 1024);
    let mut answer = Vec::new();
    let mut chunk = [0; 1024];
    while Instant::now() < deadline {
        match stream.read(&mut chunk) {
            Ok(read) if read > 0 => answer.extend(chunk.iter().take(read)),
            _ => break,
        }
    }
    let answer = String::from_utf8(answer).ok()?;
    let (head, body) = answer.split_once("\r\n\r\n")?;
    if !head.starts_with("HTTP/1.1 200 ") {
        return None;
    }
    serde_json::from_str(body).ok()
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// Some other program on a port of its own, answering every connection alike.
    fn stranger(answer: fn(TcpStream)) -> u16 {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || listener.incoming().flatten().for_each(answer));
        port
    }

    #[test]
    fn another_program_is_not_taken_for_pookye() {
        let agreeable = stranger(|mut stream| {
            let _ = stream.read(&mut [0; 1024]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\n\r\n{\"ok\":true}");
        });
        assert!(!ask(&[agreeable], None));
    }

    #[test]
    fn a_program_that_never_finishes_its_answer_is_given_up_on() {
        let silent = stranger(|stream| {
            thread::sleep(Duration::from_secs(3));
            drop(stream);
        });
        let trickling = stranger(|mut stream| {
            while stream.write_all(b"H").is_ok() {
                thread::sleep(Duration::from_millis(50));
            }
        });
        let asked = Instant::now();
        assert!(!ask(&[silent, trickling], None));
        assert!(asked.elapsed() < Duration::from_secs(2), "{:?}", asked.elapsed());
    }
}
