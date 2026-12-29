//! Job records and the manager that owns the queue and the rate limiter.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use reqwest::blocking::Client;

use super::download::{
    client, is_partial_file, name_from_url, sanitize_name, supervisor, total_streams,
};
use super::tools::{path as find_tool, Tool};
use super::torrent::{self, TorrentJob};
use super::resume::{self, SavedContext, SavedJob, SavedSegment};
use super::video::{self, find_tools, is_video_url, VideoJob, INSTALL_HINT};
use super::{
    now_secs, Category, Limiter, Progress, RequestContext, ResumePlan, Segment, SegmentPlan, Status,
};

/// The mark of the web, as browsers write it: Windows then asks before it runs a
/// downloaded program.
const WEB_MARK: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";

/// Marks the file a run has just finished as downloaded. Only NTFS keeps the mark,
/// so failing to write it is not an error.
fn mark_as_downloaded(folder: &Path, name: &Mutex<Option<String>>, progress: &Progress) {
    let failed = progress.outcome.lock().map_or(true, |outcome| matches!(*outcome, Some(Err(_))));
    if !cfg!(windows) || failed || progress.cancel.load(Ordering::Relaxed) {
        return;
    }
    let Some(name) = name.lock().ok().and_then(|name| name.clone()) else {
        return;
    };
    // Writing the stream of a file that is gone would leave an empty file behind.
    mark(&folder.join(name));
}

/// Marks a file, or every file in a torrent's folder.
fn mark(path: &Path) {
    if path.is_file() {
        let mut stream = path.as_os_str().to_os_string();
        stream.push(":Zone.Identifier");
        let _ = std::fs::write(stream, WEB_MARK);
    }
    for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
        mark(&entry.path());
    }
}

pub struct Job {
    pub id: u64,
    pub url: String,
    pub file_name: String,
    pub folder: PathBuf,
    pub category: Category,
    pub connections: usize,
    /// Streams per network; `connections` is this multiplied by the networks.
    pub per_network: usize,
    /// Names of the networks carrying this job, for the interface.
    pub networks: Vec<String>,
    /// The local address each network's streams bind to.
    binds: Vec<Option<std::net::IpAddr>>,
    /// Bytes per network at the previous sample, and the rate since then.
    net_sampled: Vec<u64>,
    pub net_speed: Vec<f64>,
    pub status: Status,
    pub error: Option<String>,
    /// A completed job whose file is no longer in its folder.
    pub missing: bool,
    missing_at: Instant,
    pub progress: Arc<Progress>,
    pub speed: f64,
    pub peak: f64,
    /// Smoothed seconds left, so the row's estimate counts down instead of
    /// being rewritten by every sample.
    pub eta: Option<f64>,
    pub started_at: Instant,
    pub finished_at: Option<u64>,
    /// Wall clock of the moment the transfer began, so a finished job can still
    /// say how long it took once `started_at` has been left behind.
    pub started_secs: u64,
    /// The run's length in sub-second precision, frozen when it ends. A file that
    /// completes inside one second otherwise reads as zero seconds, and its
    /// average and peak speeds as zero too.
    run_secs: Option<f64>,
    /// One speed sample a second, for the chart on the finished row.
    pub history: Vec<f32>,
    /// The name the user chose, kept so a retry reuses it.
    pub requested_name: Option<String>,
    /// The supervisor fills this in once the server has been asked for the name.
    pub name_slot: Arc<Mutex<Option<String>>>,
    /// Browser cookies, referer and agent to replay with every request.
    pub context: RequestContext,
    /// Where an interrupted run left off, handed to the supervisor when this job
    /// starts (and taken then, so a later retry begins afresh).
    resume: Option<ResumePlan>,
    /// A video page that yt-dlp has to resolve instead of a plain file.
    pub is_video: bool,
    pub started: bool,
    sampled_bytes: u64,
    sampled_at: Instant,
    history_at: Instant,
    worker: Option<thread::JoinHandle<()>>,
}

pub struct Manager {
    pub jobs: Vec<Job>,
    next_id: u64,
    client: Option<Client>,
    proxy: Option<String>,
    pub max_concurrent: usize,
    /// False while a schedule window is shut; queued jobs then stay queued.
    allowed: bool,
    limiter: Arc<Limiter>,
    /// The whole queue's speed, one sample a second.
    pub speed_history: Vec<f32>,
    speed_history_at: Instant,
}

impl Manager {
    pub fn new(max_concurrent: usize, speed_limit_kbps: u64) -> Self {
        let limiter = Arc::new(Limiter::new());
        limiter.set_rate(speed_limit_kbps as f64 * 1024.0);
        Self {
            jobs: Vec::new(),
            next_id: 1,
            client: client(None).ok(),
            proxy: None,
            max_concurrent: max_concurrent.clamp(1, 10),
            allowed: true,
            limiter,
            speed_history: Vec::new(),
            speed_history_at: Instant::now(),
        }
    }

    /// Sets the proxy used by downloads started from now on. Running jobs keep
    /// the connection they were built with, like the original's "next downloads".
    pub fn set_proxy(&mut self, proxy: Option<String>) {
        if self.proxy == proxy {
            return;
        }
        self.client = client(proxy.as_deref()).ok();
        self.proxy = proxy;
    }

