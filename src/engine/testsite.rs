//! A small HTTP site for the engine's tests, with the faults real sites have.

use std::collections::HashMap;
use std::io::{self, BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// One request as the site sees it. `hit` counts from 0, the probe included.
pub(crate) struct Ask {
    pub peer: Ipv4Addr,
    pub range: Option<(u64, Option<u64>)>,
    pub hit: usize,
    /// How many other requests are being answered right now.
    pub serving: usize,
}

pub(crate) enum Reply {
    /// The range that was asked for.
    Part,
    /// The whole file, whatever was asked for.
    Whole,
    /// Announces the whole file and closes the connection after this many bytes.
    WholeCut(u64),
    /// A whole file that is only this long, as if it had another version.
    WholeOf(u64),
    /// This body instead of the file, as a complete answer that never says its length.
    Chunked(Vec<u8>),
    /// The file without its length, closing the connection after this many bytes.
    ChunkedCut(u64),
    /// A partial answer that starts at this byte instead of the one asked for.
    PartFrom(u64),
    /// This HTTP status and no body.
    Refuse(u16),
    /// The range or the file, with whatever goes wrong on the way.
    Rough(Rough),
}

#[derive(Clone, Copy)]
pub(crate) struct Rough {
    /// The whole file, whatever was asked for.
    pub whole: bool,
    /// Says how long the file is.
    pub sized: bool,
    /// Announces and sends at most this many bytes of a range.
    pub most: u64,
    /// Closes the connection after this many bytes.
    pub cut: u64,
    /// After this many bytes nothing comes for this long.
    pub silence: (u64, Duration),
    /// Bytes per second before the silence and after it.
    pub rates: (f64, f64),
    /// Closes the connection after a complete answer, without a word.
    pub close: bool,
}

pub(crate) struct Site {
    pub url: String,
    pub hits: Arc<AtomicUsize>,
    /// Body bytes handed to the network so far.
    pub sent: Arc<AtomicU64>,
    closed: Arc<AtomicBool>,
}

impl Drop for Site {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::SeqCst);
        // Wakes the listener, so it sees that and lets go of the data.
        let address = self.url.trim_start_matches("http://").trim_end_matches("/file.bin");
        let _ = TcpStream::connect(address);
    }
}

struct Shared<F> {
    data: Vec<u8>,
    rate: Box<dyn Fn(Ipv4Addr) -> f64 + Send + Sync>,
    /// Bytes handed to the network at a time.
    piece: usize,
    reply: F,
    hits: Arc<AtomicUsize>,
    sent: Arc<AtomicU64>,
    serving: AtomicUsize,
    /// When each peer address may be sent its next bytes.
    next: Mutex<HashMap<Ipv4Addr, Instant>>,
}

/// Serves `data` on a free loopback port, one thread per connection, until the
/// `Site` goes away. `rate` is bytes per second for one peer address, shared by
/// all its connections.
pub(crate) fn site(
    data: Vec<u8>,
    rate: impl Fn(Ipv4Addr) -> f64 + Send + Sync + 'static,
    reply: impl Fn(&Ask) -> Reply + Send + Sync + 'static,
) -> Site {
    site_in_pieces(16 * 1024, data, rate, reply)
}

/// The same, sending `piece` bytes at a time.
pub(crate) fn site_in_pieces(
    piece: usize,
    data: Vec<u8>,
    rate: impl Fn(Ipv4Addr) -> f64 + Send + Sync + 'static,
    reply: impl Fn(&Ask) -> Reply + Send + Sync + 'static,
) -> Site {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a free port");
    let url = format!("http://{}/file.bin", listener.local_addr().expect("an address"));
    let hits = Arc::new(AtomicUsize::new(0));
    let sent = Arc::new(AtomicU64::new(0));
    let shared = Arc::new(Shared {
        data,
        rate: Box::new(rate),
        piece,
        reply,
        hits: hits.clone(),
        sent: sent.clone(),
        serving: AtomicUsize::new(0),
        next: Mutex::new(HashMap::new()),
    });
    let closed = Arc::new(AtomicBool::new(false));
    let site = Site { url, hits, sent, closed: closed.clone() };
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            if closed.load(Ordering::SeqCst) {
                return;
            }
            let shared = shared.clone();
            // An error here is the client hanging up, which tests do on purpose.
            thread::spawn(move || shared.serve(stream));
        }
    });
    site
}

impl<F: Fn(&Ask) -> Reply> Shared<F> {
    fn serve(&self, mut stream: TcpStream) -> io::Result<()> {
        stream.set_nodelay(true)?;
        let IpAddr::V4(peer) = stream.peer_addr()?.ip() else {
            return Ok(());
        };
        let mut input = BufReader::new(stream.try_clone()?);
        loop {
            let mut range = None;
            loop {
                let mut line = String::new();
                if input.read_line(&mut line)? == 0 {
                    return Ok(());
                }
                let line = line.trim().to_ascii_lowercase();
                if line.is_empty() {
                    break;
                }
                if let Some((from, to)) = line
                    .strip_prefix("range: bytes=")
                    .and_then(|range| range.split_once('-'))
                {
                    range = Some((from.parse().expect("a range start"), to.parse().ok()));
                }
            }
            let ask = Ask {
                peer,
                range,
                hit: self.hits.fetch_add(1, Ordering::SeqCst),
                serving: self.serving.fetch_add(1, Ordering::SeqCst),
            };
            let kept = self.answer(&mut stream, &ask);
            self.serving.fetch_sub(1, Ordering::SeqCst);
            if !kept? {
                return Ok(());
            }
        }
    }

