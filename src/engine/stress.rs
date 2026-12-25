//! Downloads from a site that misbehaves at random, while the person pauses, stops
//! and restarts. Every run must end in time, with the right file or with a reason.
//!
//! Many runs: `cargo test --release many_seeds -- --ignored --nocapture`, with
//! `STRESS_FROM` and `STRESS_RUNS` to pick the seeds. The seed fixes the site's answer
//! to each request and what the person does; the threads still race.

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::{Duration, Instant};

use super::download::{client, supervisor};
use super::testsite::{sample, site, Ask, Reply, Rough, Site};
use super::{Limiter, Progress, RequestContext, ResumePlan, SegmentPlan, MAX_RETRIES, MIN_SEGMENT};

/// No run may take longer, whatever the site does.
const LIMIT: Duration = Duration::from_secs(90);

/// A small fixed-seed generator (splitmix64).
struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    /// 0 to `end - 1`.
    fn below(&mut self, end: u64) -> u64 {
        self.next() % end.max(1)
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Copy>(&mut self, options: &[T]) -> T {
        options[self.below(options.len() as u64) as usize]
    }
}

#[derive(Clone, Copy, Debug)]
enum Act {
    Pause(Duration),
    /// The app closes this long after it last saved the queue, and starts again.
    Restart(Duration),
    /// The same, but something else cut the file short in between.
    RestartCut,
    Stop,
}

#[derive(Clone, Debug)]
struct Case {
    seed: u64,
    size: u64,
    streams: usize,
    networks: usize,
    /// The site can answer from the middle, and says how long the file is.
    ranges: bool,
    sized: bool,
    /// How many percent of the requests go wrong, and how many at most.
    trouble: u64,
    budget: usize,
    /// This network never gets a byte.
    dead: Option<u8>,
    /// The longest silence of the site.
    longest: Duration,
    /// Bytes per second of the site, for each request.
    rate: f64,
    /// The speed limit in the app; 0 for none.
    limit: f64,
    /// What the person does once this many bytes have landed.
    acts: Vec<(u64, Act)>,
}

impl Case {
    fn new(seed: u64, long: bool) -> Self {
        let mut dice = Dice(seed);
        let size = if dice.chance(50) {
            const BLOCK: u64 = 64 * 1024;
            dice.pick(&[
                0,
                1,
                BLOCK - 1,
                BLOCK,
                BLOCK + 1,
                MIN_SEGMENT - 1,
                MIN_SEGMENT,
                MIN_SEGMENT + 1,
                2 * MIN_SEGMENT - 1,
                2 * MIN_SEGMENT + 1,
            ])
        } else {
            dice.below(if long { 4 << 20 } else { 1 << 20 })
        };
        let networks = dice.pick(&[1, 2, 3]);
        let mut acts: Vec<(u64, Act)> = (0..dice.pick(&[0, 0, 1, 1, 2, 3]))
            .map(|_| {
                let act = match dice.below(10) {
                    0..=3 => Act::Pause(Duration::from_millis(dice.below(150))),
                    4..=7 => Act::Restart(Duration::from_millis(dice.below(30))),
                    8 => Act::RestartCut,
                    _ => Act::Stop,
                };
                (dice.below(size + 1), act)
            })
            .collect();
        acts.sort_by_key(|(at, _)| *at);
        Case {
            seed,
            size,
            streams: dice.pick(&[1, 2, 4, 8]),
            networks,
            ranges: dice.chance(70),
            sized: dice.chance(75),
            trouble: dice.pick(&[0, 10, 30, 60, 90]),
            budget: dice.pick(&[MAX_RETRIES as usize, usize::MAX]),
            dead: (networks > 1 && dice.chance(15)).then(|| 1 + dice.below(networks as u64) as u8),
            longest: Duration::from_millis(if long && dice.chance(25) { 5000 } else { 150 }),
            rate: dice.pick(&[1e6, 4e6, 50e6, f64::INFINITY]),
            limit: if dice.chance(15) { dice.pick(&[2e6, 8e6]) } else { 0.0 },
            acts,
        }
    }