    /// Opens or shuts the start gate used by the weekly schedule.
    pub fn set_allowed(&mut self, allowed: bool) {
        if self.allowed == allowed {
            return;
        }
        self.allowed = allowed;
        self.pump();
    }

    pub fn allowed(&self) -> bool {
        self.allowed
    }

    pub fn set_max_concurrent(&mut self, value: usize) {
        self.max_concurrent = value.clamp(1, 10);
        self.pump();
    }

    pub fn set_speed_limit(&self, kbps: u64) {
        self.limiter.set_rate(kbps as f64 * 1024.0);
    }

    pub fn add(
        &mut self,
        url: String,
        requested_name: Option<String>,
        folder: &Path,
        connections: usize,
        context: RequestContext,
    ) -> Result<u64, String> {
        self.add_bound(
            url,
            requested_name,
            folder,
            connections,
            Vec::new(),
            Vec::new(),
            context,
        )
    }

    /// The same, but spread over the networks the user picked: one local address
    /// per network in `binds`, with `per_network` streams each.
    pub fn add_bound(
        &mut self,
        url: String,
        requested_name: Option<String>,
        folder: &Path,
        per_network: usize,
        binds: Vec<Option<std::net::IpAddr>>,
        labels: Vec<String>,
        context: RequestContext,
    ) -> Result<u64, String> {
        let binds = if binds.is_empty() {
            vec![None]
        } else {
            binds
        };
        let per_network = per_network.clamp(1, 32);
        let connections = total_streams(per_network, binds.len());
        let labels = if labels.len() == binds.len() {
            labels
        } else {
            vec![String::from("Default route"); binds.len()]
        };
        let url = url.trim().to_string();
        if let Some(torrent) = &context.torrent {
            if find_tool(Tool::Aria2).is_none() {
                return Err(torrent::NEEDS_ARIA2.to_string());
            }
            // Two at once would work in the same folder.
            let same = |job: &Job| {
                job.context.torrent.as_ref().is_some_and(|other| other.file == torrent.file)
                    && job.folder == folder
                    && job.status != Status::Completed
            };
            if self.jobs.iter().any(same) {
                return Err("This torrent is already in the list".to_string());
            }
        } else if !(url.starts_with("http://") || url.starts_with("https://")) {
            return Err("That isn't a web link. Links start with http:// or https://.".to_string());
        }
        // Video pages need both tools; say the install command instead of failing later.
        let is_video = context.torrent.is_none() && is_video_url(&url);
        if is_video && find_tools().is_none() {
            return Err(INSTALL_HINT.to_string());
        }
        if self.client.is_none() && !is_video && context.torrent.is_none() {
            return Err("The HTTP client isn't available.".to_string());
        }

        let id = self.next_id;
        self.next_id += 1;

        let requested = requested_name
            .map(|name| sanitize_name(&name))
            .filter(|name| !name.is_empty());
        let name = requested
            .clone()
            .or_else(|| name_from_url(&url))
            .unwrap_or_else(|| "download".to_string());
        // A page has no file name yet; yt-dlp supplies the title once it runs.
        let name = if is_video {
            video::file_name(requested.as_deref().unwrap_or("video"), context.video.as_ref())
        } else {
            name
        };

        self.jobs.push(Job {
            id,
            url,
            category: Category::of(&name),
            file_name: name,
            folder: folder.to_path_buf(),
            connections,
            per_network,
            networks: labels,
            binds,
            net_sampled: Vec::new(),
            net_speed: Vec::new(),
            status: Status::Queued,
            error: None,
            missing: false,
            missing_at: Instant::now(),
            progress: Arc::new(Progress::new()),
            speed: 0.0,
            peak: 0.0,
            eta: None,
            started_at: Instant::now(),
            finished_at: None,
            started_secs: 0,
            run_secs: None,
            history: Vec::new(),
            requested_name: requested,
            name_slot: Arc::new(Mutex::new(None)),
            context,
            is_video,
            started: false,
            sampled_bytes: 0,
            sampled_at: Instant::now(),
            history_at: Instant::now(),
            worker: None,
            resume: None,
        });
        self.pump();
        Ok(id)
    }

