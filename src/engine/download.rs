//! Probing a link and moving its bytes: the range workers and the supervisor.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use reqwest::header::{COOKIE, RANGE, REFERER, USER_AGENT};

use super::share::{claim, Asker, Claim};
use super::{
    now_secs, Limiter, Progress, RequestContext, ResumePlan, Segment, SegmentPlan, CHUNK,
    HOLD_EVERY, MAX_RETRIES, MIN_SEGMENT, RETRY_STEP, USER_AGENT_VALUE,
};

/// How long a worker with nothing to do waits before it looks again.
const IDLE: Duration = Duration::from_millis(100);
/// How often a worker measures its speed.
const RATE_EVERY: Duration = Duration::from_millis(500);

pub(crate) fn client(proxy: Option<&str>) -> Result<Client, String> {
    client_bound(proxy, None, Duration::from_secs(120))
}

/// A client whose sockets leave from one adapter's address, so a download can
/// be spread across the networks the user picked.
pub(crate) fn client_bound(
    proxy: Option<&str>,
    local: Option<std::net::IpAddr>,
    timeout: Duration,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(USER_AGENT_VALUE)
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout);
    if let Some(local) = local {
        builder = builder.local_address(local);
    }
    if let Some(proxy) = proxy.map(str::trim).filter(|proxy| !proxy.is_empty()) {
        let proxy = reqwest::Proxy::all(proxy)
            .map_err(|e| format!("that proxy couldn't be used: {e}"))?;
        builder = builder.proxy(proxy);
    }
    builder
        .build()
        .map_err(|e| format!("could not start the HTTP client: {e}"))
}

/// Checks a proxy like the original does: a scheme, a host and a port.
pub fn proxy_is_valid(raw: &str) -> Result<(), String> {
    const HINT: &str = "That isn't a proxy like socks5://10.0.0.1:1080.";
    let raw = raw.trim();
    if raw.is_empty() {
        return Err("Enter a proxy first, like socks5://10.0.0.1:1080.".to_string());
    }
    let Some((scheme, rest)) = raw.split_once("://") else {
        return Err(HINT.to_string());
    };
    let scheme = scheme.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "socks5" | "socks5h") {
        return Err(HINT.to_string());
    }
    let authority = rest.split('/').next().unwrap_or("");
    let Some((host, port)) = authority.rsplit_once(':') else {
        return Err(HINT.to_string());
    };
    if host.trim().is_empty() || port.parse::<u16>().is_err() {
        return Err(HINT.to_string());
    }
    Ok(())
}

/// A GET that carries whatever the browser told us about the request.
fn get(client: &Client, url: &str, context: &RequestContext) -> reqwest::blocking::RequestBuilder {
    let mut builder = client.get(url);
    if let Some(agent) = &context.user_agent {
        builder = builder.header(USER_AGENT, agent);
    }
    if let Some(referer) = &context.referer {
        builder = builder.header(REFERER, referer);
    }
    if let Some(cookies) = &context.cookies {
        builder = builder.header(COOKIE, cookies);
    }
    builder
}

fn header_text(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string())
}

