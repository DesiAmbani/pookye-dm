//! Probing a link and moving its bytes: the range workers and the supervisor.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use reqwest::header::{COOKIE, RANGE, REFERER, USER_AGENT};

use super::{
    now_secs, Limiter, Progress, RequestContext, ResumePlan, Segment, CHUNK, HOLD_EVERY,
    MAX_RETRIES, MIN_SEGMENT, RETRY_STEP, USER_AGENT_VALUE,
};

pub(crate) fn client(proxy: Option<&str>) -> Result<Client, String> {
    client_bound(proxy, None)
}

/// A client whose sockets leave from one adapter's address, so a download can
/// be spread across the networks the user picked.
pub(crate) fn client_bound(
    proxy: Option<&str>,
    local: Option<std::net::IpAddr>,
) -> Result<Client, String> {
    let mut builder = Client::builder()
        .user_agent(USER_AGENT_VALUE)
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(120));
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

pub(crate) fn sanitize_name(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if (c as u32) < 0x20 => '_',
            c => c,
        })
        .take(180)
        .collect();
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

/// One pickable video quality, as yt-dlp names it: the selector to hand back
/// when the choice is made, and what it costs.
#[derive(Clone, Debug)]
pub struct FormatOption {
    pub id: String,
    pub label: String,
    pub detail: String,
    pub total: Option<u64>,
}

/// What a probe learned about a link, before any bytes are downloaded.
#[derive(Clone, Debug)]
pub struct ProbeInfo {
    pub total: Option<u64>,
    pub ranges: bool,
    pub suggested: Option<String>,
    pub is_video: bool,
    /// The qualities a video page offers, best first; empty for a plain file.
    pub formats: Vec<FormatOption>,
}

struct Probe {
    total: Option<u64>,
    ranges: bool,
    suggested: Option<String>,
    is_video: bool,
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
        is_video: info.is_video,
        formats: Vec::new(),
    })
}

fn probe_with(client: &Client, url: &str, context: &RequestContext) -> Result<Probe, String> {
    let response = get(client, url, context)
        .header(RANGE, "bytes=0-0")
        .send()
        .map_err(|e| format!("could not reach the server: {e}"))?;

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
    while Instant::now() < until
        && progress.pause.load(Ordering::Relaxed)
        && !progress.cancel.load(Ordering::Relaxed)
    {
        thread::sleep(Duration::from_millis(50));
    }
}

