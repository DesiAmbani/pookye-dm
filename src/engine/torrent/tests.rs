use std::io::{BufRead, BufReader, Write};
use std::sync::OnceLock;

use super::*;
use crate::engine::testsite::sample;
use crate::engine::{Manager, RequestContext, Status};

const PIECE: usize = 16 * 1024;

fn text(value: &str) -> Vec<u8> {
    [format!("{}:", value.len()).as_bytes(), value.as_bytes()].concat()
}

fn pieces(data: &[u8]) -> Vec<u8> {
    let hash = |piece| digest::digest(&digest::SHA1_FOR_LEGACY_USE_ONLY, piece);
    let hashes = data.chunks(PIECE).flat_map(|piece| hash(piece).as_ref().to_vec());
    let hashes: Vec<u8> = hashes.collect();
    [format!("{}:", hashes.len()).as_bytes(), &hashes].concat()
}

/// A torrent of these files. Without a path it is a single file.
fn torrent(tracker: &str, name: &str, files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut all = Vec::new();
    let mut out = [b"d8:announce".to_vec(), text(tracker), b"4:infod".to_vec()].concat();
    match files {
        [("", data)] => {
            all.extend_from_slice(data);
            out.extend(format!("6:lengthi{}e", data.len()).bytes());
        }
        _ => {
            out.extend(b"5:filesl");
            for (path, data) in files {
                all.extend_from_slice(data);
                out.extend(format!("d6:lengthi{}e4:pathl", data.len()).bytes());
                path.split('/').for_each(|part| out.extend(text(part)));
                out.extend(b"ee");
            }
            out.push(b'e');
        }
    }
    out.extend(b"4:name");
    out.extend(text(name));
    out.extend(format!("12:piece lengthi{PIECE}e6:pieces").bytes());
    out.extend(pieces(&all));
    out.extend(b"ee");
    out
}

#[test]
fn a_torrent_is_read() {
    let data = torrent("http://t/a", "Tide tables", &[("a.txt", b"12345"), ("maps/b.txt", b"678")]);
    let info = read_file(&data).unwrap();
    assert_eq!((info.name.as_str(), info.total, info.folder), ("Tide tables", 8, true));
    let files: Vec<_> = info.files.iter().map(|f| (f.index, f.path.as_str(), f.bytes)).collect();
    assert_eq!(files, [(1, "a.txt", 5), (2, "maps/b.txt", 3)]);
    assert_eq!(info.hash.len(), 40);

    let one = read_file(&torrent("http://t/a", "one.bin", &[("", b"12345")])).unwrap();
    assert_eq!((one.files.len(), one.folder, one.total), (1, false, 5));
}

#[test]
fn a_torrent_made_to_do_harm_is_refused() {
    let long = "a".repeat(300);
    for path in [
        "../x", "a/../x", "..", ".", "a//b", "/etc/x", "C:x", "a\\b", "CON", "nul.txt", "x.", "x ",
        "a\nb", "a\0b", "a/COM1/b", &long,
    ] {
        let read = read_file(&torrent("http://t/a", "ok", &[(path, b"1"), ("b", b"2")]));
        assert!(read.is_err(), "{path:?}");
        if !path.contains('/') {
            assert!(read_file(&torrent("http://t/a", path, &[("", b"1")])).is_err(), "{path:?}");
        }
    }
}

#[test]
fn what_is_shown_is_what_aria2_takes() {
    // Names given twice: aria2 goes by the last.
    let mut data = torrent("http://t/a", "Nice", &[("movie.mkv", b"1"), ("b", b"2")]);
    let at = data.windows(5).position(|part| part == b"infod").unwrap() + 5;
    data.splice(at..at, *b"4:name4:Trap5:filesld6:lengthi2e4:pathl9:setup.exeeee");
    let info = read_file(&data).unwrap();
    assert_eq!((info.name.as_str(), info.files[0].path.as_str()), ("Nice", "movie.mkv"));

    // Filler keeps its number but is not offered.
    let filler = b"d6:lengthi1e4:pathl1:beee";
    let mut data = torrent("http://t/a", "Nice", &[("a", b"1"), ("b", b"2"), ("c", b"3")]);
    let at = data.windows(filler.len() - 1).position(|part| part == &filler[..filler.len() - 1]);
    data.splice(at.unwrap() + 1..at.unwrap() + 1, *b"4:attr1:p");
    let indexes: Vec<usize> = read_file(&data).unwrap().files.iter().map(|f| f.index).collect();
    assert_eq!(indexes, [1, 3]);
}

