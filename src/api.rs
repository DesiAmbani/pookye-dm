//! Loopback HTTP API so browsers and scripts can hand downloads to Pookye DM.
//!
//! Browser extensions and programs on this PC may use it; web pages are refused
//! before any endpoint is reached, so they can neither read the list nor add to it.
//!
//! Endpoints (all JSON):
//!   GET  /ping     -> { app, api, version, name }
//!   GET  /jobs     -> { app, api, version, averageSpeedBps, active, queued, jobs: [...] }
//!   POST /add      <- { url, fileName?, browser? } -> { ok, token, fileName, queued }
//!   POST /confirm  <- { token }                    -> { ok, queued }
//!   POST /show     -> { ok }, and the window comes forward
//!
//! A hand-off that carries `browser` (cookies, referer, userAgent, name) is held
//! until the extension confirms its token, so the page can finish any last
//! checks first. Plain `url` hand-offs are queued immediately and still receive
//! a token, which keeps simple scripts working.

use std::io::Read;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use tiny_http::{Header, Method, Request, Response, Server, StatusCode};

use crate::engine::RequestContext;
use crate::handover::{self, Opened};

pub const PORTS: [u16; 3] = [19330, 19331, 19332];

/// The largest request body that is read.
const MAX_BODY: usize = 256 * 1024;

/// How many things to open may wait at once; each gets a window of its own.
pub(crate) const MAX_OPENED: usize = 20;

/// The browser's side of a hand-off.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(rename_all = "camelCase")]
pub struct BrowserContext {
    #[serde(default)]
    pub cookies: Option<String>,
    #[serde(default)]
    pub referer: Option<String>,
    #[serde(default, alias = "user_agent", alias = "useragent")]
    pub user_agent: Option<String>,
    /// The name the browser would have given the file.
    #[serde(default)]
    pub name: Option<String>,
}

impl BrowserContext {
    fn is_empty(&self) -> bool {
        self.cookies.is_none() && self.referer.is_none() && self.user_agent.is_none()
    }
}

#[derive(Deserialize, Clone, Debug)]
pub struct AddRequest {
    pub url: String,
    #[serde(default, alias = "filename", alias = "file_name", alias = "fileName")]
    pub file_name: Option<String>,
    /// Cookies and headers the browser holds for this URL.
    #[serde(default)]
    pub browser: Option<BrowserContext>,
}

impl AddRequest {
    /// The name to write to disk: an explicit one wins, then the browser's.
    pub fn file_name(&self) -> Option<String> {
        self.file_name
            .clone()
            .or_else(|| self.browser.as_ref().and_then(|b| b.name.clone()))
    }

    pub fn context(&self) -> RequestContext {
        let Some(browser) = &self.browser else {
            return RequestContext::default();
        };
        RequestContext {
            cookies: browser.cookies.clone().filter(|c| !c.trim().is_empty()),
            referer: browser.referer.clone().filter(|r| !r.trim().is_empty()),
            user_agent: browser
                .user_agent
                .clone()
                .filter(|a| !a.trim().is_empty()),
            format: None,
            video: None,
            torrent: None,
        }
    }
}

struct Pending {
    token: String,
    request: AddRequest,
}

pub struct Bridge {
    pub add_queue: Mutex<Vec<AddRequest>>,
    /// Links and files sent with `/show`, already checked.
    opened: Mutex<Vec<Opened>>,
    awaiting: Mutex<Vec<Pending>>,
    tokens: AtomicU64,
    pub snapshot: Mutex<String>,
    pub port: Mutex<Option<u16>>,
    pub requests: AtomicU64,
    /// Set once the app is closing: nothing sent to it from then on would be kept.
    pub closing: AtomicBool,
}

impl Default for Bridge {
    fn default() -> Self {
        Self::new()
    }
}

impl Bridge {
    pub fn new() -> Self {
        Self {
            add_queue: Mutex::new(Vec::new()),
            opened: Mutex::new(Vec::new()),
            awaiting: Mutex::new(Vec::new()),
            tokens: AtomicU64::new(1),
            snapshot: Mutex::new(String::from("{\"app\":\"pookye\",\"api\":1,\"jobs\":[]}")),
            port: Mutex::new(None),
            requests: AtomicU64::new(0),
            closing: AtomicBool::new(false),
        }
    }