    /// The answer to one request. `went_wrong` counts the bad ones.
    fn reply(&self, ask: &Ask, went_wrong: &AtomicUsize, probe_refused: &AtomicBool) -> Reply {
        let probe = ask.range == Some((0, Some(0)));
        let fine = Rough {
            whole: !self.ranges,
            sized: self.sized,
            most: u64::MAX,
            cut: u64::MAX,
            silence: (u64::MAX, Duration::ZERO),
            rates: (self.rate, self.rate),
            close: false,
        };
        if !probe && self.dead == Some(ask.peer.octets()[3]) {
            return Reply::Refuse(503);
        }
        let mut dice = Dice(self.seed ^ (ask.hit as u64 + 1).wrapping_mul(0xA076_1D64_78BD_642F));
        if !dice.chance(self.trouble)
            || went_wrong.fetch_add(1, Ordering::SeqCst) >= self.budget
        {
            return Reply::Rough(fine);
        }
        let (first, last) = ask.range.unwrap_or((0, None));
        let end = last.map_or(self.size, |last| self.size.min(last + 1));
        let first = if fine.whole { 0 } else { first };
        let somewhere = dice.below(end.saturating_sub(first) + 1);
        let silence = Duration::from_millis(dice.below(self.longest.as_millis() as u64));
        match dice.below(9) {
            0 => {
                probe_refused.fetch_or(probe, Ordering::SeqCst);
                Reply::Refuse(dice.pick(&[403, 429, 500, 503]))
            }
            1 | 2 => Reply::Rough(Rough { cut: somewhere, ..fine }),
            3 => Reply::Rough(Rough { silence: (somewhere, silence), ..fine }),
            4 => {
                thread::sleep(silence);
                Reply::Rough(fine)
            }
            // A part shorter than asked for.
            5 => Reply::Rough(Rough { most: somewhere.max(1), ..fine }),
            // Another place. The file's own bytes, so writing them would show.
            6 if self.ranges && end > 0 => Reply::PartFrom(dice.below(end)),
            // Nobody can tell a wrong page from the file when the size is unknown,
            // or when it is the first thing the site ever says.
            6 if self.sized && !probe => Reply::WholeOf(dice.below(self.size + 1)),
            7 => Reply::Rough(Rough { whole: true, ..fine }),
            8 => Reply::Rough(Rough {
                silence: (somewhere, Duration::ZERO),
                rates: (dice.pick(&[2e5, 1e6, 5e7]), dice.pick(&[2e5, 1e6, 5e7])),
                ..fine
            }),
            _ => Reply::Rough(Rough { close: true, ..fine }),
        }
    }
}

/// One start of the app: the download as the manager runs it.
struct Launch {
    progress: Arc<Progress>,
    name: Arc<Mutex<Option<String>>>,
}

impl Launch {
    fn new(case: &Case, site: &Site, folder: &Path, resume: Option<ResumePlan>) -> Self {
        let binds = match case.networks {
            1 => vec![None],
            count => (1..=count as u8)
                .map(|host| Some(IpAddr::V4(Ipv4Addr::new(127, 0, 0, host))))
                .collect(),
        };
        let limiter = Arc::new(Limiter::new());
        limiter.set_rate(case.limit);
        let progress = Arc::new(Progress::new());
        if let Some(plan) = &resume {
            // As `restore_job` does.
            progress.total.store(plan.total, Ordering::Relaxed);
            *progress.segments.lock().expect("the ranges") = plan
                .segments
                .iter()
                .map(|plan| Arc::new(super::Segment::from_plan(plan)))
                .collect();
        }
        let name = Arc::new(Mutex::new(None));
        let (url, folder) = (site.url.clone(), folder.to_path_buf());
        let (streams, shared, slot) = (case.streams, progress.clone(), name.clone());
        thread::spawn(move || {
            let client = client(None).expect("a client");
            let context = RequestContext::default();
            supervisor(
                client, url, folder, None, streams, binds, None, context, shared, slot, limiter,
                resume,
            )
        });
        Launch { progress, name }
    }

    fn finished(&self) -> bool {
        self.progress.finished.load(Ordering::Relaxed)
    }

    fn path(&self, folder: &Path) -> Option<PathBuf> {
        self.name.lock().expect("the name").as_ref().map(|name| folder.join(name))
    }