#[test]
fn broken_torrents_give_a_reason_and_never_a_panic() {
    let good = torrent("http://t/a", "ok", &[("a", b"1"), ("b", b"2")]);
    for end in 0..good.len() {
        assert!(read_file(&good[..end]).is_err(), "{end}");
    }
    let nested = [b"d4:info".to_vec(), b"l".repeat(1_000_000)].concat();
    let many = [b"d4:infol".to_vec(), b"le".repeat(5_000_000), b"ee".to_vec()].concat();
    let twice = [&good[..good.len() - 1], b"4:infodee"].concat();
    for bad in [
        nested, many, twice, vec![0; MAX_TORRENT as usize + 1], b"d4:infodee".to_vec(),
        b"99999999999999999999:x".to_vec(), b"d4:info18446744073709551615:x".to_vec(),
        b"i-0e".to_vec(), b"<html>".to_vec(),
    ] {
        assert!(read_file(&bad).is_err());
    }
    // Wrong sizes: the pieces no longer cover the files.
    let size = |from: &str, to: &str| {
        let at = good.windows(from.len()).position(|part| part == from.as_bytes()).unwrap();
        [&good[..at], to.as_bytes(), &good[at + from.len()..]].concat()
    };
    for (from, to) in [
        ("lengthi1e", "lengthi-1e"), ("lengthi1e", "lengthi9223372036854775807e"),
        ("piece lengthi16384e", "piece lengthi0e"),
    ] {
        assert!(read_file(&size(from, to)).is_err(), "{to}");
    }

    let mut state = 7u64;
    let mut next = move || {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (state >> 33) as usize
    };
    for _ in 0..100_000 {
        let bytes: Vec<u8> = (0..next() % 60).map(|_| b"dlie0123456789:-x/."[next() % 19]).collect();
        let _ = read_file(&bytes);
        // And a good one with one byte changed.
        let mut near = good.clone();
        let at = next() % near.len();
        near[at] = next() as u8;
        let _ = read_file(&near);
    }
}

#[test]
fn magnet_links_need_a_whole_hash() {
    let hash = "0123456789abcdef0123456789ABCDEF01234567";
    for good in [
        format!("magnet:?xt=urn:btih:{hash}"),
        format!("MAGNET:?dn=A%20name&xt=urn:btih:{hash}&tr=udp://t.example:80"),
        "magnet:?xt=urn:btih:ABCDEFGHIJKLMNOPQRSTUVWXYZ234567".to_string(),
    ] {
        assert!(is_magnet(&good), "{good}");
    }
    for bad in [
        String::new(),
        "magnet:?xt=urn:btih:0123".to_string(),
        "magnet:?xt=urn:btih:é123456789abcdef0123456789abcdef0123456".to_string(),
        format!("magnet:?xt=urn:sha1:{hash}"),
        format!("magnet:?xt=urn:btih:{hash}\nx"),
        format!("magnet:?xt=urn:btih:{hash}&dn=\" --x"),
        format!("https://example.com/?xt=urn:btih:{hash}"),
    ] {
        assert!(!is_magnet(&bad), "{bad}");
    }
}

#[test]
fn files_are_picked_in_spans() {
    assert_eq!(picked(&[7, 1, 2, 3, 3, 9, 10]), "1-3,7,9-10");
}

#[test]
fn sharing_stays_within_its_bounds() {
    assert_eq!(limits(0)[1].1, "1048576");
    assert_eq!(limits(400_000).map(|(_, value)| value), ["400000", "100000"]);
    assert_eq!(limits(100_000_000)[1].1, "1048576");
}