fn name_from_disposition(value: &str) -> Option<String> {
    // filename*=UTF-8''name  |  filename="name"
    let lower = value.to_ascii_lowercase();
    let raw = if let Some(pos) = lower.find("filename*=") {
        let rest = &value[pos + 10..];
        let rest = rest.trim_matches(|c| c == '"' || c == '\'');
        rest.rsplit("''").next().unwrap_or(rest).to_string()
    } else if let Some(pos) = lower.find("filename=") {
        value[pos + 9..]
            .trim()
            .trim_matches('"')
            .split(';')
            .next()
            .unwrap_or("")
            .to_string()
    } else {
        return None;
    };
    Some(percent_decode(&raw))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // Bytes, not a slice of the string: a letter like é after the % spans several.
        if let [b'%', high, low, ..] = bytes[i..] {
            let digit = |byte: u8| char::from(byte).to_digit(16);
            if let (Some(high), Some(low)) = (digit(high), digit(low)) {
                out.push((high * 16 + low) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// The start of a name, at most `most` long the way the file system counts: Windows in
/// UTF-16 units, others in bytes. Both allow 255.
pub(crate) fn cut_name(name: &str, most: usize) -> &str {
    let size = |letter: char| if cfg!(windows) { letter.len_utf16() } else { letter.len_utf8() };
    let mut used = 0;
    let end = name.char_indices().find(|(_, letter)| {
        used += size(*letter);
        used > most
    });
    end.map_or(name, |(end, _)| name[..end].trim_end())
}

pub(crate) fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .collect();
    // The ending says what opens the file, so a long name is cut before it.
    const MOST: usize = 180;
    let cleaned = match cleaned.rsplit_once('.') {
        Some((stem, ext)) if ext.len() <= 10 && !ext.contains(' ') => {
            format!("{}.{ext}", cut_name(stem, MOST - ext.len() - 1))
        }
        _ => cut_name(&cleaned, MOST).to_string(),
    };
    // Windows drops dots and spaces at the end, so the file would get another name
    // than the one kept here. Cut first: the cut can leave one at the end.
    let cleaned = cleaned.trim_matches(|c: char| c == '.' || c.is_whitespace());
    if cleaned.is_empty() {
        "download".to_string()
    } else if is_device_name(cleaned) {
        format!("_{cleaned}")
    } else {
        cleaned.to_string()
    }
}

/// Whether a name from a stranger is one plain file or folder name, on Windows too.
pub(crate) fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.contains(|c: char| matches!(c, '/' | '\\' | ':') || c.is_control())
        // Also `.` and `..`. Windows drops these from the end of a name.
        && !name.ends_with(['.', ' '])
        && !is_device_name(name)
        && cut_name(name, 255) == name
}

/// Names Windows keeps for devices, whatever extension follows.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end().to_ascii_uppercase();
    let port = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || port.map_or(false, |number| {
            matches!(number, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³")
        })
}

pub(crate) fn name_from_url(url: &str) -> Option<String> {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let last = without_query.rsplit('/').next().unwrap_or("");
    if last.is_empty() {
        None
    } else {
        Some(sanitize_name(&percent_decode(last)))
    }
}

pub(crate) fn unique_path(folder: &Path, name: &str) -> PathBuf {
    let candidate = folder.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let path = Path::new(name);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| name.to_string());
    let ext = path
        .extension()
        .map(|s| format!(".{}", s.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..10_000 {
        let next = folder.join(format!("{stem} ({n}){ext}"));
        if !next.exists() {
            return next;
        }
    }
    folder.join(format!("{stem}-{}{ext}", now_secs()))
}

/// Creates a new file under `name`, or a free name like it. Never opens one that is
/// there already, also when another download takes the name at the same moment.
fn create_unique(folder: &Path, name: &str) -> std::io::Result<(File, PathBuf)> {
    let mut tries = 0;
    loop {
        let path = unique_path(folder, name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Err(e) if e.kind() == ErrorKind::AlreadyExists && tries < 100 => tries += 1,
            result => return result.map(|file| (file, path)),
        }
    }
}

/// Moves a finished file to `name` or a free name like it. The name is claimed first, so
/// nothing that turns up in the meantime is replaced.
pub(crate) fn move_unique(made: &Path, folder: &Path, name: &str) -> std::io::Result<PathBuf> {
    let (file, target) = create_unique(folder, name)?;
    drop(file);
    std::fs::rename(made, &target).inspect_err(|_| {
        let _ = std::fs::remove_file(&target);
    })?;
    Ok(target)
}

/// The same for a finished folder, which has no ending to put the number before.
pub(crate) fn move_unique_folder(made: &Path, folder: &Path, name: &str) -> std::io::Result<PathBuf> {
    let mut target = folder.join(name);
    let mut n = 1;
    loop {
        // The second look is for a name that was taken in between.
        if !target.exists() {
            match std::fs::rename(made, &target) {
                Ok(()) => return Ok(target),
                Err(error) if !target.exists() => return Err(error),
                Err(_) => {}
            }
        }
        target = folder.join(format!("{name} ({n})"));
        n += 1;
    }
}

/// What a probe learned about a link, before any bytes are downloaded.
#[derive(Clone, Debug)]
pub struct ProbeInfo {
    pub total: Option<u64>,
    pub ranges: bool,
    pub suggested: Option<String>,
}

struct Probe {
    total: Option<u64>,
    ranges: bool,
    suggested: Option<String>,
    is_video: bool,
}

/// Whether this is still a file a download of `total` bytes wrote: it gets its full
/// length when it is made. A download of unknown size grows its file as it goes.
pub(crate) fn is_partial_file(path: &Path, total: u64) -> bool {
    std::fs::metadata(path)
        .map_or(false, |file| file.is_file() && (total == 0 || file.len() == total))
}

/// Asks the server for the size, name and range support of a link.
pub fn probe(url: &str, proxy: Option<&str>) -> Result<ProbeInfo, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("That isn't a web link. Links start with http:// or https://.".to_string());
    }
    let client = client(proxy)?;
    let info = probe_with(&client, url, &RequestContext::default())?;
    Ok(ProbeInfo {
        total: info.total,
        ranges: info.ranges,
        suggested: info.suggested,
    })
}

/// Why a request got no answer, in plain words.
fn broken(error: &reqwest::Error) -> String {
    if error.is_builder() {
        "This link isn't valid".to_string()
    } else if error.is_timeout() {
        "The site took too long to answer".to_string()
    } else if error.is_connect() {
        "Couldn't reach the site. Check the link and the connection".to_string()
    } else {
        "The site ended the connection without an answer".to_string()
    }
}

fn probe_with(client: &Client, url: &str, context: &RequestContext) -> Result<Probe, String> {
    let response = get(client, url, context)
        .header(RANGE, "bytes=0-0")
        .send()
        .map_err(|e| broken(&e))?;

    let status = response.status();
    let content_type = header_text(&response, "content-type")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let disposition = header_text(&response, "content-disposition");
    let suggested = disposition.and_then(|d| name_from_disposition(&d));
    let is_video = content_type.starts_with("video/") || content_type.starts_with("audio/");

    if status.as_u16() == 206 {
        let ranges_header = header_text(&response, "content-range").unwrap_or_default();
        let total = ranges_header
            .rsplit('/')
            .next()
            .and_then(|s| s.trim().parse::<u64>().ok());
        return Ok(Probe {
            total,
            ranges: true,
            suggested,
            is_video,
        });
    }

    if status.is_success() {
        let length = header_text(&response, "content-length").and_then(|s| s.parse::<u64>().ok());
        return Ok(Probe {
            total: length,
            // It just ignored a range, whatever its Accept-Ranges header says.
            ranges: false,
            suggested,
            is_video,
        });
    }

    if status.as_u16() == 416 {
        return Ok(Probe {
            total: Some(0),
            ranges: false,
            suggested,
            is_video,
        });
    }

    Err(format!("the server answered HTTP {}", status.as_u16()))
}

pub(crate) fn set_error(progress: &Progress, message: String) {
    if let Ok(mut slot) = progress.outcome.lock() {
        if slot.is_none() {
            *slot = Some(Err(message));
        }
    }
}

/// Where the bytes of an answer belong.
#[derive(Debug, PartialEq)]
enum Answer {
    /// At the byte that was asked for.
    Here,
    /// At the start of the file: the site cannot continue from the middle.
    FromZero,
    /// Nowhere in this file, so none of them may be written.
    Wrong,
}

/// Checks an answer against the byte it was asked for. `total` is 0 when unknown.
fn judge(status: u16, content_range: Option<&str>, pos: u64, total: u64, ranges: bool) -> Answer {
    let right = match status {
        206 => match content_range.and_then(parse_content_range) {
            Some((start, size)) => {
                start == pos && (total == 0 || size.map_or(true, |size| size == total))
            }
            None => pos == 0,
        },
        200 if pos > 0 && !ranges => return Answer::FromZero,
        200 => pos == 0,
        _ => false,
    };
    if right {
        Answer::Here
    } else {
        Answer::Wrong
    }
}

/// The first byte and the file size in `bytes 100-199/1000`; a size of `*` is unknown.
fn parse_content_range(value: &str) -> Option<(u64, Option<u64>)> {
    let (unit, rest) = value.trim().split_once(' ')?;
    let (span, size) = rest.split_once('/')?;
    let start = span.split_once('-')?.0.trim().parse().ok()?;
    let size = match size.trim() {
        "*" => None,
        size => Some(size.parse().ok()?),
    };
    unit.eq_ignore_ascii_case("bytes").then_some((start, size))
}

/// Waits out one `HOLD_EVERY`, or less once the job is resumed or cancelled.
fn hold(progress: &Progress) {
    let until = Instant::now() + HOLD_EVERY;
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero()
            || !progress.pause.load(Ordering::Relaxed)
            || progress.cancel.load(Ordering::Relaxed)
        {
            return;
        }
        thread::sleep(left.min(Duration::from_millis(50)));
    }
}

/// What the workers of one job share.
struct Shared {
    url: String,
    context: RequestContext,
    path: PathBuf,
    progress: Arc<Progress>,
    limiter: Arc<Limiter>,
    ranges: bool,
    /// 0 when unknown.
    total: u64,
    started: Instant,
    /// The job has ended, for whatever reason: nobody may touch the file any more.
    over: AtomicBool,
    /// Why the last worker that gave up did.
    reason: Mutex<String>,
}

impl Shared {
    fn is_over(&self) -> bool {
        self.over.load(Ordering::Relaxed) || self.progress.cancel.load(Ordering::Relaxed)
    }

    /// Ends the whole job: no worker can do better when the file can't be written.
    fn fail(&self, message: String) {
        set_error(&self.progress, message);
        self.over.store(true, Ordering::Relaxed);
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// Runs something that waits for the site, so others can tell when it stalls.
    fn wait_on<T>(&self, segment: &Segment, ask: impl FnOnce() -> T) -> T {
        segment.waiting.store(self.now_ms().max(1), Ordering::Relaxed);
        let answer = ask();
        segment.waiting.store(0, Ordering::Relaxed);
        answer
    }

    fn is_complete(&self) -> bool {
        self.progress
            .segments
            .lock()
            .map_or(false, |segments| segments.iter().all(|segment| segment.left() == 0))
    }
}

fn hold_edge(segment: &Segment) -> MutexGuard<'_, Option<File>> {
    segment.edge.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Worker {
    client: Client,
    network: usize,
    /// Bytes per second lately, also on the ranges before this one; 0 while unknown.
    rate: u64,
    /// Failed requests since bytes last landed.
    failures: u32,
}

impl Worker {
    fn asker(&self, ranges: bool) -> Asker {
        Asker {
            network: self.network,
            rate: self.rate,
            ranges,
            may_split: ranges && (self.failures == 0 || self.rate > 0),
        }
    }