    /// Waits for `ready` or the end, and checks on the way that a queue saved right now
    /// could be trusted.
    fn wait(&self, limit: Duration, ready: impl Fn() -> bool) -> Result<(), String> {
        let started = Instant::now();
        while !self.finished() && !ready() {
            if started.elapsed() > limit {
                return Err(format!("stuck for {limit:?}: {:?}", self.progress.plans()));
            }
            let total = self.progress.total();
            check_plans(&self.progress.plans(), total)?;
            thread::sleep(Duration::from_millis(1));
        }
        Ok(())
    }

    fn stop(&self) -> Result<(), String> {
        // The probe is one request that can't be interrupted.
        let running = !self.progress.plans().is_empty() && self.name.lock().expect("it").is_some();
        self.progress.cancel.store(true, Ordering::Relaxed);
        let limit = Duration::from_secs(if running { 3 } else { 15 });
        self.wait(limit, || false).map_err(|e| format!("stopping: {e}"))
    }
}

/// The ranges cover the file once, and none holds more than fits.
fn check_plans(plans: &[SegmentPlan], total: u64) -> Result<(), String> {
    if total == 0 || plans.is_empty() || plans[0].unbounded {
        return Ok(());
    }
    let mut next = 0;
    for plan in plans {
        if plan.start != next || plan.done > plan.end + 1 - plan.start {
            return Err(format!("bad ranges for {total} bytes: {plans:?}"));
        }
        next = plan.end + 1;
    }
    if next != total {
        return Err(format!("the ranges end at {next} of {total}: {plans:?}"));
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum End {
    Complete,
    Failed,
    Stopped,
}

fn run(case: &Case) -> Result<End, String> {
    let folder = std::env::temp_dir().join(format!(
        "pookye-stress-{}-{}",
        std::process::id(),
        case.seed
    ));
    let _ = std::fs::remove_dir_all(&folder);
    let result = run_in(case, &folder);
    let _ = std::fs::remove_dir_all(&folder);
    result
}

fn run_in(case: &Case, folder: &Path) -> Result<End, String> {
    let data = sample(case.size as usize);
    let went_wrong = Arc::new(AtomicUsize::new(0));
    let probe_refused = Arc::new(AtomicBool::new(false));
    let site = {
        let (case, went_wrong, refused) = (case.clone(), went_wrong.clone(), probe_refused.clone());
        site(data.clone(), |_| f64::INFINITY, move |ask| case.reply(ask, &went_wrong, &refused))
    };
    let mut launch = Launch::new(case, &site, folder, None);
    let mut stopped = false;
    for (at, act) in &case.acts {
        // A site that never gets that far must not keep the person waiting.
        let patience = Instant::now();
        launch.wait(LIMIT, || {
            launch.progress.bytes() >= *at || patience.elapsed() > Duration::from_secs(2)
        })?;
        if launch.finished() {
            break;
        }
        match act {
            Act::Pause(time) => {
                launch.progress.pause.store(true, Ordering::Relaxed);
                thread::sleep(*time);
                launch.progress.pause.store(false, Ordering::Relaxed);
            }
            Act::Stop => {
                launch.stop()?;
                stopped = true;
                break;
            }
            Act::Restart(_) | Act::RestartCut => {
                let (plans, total) = (launch.progress.plans(), launch.progress.total());
                let path = launch.path(folder);
                if let Act::Restart(time) = act {
                    thread::sleep(*time);
                }
                launch.stop()?;
                let resume = path.filter(|_| {
                    total > 0
                        && !plans.is_empty()
                        && launch.progress.ranges.load(Ordering::Relaxed)
                });
                let resume = resume.map(|path| {
                    if let (Act::RestartCut, Ok(file)) =
                        (act, std::fs::OpenOptions::new().write(true).open(&path))
                    {
                        let _ = file.set_len(case.size / 2);
                    }
                    ResumePlan {
                        name: path.file_name().expect("a name").to_string_lossy().to_string(),
                        total,
                        segments: plans,
                    }
                });
                launch = Launch::new(case, &site, folder, resume);
            }
        }
    }
    launch.wait(LIMIT, || false)?;

    let error = launch.progress.outcome.lock().expect("the outcome").clone().and_then(Result::err);
    let path = launch.path(folder);
    let end = match error {
        _ if stopped => End::Stopped,
        Some(reason) if reason.trim().is_empty() => return Err("failed without a reason".into()),
        Some(reason) => {
            // Each worker survives this many bad answers, so together they do too.
            if case.budget <= MAX_RETRIES as usize && !probe_refused.load(Ordering::SeqCst) {
                return Err(format!("gave up on a site that recovers: {reason}"));
            }
            End::Failed
        }
        None => {
            let bytes = launch.progress.bytes();
            if bytes != case.size {
                return Err(format!("complete, but it counts {bytes} of {}", case.size));
            }
            let path = path.as_ref().ok_or("complete without a name")?;
            let file = std::fs::read(path).map_err(|e| format!("complete without a file: {e}"))?;
            if file != data {
                let at = file.iter().zip(&data).position(|(a, b)| a != b);
                return Err(format!("complete, but wrong: {} bytes, differs at {at:?}", file.len()));
            }
            End::Complete
        }
    };

    // Somebody else's file under that name stays as it is, also once the site speaks up again.
    if let Some(path) = path.filter(|path| path.exists()) {
        const OTHER: &[u8] = b"another file";
        std::fs::write(&path, OTHER).map_err(|e| e.to_string())?;
        thread::sleep(case.longest + Duration::from_millis(50));
        if std::fs::read(&path).map_err(|e| e.to_string())? != OTHER {
            return Err("something still wrote after the end".to_string());
        }
    }
    Ok(end)
}

/// Runs the seeds `from..from + count`, `at_once` at a time, and says which broke the rule.
fn run_seeds(from: u64, count: u64, at_once: usize, long: bool) {
    static PANICS: AtomicUsize = AtomicUsize::new(0);
    static HOOK: Once = Once::new();
    // A panic in a worker only ends its thread here. In the app it closes everything.
    HOOK.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let file = info.location().map_or("", |place| place.file());
            if ["download.rs", "share.rs", "mod.rs"].iter().any(|name| file.ends_with(name)) {
                PANICS.fetch_add(1, Ordering::SeqCst);
            }
            before(info);
        }));
    });

    let next = AtomicU64::new(from);
    let ends = Mutex::new([0u64; 3]);
    let broken = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for _ in 0..at_once {
            scope.spawn(|| loop {
                let seed = next.fetch_add(1, Ordering::SeqCst);
                if seed >= from + count {
                    return;
                }
                let case = Case::new(seed, long);
                match run(&case) {
                    Ok(end) => ends.lock().expect("the ends")[end as usize] += 1,
                    Err(problem) => {
                        println!("{problem}\n    {case:?}");
                        broken.lock().expect("the list").push(seed);
                    }
                }
            });
        }
    });
    let [complete, failed, stopped] = *ends.lock().expect("the ends");
    println!("{count} runs: {complete} complete, {failed} failed, {stopped} stopped");
    let broken = broken.lock().expect("the list");
    assert!(broken.is_empty(), "{} seeds broke the rule: {broken:?}", broken.len());
    assert_eq!(PANICS.load(Ordering::SeqCst), 0, "a worker panicked");
}