    fn start(&mut self, index: usize) {
        if self.jobs[index].started || self.jobs[index].status != Status::Queued {
            return;
        }
        let is_video = self.jobs[index].is_video;
        if is_video && find_tools().is_none() {
            let job = &mut self.jobs[index];
            job.status = Status::Failed;
            job.error = Some(INSTALL_HINT.to_string());
            return;
        }
        let is_torrent = self.jobs[index].is_torrent();
        let client = if is_video { None } else { self.client.clone() };
        if !is_video && !is_torrent && client.is_none() {
            let job = &mut self.jobs[index];
            job.status = Status::Failed;
            job.error = Some("The HTTP client isn't available.".to_string());
            return;
        }
        let job = &mut self.jobs[index];
        job.started = true;
        job.status = Status::Downloading;
        job.error = None;
        job.started_at = Instant::now();
        job.started_secs = now_secs();
        job.run_secs = None;
        job.sampled_at = Instant::now();
        // Bytes already on disk from an earlier run are not this run's speed.
        job.sampled_bytes = job.progress.bytes();
        job.speed = 0.0;
        job.peak = 0.0;
        job.eta = None;
        job.history.clear();
        job.history_at = Instant::now();

        let progress = job.progress.clone();
        let slot = job.name_slot.clone();
        let url = job.url.clone();
        let folder = job.folder.clone();
        let requested = job.requested_name.clone();
        let resume = job.resume.take();
        let marked = (folder.clone(), slot.clone(), progress.clone());
        let run: Box<dyn FnOnce() + Send> = if let Some(choice) = job.context.torrent.clone() {
            let torrent = TorrentJob {
                choice,
                folder,
                binds: job.binds.iter().copied().flatten().collect(),
                proxy: self.proxy.is_some(),
            };
            let limiter = self.limiter.clone();
            Box::new(move || torrent::supervisor(torrent, progress, slot, limiter))
        } else if is_video {
            // A video page has no byte map to carry on from; it fetches again.
            let video = VideoJob {
                url,
                folder,
                requested,
                proxy: self.proxy.clone(),
                limit: self.limiter.rate(),
                choice: job.context.video.clone(),
                old_format: job.context.format.clone(),
            };
            Box::new(move || video::supervisor(video, progress, slot))
        } else {
            let per_network = job.per_network;
            let binds = job.binds.clone();
            let proxy = self.proxy.clone();
            let context = job.context.clone();
            let limiter = self.limiter.clone();
            let client = client.expect("client checked above");
            Box::new(move || {
                supervisor(
                    client,
                    url,
                    folder,
                    requested,
                    per_network,
                    binds,
                    proxy,
                    context,
                    progress,
                    slot,
                    limiter,
                    resume,
                )
            })
        };
        job.worker = Some(thread::spawn(move || {
            run();
            let (folder, name, progress) = marked;
            mark_as_downloaded(&folder, &name, &progress);
        }));
    }

    /// Starts queued downloads while there is room under the concurrency limit.
    pub fn pump(&mut self) {
        if !self.allowed {
            return;
        }
        let mut active = self
            .jobs
            .iter()
            .filter(|job| job.status == Status::Downloading)
            .count();
        for index in 0..self.jobs.len() {
            if active >= self.max_concurrent {
                break;
            }
            if self.jobs[index].status == Status::Queued && !self.jobs[index].started {
                self.start(index);
                active += 1;
            }
        }
    }