fn worker(
    client: Client,
    url: String,
    context: RequestContext,
    path: PathBuf,
    segment: Arc<Segment>,
    progress: Arc<Progress>,
    limiter: Arc<Limiter>,
) {
    let ranges = progress.ranges.load(Ordering::Relaxed);
    let total = progress.total.load(Ordering::Relaxed);
    let mut failures = 0u32;
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            return;
        }
        while progress.pause.load(Ordering::Relaxed) {
            if progress.cancel.load(Ordering::Relaxed) {
                return;
            }
            thread::sleep(Duration::from_millis(120));
        }

        let mut pos = segment.start + segment.done.load(Ordering::Relaxed);
        if !segment.unbounded && pos > segment.end {
            return;
        }

        let last = if segment.unbounded {
            String::new()
        } else {
            segment.end.to_string()
        };
        let range = format!("bytes={pos}-{last}");
        let (response, answer) = match get(&client, &url, &context).header(RANGE, range).send() {
            Ok(r) => {
                let status = r.status();
                // A whole file has to announce the size this job started with: anything
                // else is another file, or a page such as "too many requests".
                let resized =
                    total > 0 && status.as_u16() == 200 && r.content_length() != Some(total);
                let place = header_text(&r, "content-range");
                let answer = judge(status.as_u16(), place.as_deref(), pos, total, ranges);
                if resized || answer == Answer::Wrong {
                    failures += 1;
                    if failures > MAX_RETRIES {
                        let reason = if status.is_success() {
                            "The site stopped sending the right part of the file. Try again."
                                .to_string()
                        } else {
                            format!("the server kept answering HTTP {}", status.as_u16())
                        };
                        set_error(&progress, reason);
                        return;
                    }
                    thread::sleep(RETRY_STEP * failures.min(10));
                    continue;
                }
                (r, answer)
            }
            Err(e) => {
                failures += 1;
                if failures > MAX_RETRIES {
                    set_error(&progress, format!("connection failed: {e}"));
                    return;
                }
                thread::sleep(RETRY_STEP * failures.min(10));
                continue;
            }
        };

        // The wait may have been long, and a stopped job's file name may be in use again.
        if progress.cancel.load(Ordering::Relaxed) {
            return;
        }

        if answer == Answer::FromZero {
            failures += 1;
            if failures > MAX_RETRIES {
                set_error(
                    &progress,
                    "The site kept dropping the connection and can't continue from the middle. Try again."
                        .to_string(),
                );
                return;
            }
            let lost = segment.done.swap(0, Ordering::Relaxed);
            progress.bytes.fetch_sub(lost, Ordering::Relaxed);
            pos = 0;
        }

        let mut file = match OpenOptions::new().write(true).open(&path) {
            Ok(f) => f,
            Err(e) => {
                set_error(&progress, format!("could not write the file: {e}"));
                return;
            }
        };
        if let Err(e) = file.seek(SeekFrom::Start(pos)) {
            set_error(&progress, format!("could not seek in the file: {e}"));
            return;
        }
        if segment.unbounded {
            // Starting over may bring fewer bytes than last time; drop the old tail.
            if let Err(e) = file.set_len(pos) {
                set_error(&progress, format!("could not write the file: {e}"));
                return;
            }
        }

        let mut response = response;
        let mut buffer = vec![0u8; CHUNK];
        let mut progressed = false;
        let mut finished_stream = false;
        let mut stall = None;
        // Bytes read since the last wait of a held connection; full, so a pause waits first.
        let mut since_hold = CHUNK;

        loop {
            if progress.cancel.load(Ordering::Relaxed) {
                break;
            }
            if progress.pause.load(Ordering::Relaxed) {
                if ranges {
                    break;
                }
                // This site cannot continue from the middle, so keep the connection
                // and take just enough for the site not to hang up.
                if since_hold >= CHUNK {
                    since_hold = 0;
                    hold(&progress);
                    continue;
                }
            }
            let remaining = segment.end.saturating_add(1).saturating_sub(pos);
            let want = if segment.unbounded {
                CHUNK
            } else {
                remaining.min(CHUNK as u64) as usize
            };
            if want == 0 {
                finished_stream = true;
                break;
            }
            match response.read(&mut buffer[..want]) {
                Ok(0) => {
                    finished_stream = true;
                    break;
                }
                Ok(n) => {
                    if let Err(e) = file.write_all(&buffer[..n]) {
                        set_error(&progress, format!("could not write the file: {e}"));
                        return;
                    }
                    pos += n as u64;
                    segment.done.fetch_add(n as u64, Ordering::Relaxed);
                    progress.bytes.fetch_add(n as u64, Ordering::Relaxed);
                    progressed = true;
                    since_hold = since_hold.saturating_add(n);
                    limiter.consume(n as u64, &progress.cancel);
                }
                Err(e) => {
                    stall = Some(e);
                    break;
                }
            }
        }

        if segment.unbounded {
            if finished_stream {
                return;
            }
        } else if pos > segment.end {
            return;
        }

        if progressed {
            // Without ranges these bytes are lost with the connection, so they don't
            // count as getting anywhere.
            if ranges {
                failures = 0;
            }
        } else {
            failures += 1;
            if failures > MAX_RETRIES {
                let reason = match stall {
                    Some(e) => format!("transfer stalled: {e}"),
                    None => "the download kept failing without progress".to_string(),
                };
                set_error(&progress, reason);
                return;
            }
            thread::sleep(RETRY_STEP * failures.min(10));
        }
    }
}

/// How many ranges a transfer asks for: streams per network times the networks.
pub(crate) fn total_streams(per_network: usize, lanes: usize) -> usize {
    per_network.max(1) * lanes.max(1)
}