    fn run(mut self, job: &Shared) {
        while !job.is_over() {
            if job.progress.pause.load(Ordering::Relaxed) {
                thread::sleep(IDLE);
                continue;
            }
            let asker = self.asker(job.ranges);
            let claimed = match job.progress.segments.lock() {
                Ok(mut segments) => claim(&mut segments, &asker, job.now_ms()),
                Err(_) => return,
            };
            let segment = match claimed {
                Claim::Work(segment) => segment,
                Claim::Wait => {
                    thread::sleep(IDLE);
                    continue;
                }
                Claim::Done => return,
            };
            let result = self.fetch(job, &segment);
            *hold_edge(&segment) = None;
            // Release pairs with `claim`: whoever takes it next sees every byte counted.
            segment.busy.store(false, Ordering::Release);
            if let Err(reason) = result {
                self.failures += 1;
                if self.failures > MAX_RETRIES {
                    if let Ok(mut last) = job.reason.lock() {
                        *last = reason;
                    }
                    return;
                }
                thread::sleep(RETRY_STEP * self.failures);
            }
        }
    }

    /// Fetches what the range still needs with one request. `Ok` also when it stopped
    /// early on purpose: paused, over, or the rest was taken over.
    fn fetch(&mut self, job: &Shared, segment: &Segment) -> Result<(), String> {
        let (total, ranges) = (job.total, job.ranges);
        let mut clock = Instant::now();
        let mut pos = segment.start + segment.done.load(Ordering::Relaxed);
        let end = segment.start.saturating_add(segment.length());
        if pos >= end {
            return Ok(());
        }
        let last = if segment.unbounded {
            String::new()
        } else {
            (end - 1).to_string()
        };
        let request = get(&self.client, &job.url, &job.context)
            .header(RANGE, format!("bytes={pos}-{last}"));
        let mut response = job
            .wait_on(segment, || request.send())
            .map_err(|e| broken(&e))?;

        let status = response.status();
        // A whole file has to announce the size this job started with: anything
        // else is another file, or a page such as "too many requests".
        let resized =
            total > 0 && status.as_u16() == 200 && response.content_length() != Some(total);
        let place = header_text(&response, "content-range");
        // "Nothing from there on": how a file of unknown size, or an empty one, ends.
        if status.as_u16() == 416 && segment.unbounded {
            let size = place.as_deref().and_then(|place| place.strip_prefix("bytes */")?.parse().ok());
            if size.map_or(pos > 0, |size: u64| size == pos) {
                segment.length.store(segment.done.load(Ordering::Relaxed), Ordering::Relaxed);
                return Ok(());
            }
        }
        let answer = judge(status.as_u16(), place.as_deref(), pos, total, ranges);
        if resized || answer == Answer::Wrong {
            return Err(if status.is_success() {
                "The site stopped sending the right part of the file. Try again.".to_string()
            } else {
                format!("the server kept answering HTTP {}", status.as_u16())
            });
        }

        {
            let mut edge = hold_edge(segment);
            // The wait may have been long: a stopped job's file name may be in use
            // again, and a stalled range belongs to another worker by now.
            if job.is_over() || segment.left() == 0 {
                return Ok(());
            }
            if answer == Answer::FromZero {
                // Only without range support, where a range is never shared: `busy`
                // makes this the one worker that writes.
                let lost = segment.done.swap(0, Ordering::Relaxed);
                job.progress.bytes.fetch_sub(lost, Ordering::Relaxed);
                pos = 0;
            }
            let opened = OpenOptions::new().write(true).open(&job.path).and_then(|mut file| {
                file.seek(SeekFrom::Start(pos))?;
                if segment.unbounded {
                    // Starting over may bring fewer bytes than last time; drop the old tail.
                    file.set_len(pos)?;
                }
                Ok(file)
            });
            match opened {
                Ok(file) => *edge = Some(file),
                Err(e) => {
                    job.fail(format!("could not write the file: {e}"));
                    return Ok(());
                }
            }
        }

        let mut buffer = vec![0u8; CHUNK];
        let mut landed = false;
        // Bytes since the speed was last measured.
        let mut measured = 0u64;
        // Bytes read since the last wait of a held connection; full, so a pause waits first.
        let mut since_hold = CHUNK;
        loop {
            if job.is_over() {
                return Ok(());
            }
            if job.progress.pause.load(Ordering::Relaxed) {
                if ranges {
                    return Ok(());
                }
                // This site cannot continue from the middle, so keep the connection
                // and take just enough for the site not to hang up.
                if since_hold >= CHUNK {
                    since_hold = 0;
                    hold(&job.progress);
                    continue;
                }
            }
            let want = segment.left().min(CHUNK as u64) as usize;
            if want == 0 {
                return Ok(());
            }
            let read = job.wait_on(segment, || response.read(&mut buffer[..want]));
            let count = match read {
                // One part has ended, and nobody said whether it was the last.
                Ok(0) if segment.unbounded && landed && status.as_u16() == 206 => {
                    // A site that did not offer parts at first gets a limited number of
                    // tries: it may send the whole file each time.
                    let reason = "The site kept sending only a part of the file";
                    return if ranges { Ok(()) } else { Err(reason.to_string()) };
                }
                Ok(0) if segment.unbounded => {
                    // No size to check against, so this has to be the end of the file.
                    let done = segment.done.load(Ordering::Relaxed);
                    segment.length.store(done, Ordering::Relaxed);
                    return Ok(());
                }
                // A shorter part than asked for is allowed; the next request goes on.
                Ok(0) if landed && ranges => return Ok(()),
                Ok(0) => return Err("the download kept failing without progress".to_string()),
                Err(_) if landed && !ranges => {
                    return Err("The site kept dropping the connection and can't continue \
                                from the middle. Try again."
                        .to_string())
                }
                Err(_) => return Err("The connection broke before the file was complete".to_string()),
                Ok(count) => count,
            };

            let kept = {
                let mut edge = hold_edge(segment);
                if job.is_over() {
                    return Ok(());
                }
                // The end may have moved closer while the site kept us waiting.
                let kept = segment.left().min(count as u64);
                // No file means that another worker took the range over and closed it.
                let written = match edge.as_mut() {
                    Some(file) => file.write_all(&buffer[..kept as usize]),
                    None => Ok(()),
                };
                if let Err(e) = written {
                    job.fail(format!("could not write the file: {e}"));
                    return Ok(());
                }
                segment.done.fetch_add(kept, Ordering::Relaxed);
                job.progress.bytes.fetch_add(kept, Ordering::Relaxed);
                kept
            };
            landed = true;
            if ranges {
                // Without ranges these bytes are lost with the connection, so they
                // don't count as getting anywhere.
                self.failures = 0;
            }
            if kept == 0 {
                // Nothing of this counts, so it must not be measured as a speed near zero.
                return Ok(());
            }
            since_hold = since_hold.saturating_add(count);
            job.limiter.consume(count as u64, &job.progress.cancel);

            measured += kept;
            let elapsed = clock.elapsed();
            // A first range that ends sooner still has to give the next claim a speed.
            if elapsed >= RATE_EVERY || (self.rate == 0 && segment.left() == 0) {
                self.rate = (measured as f64 / elapsed.as_secs_f64()).max(1.0) as u64;
                segment.rate.store(self.rate, Ordering::Relaxed);
                measured = 0;
                clock = Instant::now();
            }
        }
    }
}

/// How many ranges a transfer asks for: streams per network times the networks.
pub(crate) fn total_streams(per_network: usize, lanes: usize) -> usize {
    per_network.max(1) * lanes.max(1)
}

/// Splits `total` bytes into streams for each of `lanes` networks, handing the
/// ranges out round-robin so the networks take turns. A server without range
/// support, an unknown size, a single stream or no selected network all fall back
/// to one range on network 0.
///
/// The ranges always tile the file exactly: the first starts at 0, each one starts
/// where the previous ended, and the last ends at `total - 1`.
pub(crate) fn plan_ranges(
    total: u64,
    ranges: bool,
    per_network: usize,
    lanes: usize,
) -> Vec<SegmentPlan> {
    let lanes = lanes.max(1);
    let streams = total_streams(per_network, lanes);
    let mut planned = Vec::new();
    if total > 0 && ranges && streams > 1 {
        // Never create a range smaller than MIN_SEGMENT.
        let wanted = (total / MIN_SEGMENT).max(1) as usize;
        let count = streams.min(wanted).max(1);
        let size = total / count as u64;
        for index in 0..count {
            let start = index as u64 * size;
            let end = if index + 1 == count {
                total - 1
            } else {
                start + size - 1
            };
            planned.push(SegmentPlan {
                start,
                end,
                done: 0,
                network: index % lanes,
                unbounded: false,
            });
        }
    } else if total > 0 {
        planned.push(SegmentPlan {
            start: 0,
            end: total - 1,
            done: 0,
            network: 0,
            unbounded: false,
        });
    } else {
        planned.push(SegmentPlan {
            start: 0,
            end: u64::MAX - 1,
            done: 0,
            network: 0,
            unbounded: true,
        });
    }
    planned
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn supervisor(
    client: Client,
    url: String,
    folder: PathBuf,
    requested: Option<String>,
    connections: usize,
    // One entry per chosen network: the local address its streams bind to.
    binds: Vec<Option<std::net::IpAddr>>,
    proxy: Option<String>,
    context: RequestContext,
    progress: Arc<Progress>,
    file_name_slot: Arc<Mutex<Option<String>>>,
    limiter: Arc<Limiter>,
    // Where an interrupted run left off, if this job came back from disk.
    resume: Option<ResumePlan>,
) {
    let result = (|| -> Result<(), String> {
        let info = probe_with(&client, &url, &context)?;
        progress.ranges.store(info.ranges, Ordering::Relaxed);

        let total = info.total.unwrap_or(0);
        let mut name = requested
            .as_deref()
            .map(sanitize_name)
            .filter(|n| !n.is_empty())
            .or_else(|| info.suggested.map(|n| sanitize_name(&n)))
            .or_else(|| name_from_url(&url))
            .unwrap_or_else(|| "download".to_string());

        if !name.contains('.') && info.is_video {
            name.push_str(".mp4");
        }

        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("could not create {}: {e}", folder.display()))?;

        // A restarted job keeps the file it was writing, and only carries on
        // when the server still offers the same bytes over ranges. A file that
        // has gone from the folder, or a size that changed in either place, means
        // the bytes already on disk are no longer this file's, so it starts again
        // under a free name instead of writing into them.
        let kept = resume.filter(|plan| {
            total > 0
                && plan.total == total
                && info.ranges
                && !plan.segments.is_empty()
                && is_partial_file(&folder.join(&plan.name), total)
        });

        // Stopped during the probe: nothing was made, and a kept name may belong to a
        // newer download by now.
        if progress.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }

        let lanes = binds.len().max(1);
        let (path, plans) = match kept {
            // The ranges it had, so the bytes on disk stay where they were written.
            Some(plan) => (folder.join(&plan.name), plan.segments),
            None => {
                // The old ranges go first: saved together with the new name, they would
                // pass an empty file off as partly done.
                if let Ok(mut slot) = progress.segments.lock() {
                    slot.clear();
                }
                let (file, path) = create_unique(&folder, &name)
                    .map_err(|e| format!("could not open the file: {e}"))?;
                if total > 0 {
                    let _ = file.set_len(total);
                }
                (path, plan_ranges(total, info.ranges, connections, lanes))
            }
        };
        // Only now, since the file under this name is the one that goes with the job.
        if let Ok(mut slot) = file_name_slot.lock() {
            *slot = path.file_name().map(|name| name.to_string_lossy().to_string());
        }
        progress.total.store(total, Ordering::Relaxed);

        let carried: u64 = plans.iter().map(|plan| plan.done).sum();
        progress.bytes.store(carried, Ordering::Relaxed);
        if let Ok(mut slot) = progress.segments.lock() {
            *slot = plans.iter().map(|plan| Arc::new(Segment::from_plan(plan))).collect();
        }

        let workers = if info.ranges {
            let worth = (total.saturating_sub(carried) / MIN_SEGMENT) as usize;
            total_streams(connections, lanes).min(worth).max(lanes)
        } else {
            lanes
        };
        let job = Arc::new(Shared {
            url,
            context,
            path,
            progress: progress.clone(),
            limiter,
            ranges: info.ranges,
            total,
            started: Instant::now(),
            over: AtomicBool::new(false),
            reason: Mutex::new(String::new()),
        });
        // A site without range support may be preparing the file, and asking again
        // would start that over.
        let timeout = Duration::from_secs(if info.ranges { 30 } else { 120 });
        let mut handles = Vec::new();
        for index in 0..workers {
            let network = index % lanes;
            let bound = binds.get(network).copied().flatten();
            let worker = Worker {
                client: client_bound(proxy.as_deref(), bound, timeout)
                    .unwrap_or_else(|_| client.clone()),
                network,
                rate: 0,
                failures: 0,
            };
            let job = job.clone();
            handles.push(thread::spawn(move || worker.run(&job)));
        }

        let result = loop {
            // Looked at first: the last worker may finish the file and leave in between.
            let all_left = handles.iter().all(|handle| handle.is_finished());
            if job.is_over() || job.is_complete() {
                break Ok(());
            }
            if all_left {
                break Err(job.reason.lock().map(|reason| reason.clone()).unwrap_or_default());
            }
            thread::sleep(Duration::from_millis(20));
        };

        // Workers stuck in a request are not waited for, only a write that is going on.
        // After this none of them touches the file or the counters, or has it open.
        job.over.store(true, Ordering::Relaxed);
        let segments = progress.segments.lock().map(|list| list.clone()).unwrap_or_default();
        for segment in segments {
            *hold_edge(&segment) = None;
        }
        result
    })();