    pub fn pause(&mut self, id: u64) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if job.status == Status::Downloading || job.status == Status::Queued {
                if job.is_video {
                    // yt-dlp cannot be paused midway, so stop it and start over on resume.
                    job.progress.cancel.store(true, Ordering::Relaxed);
                    job.progress = Arc::new(Progress::new());
                } else {
                    job.progress.pause.store(true, Ordering::Relaxed);
                }
                job.status = Status::Paused;
                job.speed = 0.0;
                job.eta = None;
            }
        }
    }

    pub fn resume(&mut self, id: u64) {
        let Some(index) = self.jobs.iter().position(|job| job.id == id) else {
            return;
        };
        if self.jobs[index].status != Status::Paused {
            return;
        }
        let video = self.jobs[index].is_video;
        if video {
            // The stopped run left no usable state, so queue it again.
            let job = &mut self.jobs[index];
            job.started = false;
            job.error = None;
            job.status = Status::Queued;
            job.sampled_at = Instant::now();
            job.sampled_bytes = 0;
            self.pump();
            return;
        }
        let job = &mut self.jobs[index];
        job.progress.pause.store(false, Ordering::Relaxed);
        if job.started {
            job.status = Status::Downloading;
            job.sampled_at = Instant::now();
            job.sampled_bytes = job.progress.bytes();
        } else {
            job.status = Status::Queued;
        }
        self.pump();
    }

    pub fn cancel(&mut self, id: u64) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if job.status.is_active() {
                job.progress.cancel.store(true, Ordering::Relaxed);
                job.progress.pause.store(false, Ordering::Relaxed);
                job.status = Status::Cancelled;
                job.speed = 0.0;
                job.eta = None;
                // Freeze the end time, so the summary tiles stop counting.
                job.finished_at = Some(now_secs());
                job.run_secs = Some(job.started_at.elapsed().as_secs_f64());
            }
        }
        self.pump();
    }

    pub fn pause_all(&mut self) {
        let ids: Vec<u64> = self
            .jobs
            .iter()
            .filter(|job| matches!(job.status, Status::Downloading | Status::Queued))
            .map(|job| job.id)
            .collect();
        for id in ids {
            self.pause(id);
        }
    }

    pub fn resume_all(&mut self) {
        let ids: Vec<u64> = self
            .jobs
            .iter()
            .filter(|job| job.status == Status::Paused)
            .map(|job| job.id)
            .collect();
        for id in ids {
            self.resume(id);
        }
    }

    pub fn retry(&mut self, id: u64) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.id == id) {
            if !matches!(job.status, Status::Failed | Status::Cancelled) {
                return;
            }
            job.progress = Arc::new(Progress::new());
            job.name_slot = Arc::new(Mutex::new(None));
            job.error = None;
            job.started = false;
            job.speed = 0.0;
            job.peak = 0.0;
            job.eta = None;
            job.finished_at = None;
            job.started_secs = 0;
            job.run_secs = None;
            job.history.clear();
            job.status = Status::Queued;
            job.file_name = job
                .requested_name
                .clone()
                .or_else(|| name_from_url(&job.url))
                .unwrap_or_else(|| "download".to_string());
            job.is_video = is_video_url(&job.url);
            if job.is_video {
                let title = job.requested_name.as_deref().unwrap_or("video");
                job.file_name = video::file_name(title, job.context.video.as_ref());
            }
            job.category = Category::of(&job.file_name);
        }
        self.pump();
    }

    /// Refresh statuses and speed samples. Call once per frame.
    pub fn tick(&mut self) -> Vec<Job> {
        let mut completed = Vec::new();
        for job in self.jobs.iter_mut() {
            let total = job.progress.total();
            let bytes = job.progress.bytes();

            let resolved = job.name_slot.lock().ok().and_then(|slot| slot.clone());
            if let Some(name) = resolved {
                if job.file_name != name {
                    job.category = Category::of(&name);
                    job.file_name = name;
                }
            }

            if job.status == Status::Downloading {
                let elapsed = job.sampled_at.elapsed().as_secs_f64();
                if elapsed >= 0.25 {
                    let delta = bytes.saturating_sub(job.sampled_bytes) as f64;
                    let sample = delta / elapsed;
                    // A quarter-second sample is noisy. A weighted average
                    // settles in about two seconds, which keeps the speed and
                    // the estimate still while still following a real change.
                    job.speed = if job.speed > 0.0 {
                        job.speed * 0.62 + sample * 0.38
                    } else {
                        sample
                    };
                    job.peak = job.peak.max(sample);
                    job.sampled_bytes = bytes;
                    job.sampled_at = Instant::now();
                    let counts = job.network_bytes();
                    if job.net_sampled.len() != counts.len() {
                        job.net_sampled = vec![0; counts.len()];
                    }
                    job.net_speed = counts
                        .iter()
                        .zip(job.net_sampled.iter())
                        .map(|(now, before)| now.saturating_sub(*before) as f64 / elapsed)
                        .collect();
                    job.net_sampled = counts;
                }
                // The estimate is averaged too, and only ever in seconds left:
                // recomputing it from the raw rate made it jump every frame.
                if total > 0 && job.speed > 1.0 && bytes < total {
                    let target = (total - bytes) as f64 / job.speed;
                    job.eta = Some(match job.eta {
                        Some(old) => old + (target - old) * 0.15,
                        None => target,
                    });
                } else {
                    job.eta = None;
                }
            } else {
                job.speed = 0.0;
                job.eta = None;
            }

            if job.status == Status::Downloading && job.history_at.elapsed().as_secs_f32() >= 1.0 {
                job.history.push(job.speed as f32);
                if job.history.len() > 90 {
                    job.history.remove(0);
                }
                job.history_at = Instant::now();
            }

            // The worker marks the file after its last byte, so its end is waited for:
            // nothing offers to open a file that has no mark yet.
            if job.progress.finished.load(Ordering::Acquire)
                && job.worker.as_ref().map_or(true, |worker| worker.is_finished())
                && matches!(job.status, Status::Downloading | Status::Paused)
            {
                job.status = match job.progress.outcome.lock().ok().and_then(|o| o.clone()) {
                    None => {
                        // Read again: the last bytes may have landed since `bytes` was.
                        if total == 0 || job.progress.bytes() >= total {
                            Status::Completed
                        } else {
                            Status::Failed
                        }
                    }
                    Some(Ok(())) => Status::Completed,
                    Some(Err(message)) => {
                        job.error = Some(message);
                        Status::Failed
                    }
                };
                let run_secs = job.started_at.elapsed().as_secs_f64();
                if job.status == Status::Failed && job.finished_at.is_none() {
                    job.finished_at = Some(now_secs());
                    job.run_secs = Some(run_secs);
                }
                if job.status == Status::Completed {
                    job.finished_at = Some(now_secs());
                    job.run_secs = Some(run_secs);
                    // A transfer shorter than the 0.25 s sampling window never
                    // records a live sample; the average is then the only honest
                    // peak, and it keeps the panel from reading "0 B/s" next to
                    // a real average speed.
                    job.peak = job.peak.max(job.average_speed());
                    completed.push(job.clone_for_history());
                }
                job.speed = 0.0;
                if let Some(handle) = job.worker.take() {
                    let _ = handle.join();
                }
            }
            job.check_missing();
        }
        // One sample a second for the whole queue, so the Speed page can draw
        // the same kind of history the row charts keep per download.
        if self.speed_history_at.elapsed().as_secs_f32() >= 1.0 {
            self.speed_history.push(self.total_speed() as f32);
            if self.speed_history.len() > 90 {
                self.speed_history.remove(0);
            }
            self.speed_history_at = Instant::now();
        }

        self.pump();
        completed
    }

    /// Seconds until everything running has finished, at the current rate.
    pub fn time_left(&self) -> Option<f64> {
        let speed = self.total_speed();
        if speed <= 1.0 {
            return None;
        }
        let mut remaining = 0u64;
        for job in self.jobs.iter().filter(|j| j.status == Status::Downloading) {
            let total = job.progress.total();
            if total > 0 {
                remaining += total.saturating_sub(job.progress.bytes());
            }
        }
        if remaining == 0 {
            None
        } else {
            Some(remaining as f64 / speed)
        }
    }

    pub fn total_speed(&self) -> f64 {
        // Folded from positive zero: `f64`'s `Sum` identity is `-0.0`, which an
        // idle queue would hand to the API and paint as a negative speed.
        self.jobs
            .iter()
            .filter(|j| j.status == Status::Downloading)
            .fold(0.0, |total, job| total + job.speed)
    }

    pub fn total_downloaded(&self) -> u64 {
        self.jobs.iter().map(|job| job.progress.bytes()).sum()
    }

    /// Bytes so far and bytes expected across everything still unfinished, for
    /// the taskbar button. A job whose size the server never gave is left out,
    /// since it would drag the total to something the bar cannot measure.
    pub fn batch_progress(&self) -> (u64, u64) {
        self.jobs
            .iter()
            .filter(|job| job.status.is_active() && job.progress.total() > 0)
            .fold((0, 0), |(done, total), job| {
                let size = job.progress.total();
                (done + job.progress.bytes().min(size), total + size)
            })
    }

    pub fn active_count(&self) -> usize {
        self.jobs.iter().filter(|j| j.status.is_active()).count()
    }

    pub fn downloading_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.status == Status::Downloading)
            .count()
    }

    pub fn queued_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.status == Status::Queued)
            .count()
    }

    pub fn completed_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| j.status == Status::Completed)
            .count()
    }

    pub fn clear_finished(&mut self) {
        self.jobs.iter().filter(|job| job.status.is_finished()).for_each(Job::clear_away);
        self.jobs.retain(|job| !job.status.is_finished());
    }

    pub fn remove(&mut self, id: u64) {
        if let Some(job) = self.jobs.iter().find(|j| j.id == id) {
            if job.status.is_active() {
                return;
            }
        }
        if let Some(position) = self.jobs.iter().position(|j| j.id == id) {
            self.jobs.remove(position).clear_away();
        }
    }

    /// Removes a finished job and deletes the file it wrote. Only that one: a job that
    /// never got as far as making a file may show the name of somebody else's.
    pub fn remove_with_file(&mut self, id: u64) {
        let path = self
            .jobs
            .iter()
            .find(|job| job.id == id)
            .filter(|job| !job.status.is_active())
            .and_then(|job| job.own_file())
            // Once the file was gone, a newer download may have taken its name.
            .filter(|path| {
                !self.jobs.iter().any(|job| job.id != id && job.own_file().as_ref() == Some(path))
            });
        let choice =
            self.jobs.iter().find(|job| job.id == id).and_then(|job| job.context.torrent.clone());
        match (path, choice) {
            (None, _) => {}
            (Some(path), None) => {
                let _ = std::fs::remove_file(path);
            }
            // A thread, as there can be many files.
            (Some(path), Some(choice)) => {
                thread::spawn(move || torrent::remove_made(&choice, &path));
            }
        }
        self.remove(id);
    }

    /// Compact JSON view of the queue, served by the local API.
    pub fn snapshot_json(&self) -> String {
        let jobs: Vec<serde_json::Value> = self
            .jobs
            .iter()
            .map(|job| {
                let total = job.progress.total();
                serde_json::json!({
                    "id": job.id,
                    "url": job.url,
                    "fileName": job.display_name(),
                    "category": job.category.label(),
                    "status": job.status.label().to_lowercase(),
                    "totalBytes": total,
                    "bytesDownloaded": job.progress.bytes(),
                    "speedBps": job.speed,
                    "connections": job.connections,
                    "perNetwork": job.per_network,
                    "networks": job.networks,
                    "folder": job.folder.to_string_lossy(),
                    "error": job.error,
                })
            })
            .collect();
        serde_json::json!({
            "app": "pookye",
            "api": 1,
            "version": super::VERSION,
            "averageSpeedBps": self.total_speed(),
            "active": self.active_count(),
            "queued": self.queued_count(),
            "jobs": jobs
        })
        .to_string()
    }

    /// Stops the programs that fetch videos and torrents, for when the app closes: they would go on
    /// without it. True while one still runs.
    pub fn stop_programs(&self) -> bool {
        let running = |job: &&Job| {
            (job.is_video || job.is_torrent()) && job.worker.as_ref().is_some_and(|worker| !worker.is_finished())
        };
        let mut any = false;
        for job in self.jobs.iter().filter(running) {
            job.progress.cancel.store(true, Ordering::Relaxed);
            any = true;
        }
        any
    }

    /// Whether anything would be lost by closing now.
    pub fn has_unfinished(&self) -> bool {
        self.jobs.iter().any(|job| job.status.is_active())
    }

    /// Writes the unfinished jobs, with their byte maps, beside the settings.
    /// Called a few times a second while anything is active, so even a crash or
    /// a kill leaves a queue that can be picked up again.
    pub fn save_queue(&self) {
        let jobs: Vec<SavedJob> = self
            .jobs
            .iter()
            .filter(|job| job.status.is_active())
            .map(Job::saved)
            .collect();
        resume::save(jobs);
    }

    /// Rebuilds the queue the last run left behind. Job ids are kept, so a row
    /// the interface remembers still points at the same download. Downloads that
    /// were running come back queued and start on the first frame; ones the user
    /// had paused stay paused. A video has no byte map, so it starts over.
    pub fn restore_queue(&mut self) {
        let saved = resume::load();
        let mut highest = 0u64;
        for saved in saved {
            highest = highest.max(saved.id);
            if let Some(job) = restore_job(saved) {
                self.jobs.push(job);
            }
        }
        if highest >= self.next_id {
            self.next_id = highest + 1;
        }
        let torrents: Vec<_> =
            self.jobs.iter().filter_map(|job| job.context.torrent.as_ref()).collect();
        torrent::forget_all_but(&torrents);
    }
}