    /// Sends one answer; false when the connection has to close after it.
    fn answer(&self, stream: &mut TcpStream, ask: &Ask) -> io::Result<bool> {
        let reply = (self.reply)(ask);
        if let Reply::Rough(rough) = reply {
            return self.answer_roughly(stream, ask, &rough);
        }
        let chunked = matches!(reply, Reply::Chunked(_) | Reply::ChunkedCut(_));
        let data = match &reply {
            Reply::Chunked(body) => body,
            _ => &self.data,
        };
        let len = data.len() as u64;
        let (first, last) = ask.range.unwrap_or((0, None));
        let end = last.map_or(len, |last| (last + 1).min(len));
        // The bytes announced are `from..to`; the ones really sent end at `stop`.
        let (status, from, to, stop) = match reply {
            Reply::Part if ask.range.is_some() => (206, first, end, end),
            Reply::Part | Reply::Whole | Reply::Chunked(_) => (200, 0, len, len),
            Reply::WholeCut(stop) | Reply::ChunkedCut(stop) => (200, 0, len, stop),
            Reply::WholeOf(len) => (200, 0, len, len),
            Reply::PartFrom(from) => (206, from, end, end),
            Reply::Refuse(status) => (status, 0, 0, 0),
            Reply::Rough(_) => unreachable!("answered above"),
        };
        let mut head = format!("HTTP/1.1 {status} Test\r\nAccept-Ranges: bytes\r\n");
        if chunked {
            head.push_str("Transfer-Encoding: chunked\r\n");
        } else {
            head.push_str(&format!("Content-Length: {}\r\n", to - from));
        }
        if status == 206 {
            head.push_str(&format!("Content-Range: bytes {from}-{}/{len}\r\n", to - 1));
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;
        for piece in data[from as usize..stop as usize].chunks(self.piece) {
            self.wait_turn(ask.peer, piece.len());
            if chunked {
                write!(stream, "{:x}\r\n", piece.len())?;
            }
            stream.write_all(piece)?;
            if chunked {
                stream.write_all(b"\r\n")?;
            }
            self.sent.fetch_add(piece.len() as u64, Ordering::SeqCst);
        }
        if chunked && stop == to {
            stream.write_all(b"0\r\n\r\n")?;
        }
        Ok(stop == to)
    }

    fn answer_roughly(
        &self,
        stream: &mut TcpStream,
        ask: &Ask,
        rough: &Rough,
    ) -> io::Result<bool> {
        let len = self.data.len() as u64;
        let (status, from, to) = match ask.range {
            Some((from, _)) if !rough.whole && from >= len => (416, 0, 0),
            Some((from, last)) if !rough.whole => {
                let end = last.map_or(len, |last| (last + 1).min(len));
                (206, from, end.min(from.saturating_add(rough.most)))
            }
            _ => (200, 0, len),
        };
        let size = if rough.sized { len.to_string() } else { "*".to_string() };
        let chunked = status == 200 && !rough.sized;
        let mut head = format!("HTTP/1.1 {status} Test\r\n");
        if chunked {
            head.push_str("Transfer-Encoding: chunked\r\n");
        } else {
            head.push_str(&format!("Content-Length: {}\r\n", to - from));
        }
        match status {
            206 => head.push_str(&format!("Content-Range: bytes {from}-{}/{size}\r\n", to - 1)),
            416 => head.push_str(&format!("Content-Range: bytes */{len}\r\n")),
            _ => {}
        }
        head.push_str("\r\n");
        stream.write_all(head.as_bytes())?;

        let stop = to.min(from.saturating_add(rough.cut));
        let quiet = from.saturating_add(rough.silence.0);
        let mut pos = from;
        while pos < stop {
            if pos == quiet {
                thread::sleep(rough.silence.1);
            }
            let (edge, rate) = if pos < quiet {
                (stop.min(quiet), rough.rates.0)
            } else {
                (stop, rough.rates.1)
            };
            let next = edge.min(pos + 16 * 1024);
            thread::sleep(Duration::from_secs_f64((next - pos) as f64 / rate));
            let piece = &self.data[pos as usize..next as usize];
            if chunked {
                write!(stream, "{:x}\r\n", piece.len())?;
            }
            stream.write_all(piece)?;
            if chunked {
                stream.write_all(b"\r\n")?;
            }
            self.sent.fetch_add(piece.len() as u64, Ordering::SeqCst);
            pos = next;
        }
        if stop < to || (rough.cut == 0 && chunked) {
            return Ok(false);
        }
        if chunked {
            stream.write_all(b"0\r\n\r\n")?;
        }
        Ok(!rough.close)
    }

    fn wait_turn(&self, peer: Ipv4Addr, bytes: usize) {
        let now = Instant::now();
        let turn = {
            let mut next = self.next.lock().expect("the pace");
            let slot = next.entry(peer).or_insert(now);
            let turn = (*slot).max(now);
            *slot = turn + Duration::from_secs_f64(bytes as f64 / (self.rate)(peer));
            turn
        };
        thread::sleep(turn - now);
    }
}

/// `len` bytes with no repeating 64 KiB block, so a misplaced block is caught.
pub(crate) fn sample(len: usize) -> Vec<u8> {
    let mut state = 1u64;
    (0..len)
        .map(|_| {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            (state >> 56) as u8
        })
        .collect()
}