#[test]
fn a_few_seeds() {
    run_seeds(0, 48, 12, false);
}

#[test]
#[ignore = "takes minutes; see the top of the file"]
fn many_seeds() {
    let number = |name: &str, or: u64| {
        std::env::var(name).ok().and_then(|text| text.parse().ok()).unwrap_or(or)
    };
    run_seeds(number("STRESS_FROM", 0), number("STRESS_RUNS", 2000), 24, true);
}

/// Prints how long `STRESS_URL` takes, to hold against `curl` on the same link.
#[test]
#[ignore = "a measurement; needs a server"]
fn time_one_link() {
    let url = std::env::var("STRESS_URL").expect("STRESS_URL");
    let folder = std::env::temp_dir().join(format!("pookye-speed-{}", std::process::id()));
    for streams in [1, 8, 32] {
        let progress = Arc::new(Progress::new());
        let started = Instant::now();
        supervisor(
            client(None).expect("a client"),
            url.clone(),
            folder.clone(),
            None,
            streams,
            vec![None],
            None,
            RequestContext::default(),
            progress.clone(),
            Arc::new(Mutex::new(None)),
            Arc::new(Limiter::new()),
            None,
        );
        let seconds = started.elapsed().as_secs_f64();
        assert!(progress.outcome.lock().expect("the outcome").is_none());
        println!("{streams} streams: {seconds:.2} s for {} bytes", progress.bytes());
        std::fs::remove_dir_all(&folder).expect("an empty folder again");
    }
}