/// Rebuilds one job from the queue file. The progress counters start at the
/// bytes already on disk, so the row shows the real percentage before the
/// supervisor has re-probed the link.
fn restore_job(saved: SavedJob) -> Option<Job> {
    let folder = PathBuf::from(saved.folder.trim());
    if folder.as_os_str().is_empty() || saved.file_name.trim().is_empty() {
        return None;
    }
    let binds: Vec<Option<std::net::IpAddr>> = saved
        .binds
        .iter()
        .map(|bind| bind.as_deref().and_then(|text| text.parse().ok()))
        .collect();
    let lanes = binds.len().max(1);
    let per_network = saved.per_network.clamp(1, 32);
    let connections = total_streams(per_network, lanes);
    let networks = if saved.networks.len() == lanes {
        saved.networks.clone()
    } else {
        vec![String::from("Default route"); lanes]
    };
    let file_name = saved.file_name;
    let segments: Vec<SegmentPlan> = saved.segments.iter().map(|s| s.plan(lanes)).collect();
    let carried: u64 = segments.iter().map(|segment| segment.done).sum();
    // A job has ranges only once it has made its file.
    let owned = !segments.is_empty() && is_partial_file(&folder.join(&file_name), saved.total);
    let name_slot = Arc::new(Mutex::new(owned.then(|| file_name.clone())));

    let resume = (!saved.is_video && saved.total > 0 && saved.ranges && !segments.is_empty()).then(
        || ResumePlan {
            name: file_name.clone(),
            total: saved.total,
            segments: segments.clone(),
        },
    );

    let progress = Arc::new(Progress::new());
    progress.total.store(saved.total, Ordering::Relaxed);
    progress.bytes.store(carried, Ordering::Relaxed);
    progress.ranges.store(saved.ranges, Ordering::Relaxed);
    if let Ok(mut slot) = progress.segments.lock() {
        *slot = segments
            .iter()
            .map(|plan| Arc::new(Segment::from_plan(plan)))
            .collect();
    }

    let paused = saved.paused;
    Some(Job {
        id: saved.id,
        url: saved.url,
        category: Category::of(&file_name),
        file_name,
        folder,
        connections,
        per_network,
        networks,
        binds,
        net_sampled: Vec::new(),
        net_speed: Vec::new(),
        status: if paused {
            Status::Paused
        } else {
            Status::Queued
        },
        error: None,
        missing: false,
        missing_at: Instant::now(),
        progress,
        speed: 0.0,
        peak: 0.0,
        eta: None,
        started_at: Instant::now(),
        finished_at: None,
        started_secs: 0,
        run_secs: None,
        history: Vec::new(),
        requested_name: saved.requested_name,
        name_slot,
        context: saved.context.to_context(),
        is_video: saved.is_video,
        started: false,
        sampled_bytes: 0,
        sampled_at: Instant::now(),
        history_at: Instant::now(),
        worker: None,
        resume,
    })
}