    pub fn drain(&self) -> Vec<AddRequest> {
        self.add_queue
            .lock()
            .map(|mut queue| std::mem::take(&mut *queue))
            .unwrap_or_default()
    }

    pub(crate) fn take_opened(&self) -> Vec<Opened> {
        self.opened
            .lock()
            .map(|mut opened| std::mem::take(&mut *opened))
            .unwrap_or_default()
    }

    /// Register a hand-off waiting for its token to be confirmed.
    fn hold(&self, request: AddRequest) -> String {
        let token = self.new_token();
        if let Ok(mut pending) = self.awaiting.lock() {
            pending.push(Pending {
                token: token.clone(),
                request,
            });
            // Nobody is going to confirm ancient tokens; keep the list small.
            if pending.len() > 32 {
                pending.remove(0);
            }
        }
        token
    }

    /// Moves a held hand-off into the queue. `false` when the token is unknown.
    fn confirm(&self, token: &str) -> bool {
        let found = {
            let Ok(mut pending) = self.awaiting.lock() else {
                return false;
            };
            pending
                .iter()
                .position(|entry| entry.token == token)
                .map(|index| pending.remove(index))
        };
        let Some(entry) = found else { return false };
        if let Ok(mut queue) = self.add_queue.lock() {
            queue.push(entry.request);
        }
        true
    }

    fn new_token(&self) -> String {
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let sequence = self.tokens.fetch_add(1, Ordering::Relaxed);
        format!("{millis:x}{sequence:x}")
    }

    pub fn publish(&self, json: String) {
        if let Ok(mut slot) = self.snapshot.lock() {
            *slot = json;
        }
    }

    pub fn port(&self) -> Option<u16> {
        self.port.lock().ok().and_then(|p| *p)
    }

    /// Hand-offs that arrived but have not been confirmed yet.
    pub fn awaiting_count(&self) -> usize {
        self.awaiting.lock().map(|p| p.len()).unwrap_or(0)
    }
}

fn header(name: &str, value: &str) -> Header {
    Header::from_bytes(name.as_bytes(), value.as_bytes()).expect("static header")
}

fn from_extension(origin: &str) -> bool {
    origin.starts_with("chrome-extension://") || origin.starts_with("moz-extension://")
}

/// Whether a request may be answered at all. Browsers name the page that sends a
/// request in `Origin`; local scripts send none. `Host` must be this PC, or a site
/// could point its own name at 127.0.0.1 and pass as local.
fn allowed(origin: Option<&str>, host: Option<&str>) -> bool {
    let local = host.map_or(true, |host| {
        let name = host.split(':').next().unwrap_or("");
        name == "127.0.0.1" || name.eq_ignore_ascii_case("localhost")
    });
    local && origin.map_or(true, from_extension)
}

fn respond(request: Request, code: u16, body: String) {
    let mut response = Response::from_string(body).with_status_code(StatusCode(code));
    let extension = request
        .headers()
        .iter()
        .find(|h| h.field.equiv("Origin") && from_extension(h.value.as_str()));
    if let Some(origin) = extension {
        let origin = origin.value.as_str();
        if let Ok(echo) = Header::from_bytes("Access-Control-Allow-Origin", origin) {
            response.add_header(echo);
            response.add_header(header("Vary", "Origin"));
        }
    }
    for h in [
        header("Content-Type", "application/json; charset=utf-8"),
        header(
            "Access-Control-Allow-Headers",
            "content-type, x-pookye-client, x-quantumdm-client",
        ),
        header("Access-Control-Allow-Methods", "GET, POST, OPTIONS"),
        header("Cache-Control", "no-store"),
    ] {
        response.add_header(h);
    }
    let _ = request.respond(response);
}

fn suggested_name(url: &str) -> Option<String> {
    url.split(['?', '#'])
        .next()
        .unwrap_or(url)
        .rsplit('/')
        .next()
        .filter(|last| !last.is_empty())
        .map(|last| last.to_string())
}

/// Reads `token` from a JSON body or a `?token=` query.
fn token_from(body: &str, query: &str) -> Option<String> {
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(token) = value.get("token").and_then(|t| t.as_str()) {
            if !token.trim().is_empty() {
                return Some(token.trim().to_string());
            }
        }
    }
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key == "token" && !value.is_empty() {
            Some(value.to_string())
        } else {
            None
        }
    })
}