    if !progress.cancel.load(Ordering::Relaxed) && result.is_err() {
        set_error(&progress, result.err().unwrap_or_default());
    }
    // Release: whoever sees it also sees the outcome, the name and every byte counted.
    progress.finished.store(true, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use std::net::{IpAddr, Ipv4Addr};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use super::{
        client, create_unique, judge, name_from_url, plan_ranges, sanitize_name, supervisor,
        total_streams, Answer, Worker,
    };
    use crate::engine::testsite::{sample, site, site_in_pieces, Reply, Site};
    use crate::engine::{
        Limiter, Progress, RequestContext, ResumePlan, SegmentPlan, MIN_SEGMENT,
    };

    const MIB: u64 = 1024 * 1024;

    fn networks(plan: &[SegmentPlan]) -> Vec<usize> {
        plan.iter().map(|range| range.network).collect()
    }

    fn bytes_per_network(plan: &[SegmentPlan]) -> Vec<u64> {
        let lanes = plan.iter().map(|range| range.network).max().unwrap_or(0) + 1;
        let mut bytes = vec![0u64; lanes];
        for range in plan {
            bytes[range.network] += range.end - range.start + 1;
        }
        bytes
    }

    #[test]
    fn a_name_never_ends_in_what_windows_drops() {
        assert_eq!(sanitize_name("setup.exe ."), "setup.exe");
        assert_eq!(sanitize_name(" . setup.exe. . "), "setup.exe");
        assert_eq!(sanitize_name(". ."), "download");
        let long = "a".repeat(179);
        // The cut itself can leave a dot or a space at the end.
        assert_eq!(sanitize_name(&format!("{long}. and more words")), long);
        assert_eq!(sanitize_name(&format!("{long} and more words")), long);
    }

    #[test]
    fn a_name_is_never_a_windows_device() {
        assert_eq!(sanitize_name("NUL.txt"), "_NUL.txt");
        assert_eq!(sanitize_name("con"), "_con");
        assert_eq!(sanitize_name("Lpt9 .tar.gz"), "_Lpt9 .tar.gz");
        for fine in ["COM0", "COM10.zip", "console.log", "nul-1.txt"] {
            assert_eq!(sanitize_name(fine), fine);
        }
    }

    #[test]
    fn streams_multiply_by_networks() {
        assert_eq!(total_streams(4, 2), 8);
        assert_eq!(total_streams(8, 1), 8);
        assert_eq!(total_streams(8, 3), 24);
        // Nothing selected still means one lane, one stream per network.
        assert_eq!(total_streams(0, 0), 1);
    }

    #[test]
    fn two_networks_take_turns() {
        let plan = plan_ranges(64 * MIB, true, 4, 2);
        assert_eq!(plan.len(), 8);
        assert_eq!(networks(&plan), vec![0, 1, 0, 1, 0, 1, 0, 1]);
    }

    #[test]
    fn three_networks_take_turns() {
        let plan = plan_ranges(96 * MIB, true, 2, 3);
        assert_eq!(plan.len(), 6);
        assert_eq!(networks(&plan), vec![0, 1, 2, 0, 1, 2]);
    }

    #[test]
    fn each_network_carries_an_even_share() {
        let total = 8 * MIB;
        let plan = plan_ranges(total, true, 4, 2);
        let bytes = bytes_per_network(&plan);
        assert_eq!(bytes, vec![total / 2, total / 2]);
        assert_eq!(bytes.iter().sum::<u64>(), total);
    }

    #[test]
    fn one_network_uses_lane_zero() {
        let plan = plan_ranges(8 * MIB, true, 8, 1);
        assert_eq!(plan.len(), 8);
        assert!(plan.iter().all(|range| range.network == 0));
    }

    #[test]
    fn no_selected_network_falls_back_to_one_lane() {
        let plan = plan_ranges(8 * MIB, true, 4, 0);
        assert_eq!(plan.len(), 4);
        assert!(plan.iter().all(|range| range.network == 0));
    }

    #[test]
    fn ranges_tile_the_file_without_gaps_or_overlap() {
        for (total, per_network, lanes) in [
            (8 * MIB, 8usize, 1usize),
            (8 * MIB, 4, 2),
            (33 * MIB + 7, 2, 3),
            (97 * MIB + 13, 3, 5),
        ] {
            let plan = plan_ranges(total, true, per_network, lanes);
            assert_eq!(plan[0].start, 0);
            assert_eq!(plan.last().expect("a plan").end, total - 1);
            for pair in plan.windows(2) {
                assert_eq!(pair[1].start, pair[0].end + 1);
            }
            assert_eq!(bytes_per_network(&plan).iter().sum::<u64>(), total);
        }
    }

    #[test]
    fn small_files_blocked_servers_and_unknown_sizes_stay_single() {
        // Smaller than the minimum range: one range, no splitting at all.
        let tiny = plan_ranges(MIN_SEGMENT / 2, true, 8, 2);
        assert_eq!(tiny.len(), 1);
        assert_eq!(tiny[0].start, 0);
        assert_eq!(tiny[0].end, MIN_SEGMENT / 2 - 1);
        assert_eq!(tiny[0].network, 0);

        // A server without Range support ignores the network plan entirely.
        let plain = plan_ranges(1024, false, 16, 4);
        assert_eq!(plain.len(), 1);
        assert_eq!(plain[0].network, 0);
        assert!(!plain[0].unbounded);

        // Unknown length: one open-ended range on the first network.
        let unknown = plan_ranges(0, true, 16, 4);
        assert_eq!(unknown.len(), 1);
        assert!(unknown[0].unbounded);
        assert_eq!(unknown[0].network, 0);
    }

    #[test]
    fn odd_percent_signs_are_kept_as_they_are() {
        assert_eq!(name_from_url("http://h/100%aé.zip").as_deref(), Some("100%aé.zip"));
        assert_eq!(name_from_url("http://h/50%").as_deref(), Some("50%"));
        assert_eq!(name_from_url("http://h/a%+5b").as_deref(), Some("a%+5b"));
        assert_eq!(name_from_url("http://h/caf%C3%A9%20menu.pdf").as_deref(), Some("café menu.pdf"));
    }

    /// One download into its own folder, which goes away with it.
    struct Run {
        progress: Arc<Progress>,
        folder: PathBuf,
        thread: Option<JoinHandle<()>>,
    }

    impl Run {
        fn start(site: &Site, streams: usize, name: &str) -> Self {
            Self::over(site, streams, name, vec![None], None)
        }

        /// One download per `name`; the same name again uses the same folder.
        fn over(
            site: &Site,
            streams: usize,
            name: &str,
            binds: Vec<Option<IpAddr>>,
            resume: Option<ResumePlan>,
        ) -> Self {
            Self::limited(site, streams, name, binds, resume, 0.0)
        }

        fn limited(
            site: &Site,
            streams: usize,
            name: &str,
            binds: Vec<Option<IpAddr>>,
            resume: Option<ResumePlan>,
            bytes_per_second: f64,
        ) -> Self {
            let folder =
                std::env::temp_dir().join(format!("pookye-test-{}-{name}", std::process::id()));
            let limiter = Arc::new(Limiter::new());
            limiter.set_rate(bytes_per_second);
            let progress = Arc::new(Progress::new());
            let thread = {
                let (url, folder, progress) = (site.url.clone(), folder.clone(), progress.clone());
                thread::spawn(move || {
                    supervisor(
                        client(None).expect("a client"),
                        url,
                        folder,
                        None,
                        streams,
                        binds,
                        None,
                        RequestContext::default(),
                        progress,
                        Arc::new(Mutex::new(None)),
                        limiter,
                        resume,
                    )
                })
            };
            Run {
                progress,
                folder,
                thread: Some(thread),
            }
        }

        /// Waits for `ready`; false when it takes longer than `limit`.
        fn wait(&self, limit: Duration, ready: impl Fn(&Progress) -> bool) -> bool {
            let started = Instant::now();
            while !ready(&self.progress) {
                if started.elapsed() > limit {
                    return false;
                }
                thread::sleep(Duration::from_millis(5));
            }
            true
        }

        fn finishes_within(&self, seconds: u64) -> bool {
            self.wait(Duration::from_secs(seconds), |progress| {
                progress.finished.load(Ordering::Relaxed)
            })
        }

        fn error(&self) -> Option<String> {
            let outcome = self.progress.outcome.lock().expect("the outcome").clone();
            outcome.and_then(Result::err)
        }

        fn file(&self) -> Vec<u8> {
            std::fs::read(self.folder.join("file.bin")).expect("the file")
        }

        /// The download ended, says so, and holds exactly these bytes.
        fn assert_holds(&self, data: &[u8]) {
            assert_eq!(self.error(), None);
            assert_eq!(self.progress.bytes(), self.progress.total());
            // Not assert_eq: it would print megabytes.
            assert!(self.file() == data, "the file differs from its source");
        }
    }

    impl Drop for Run {
        fn drop(&mut self) {
            self.progress.cancel.store(true, Ordering::Relaxed);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    #[test]
    fn a_long_name_keeps_its_ending() {
        let long = format!("{}.mp4", "\u{995}".repeat(300));
        let name = sanitize_name(&long);
        assert!(name.ends_with(".mp4") && name.encode_utf16().count() <= 180, "{name}");
        assert!(sanitize_name(&"a".repeat(300)).len() == 180);
        assert_eq!(sanitize_name("v1. a sentence"), "v1. a sentence");
    }

    #[test]
    fn downloads_that_start_together_never_share_a_file() {
        let folder = std::env::temp_dir().join(format!("pookye-test-{}-names", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        let made: Vec<_> = (0..16)
            .map(|_| {
                let folder = folder.clone();
                thread::spawn(move || create_unique(&folder, "file.bin").expect("a file").1)
            })
            .collect();
        let made: std::collections::HashSet<_> =
            made.into_iter().map(|thread| thread.join().expect("a path")).collect();
        assert_eq!(made.len(), 16);
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_worker_that_failed_shares_again_once_bytes_have_reached_it() {
        let mut worker = Worker {
            client: client(None).expect("a client"),
            network: 0,
            rate: 0,
            failures: 1,
        };
        assert!(!worker.asker(true).may_split);
        worker.rate = 1_000;
        assert!(worker.asker(true).may_split);
        assert!(!worker.asker(false).may_split);
    }

    fn full_speed(_: Ipv4Addr) -> f64 {
        f64::INFINITY
    }

    #[test]
    fn judge_accepts_only_the_byte_it_asked_for() {
        use Answer::{FromZero, Here, Wrong};
        for (status, content_range, pos, total, ranges, expected) in [
            // The right place, with the size known, unknown to the site, or to us.
            (206, Some("bytes 100-199/1000"), 100, 1000, true, Here),
            (206, Some("bytes 100-199/*"), 100, 1000, true, Here),
            (206, Some("bytes 100-199/1000"), 100, 0, true, Here),
            // Nothing readable says where the bytes start.
            (206, None, 0, 1000, true, Here),
            (206, Some("nonsense"), 0, 1000, true, Here),
            (206, None, 100, 1000, true, Wrong),
            (206, Some("nonsense"), 100, 1000, true, Wrong),
            // Another place, or another file.
            (206, Some("bytes 0-99/1000"), 100, 1000, true, Wrong),
            (206, Some("bytes 100-199/2000"), 100, 1000, true, Wrong),
            (200, None, 0, 1000, true, Here),
            (200, None, 0, 1000, false, Here),
            (200, None, 100, 1000, false, FromZero),
            (200, None, 100, 1000, true, Wrong),
            (204, None, 0, 1000, true, Wrong),
            (503, None, 0, 1000, false, Wrong),
        ] {
            assert_eq!(
                judge(status, content_range, pos, total, ranges),
                expected,
                "{status} {content_range:?} at {pos} of {total}, ranges {ranges}"
            );
        }
    }

    #[test]
    fn a_dropped_connection_starts_over_instead_of_corrupting() {
        let data = sample(200_000);
        let site = site(data.clone(), full_speed, |ask| match ask.hit {
            1 => Reply::WholeCut(100_000),
            _ => Reply::Whole,
        });
        let run = Run::start(&site, 8, "drop");
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
    }

    #[test]
    fn a_site_that_always_drops_fails_with_a_reason() {
        let site = site(sample(200_000), full_speed, |_| Reply::WholeCut(50_000));
        let run = Run::start(&site, 8, "always-drops");
        assert!(run.finishes_within(5));
        assert!(run.error().is_some());
    }

    #[test]
    fn a_range_header_that_is_ignored_means_one_stream() {
        let data = sample(4 * MIB as usize);
        let site = site(data.clone(), full_speed, |_| Reply::Whole);
        let run = Run::start(&site, 8, "ignored");
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
    }

    #[test]
    fn bytes_from_the_wrong_place_are_never_written() {
        let site = site(sample(4 * MIB as usize), full_speed, |ask| match ask.range {
            Some((from, _)) if from > 0 => Reply::PartFrom(0),
            _ => Reply::Part,
        });
        let run = Run::start(&site, 8, "wrong-place");
        assert!(run.finishes_within(5));
        assert_eq!(
            run.error().as_deref(),
            Some("The site stopped sending the right part of the file. Try again.")
        );
        // Only the range at the start of the file got its bytes.
        assert_eq!(run.progress.bytes(), MIB / 2);
    }

    #[test]
    fn a_whole_file_of_another_size_is_not_cut_to_fit() {
        let site = site(sample(200_000), full_speed, |ask| match ask.hit {
            0 => Reply::WholeOf(100_000),
            _ => Reply::Whole,
        });
        let run = Run::start(&site, 1, "resized");
        assert!(run.finishes_within(5));
        assert!(run.error().is_some());
        assert_eq!(run.progress.bytes(), 0);
    }

    #[test]
    fn a_page_without_a_length_is_not_taken_for_the_file() {
        let data = sample(4 * MIB as usize);
        let busy = AtomicBool::new(true);
        let site = site(data.clone(), full_speed, move |ask| match ask.range {
            // The first stream gets a short page once, as from a site that is too busy.
            Some((0, Some(last))) if last > 0 && busy.swap(false, Ordering::SeqCst) => {
                Reply::Chunked(vec![b'!'; 5000])
            }
            _ => Reply::Part,
        });
        let run = Run::start(&site, 8, "page");
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
        // The probe, eight ranges and one more try: the page was refused, not kept.
        // A stream that starts late may add one by sharing a range.
        assert!(site.hits.load(Ordering::SeqCst) >= 10);
    }

    #[test]
    fn starting_over_with_fewer_bytes_leaves_no_old_tail() {
        let data = sample(200_000);
        let shorter = data[..100_000].to_vec();
        let site = site(data.clone(), full_speed, move |ask| match ask.hit {
            1 => Reply::ChunkedCut(150_000),
            _ => Reply::Chunked(shorter.clone()),
        });
        let run = Run::start(&site, 1, "tail");
        assert!(run.finishes_within(5));
        assert_eq!(run.error(), None);
        assert_eq!(site.hits.load(Ordering::SeqCst), 3);
        assert_eq!(run.progress.bytes(), 100_000);
        assert!(run.file() == data[..100_000], "the file differs from its source");
    }

    #[test]
    fn a_stopped_download_leaves_a_new_file_of_that_name_alone() {
        let answer = Arc::new(AtomicBool::new(false));
        let gate = answer.clone();
        let site = site(sample(200_000), full_speed, move |ask| {
            while ask.hit == 1 && !gate.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            Reply::Chunked(vec![b'!'; 200_000])
        });
        let run = Run::start(&site, 1, "stopped");
        assert!(run.wait(Duration::from_secs(5), |_| site.hits.load(Ordering::SeqCst) == 2));
        run.progress.cancel.store(true, Ordering::Relaxed);
        // The site is still silent, and nobody waits for it.
        assert!(run.finishes_within(1));
        std::fs::write(run.folder.join("file.bin"), "another download").expect("a new file");
        answer.store(true, Ordering::SeqCst);
        thread::sleep(Duration::from_millis(300));
        assert!(run.file() == b"another download", "the new file was changed");
    }

    #[test]
    fn a_stopped_stream_writes_nothing_when_its_bytes_arrive() {
        // One 16 KiB piece a second, so the stream is inside a read when it is stopped.
        let site = site(sample(200_000), |_| 16.0 * 1024.0, |_| Reply::Whole);
        let run = Run::start(&site, 1, "late-bytes");
        assert!(run.wait(Duration::from_secs(3), |progress| progress.bytes() > 0));
        run.progress.cancel.store(true, Ordering::Relaxed);
        assert!(run.wait(Duration::from_millis(500), |progress| {
            progress.finished.load(Ordering::Relaxed)
        }));
        std::fs::write(run.folder.join("file.bin"), "another download").expect("a new file");
        let sent = site.sent.load(Ordering::SeqCst);
        assert!(run.wait(Duration::from_secs(3), |_| site.sent.load(Ordering::SeqCst) > sent));
        thread::sleep(Duration::from_millis(300));
        assert!(run.file() == b"another download", "the new file was changed");
    }

    #[test]
    fn a_restored_download_stopped_during_its_probe_leaves_the_file_alone() {
        let answer = Arc::new(AtomicBool::new(false));
        let gate = answer.clone();
        let site = site(sample(200_000), full_speed, move |_| {
            while !gate.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(5));
            }
            Reply::Part
        });
        let resume = ResumePlan {
            name: "file.bin".to_string(),
            total: 200_000,
            segments: vec![SegmentPlan {
                start: 0,
                end: 199_999,
                done: 100_000,
                network: 0,
                unbounded: false,
            }],
        };
        let run = Run::over(&site, 1, "restored", vec![None], Some(resume));
        assert!(run.wait(Duration::from_secs(5), |_| site.hits.load(Ordering::SeqCst) == 1));
        std::fs::create_dir_all(&run.folder).expect("a folder");
        std::fs::write(run.folder.join("file.bin"), "another download").expect("a new file");
        run.progress.cancel.store(true, Ordering::Relaxed);
        answer.store(true, Ordering::SeqCst);
        assert!(run.finishes_within(5));
        assert!(run.file() == b"another download", "the new file was changed");
    }

    #[test]
    fn an_answer_longer_than_its_range_stops_at_the_end_of_it() {
        let data = sample(4 * MIB as usize);
        let site = site(data.clone(), full_speed, |ask| match ask.range {
            Some((0, Some(last))) if last > 0 => Reply::Whole,
            _ => Reply::Part,
        });
        let run = Run::start(&site, 8, "longer");
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
    }

    #[test]
    fn a_refused_request_is_tried_again() {
        let data = sample(4 * MIB as usize);
        let site = site(data.clone(), full_speed, |ask| match ask.hit {
            1..=3 => Reply::Refuse(503),
            _ => Reply::Part,
        });
        let run = Run::start(&site, 8, "refused");
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
    }

    /// A download from a site that cannot resume, paused 2 MiB in.
    fn paused_run(data: Vec<u8>, name: &str) -> (Site, Run) {
        let site = site(data, |_| 8.0 * MIB as f64, |_| Reply::Whole);
        let run = Run::start(&site, 1, name);
        assert!(run.wait(Duration::from_secs(5), |progress| progress.bytes() >= 2 * MIB));
        run.progress.pause.store(true, Ordering::Relaxed);
        (site, run)
    }

    // Takes about 5 seconds: the site is slow so the pause lands midway.
    #[test]
    fn pausing_holds_the_connection_and_resumes_on_it() {
        let data = sample(24 * MIB as usize);
        let (site, run) = paused_run(data.clone(), "pause");
        thread::sleep(Duration::from_secs(1));
        let sent = site.sent.load(Ordering::SeqCst);
        thread::sleep(Duration::from_secs(2));
        assert!(site.sent.load(Ordering::SeqCst) > sent, "the site was left waiting");
        assert!(run.progress.bytes() < run.progress.total());

        run.progress.pause.store(false, Ordering::Relaxed);
        assert!(run.finishes_within(8));
        run.assert_holds(&data);
        assert_eq!(site.hits.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn stopping_a_held_download_ends_at_once() {
        let (_site, run) = paused_run(sample(24 * MIB as usize), "stop");
        thread::sleep(Duration::from_millis(500));
        assert!(!run.progress.finished.load(Ordering::Relaxed));
        run.progress.cancel.store(true, Ordering::Relaxed);
        assert!(run.finishes_within(1));
    }

    const FAST: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
    const OTHER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);

    fn both() -> Vec<Option<IpAddr>> {
        vec![Some(IpAddr::V4(FAST)), Some(IpAddr::V4(OTHER))]
    }

    // Takes about 6 seconds: the two downloads run one after the other.
    #[test]
    fn a_slow_network_never_holds_up_a_fast_one() {
        let data = sample(24 * MIB as usize);
        let seconds = |binds: Vec<Option<IpAddr>>, name: &str| {
            let site = site(
                data.clone(),
                |peer| if peer == OTHER { 800_000.0 } else { 8_000_000.0 },
                |_| Reply::Part,
            );
            let started = Instant::now();
            let run = Run::over(&site, 4, name, binds, None);
            assert!(run.finishes_within(20));
            let took = started.elapsed().as_secs_f64();
            run.assert_holds(&data);
            took
        };
        let alone = seconds(vec![Some(IpAddr::V4(FAST))], "fast");
        let together = seconds(both(), "fast-and-slow");
        println!("fast alone {alone:.2} s, with a slow network {together:.2} s");
        assert!(together <= alone + 1.0, "{together:.2} s, alone {alone:.2} s");
    }

    #[test]
    fn a_dead_network_does_not_fail_the_download() {
        let data = sample(8 * MIB as usize);
        let site = site(data.clone(), full_speed, |ask| {
            if ask.peer == OTHER {
                Reply::Refuse(503)
            } else {
                Reply::Part
            }
        });
        let run = Run::over(&site, 4, "dead", both(), None);
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
    }

    #[test]
    fn a_site_that_allows_two_connections_still_finishes() {
        let data = sample(8 * MIB as usize);
        let site = site(data.clone(), |_| 8_000_000.0, |ask| {
            if ask.serving >= 2 {
                Reply::Refuse(429)
            } else {
                Reply::Part
            }
        });
        let run = Run::start(&site, 8, "two-allowed");
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
    }

    #[test]
    fn all_connections_refused_gives_a_reason() {
        let site = site(sample(4 * MIB as usize), full_speed, |ask| match ask.hit {
            0 => Reply::Part,
            _ => Reply::Refuse(403),
        });
        let run = Run::over(&site, 4, "all-refused", both(), None);
        assert!(run.finishes_within(5));
        let error = run.error().expect("a reason");
        assert!(error.contains("HTTP 403"), "{error}");
    }

    #[test]
    fn a_speed_limit_does_not_shred_the_file() {
        let data = sample(3 * MIB as usize);
        let site = site(data.clone(), full_speed, |_| Reply::Part);
        let started = Instant::now();
        let run = Run::limited(&site, 16, "limited", vec![None], None, 1_000_000.0);
        assert!(run.finishes_within(5));
        assert!(started.elapsed() >= Duration::from_millis(2500));
        run.assert_holds(&data);
        assert!(run.progress.plans().len() <= 32);
    }

    #[test]
    fn pausing_a_shared_download_keeps_every_byte() {
        let data = sample(8 * MIB as usize);
        let site = site(data.clone(), |_| 4_000_000.0, |_| Reply::Part);
        let run = Run::over(&site, 4, "shared-pause", both(), None);
        assert!(run.wait(Duration::from_secs(5), |progress| progress.bytes() >= 4 * MIB));
        run.progress.pause.store(true, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(250));
        let held = run.progress.bytes();
        thread::sleep(Duration::from_millis(250));
        assert_eq!(run.progress.bytes(), held);
        assert!(held < run.progress.total());
        run.progress.pause.store(false, Ordering::Relaxed);
        assert!(run.finishes_within(5));
        run.assert_holds(&data);
    }

    #[test]
    fn a_file_that_cannot_be_written_ends_the_whole_download() {
        let site = site(sample(8 * MIB as usize), |_| 8_000_000.0, |_| Reply::Part);
        let run = Run::start(&site, 8, "unwritable");
        assert!(run.wait(Duration::from_secs(5), |progress| progress.bytes() >= MIB));
        // Paused, the streams let go of the file, and have to open it again after.
        run.progress.pause.store(true, Ordering::Relaxed);
        thread::sleep(Duration::from_millis(200));
        std::fs::remove_file(run.folder.join("file.bin")).expect("the file");
        run.progress.pause.store(false, Ordering::Relaxed);
        assert!(run.finishes_within(1));
        let error = run.error().expect("a reason");
        assert!(error.contains("could not write the file"), "{error}");
    }

    #[test]
    fn a_shared_download_continues_after_a_restart() {
        let data = sample(8 * MIB as usize);
        // The networks differ, so ranges have been taken over by the time it stops.
        let site = site(
            data.clone(),
            |peer| if peer == OTHER { 1_000_000.0 } else { 8_000_000.0 },
            |_| Reply::Part,
        );
        let first = Run::over(&site, 4, "restart", both(), None);
        assert!(first.wait(Duration::from_secs(5), |progress| progress.bytes() >= 6 * MIB));
        first.progress.cancel.store(true, Ordering::Relaxed);
        assert!(first.finishes_within(1));
        let resume = ResumePlan {
            name: "file.bin".to_string(),
            total: first.progress.total(),
            segments: first.progress.plans(),
        };
        let sent = site.sent.load(Ordering::SeqCst);
        // `first` still owns the folder, so it has to outlive the second run.
        let second = Run::over(&site, 4, "restart", both(), Some(resume));
        assert!(second.finishes_within(5));
        second.assert_holds(&data);
        assert!(site.sent.load(Ordering::SeqCst) - sent < data.len() as u64);
    }

    // Takes about 5 seconds. The slow network sends 16 KiB at once and the next 4 seconds
    // later, when the fast one has taken its range over and is still busy with it.
    #[test]
    fn bytes_that_arrive_after_a_takeover_are_dropped() {
        let data = sample(5 * MIB as usize);
        let site = site(
            data.clone(),
            |peer| if peer == OTHER { 4096.0 } else { 1_100_000.0 },
            |_| Reply::Part,
        );
        let run = Run::over(&site, 1, "late-block", both(), None);
        assert!(run.finishes_within(8));
        run.assert_holds(&data);
    }

    // The slow network never goes silent: it sends 1 KiB at a time. The fast one halves
    // its range before anyone knows its speed, which leaves it with under 128 KiB.
    #[test]
    fn a_dripping_network_never_holds_up_a_fast_one() {
        let data = sample(MIB as usize / 2);
        let site = site_in_pieces(
            1024,
            data.clone(),
            |peer| if peer == OTHER { 1_200.0 } else { 437_000.0 },
            |_| Reply::Part,
        );
        let started = Instant::now();
        let run = Run::over(&site, 1, "drip", both(), None);
        assert!(run.finishes_within(4));
        let took = started.elapsed().as_secs_f64();
        println!("with a dripping network {took:.2} s");
        run.assert_holds(&data);
    }

    // Takes about 5.5 seconds. One network goes silent from 0.7 to 5 seconds, long enough
    // for the other one to run out of work and take over the rest.
    #[test]
    fn a_network_that_was_frozen_gets_even_shares_again() {
        let data = sample(26 * MIB as usize);
        let started = Instant::now();
        let silent = AtomicBool::new(false);
        let site = site(
            data.clone(),
            move |peer| {
                let now = started.elapsed().as_secs_f64();
                // One piece takes all of the silence, and those after it queue behind it.
                if peer == OTHER && now > 0.7 && !silent.swap(true, Ordering::SeqCst) {
                    16384.0 / (5.0 - now)
                } else {
                    4_000_000.0
                }
            },
            |_| Reply::Part,
        );
        let run = Run::over(&site, 1, "frozen", both(), None);
        assert!(run.finishes_within(10));
        let took = started.elapsed().as_secs_f64();
        run.assert_holds(&data);
        let plans = run.progress.plans();
        let other: u64 = plans.iter().filter(|p| p.network == 1).map(|p| p.done).sum();
        println!("with a frozen network {took:.2} s, which carried {other} bytes");
        // It landed about 2.8 MB before the silence.
        assert!(other > 4_500_000, "the frozen network carried {other} bytes");
    }

    /// How many handles this process has on files under this folder.
    #[cfg(target_os = "linux")]
    fn open_files(folder: &std::path::Path) -> usize {
        std::fs::read_dir("/proc/self/fd")
            .expect("the handles")
            .flatten()
            .filter(|fd| std::fs::read_link(fd.path()).map_or(false, |to| to.starts_with(folder)))
            .count()
    }

    // Takes about 4 seconds. The slow network's next piece comes after 16.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_finished_file_is_not_kept_open_by_a_stuck_stream() {
        let data = sample(3 * MIB as usize);
        let site = site(
            data.clone(),
            |peer| if peer == OTHER { 1024.0 } else { 1_100_000.0 },
            |_| Reply::Part,
        );
        let run = Run::over(&site, 1, "stuck-open", both(), None);
        assert!(run.finishes_within(8));
        assert_eq!(open_files(&run.folder), 0);
        run.assert_holds(&data);
    }

    #[test]
    fn a_partial_file_of_another_length_is_not_continued() {
        let data = sample(200_000);
        let site = site(data.clone(), full_speed, |_| Reply::Part);
        let resume = ResumePlan {
            name: "file.bin".to_string(),
            total: 200_000,
            segments: vec![SegmentPlan {
                start: 0,
                end: 199_999,
                done: 100_000,
                network: 0,
                unbounded: false,
            }],
        };
        let folder = std::env::temp_dir().join(format!("pookye-test-{}-cut", std::process::id()));
        std::fs::create_dir_all(&folder).expect("a folder");
        std::fs::write(folder.join("file.bin"), "cut short").expect("a file");
        let run = Run::over(&site, 1, "cut", vec![None], Some(resume));
        assert!(run.finishes_within(5));
        assert_eq!(run.error(), None);
        assert!(run.file() == b"cut short", "the file on disk was changed");
        let fresh = std::fs::read(run.folder.join("file (1).bin")).expect("the new file");
        assert!(fresh == data, "the file differs from its source");
    }

    // Takes about 5 seconds: a stream counts as stalled after 3.
    #[test]
    fn a_silent_connection_does_not_hold_up_the_rest() {
        let data = sample(4 * MIB as usize);
        let silent = AtomicBool::new(true);
        let site = site(data.clone(), full_speed, move |ask| {
            if matches!(ask.range, Some((0, Some(last))) if last > 0)
                && silent.swap(false, Ordering::SeqCst)
            {
                thread::sleep(Duration::from_millis(4500));
            }
            Reply::Part
        });
        let started = Instant::now();
        let run = Run::start(&site, 4, "silent");
        assert!(run.finishes_within(4));
        run.assert_holds(&data);
        // The late answer finds nothing left to do.
        thread::sleep(Duration::from_millis(4700).saturating_sub(started.elapsed()));
        run.assert_holds(&data);
    }
}