impl Job {
    /// The job as the queue file holds it: its link and destination, and the
    /// byte map its workers have filled in so far.
    fn saved(&self) -> SavedJob {
        SavedJob {
            id: self.id,
            url: self.url.clone(),
            file_name: self.display_name(),
            folder: self.folder.to_string_lossy().to_string(),
            per_network: self.per_network,
            binds: self
                .binds
                .iter()
                .map(|bind| bind.map(|ip| ip.to_string()))
                .collect(),
            networks: self.networks.clone(),
            requested_name: self.requested_name.clone(),
            is_video: self.is_video,
            paused: self.status == Status::Paused,
            total: self.progress.total(),
            ranges: self.progress.ranges.load(Ordering::Relaxed),
            segments: self
                .progress
                .plans()
                .iter()
                .map(SavedSegment::from_plan)
                .collect(),
            context: SavedContext::from(&self.context),
        }
    }

    fn clone_for_history(&self) -> Job {
        Job {
            id: self.id,
            url: self.url.clone(),
            file_name: self.file_name.clone(),
            folder: self.folder.clone(),
            category: self.category,
            connections: self.connections,
            per_network: self.per_network,
            networks: self.networks.clone(),
            binds: self.binds.clone(),
            net_sampled: Vec::new(),
            net_speed: Vec::new(),
            status: self.status,
            error: self.error.clone(),
            missing: self.missing,
            missing_at: Instant::now(),
            progress: self.progress.clone(),
            speed: 0.0,
            peak: self.peak,
            eta: None,
            started_at: self.started_at,
            finished_at: self.finished_at,
            started_secs: self.started_secs,
            run_secs: self.run_secs,
            history: self.history.clone(),
            requested_name: self.requested_name.clone(),
            name_slot: self.name_slot.clone(),
            context: self.context.clone(),
            is_video: self.is_video,
            started: self.started,
            sampled_bytes: 0,
            sampled_at: Instant::now(),
            history_at: Instant::now(),
            worker: None,
            resume: None,
        }
    }