/// What a `/show` asks to open, if anything. Checked again here: it comes from another
/// program, or from the browser extension.
fn to_open(request: &mut Request) -> Result<Option<Opened>, &'static str> {
    let from_browser = request.headers().iter().any(|header| header.field.equiv("Origin"));
    let mut body = String::new();
    let read = request.as_reader().take(MAX_BODY as u64).read_to_string(&mut body);
    read.map_err(|_| "The request could not be read.")?;
    if body.trim().is_empty() {
        return Ok(None);
    }
    let body: serde_json::Value =
        serde_json::from_str(&body).map_err(|_| "The request is not JSON.")?;
    let open = match body.as_object().ok_or("The request is not an object.")?.get("open") {
        None | Some(serde_json::Value::Null) => return Ok(None),
        Some(open) => open.as_str().ok_or("`open` has to be text.")?,
    };
    match handover::check(open) {
        // An extension has no business naming files on this PC.
        Some(Opened::TorrentFile(_)) if from_browser => Err("That can't be opened from a browser."),
        Some(opened) => Ok(Some(opened)),
        None => Err("That can't be opened."),
    }
}

/// Start the loopback server on the first free port of `PORTS`.
pub fn spawn(bridge: Arc<Bridge>, version: String) {
    thread::spawn(move || {
        let mut server = None;
        for port in PORTS {
            if let Ok(candidate) = Server::http(("127.0.0.1", port)) {
                if let Ok(mut slot) = bridge.port.lock() {
                    *slot = Some(port);
                }
                server = Some(candidate);
                break;
            }
        }
        let Some(server) = server else { return };

        for mut request in server.incoming_requests() {
            bridge.requests.fetch_add(1, Ordering::Relaxed);
            // Dropping a request makes tiny_http 0.12 allocate whatever is left of the
            // length the client declared, and a failed allocation closes the app.
            // shortcut: an oversized request gets no answer and keeps its socket and
            // thread until the app exits, drop this when tiny_http is fixed.
            if request.body_length().map_or(false, |length| length > MAX_BODY) {
                std::mem::forget(request);
                continue;
            }
            let method = request.method().clone();
            let url = request.url().to_string();
            let query = url.split_once('?').map(|(_, q)| q).unwrap_or("").to_string();
            let path = url
                .split('?')
                .next()
                .unwrap_or("/")
                .trim_end_matches('/')
                .to_string();

            // Each header is checked on its own, so a repeated one can't hide another.
            let permitted = request.headers().iter().all(|h| {
                let value = Some(h.value.as_str());
                (!h.field.equiv("Origin") || allowed(value, None))
                    && (!h.field.equiv("Host") || allowed(None, value))
            });
            if !permitted {
                respond(
                    request,
                    403,
                    serde_json::json!({
                        "ok": false,
                        "reason": "Only Pookye's browser extension and programs on this PC can use this."
                    })
                    .to_string(),
                );
                continue;
            }

            if method == Method::Options {
                respond(request, 204, String::new());
                continue;
            }

            match (&method, path.as_str()) {
                (Method::Get, "/ping") | (Method::Get, "") => {
                    let body = serde_json::json!({
                        "app": "pookye",
                        "api": 1,
                        "version": version,
                        "name": "Pookye Download Manager",
                        "awaiting": bridge.awaiting_count(),
                    })
                    .to_string();
                    respond(request, 200, body);
                }
                (Method::Get, "/jobs") => {
                    let body = bridge
                        .snapshot
                        .lock()
                        .map(|s| s.clone())
                        .unwrap_or_else(|_| "{}".to_string());
                    respond(request, 200, body);
                }
                // `/ping` still answers, so a second copy knows to wait for this one.
                (Method::Post, _) if bridge.closing.load(Ordering::Relaxed) => respond(
                    request,
                    503,
                    serde_json::json!({ "ok": false, "reason": "Pookye DM is closing." })
                        .to_string(),
                ),
                (Method::Post, "/add") => {
                    let mut body = String::new();
                    let _ = request.as_reader().take(MAX_BODY as u64).read_to_string(&mut body);
                    match serde_json::from_str::<AddRequest>(&body) {
                        Ok(mut add) => {
                            add.url = add.url.trim().to_string();
                            if !(add.url.starts_with("http://")
                                || add.url.starts_with("https://"))
                            {
                                respond(
                                    request,
                                    400,
                                    serde_json::json!({
                                        "ok": false,
                                        "reason": "That isn't a web link. Links start with http:// or https://."
                                    })
                                    .to_string(),
                                );
                                continue;
                            }
                            let file_name = add
                                .file_name()
                                .or_else(|| suggested_name(&add.url))
                                .unwrap_or_else(|| "download".to_string());
                            let browser = add.browser.clone().filter(|b| !b.is_empty());
                            // A browser hand-off waits for /confirm; a plain link starts now.
                            let token = if browser.is_some() {
                                bridge.hold(add)
                            } else {
                                let token = bridge.new_token();
                                if let Ok(mut queue) = bridge.add_queue.lock() {
                                    queue.push(add);
                                }
                                token
                            };
                            respond(
                                request,
                                200,
                                serde_json::json!({
                                    "ok": true,
                                    "token": token,
                                    "fileName": file_name,
                                    "queued": browser.is_none(),
                                })
                                .to_string(),
                            );
                        }
                        Err(error) => respond(
                            request,
                            400,
                            serde_json::json!({
                                "ok": false,
                                "reason": format!("That request wasn't understood: {error}")
                            })
                            .to_string(),
                        ),
                    }
                }
                (Method::Post, "/confirm") => {
                    let mut body = String::new();
                    let _ = request.as_reader().take(16 * 1024).read_to_string(&mut body);
                    match token_from(&body, &query) {
                        Some(token) if bridge.confirm(&token) => respond(
                            request,
                            200,
                            serde_json::json!({ "ok": true, "queued": true }).to_string(),
                        ),
                        Some(_) => respond(
                            request,
                            404,
                            serde_json::json!({
                                "ok": false,
                                "reason": "That download token is unknown or already confirmed."
                            })
                            .to_string(),
                        ),
                        None => respond(
                            request,
                            400,
                            serde_json::json!({
                                "ok": false,
                                "reason": "Send the token from /add as { \"token\": \"…\" }."
                            })
                            .to_string(),
                        ),
                    }
                }
                (Method::Post, "/show") => {
                    match to_open(&mut request) {
                        Ok(open) => {
                            if let (Some(open), Ok(mut opened)) = (open, bridge.opened.lock()) {
                                if opened.len() < MAX_OPENED {
                                    opened.push(open);
                                }
                            }
                            crate::tray::request_show();
                            respond(request, 200, serde_json::json!({ "ok": true }).to_string());
                        }
                        Err(reason) => respond(
                            request,
                            400,
                            serde_json::json!({ "ok": false, "reason": reason }).to_string(),
                        ),
                    }
                }
                _ => respond(
                    request,
                    404,
                    serde_json::json!({ "ok": false, "reason": "No such endpoint." }).to_string(),
                ),
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::net::TcpStream;
    use std::sync::{MutexGuard, OnceLock};
    use std::time::Duration;

    use super::*;

    /// The one server all tests share, one test at a time: its ports are fixed.
    /// Requests go to the port it got, as another copy may hold the first ones.
    fn server() -> (MutexGuard<'static, ()>, &'static Bridge, u16) {
        static TURN: Mutex<()> = Mutex::new(());
        static BRIDGE: OnceLock<Arc<Bridge>> = OnceLock::new();
        let turn = TURN.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let bridge = BRIDGE.get_or_init(|| {
            let bridge = Arc::new(Bridge::new());
            spawn(bridge.clone(), "test".to_string());
            bridge
        });
        for _ in 0..200 {
            if let Some(port) = bridge.port() {
                bridge.drain();
                bridge.closing.store(false, Ordering::Relaxed);
                return (turn, bridge, port);
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("other programs hold all of the ports {PORTS:?}");
    }

    /// Sends one request as written and returns the head and body of the answer.
    fn ask(port: u16, line: &str, headers: &[&str], body: &str) -> (String, String) {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut request = format!("{line} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n");
        for header in headers {
            request += &format!("{header}\r\n");
        }
        request += &format!(
            "Connection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        (head.to_ascii_lowercase(), body.to_string())
    }

    const LINK: &str = r#"{ "url": "https://example.com/file.bin" }"#;

    #[test]
    fn only_extensions_and_local_scripts_may_ask() {
        let here = Some("127.0.0.1:19330");
        assert!(allowed(None, here));
        assert!(allowed(None, Some("localhost:19330")));
        assert!(allowed(None, None));
        assert!(allowed(Some("chrome-extension://abcdefghijklmnop"), here));
        assert!(allowed(Some("moz-extension://1b2c"), here));
        assert!(!allowed(Some("https://example.com"), here));
        assert!(!allowed(Some("http://127.0.0.1:19330"), here));
        assert!(!allowed(Some("null"), here));
        assert!(!allowed(None, Some("rebind.example.com:19330")));
        assert!(!allowed(None, Some("127.0.0.1.example.com")));
    }

    #[test]
    fn a_web_page_can_neither_read_nor_add() {
        let (_turn, bridge, port) = server();
        let site = "Origin: https://example.com";
        let extension = "Origin: chrome-extension://abc";
        let allows = "access-control-allow-origin";

        let (head, body) = ask(port, "GET /jobs", &[site], "");
        assert!(head.starts_with("http/1.1 403 "), "{head}");
        assert!(!head.contains(allows), "{head}");
        assert!(!body.contains("jobs"), "{body}");

        let (head, _) = ask(port, "POST /add", &[site, "Content-Type: text/plain"], LINK);
        assert!(head.starts_with("http/1.1 403 "), "{head}");
        let (head, _) = ask(port, "POST /add", &[extension, site], LINK);
        assert!(head.starts_with("http/1.1 403 "), "{head}");
        let (head, _) = ask(port, "POST /add", &["Host: rebind.example.com"], LINK);
        assert!(head.starts_with("http/1.1 403 "), "{head}");
        assert!(bridge.drain().is_empty());

        let (head, _) = ask(port, "POST /add", &[extension], LINK);
        assert!(head.starts_with("http/1.1 200 "), "{head}");
        assert!(head.contains(&format!("{allows}: chrome-extension://abc")), "{head}");
        assert!(head.contains("vary: origin"), "{head}");
        let (head, _) = ask(port, "POST /add", &[], LINK);
        assert!(head.starts_with("http/1.1 200 "), "{head}");
        assert!(!head.contains(allows), "{head}");
        assert_eq!(bridge.drain().len(), 2);
    }

    #[test]
    fn a_preflight_is_answered_for_extensions_only() {
        let (_turn, _, port) = server();
        let (head, _) = ask(port, "OPTIONS /add", &["Origin: chrome-extension://abc"], "");
        assert!(head.starts_with("http/1.1 204 "), "{head}");
        for expected in [
            "access-control-allow-origin: chrome-extension://abc",
            "access-control-allow-headers: content-type",
            "access-control-allow-methods: get, post, options",
        ] {
            assert!(head.contains(expected), "{head}");
        }
        let (head, _) = ask(port, "OPTIONS /add", &["Origin: https://example.com"], "");
        assert!(head.starts_with("http/1.1 403 "), "{head}");
        assert!(!head.contains("access-control-allow-origin"), "{head}");
    }

    #[test]
    fn a_huge_declared_body_does_not_close_the_app() {
        let (_turn, bridge, port) = server();
        for request in [
            "POST /show HTTP/1.1\r\nOrigin: https://example.com",
            "POST /add HTTP/1.1",
        ] {
            let before = bridge.requests.load(Ordering::Relaxed);
            let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
            let request = format!("{request}\r\nContent-Length: 100000000000000\r\n\r\n");
            stream.write_all(request.as_bytes()).unwrap();
            // Requests are taken one by one, so the ping is answered after this one.
            for _ in 0..200 {
                if bridge.requests.load(Ordering::Relaxed) > before {
                    break;
                }
                thread::sleep(Duration::from_millis(10));
            }
            assert!(bridge.requests.load(Ordering::Relaxed) > before);
            let (head, _) = ask(port, "GET /ping", &[], "");
            assert!(head.starts_with("http/1.1 200 "), "{head}");
        }
    }

    #[test]
    fn another_copy_can_ask_the_window_forward() {
        let (_turn, _, port) = server();
        crate::tray::poll();
        assert!(crate::single::ask(&[port], None));
        assert_eq!(crate::tray::poll(), Some(crate::tray::TrayEvent::Show));

        let (head, _) = ask(port, "POST /show", &["Origin: https://example.com"], "");
        assert!(head.starts_with("http/1.1 403 "), "{head}");
        assert_eq!(crate::tray::poll(), None);
    }

    const MAGNET: &str = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=a%20b";

    #[test]
    fn another_copy_can_hand_over_what_it_was_opened_with() {
        let (_turn, bridge, port) = server();
        bridge.take_opened();
        crate::tray::poll();
        let magnet = Opened::Magnet(MAGNET.to_string());
        assert!(crate::single::ask(&[port], Some(&magnet)));
        assert_eq!(crate::tray::poll(), Some(crate::tray::TrayEvent::Show));
        assert_eq!(bridge.take_opened(), [magnet]);
        assert!(bridge.take_opened().is_empty());

        // A path with letters outside ASCII survives the way.
        let path = std::env::temp_dir().join(format!("pookye-été-{}.torrent", std::process::id()));
        std::fs::write(&path, "d").unwrap();
        let file = Opened::TorrentFile(path.clone());
        assert!(crate::single::ask(&[port], Some(&file)));
        assert_eq!(bridge.take_opened(), [file]);

        // An extension can send links, but has no business naming files on this PC.
        let extension = "Origin: chrome-extension://abc";
        let body = serde_json::json!({ "open": path }).to_string();
        let (head, _) = ask(port, "POST /show", &[extension], &body);
        std::fs::remove_file(&path).unwrap();
        assert!(head.starts_with("http/1.1 400 "), "{head}");
        let body = serde_json::json!({ "open": MAGNET }).to_string();
        let (head, _) = ask(port, "POST /show", &[extension], &body);
        assert!(head.starts_with("http/1.1 200 "), "{head}");
        assert_eq!(bridge.take_opened().len(), 1);
        crate::tray::poll();
    }

    #[test]
    fn what_is_not_opened_is_refused_and_brings_nothing_forward() {
        let (_turn, bridge, port) = server();
        bridge.take_opened();
        crate::tray::poll();
        for open in [
            r"\\server\share\x.torrent",
            r"C:\missing.torrent",
            "/etc/passwd",
            "/tmp/../x.torrent",
            "ftp://example.com/x",
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567\" --x",
            "",
        ] {
            let body = serde_json::json!({ "open": open }).to_string();
            let (head, _) = ask(port, "POST /show", &[], &body);
            assert!(head.starts_with("http/1.1 400 "), "{open} {head}");
        }
        for body in ["{", "[1]", r#"{ "open": 5 }"#] {
            let (head, _) = ask(port, "POST /show", &[], body);
            assert!(head.starts_with("http/1.1 400 "), "{body} {head}");
        }
        let body = serde_json::json!({ "open": MAGNET }).to_string();
        for page in ["Origin: https://example.com", "Origin: null", "Host: rebind.example.com"] {
            let (head, _) = ask(port, "POST /show", &[page], &body);
            assert!(head.starts_with("http/1.1 403 "), "{page} {head}");
        }
        assert_eq!(crate::tray::poll(), None);
        assert!(bridge.take_opened().is_empty());

        for body in ["", "{}", r#"{ "open": null }"#] {
            let (head, _) = ask(port, "POST /show", &[], body);
            assert!(head.starts_with("http/1.1 200 "), "{body} {head}");
            assert_eq!(crate::tray::poll(), Some(crate::tray::TrayEvent::Show));
        }
        assert!(bridge.take_opened().is_empty());
    }

    #[test]
    fn a_flood_of_things_to_open_is_cut_off() {
        let (_turn, bridge, port) = server();
        bridge.take_opened();
        for n in 0..MAX_OPENED + 5 {
            let body = format!("{{ \"open\": \"https://example.com/{n}\" }}");
            ask(port, "POST /show", &[], &body);
        }
        assert_eq!(bridge.take_opened().len(), MAX_OPENED);
        crate::tray::poll();
    }
}