#[test]
fn chosen_networks_are_the_only_way_out() {
    let ip = |last| IpAddr::from([10, 0, 0, last]);
    let holds = |lines: Vec<String>, line: &str| lines.iter().any(|own| own == line);
    assert!(holds(common_lines(&[ip(1)]), "interface=10.0.0.1"));
    assert!(holds(common_lines(&[ip(1)]), "disable-ipv6=true"));
    assert!(holds(common_lines(&[ip(1), ip(2)]), "multiple-interface=10.0.0.1,10.0.0.2"));
    assert!(!common_lines(&[]).iter().any(|line| line.contains("interface")));
}

/// A tracker on this machine that names everybody who ever asked.
fn tracker() -> String {
    static URL: OnceLock<String> = OnceLock::new();
    URL.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/announce", listener.local_addr().unwrap());
        thread::spawn(move || {
            // The query up to the hash, with every port that asked for it.
            let mut known: Vec<(String, u16)> = Vec::new();
            for mut stream in listener.incoming().flatten() {
                let mut line = String::new();
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let _ = reader.read_line(&mut line);
                let mut head = String::new();
                while reader.read_line(&mut head).is_ok_and(|read| read > 2) {
                    head.clear();
                }
                let field = |name: &str| {
                    let rest = line.split_once(name)?.1;
                    Some(rest.split(['&', ' ']).next()?.to_string())
                };
                let hash = field("info_hash=").unwrap_or_default();
                let port = field("port=").and_then(|port| port.parse().ok()).unwrap_or(0);
                let me = (hash.clone(), port);
                if !known.contains(&me) {
                    known.push(me);
                }
                let peers: Vec<u8> = known
                    .iter()
                    .filter(|(own, _)| *own == hash)
                    .flat_map(|(_, port)| [[127, 0, 0, 1].as_slice(), &port.to_be_bytes()].concat())
                    .collect();
                let mut body = format!("d8:intervali1e5:peers{}:", peers.len()).into_bytes();
                body.extend(peers);
                body.push(b'e');
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&[head.as_bytes(), &body].concat());
            }
        });
        url
    })
    .clone()
}

/// Somebody who has the whole torrent, and a folder to download into.
struct Swarm {
    folder: PathBuf,
    seeder: Child,
    data: Vec<u8>,
}