    /// Whether a completed download's file has gone from its folder. The disk is
    /// only touched every second and a half, not once per frame per row.
    pub fn check_missing(&mut self) {
        if self.status != Status::Completed {
            self.missing = false;
            return;
        }
        if self.missing_at.elapsed().as_secs_f32() < 1.5 {
            return;
        }
        self.missing_at = Instant::now();
        self.missing = !self.path().exists();
    }

    /// Bytes written so far by each network's ranges, in network order.
    pub fn network_bytes(&self) -> Vec<u64> {
        let lanes = self.binds.len().max(1);
        let mut bytes = vec![0u64; lanes];
        if let Ok(segments) = self.progress.segments.lock() {
            for segment in segments.iter() {
                let lane = segment.network.load(Ordering::Relaxed).min(lanes - 1);
                bytes[lane] += segment.done.load(Ordering::Relaxed);
            }
        }
        bytes
    }

    /// How long the transfer ran, in seconds.
    ///
    /// A cancelled or failed job has no `finished_at`, but still ran for a while,
    /// so the wall clock since it started is used for those too rather than zero.
    pub fn elapsed_secs(&self) -> f64 {
        if let Some(secs) = self.run_secs {
            return secs;
        }
        if let Some(finished) = self.finished_at {
            if self.started_secs > 0 && finished >= self.started_secs {
                return (finished - self.started_secs) as f64;
            }
        }
        if self.started && self.started_secs > 0 {
            let now = now_secs();
            if now > self.started_secs {
                return (now - self.started_secs) as f64;
            }
            return self.started_at.elapsed().as_secs_f64();
        }
        0.0
    }

    /// Bytes per second averaged over the whole transfer, not the last sample.
    pub fn average_speed(&self) -> f64 {
        let elapsed = self.elapsed_secs();
        if elapsed < 0.2 {
            return 0.0;
        }
        self.progress.bytes() as f64 / elapsed
    }

    /// The name the file actually got on disk, once the supervisor knows it.
    pub fn display_name(&self) -> String {
        self.name_slot
            .lock()
            .ok()
            .and_then(|slot| slot.clone())
            .unwrap_or_else(|| self.file_name.clone())
    }

    /// The file this job made. The slot is filled once there is one, except for a
    /// video: that has its title early, and its file only when it completes.
    fn own_file(&self) -> Option<PathBuf> {
        if self.is_video && self.status != Status::Completed {
            return None;
        }
        if let Some(torrent) = self.context.torrent.as_ref().filter(|_| self.status != Status::Completed) {
            return torrent::leftovers(torrent, &self.folder);
        }
        let name = self.name_slot.lock().ok()?.clone()?;
        Some(self.folder.join(name))
    }

    /// Removes the hidden work folder of a torrent that will not be finished: without a
    /// row nothing points to it any more.
    fn clear_away(&self) {
        if self.status == Status::Completed {
            return;
        }
        if let (Some(torrent), Some(path)) = (self.context.torrent.clone(), self.own_file()) {
            thread::spawn(move || torrent::remove_made(&torrent, &path));
        }
    }

    pub fn path(&self) -> PathBuf {
        self.folder.join(self.display_name())
    }

    pub fn percent(&self) -> Option<f32> {
        let total = self.progress.total();
        if total == 0 {
            return None;
        }
        let bytes = self.progress.bytes();
        Some((bytes.min(total) as f32 / total as f32).clamp(0.0, 1.0))
    }