/// One planned byte range and the network that will carry it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlannedRange {
    pub start: u64,
    pub end: u64,
    pub network: usize,
    pub unbounded: bool,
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
) -> Vec<PlannedRange> {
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
            planned.push(PlannedRange {
                start,
                end,
                network: index % lanes,
                unbounded: false,
            });
        }
    } else if total > 0 {
        planned.push(PlannedRange {
            start: 0,
            end: total - 1,
            network: 0,
            unbounded: false,
        });
    } else {
        planned.push(PlannedRange {
            start: 0,
            end: u64::MAX - 1,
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
        // has gone from the folder, or a size that changed under it, means the
        // bytes already on disk are no longer this file's, so it starts again
        // under a free name instead of writing into them.
        let mut resume = resume.filter(|plan| {
            total > 0 && plan.total == total && info.ranges && !plan.segments.is_empty()
        });
        let mut path = match &resume {
            Some(plan) => folder.join(&plan.name),
            None => unique_path(&folder, &name),
        };
        if resume.is_some() && !path.is_file() {
            resume = None;
            path = unique_path(&folder, &name);
        }
        if let Some(final_name) = path.file_name().map(|n| n.to_string_lossy().to_string()) {
            if let Ok(mut slot) = file_name_slot.lock() {
                *slot = Some(final_name);
            }
        }

        progress.total.store(total, Ordering::Relaxed);

        // A fresh file is truncated; a resumed one is opened as it is, so the
        // ranges still to fetch keep the bytes already in them.
        let file = match &resume {
            Some(_) => OpenOptions::new().write(true).open(&path),
            None => File::create(&path),
        }
        .map_err(|e| format!("could not open the file: {e}"))?;
        if total > 0 {
            let length = file.metadata().map(|m| m.len()).unwrap_or(0);
            if length != total {
                let _ = file.set_len(total);
            }
        }
        drop(file);

        // Every network gets its own share of the ranges, so two networks carry
        // twice the ranges one network would. A resumed job reuses the ranges it
        // was planned with, so the bytes on disk stay where its workers wrote
        // them, and counts the bytes it already holds.
        let lanes = binds.len().max(1);
        let (segments, carried): (Vec<Arc<Segment>>, u64) = match &resume {
            Some(plan) => (
                plan.segments
                    .iter()
                    .map(|saved| {
                        Arc::new(Segment {
                            start: saved.start,
                            end: saved.end,
                            done: std::sync::atomic::AtomicU64::new(saved.done),
                            unbounded: saved.unbounded,
                            network: saved.network.min(lanes - 1),
                        })
                    })
                    .collect(),
                plan.segments.iter().map(|saved| saved.done).sum(),
            ),
            None => (
                plan_ranges(total, info.ranges, connections, lanes)
                    .into_iter()
                    .map(|planned| {
                        Arc::new(Segment {
                            start: planned.start,
                            end: planned.end,
                            done: std::sync::atomic::AtomicU64::new(0),
                            unbounded: planned.unbounded,
                            network: planned.network,
                        })
                    })
                    .collect(),
                0,
            ),
        };
        progress.bytes.store(carried, Ordering::Relaxed);

        if let Ok(mut slot) = progress.segments.lock() {
            *slot = segments.clone();
        }

        let mut handles = Vec::new();
        for segment in segments {
            let lane = segment.network.min(lanes.saturating_sub(1));
            let bound = binds.get(lane).copied().flatten();
            let client = client_bound(proxy.as_deref(), bound).unwrap_or_else(|_| client.clone());
            let url = url.clone();
            let context = context.clone();
            let path = path.clone();
            let progress = progress.clone();
            let limiter = limiter.clone();
            handles.push(thread::spawn(move || {
                worker(client, url, context, path, segment, progress, limiter)
            }));
        }
        for handle in handles {
            let _ = handle.join();
        }

        if progress.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        if let Ok(slot) = progress.outcome.lock() {
            if let Some(Err(message)) = &*slot {
                return Err(message.clone());
            }
        }
        Ok(())
    })();

    if !progress.cancel.load(Ordering::Relaxed) && result.is_err() {
        set_error(&progress, result.err().unwrap_or_default());
    }
    progress.finished.store(true, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use super::{
        client, judge, name_from_url, plan_ranges, sanitize_name, supervisor, total_streams, Answer,
        PlannedRange,
    };
    use crate::engine::testsite::{sample, site, Reply, Site};
    use crate::engine::{Limiter, Progress, RequestContext, MIN_SEGMENT};

    const MIB: u64 = 1024 * 1024;

    fn networks(plan: &[PlannedRange]) -> Vec<usize> {
        plan.iter().map(|range| range.network).collect()
    }

    fn bytes_per_network(plan: &[PlannedRange]) -> Vec<u64> {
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
        assert_eq!(sanitize_name(&format!("{long}.exe")), long);
        assert_eq!(sanitize_name(&format!("{long} b.exe")), long);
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
            let folder =
                std::env::temp_dir().join(format!("pookye-test-{}-{name}", std::process::id()));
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
                        vec![None],
                        None,
                        RequestContext::default(),
                        progress,
                        Arc::new(Mutex::new(None)),
                        Arc::new(Limiter::new()),
                        None,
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
        // The probe, eight streams and one more try: the page was refused, not kept.
        assert_eq!(site.hits.load(Ordering::SeqCst), 10);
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
        std::fs::write(run.folder.join("file.bin"), "another download").expect("a new file");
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

    // Takes about 7 seconds: the site is slow so the pause lands midway.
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
}