impl Drop for Swarm {
    fn drop(&mut self) {
        let _ = self.seeder.kill();
        let _ = self.seeder.wait();
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// None, with a note, when aria2 is not here. `rate` is the seeder's bytes per second.
fn swarm(test: &str, name: &str, files: &[(&str, &[u8])], rate: u64) -> Option<Swarm> {
    let Some(program) = tool_path(Tool::Aria2) else {
        println!("skipped: aria2c is not on PATH");
        return None;
    };
    let folder = std::env::temp_dir().join(format!("pookye-swarm-{}-{test}", std::process::id()));
    let _ = fs::remove_dir_all(&folder);
    let have = folder.join("seeder");
    // Under plain names, as Windows doesn't have every name a torrent can.
    let mut places = Vec::new();
    for (at, (path, data)) in files.iter().enumerate() {
        let place = if path.is_empty() { "data".to_string() } else { format!("data/{path}") };
        fs::create_dir_all(have.join(&place).parent().unwrap()).unwrap();
        fs::write(have.join(&place), data).unwrap();
        places.push(format!("--index-out={}={place}", at + 1));
    }
    fs::create_dir_all(folder.join("new")).unwrap();
    let data = torrent(&tracker(), name, files);
    let file = folder.join("seed.torrent");
    fs::write(&file, &data).unwrap();
    let seeder = command(&program)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .args(["--no-conf", "--quiet", "--enable-dht=false", "--check-integrity=true"])
        .args(["--seed-ratio=0", "--bt-tracker-interval=1"])
        .args(places)
        .arg(format!("--max-upload-limit={rate}"))
        .arg(format!("--listen-port={}", free_port()))
        .arg(format!("--dir={}", have.display()))
        .arg(&file)
        .spawn()
        .unwrap();
    Some(Swarm { folder, seeder, data })
}

impl Swarm {
    fn add(&self, manager: &mut Manager, files: Vec<usize>) -> Result<u64, String> {
        let context = RequestContext {
            torrent: Some(TorrentChoice { file: keep(&self.data)?, files }),
            ..Default::default()
        };
        let name = read_file(&self.data)?.name;
        manager.add_bound(String::new(), Some(name), &self.new(), 1, vec![], vec![], context)
    }

    fn new(&self) -> PathBuf {
        self.folder.join("new")
    }
}

fn until(manager: &mut Manager, id: u64, what: &str, ready: impl Fn(&Job) -> bool) {
    let started = Instant::now();
    while started.elapsed() < Duration::from_secs(40) {
        manager.tick();
        let job = manager.jobs.iter().find(|job| job.id == id).expect("the job");
        if ready(job) {
            return;
        }
        assert!(job.status != Status::Failed, "{what}: {:?}", job.error);
        thread::sleep(Duration::from_millis(50));
    }
    panic!("{what}: took too long");
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    names
}

#[test]
fn a_whole_torrent_arrives_beside_what_was_there() {
    let (a, b) = (sample(300_000), sample(70_000));
    let Some(swarm) = swarm("whole", "Set", &[("a.bin", &a), ("in/b.bin", &b)], 0) else { return };
    fs::create_dir_all(swarm.new().join("Set")).unwrap();
    fs::write(swarm.new().join("Set").join("a.bin"), "mine").unwrap();
    let mut manager = Manager::new(2, 0);
    let id = swarm.add(&mut manager, vec![]).unwrap();
    assert!(swarm.add(&mut manager, vec![]).unwrap_err().contains("already"));
    until(&mut manager, id, "whole", |job| job.status == Status::Completed);
    let made = swarm.new().join("Set (1)");
    assert_eq!(manager.jobs[0].path(), made);
    assert!(fs::read(made.join("a.bin")).unwrap() == a && fs::read(made.join("in/b.bin")).unwrap() == b);
    assert_eq!(names(&swarm.new()), ["Set", "Set (1)"]);
    assert_eq!(manager.jobs[0].progress.bytes(), 370_000);

    // Deleting takes its own files, not what the person added.
    fs::write(made.join("notes.txt"), "mine").unwrap();
    manager.remove_with_file(id);
    let gone = Instant::now();
    while made.join("in").exists() && gone.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(names(&made), ["notes.txt"]);
    assert_eq!(fs::read(swarm.new().join("Set").join("a.bin")).unwrap(), b"mine");
}

#[test]
fn only_ticked_files_are_kept() {
    let (a, b, c) = (sample(100_000), sample(90_000), sample(50_000));
    let files: [(&str, &[u8]); 3] = [("a.bin", &a), ("b.bin", &b), ("c.bin", &c)];
    let Some(swarm) = swarm("ticked", "Some? *<x>*", &files, 0) else { return };
    let mut manager = Manager::new(2, 0);
    let id = swarm.add(&mut manager, vec![2]).unwrap();
    until(&mut manager, id, "ticked", |job| job.status == Status::Completed);
    // As a name that Windows allows.
    assert_eq!(names(&swarm.new()), ["Some_ __x__"]);
    assert_eq!(names(&swarm.new().join("Some_ __x__")), ["b.bin"]);
    assert!(fs::read(swarm.new().join("Some_ __x__/b.bin")).unwrap() == b);
    assert_eq!(manager.jobs[0].progress.total(), 90_000);
}

/// How many aria2 work in this folder.
#[cfg(target_os = "linux")]
fn at_work(folder: &Path) -> usize {
    let folder = folder.to_string_lossy().to_string();
    let processes = fs::read_dir("/proc").unwrap().flatten();
    let lines = processes.filter_map(|entry| fs::read(entry.path().join("cmdline")).ok());
    lines.filter(|line| String::from_utf8_lossy(line).contains(&folder)).count()
}

#[cfg(target_os = "linux")]
#[test]
fn a_torrent_pauses_carries_on_after_a_restart_and_stops() {
    let data = sample(2_000_000);
    let Some(swarm) = swarm("pause", "one.bin", &[("", &data)], 400_000) else { return };
    let part = |job: &Job| job.progress.bytes() > 300_000;
    let mut manager = Manager::new(2, 0);
    let id = swarm.add(&mut manager, vec![]).unwrap();
    until(&mut manager, id, "start", part);
    let (people, _) = manager.jobs[0].swarm().unwrap();
    assert!(people > 0);
    manager.pause(id);
    let waiting = Instant::now();
    while at_work(&swarm.new()) > 0 {
        assert!(waiting.elapsed() < Duration::from_secs(5), "aria2 stayed behind");
        thread::sleep(Duration::from_millis(50));
    }
    let had = manager.jobs[0].progress.bytes();

    // The app closes and starts again with what it saved.
    let choice = manager.jobs[0].context.torrent.clone();
    manager.cancel(id);
    let mut manager = Manager::new(2, 0);
    let context = RequestContext { torrent: choice, ..Default::default() };
    let id = manager
        .add_bound(String::new(), Some("one.bin".into()), &swarm.new(), 1, vec![], vec![], context)
        .unwrap();
    until(&mut manager, id, "carry on", |job| job.progress.bytes() > 0);
    assert!(manager.jobs[0].progress.bytes() + 100_000 > had, "it began again");
    until(&mut manager, id, "end", |job| job.status == Status::Completed);
    assert_eq!(names(&swarm.new()), ["one.bin"]);
    assert!(fs::read(swarm.new().join("one.bin")).unwrap() == data);
    assert_eq!(at_work(&swarm.new()), 0);

    let id = swarm.add(&mut manager, vec![]).unwrap();
    until(&mut manager, id, "again", part);
    manager.cancel(id);
    until(&mut manager, id, "stop", |job| job.progress.finished.load(Ordering::Relaxed));
    assert_eq!(at_work(&swarm.new()), 0);
    manager.remove_with_file(id);
    let gone = Instant::now();
    while names(&swarm.new()).len() > 1 && gone.elapsed() < Duration::from_secs(5) {
        thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(names(&swarm.new()), ["one.bin"]);
}

#[test]
fn a_magnet_link_finds_what_it_describes() {
    let data = sample(50_000);
    let Some(swarm) = swarm("magnet", "found.bin", &[("", &data)], 0) else { return };
    let info = read_file(&swarm.data).unwrap();
    let link = format!("magnet:?xt=urn:btih:{}&tr={}", info.hash, tracker().replace(':', "%3A"));
    let (found, bytes) = read_magnet(&link, &[], &AtomicBool::new(false)).unwrap();
    assert_eq!(found, info);
    assert_eq!(read_file(&bytes).unwrap(), info);

    let nobody = format!("magnet:?xt=urn:btih:{}", "0".repeat(40));
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(500));
        stopping.store(true, Ordering::Relaxed);
    });
    let asked = Instant::now();
    assert_eq!(read_magnet(&nobody, &[], &stop).unwrap_err(), "Stopped");
    assert!(asked.elapsed() < Duration::from_secs(2));
}

#[test]
fn a_proxy_is_never_gone_around() {
    let data = torrent("http://127.0.0.1:9/a", "x.bin", &[("", b"1")]);
    let job = TorrentJob {
        choice: TorrentChoice { file: keep(&data).unwrap(), files: vec![] },
        folder: std::env::temp_dir(),
        binds: vec![],
        proxy: true,
    };
    let progress = Arc::new(Progress::new());
    supervisor(job, progress.clone(), Arc::new(Mutex::new(None)), Arc::new(Limiter::new()));
    let outcome = progress.outcome.lock().unwrap().clone();
    assert_eq!(outcome, Some(Err(NO_PROXY.to_string())));
}