    pub fn seconds_left(&self) -> Option<f64> {
        if let Some(eta) = self.eta {
            return Some(eta);
        }
        let total = self.progress.total();
        let bytes = self.progress.bytes();
        if total == 0 || self.speed <= 1.0 || bytes >= total {
            return None;
        }
        Some((total - bytes) as f64 / self.speed)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::engine::testsite::{sample, site, Reply};

    fn until(manager: &mut Manager, id: u64, ready: impl Fn(&Job) -> bool) {
        for _ in 0..500 {
            manager.tick();
            if manager.jobs.iter().any(|job| job.id == id && ready(job)) {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("job {id} never got there");
    }

    fn folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("pookye-test-{}-{name}", std::process::id()))
    }

    #[test]
    fn deleting_a_download_stopped_early_spares_the_next_one() {
        let folder = folder("spares-next");
        let site = site(sample(300_000), |_| f64::INFINITY, |ask| {
            if ask.hit == 0 {
                thread::sleep(Duration::from_millis(300));
            }
            Reply::Part
        });
        let mut manager = Manager::new(3, 0);
        let add = |manager: &mut Manager| {
            manager.add(site.url.clone(), None, &folder, 1, RequestContext::default()).unwrap()
        };
        let stopped = add(&mut manager);
        thread::sleep(Duration::from_millis(100));
        manager.cancel(stopped);
        until(&mut manager, stopped, |job| job.progress.finished.load(Ordering::Relaxed));
        let next = add(&mut manager);
        until(&mut manager, next, |job| job.status == Status::Completed);
        manager.remove_with_file(stopped);
        assert!(folder.join("file.bin").exists());
        assert_eq!(manager.jobs.len(), 1);
        // The one that made the file still takes it along.
        manager.remove_with_file(next);
        assert!(!folder.join("file.bin").exists());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn deleting_a_failed_link_spares_a_file_that_was_there() {
        let folder = folder("spares-own");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("file.bin"), "mine").unwrap();
        let site = site(Vec::new(), |_| f64::INFINITY, |_| Reply::Refuse(404));
        let mut manager = Manager::new(3, 0);
        let id =
            manager.add(site.url.clone(), None, &folder, 1, RequestContext::default()).unwrap();
        until(&mut manager, id, |job| job.status == Status::Failed);
        manager.remove_with_file(id);
        assert!(folder.join("file.bin").exists());
        assert!(manager.jobs.is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn deleting_a_restored_download_takes_only_its_own_partial_file() {
        let folder = folder("restored-row");
        std::fs::create_dir_all(&folder).unwrap();
        let restored = |segments: &str| {
            let folder = serde_json::to_string(&folder).unwrap();
            let text = format!(
                r#"{{"url":"http://h/part.bin","file_name":"part.bin","folder":{folder},
                    "paused":true,"total":1000,"ranges":true,"segments":[{segments}]}}"#
            );
            restore_job(serde_json::from_str(&text).unwrap()).unwrap()
        };
        let mut manager = Manager::new(1, 0);
        let mut deletes = |segments: &str, length: usize| {
            std::fs::write(folder.join("part.bin"), vec![0; length]).unwrap();
            manager.jobs = vec![restored(segments)];
            manager.cancel(0);
            manager.remove_with_file(0);
            !folder.join("part.bin").exists()
        };
        let half = r#"{"start":0,"end":999,"done":500}"#;
        assert!(deletes(half, 1000));
        // Never started, so the file is not its own; then one of another length.
        assert!(!deletes("", 1000));
        assert!(!deletes(half, 4));
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn only_a_video_that_was_paused_comes_back_paused() {
        for (paused, status) in [(true, Status::Paused), (false, Status::Queued)] {
            let text = format!(
                r#"{{"url":"https://youtu.be/abc","file_name":"video.mp4","folder":"/tmp","is_video":true,"paused":{paused}}}"#
            );
            let job = restore_job(serde_json::from_str(&text).unwrap()).unwrap();
            assert_eq!(job.status, status);
            assert_eq!(job.saved().paused, paused);
        }
    }

    #[test]
    fn a_failed_video_leaves_the_file_of_that_name_alone() {
        let folder = folder("video-row");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Title.mp4"), "mine").unwrap();
        let mut manager = Manager::new(1, 0);
        manager.set_allowed(false);
        let url = "http://127.0.0.1:9/video".to_string();
        let id = manager.add(url, None, &folder, 1, RequestContext::default()).unwrap();
        // The title is known before any file is made.
        *manager.jobs[0].name_slot.lock().unwrap() = Some("Title.mp4".to_string());
        manager.jobs[0].is_video = true;
        manager.jobs[0].status = Status::Failed;
        manager.remove_with_file(id);
        assert!(folder.join("Title.mp4").exists());
        assert!(manager.jobs.is_empty());
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn the_mark_names_the_internet_zone() {
        assert_eq!(WEB_MARK, "[ZoneTransfer]\r\nZoneId=3\r\n");
    }

    #[test]
    fn a_job_is_complete_only_once_its_worker_has_ended() {
        let mut manager = Manager::new(1, 0);
        manager.set_allowed(false);
        let url = "http://127.0.0.1:9/file.exe".to_string();
        let folder = std::env::temp_dir();
        manager.add(url, None, &folder, 1, RequestContext::default()).unwrap();
        let job = &mut manager.jobs[0];
        job.status = Status::Downloading;
        job.progress.finished.store(true, Ordering::Relaxed);
        let (end, ended) = std::sync::mpsc::channel::<()>();
        job.worker = Some(thread::spawn(move || {
            let _ = ended.recv_timeout(Duration::from_secs(2));
        }));
        assert!(manager.tick().is_empty());
        assert_eq!(manager.jobs[0].status, Status::Downloading);

        end.send(()).unwrap();
        for _ in 0..200 {
            if !manager.tick().is_empty() {
                assert_eq!(manager.jobs[0].status, Status::Completed);
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("the job never completed");
    }
}
