//! Application state: settings, the job manager, selection and the frame loop.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Margin};

use crate::dialog::ProbeForm;
use crate::engine::convert::{Conversion, Converter, Format, Programs, Quality, State};
use crate::engine::tools::{self, Tool};
use crate::engine::torrent::is_magnet;
use crate::engine::{self, Manager, Status};
use crate::handover::{is_torrent_file, Opened};
use crate::ui::torrent;
use crate::update::Updates;
use crate::{api, brand, dialog, pages, store};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Page {
    Downloads,
    Convert,
    Speed,
    Networks,
    Games,
    Schedule,
    Settings,
    About,
}

/// What a chosen file or folder is for.
enum Picking {
    FileToConvert,
    DownloadFolder,
    /// Only for the download in the New download sheet.
    SheetFolder,
}

/// The sidebar's list filters, matching the original's four tabs.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    All,
    Active,
    Finished,
    Failed,
}

impl Filter {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Filter::All => "All",
            Filter::Active => "Active",
            Filter::Finished => "Finished",
            Filter::Failed => "Failed",
        }
    }

    pub(crate) fn holds(self, status: Status) -> bool {
        match self {
            Filter::All => true,
            Filter::Active => matches!(
                status,
                Status::Queued | Status::Downloading | Status::Paused
            ),
            Filter::Finished => status == Status::Completed,
            Filter::Failed => matches!(status, Status::Failed | Status::Cancelled),
        }
    }
}

pub(crate) struct App {
    pub(crate) manager: Manager,
    pub(crate) settings: store::Settings,
    pub(crate) bridge: Arc<api::Bridge>,
    pub(crate) logo: Option<egui::TextureHandle>,
    pub(crate) page: Page,
    pub(crate) url_input: String,
    pub(crate) search: String,
    pub(crate) filter: Filter,
    pub(crate) selected: HashSet<u64>,
    /// Rows whose detail panel is open.
    pub(crate) expanded: HashSet<u64>,
    pub(crate) show_add: bool,
    pub(crate) add: ProbeForm,
    pub(crate) notice: Option<(String, bool, Instant)>,
    pub(crate) dirty: bool,
    saved_at: Instant,
    /// When the unfinished queue was last written, so a kill still resumes.
    queue_saved_at: Instant,
    /// The saved queue still lists something.
    queue_on_disk: bool,
    pub(crate) clipboard: Option<arboard::Clipboard>,
    clipboard_checked: Instant,
    last_clipboard: String,
    /// The notification-area icon, present while the window may close to it.
    pub(crate) tray: Option<crate::tray::Tray>,
    /// True while only the tray icon is visible; downloads keep running.
    pub(crate) hidden: bool,
    /// The OS window, parked off-screen while hidden.
    pub(crate) window: Option<crate::tray::AppWindow>,
    parked_at: Option<(i32, i32)>,
    /// Set when the tray asked to quit, so the close request is not caught.
    quitting: bool,
    /// An edge drag that is resizing the window right now.
    pub(crate) resizing: Option<crate::ui::shell::resize::Resize>,
    /// True while the window fills the monitor's work area.
    pub(crate) maximized: bool,
    /// Whether the window held the keyboard on the previous frame.
    focused: bool,
    /// Where to put the window back when it is restored.
    restore_geometry: Option<(egui::Vec2, egui::Pos2)>,
    /// The machine's usable networks, shown in the sidebar and the add sheet.
    pub(crate) adapters: Vec<engine::Adapter>,
    /// The whole batch on the taskbar button.
    taskbar: crate::taskbar::TaskbarProgress,
    taskbar_at: Instant,
    /// The card shown above the tray when a download ends out of sight.
    pub(crate) notifier: crate::notify::Notifier,
    /// Jobs already announced as failed, so one failure is not repeated.
    failed_seen: HashSet<u64>,
    /// The machine's own network throughput, read from the adapter counters.
    net: crate::netstat::NetStat,
    /// Bytes per second in, over every adapter.
    pub(crate) system_down: f64,
    /// Bytes per second out, over every adapter.
    pub(crate) system_up: f64,
    /// One sample a second in each direction, for the Speed page chart.
    pub(crate) net_down: Vec<f32>,
    pub(crate) net_up: Vec<f32>,
    net_history_at: Instant,
    /// The small New download card, and where it was opened.
    pub(crate) show_quick: bool,
    pub(crate) quick_pos: Option<egui::Pos2>,
    pub(crate) quick_fresh: bool,
    /// The video window, and the links that arrived while it was open.
    pub(crate) video: Option<crate::ui::video::VideoWindow>,
    pub(crate) video_waiting: Vec<(String, engine::RequestContext)>,
    /// Past downloads whose file is not in its folder any more.
    pub(crate) gone: HashSet<PathBuf>,
    gone_rx: Option<Receiver<HashSet<PathBuf>>>,
    gone_at: Option<Instant>,
    /// The install that is running, or the one that failed last.
    pub(crate) installing: Option<Arc<engine::tools::Installing>>,
    /// The one started on the Settings page, which keeps the rest of its state.
    pub(crate) installing_tool: Option<Arc<engine::tools::Installing>>,
    converter: Converter,
    /// This session's conversions, newest first.
    pub(crate) conversions: Vec<Arc<Conversion>>,
    /// Conversions whose end was already announced.
    announced: HashSet<u64>,
    /// The Convert panel, while it is open.
    pub(crate) convert: Option<crate::ui::convert::Form>,
    /// The Windows dialog that is open, and what its answer is for.
    picking: Option<(Picking, Receiver<Option<PathBuf>>)>,
    pub(crate) updates: Updates,
    pub(crate) torrents: torrent::Torrents,
    /// Links and torrent files from outside, each waiting for its window.
    pub(crate) opened: Vec<Opened>,
}

impl App {
    pub(crate) fn new(
        cc: &eframe::CreationContext<'_>,
        settings: store::Settings,
        bridge: Arc<api::Bridge>,
    ) -> Self {
        brand::apply_theme(&cc.egui_ctx);
        let logo = brand::load_logo(&cc.egui_ctx);
        let mut manager = Manager::new(settings.max_concurrent, settings.effective_rate() / 1024);
        manager.set_proxy(settings.active_proxy().filter(|proxy| {
            crate::engine::proxy_is_valid(proxy).is_ok()
        }));
        // Downloads the last run left unfinished come back where they stopped.
        manager.restore_queue();
        let clipboard = if settings.clipboard {
            arboard::Clipboard::new().ok()
        } else {
            None
        };
        let tray = if settings.close_to_tray {
            crate::tray::Tray::new()
        } else {
            None
        };
        if settings.open_torrents {
            // The program may be somewhere else since the switch was turned on.
            std::thread::spawn(|| crate::handover::register(true));
        }
        let window = crate::tray::AppWindow::find();
        let adapters = engine::adapters::list();
        Self {
            manager,
            add: ProbeForm::new(&settings, &adapters),
            settings,
            bridge,
            logo,
            page: Page::Downloads,
            url_input: String::new(),
            search: String::new(),
            filter: Filter::All,
            selected: HashSet::new(),
            expanded: HashSet::new(),
            show_add: false,
            notice: None,
            dirty: false,
            saved_at: Instant::now(),
            queue_saved_at: Instant::now(),
            queue_on_disk: true,
            clipboard,
            clipboard_checked: Instant::now(),
            last_clipboard: String::new(),
            tray,
            hidden: false,
            window,
            parked_at: None,
            quitting: false,
            resizing: None,
            maximized: false,
            focused: true,
            restore_geometry: None,
            adapters,
            taskbar: crate::taskbar::TaskbarProgress::new(),
            taskbar_at: Instant::now(),
            notifier: crate::notify::Notifier::new(),
            failed_seen: HashSet::new(),
            net: crate::netstat::NetStat::new(),
            system_down: 0.0,
            system_up: 0.0,
            net_down: Vec::new(),
            net_up: Vec::new(),
            net_history_at: Instant::now(),
            show_quick: false,
            quick_pos: None,
            quick_fresh: false,
            video: None,
            video_waiting: Vec::new(),
            gone: HashSet::new(),
            gone_rx: None,
            gone_at: None,
            installing: None,
            installing_tool: None,
            converter: Converter::new(),
            conversions: Vec::new(),
            announced: HashSet::new(),
            convert: None,
            picking: None,
            updates: Updates::new(),
            torrents: torrent::Torrents::default(),
            opened: Vec::new(),
        }
    }

    /// Whether new downloads may use this adapter.
    pub(crate) fn adapter_enabled(&self, adapter: &engine::Adapter) -> bool {
        let ip = adapter.ip.to_string();
        !self.settings.networks_off.iter().any(|off| off == &ip)
    }

    /// Leaves an adapter out of future downloads, or puts it back.
    pub(crate) fn toggle_adapter(&mut self, adapter: &engine::Adapter) {
        let ip = adapter.ip.to_string();
        match self.settings.networks_off.iter().position(|off| off == &ip) {
            Some(index) => {
                self.settings.networks_off.remove(index);
            }
            None => self.settings.networks_off.push(ip),
        }
        self.dirty = true;
    }

    /// The networks a new download may spread over. Until the user leaves an
    /// adapter out there is no pin, and the default route carries the download.
    pub(crate) fn network_binds(&self) -> (Vec<Option<std::net::IpAddr>>, Vec<String>) {
        if self.settings.networks_off.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let mut binds = Vec::new();
        let mut labels = Vec::new();
        for adapter in &self.adapters {
            if self.adapter_enabled(adapter) {
                binds.push(Some(std::net::IpAddr::V4(adapter.ip)));
                labels.push(adapter.label());
            }
        }
        (binds, labels)
    }

    /// One colour per network of this job, the same ones the sidebar's dots have.
    pub(crate) fn network_colours(&self, job: &engine::Job) -> Vec<Color32> {
        job.networks
            .iter()
            .enumerate()
            .map(|(lane, name)| {
                brand::network(engine::adapters::place(&self.adapters, name, lane))
            })
            .collect()
    }

    /// Live speed carried by one network, across every running download.
    pub(crate) fn network_speed(&self, adapter: &engine::Adapter) -> f64 {
        let label = adapter.label();
        self.manager
            .jobs
            .iter()
            .fold(0.0, |total, job| match job.networks.iter().position(|n| *n == label) {
                Some(lane) => total + job.net_speed.get(lane).copied().unwrap_or(0.0),
                None => total,
            })
    }

    /// Maximizes to the monitor work area by hand: a native maximize of a
    /// frameless window keeps the framed client size and leaves a dead band.
    pub(crate) fn toggle_maximize(&mut self, ctx: &egui::Context) {
        if self.maximized {
            if let Some((size, position)) = self.restore_geometry.take() {
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(position));
            }
            self.maximized = false;
            return;
        }
        let Some(window) = self.window.as_ref() else {
            return;
        };
        let Some((x, y, width, height)) = window.work_area() else {
            return;
        };
        let size = ctx.screen_rect().size();
        let position = ctx
            .input(|input| input.viewport().outer_rect)
            .map_or(egui::Pos2::ZERO, |rect| rect.min);
        self.restore_geometry = Some((size, position));
        self.maximized = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
            width as f32,
            height as f32,
        )));
        ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(egui::pos2(
            x as f32, y as f32,
        )));
    }

    pub(crate) fn notify(&mut self, message: impl Into<String>, bad: bool) {
        self.notice = Some((message.into(), bad, Instant::now()));
    }

    pub(crate) fn go(&mut self, page: Page) {
        self.page = page;
    }

    /// Creates or drops the tray icon to match the setting.
    pub(crate) fn sync_tray(&mut self) {
        if self.settings.close_to_tray {
            if self.tray.is_none() {
                self.tray = crate::tray::Tray::new();
                if self.tray.is_none() {
                    self.notify("The tray icon could not be created here.", true);
                }
            }
        } else {
            self.tray = None;
        }
    }

    /// A close hides the window when the setting asks for the tray.
    fn handle_close(&mut self, ctx: &egui::Context) {
        if self.quitting || !self.settings.close_to_tray {
            return;
        }
        if !ctx.input(|input| input.viewport().close_requested()) {
            return;
        }
        self.sync_tray();
        if self.tray.is_none() {
            // Without an icon there would be no way back, so let it close.
            return;
        }
        if self.window.is_none() {
            self.window = crate::tray::AppWindow::find();
        }
        let Some(window) = self.window.as_ref() else {
            self.notify("This window couldn't be tucked away.", true);
            return;
        };
        ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        // Parked, not hidden: a hidden winit window stops drawing, and the
        // frame that draws is also the frame that pumps the queue.
        self.parked_at = window.park();
        self.hidden = true;
    }

    /// Answers the tray icon, a clicked notification or a second copy: show the
    /// window again, or leave for good.
    fn handle_tray(&mut self, ctx: &egui::Context) {
        match crate::tray::poll() {
            Some(crate::tray::TrayEvent::Show) => self.come_forward(ctx),
            Some(crate::tray::TrayEvent::Quit) => self.quit(ctx),
            None => {}
        }
    }

    /// Closes the app, also when a close would go to the tray.
    fn quit(&mut self, ctx: &egui::Context) {
        self.quitting = true;
        ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// What closing the app now would interrupt.
    pub(crate) fn busy(&self) -> bool {
        self.manager.downloading_count() > 0 || self.converting() > 0 || self.fetching_tools()
    }

    fn fetching_tools(&self) -> bool {
        let running = |install: &Arc<engine::tools::Installing>| install.result().is_none();
        self.installing.iter().chain(&self.installing_tool).any(running)
    }

    /// Closes the app and has the downloaded update installed.
    pub(crate) fn install_update(&mut self, ctx: &egui::Context) {
        if self.updates.install_on_exit() {
            self.quit(ctx);
        }
    }

    fn poll_updates(&mut self, ctx: &egui::Context) {
        if self.settings.check_updates {
            self.updates.check_daily(self.settings.active_proxy());
        }
        // The person asked for the update, so only running work makes it ask again.
        if self.updates.just_arrived() && !self.busy() {
            self.install_update(ctx);
        }
    }

    fn come_forward(&mut self, ctx: &egui::Context) {
        let was_hidden = std::mem::take(&mut self.hidden);
        if self.window.is_none() {
            self.window = crate::tray::AppWindow::find();
        }
        match self.window.as_ref() {
            Some(window) if was_hidden => window.restore(self.parked_at.take()),
            // Still on the desktop: raised where it is, not moved.
            Some(window) => window.come_forward(),
            None => {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            }
        }
    }

    pub(crate) fn apply_limits(&mut self) {
        self.manager
            .set_speed_limit(self.settings.effective_rate() / 1024);
        self.manager.set_max_concurrent(self.settings.max_concurrent);
        let proxy = self.settings.active_proxy().filter(|proxy| {
            crate::engine::proxy_is_valid(proxy).is_ok()
        });
        self.manager.set_proxy(proxy);
        self.dirty = true;
    }

    pub(crate) fn count_of(&self, filter: Filter) -> usize {
        self.manager
            .jobs
            .iter()
            .filter(|job| filter.holds(job.status))
            .count()
            + if filter.holds(Status::Completed) {
                store::past(&self.settings.history, &self.manager.jobs, "").len()
            } else {
                0
            }
    }

    /// The past downloads this filter and search show, as positions in the history.
    pub(crate) fn past_rows(&self) -> Vec<usize> {
        if !self.filter.holds(Status::Completed) {
            return Vec::new();
        }
        let needle = self.search.trim().to_lowercase();
        store::past(&self.settings.history, &self.manager.jobs, &needle)
    }

    /// Fetches a past download once more, into the folder it was in.
    pub(crate) fn download_again(&mut self, entry: store::HistoryEntry) {
        if entry.url.ends_with(".torrent") && is_torrent_file(std::path::Path::new(&entry.url)) {
            torrent::open(self, torrent::Source::File(PathBuf::from(entry.url)));
            return;
        }
        // These go the way of a pasted link, which asks what to take.
        if engine::is_video_url(&entry.url) || is_magnet(&entry.url) {
            let typed = std::mem::replace(&mut self.url_input, entry.url);
            self.start_pasted();
            self.url_input = typed;
            return;
        }
        let (binds, labels) = self.network_binds();
        let context = engine::RequestContext {
            referer: entry.referer,
            user_agent: entry.user_agent,
            ..Default::default()
        };
        match self.manager.add_bound(
            entry.url,
            Some(entry.file_name),
            &PathBuf::from(entry.folder),
            self.settings.connections,
            binds,
            labels,
            context,
        ) {
            Ok(_) => self.notify("Added to the queue.", false),
            Err(message) => self.notify(message, true),
        }
    }

    /// Looks up which past downloads are gone, on a thread of its own: a folder
    /// can be on a disk that sleeps or a share that is away.
    fn poll_gone(&mut self) {
        if let Some(rx) = &self.gone_rx {
            match rx.try_recv() {
                Ok(gone) => self.gone = gone,
                Err(TryRecvError::Empty) => return,
                Err(TryRecvError::Disconnected) => {}
            }
            self.gone_rx = None;
            self.gone_at = Some(Instant::now());
        }
        if self.page != Page::Downloads
            || self.settings.history.is_empty()
            || self.gone_at.is_some_and(|at| at.elapsed() < Duration::from_secs(2))
        {
            return;
        }
        let paths: Vec<PathBuf> = self.settings.history.iter().map(|e| e.path()).collect();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(paths.into_iter().filter(|path| !path.exists()).collect());
        });
        self.gone_rx = Some(rx);
    }

    fn start_download(&mut self, url: String, name: Option<String>) -> bool {
        let folder = PathBuf::from(self.settings.folder.trim());
        let (binds, labels) = self.network_binds();
        match self.manager.add_bound(
            url,
            name,
            &folder,
            self.settings.connections,
            binds,
            labels,
            engine::RequestContext::default(),
        ) {
            Ok(_) => {
                self.notify("Added to the queue.", false);
                true
            }
            Err(message) => {
                self.notify(message, true);
                false
            }
        }
    }

    pub(crate) fn start_pasted(&mut self) {
        let url = self.url_input.trim().to_string();
        if url.is_empty() {
            self.notify("Paste a link to a file first.", true);
            return;
        }
        if is_magnet(&url) {
            torrent::open(self, torrent::Source::Magnet(url));
            self.url_input.clear();
            return;
        }
        // A video page is not one file: what to take from it is chosen first,
        // rather than queueing whatever the site defaults to.
        if engine::is_video_url(&url) {
            self.open_video(url, engine::RequestContext::default());
            self.url_input.clear();
            return;
        }
        if self.start_download(url, None) {
            self.url_input.clear();
        }
    }

    pub(crate) fn open_add(&mut self) {
        self.adapters = engine::adapters::list();
        self.add = ProbeForm::new(&self.settings, &self.adapters);
        self.show_add = true;
    }

    /// Opens the small paste card at the pointer, or in the middle of the window
    /// when the keyboard asked for it (Ctrl+N).
    pub(crate) fn open_quick(&mut self, ctx: &egui::Context) {
        let pointer = ctx.input(|input| input.pointer.hover_pos());
        self.quick_pos = pointer.map(|point| point + egui::vec2(-90.0, 24.0));
        self.quick_fresh = true;
        self.show_quick = true;
    }

    pub(crate) fn check_link(&mut self) {
        let url = self.add.url.trim().to_string();
        // The sheet is for files; a video goes on in its own window.
        if engine::is_video_url(&url) {
            self.show_add = false;
            self.open_video(url, engine::RequestContext::default());
            if let Some(video) = &mut self.video {
                video.folder = self.add.folder.clone();
            }
            return;
        }
        if self.add.checking {
            return;
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            self.add.error =
                Some("That isn't a web link. Links start with http:// or https://.".to_string());
            return;
        }
        let proxy = self.settings.active_proxy();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(engine::probe(&url, proxy.as_deref()));
        });
        self.add.checking = true;
        self.add.rx = Some(rx);
        self.add.error = None;
        self.add.info = None;
    }

    fn poll_probe(&mut self) {
        let Some(rx) = &self.add.rx else { return };
        match rx.try_recv() {
            Ok(result) => {
                self.add.checking = false;
                self.add.rx = None;
                match result {
                    Ok(info) => {
                        if self.add.name.trim().is_empty() {
                            if let Some(name) = &info.suggested {
                                self.add.name = name.clone();
                            }
                        }
                        self.add.info = Some(info);
                        self.add.error = None;
                    }
                    Err(message) => self.add.error = Some(message),
                }
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.add.checking = false;
                self.add.rx = None;
            }
        }
    }

    fn poll_clipboard(&mut self) {
        if !self.settings.clipboard || self.clipboard_checked.elapsed() < Duration::from_millis(700)
        {
            return;
        }
        self.clipboard_checked = Instant::now();
        if self.clipboard.is_none() {
            self.clipboard = arboard::Clipboard::new().ok();
        }
        let text = {
            let Some(clipboard) = self.clipboard.as_mut() else {
                return;
            };
            match clipboard.get_text() {
                Ok(text) => text.trim().to_string(),
                Err(_) => return,
            }
        };
        if !(text.starts_with("http://") || text.starts_with("https://") || is_magnet(&text)) {
            return;
        }
        if text == self.last_clipboard {
            return;
        }
        self.last_clipboard = text.clone();
        if text == self.url_input.trim() {
            return;
        }
        if self.manager.jobs.iter().any(|job| job.url == text) {
            return;
        }
        self.url_input = text;
        self.notify("Link copied — press Start download.", false);
    }

    fn pump_api(&mut self, ctx: &egui::Context) {
        for request in self.bridge.drain() {
            if engine::is_video_url(&request.url) {
                let context = request.context();
                self.open_video(request.url, context);
                self.come_forward(ctx);
                continue;
            }
            let folder = PathBuf::from(self.settings.folder.trim());
            let name = request.file_name();
            let context = request.context();
            if let Err(message) = self.manager.add(
                request.url,
                name,
                &folder,
                self.settings.connections,
                context,
            ) {
                self.notify(message, true);
            }
        }
        self.bridge.publish(self.manager.snapshot_json());
        self.opened.extend(self.bridge.take_opened());
        for opened in std::mem::take(&mut self.opened) {
            match opened {
                Opened::Magnet(link) => torrent::open(self, torrent::Source::Magnet(link)),
                Opened::TorrentFile(file) => torrent::open(self, torrent::Source::File(file)),
                Opened::Link(link) => {
                    let video = engine::is_video_url(&link);
                    self.url_input = link;
                    // A file starts only when the person says so.
                    if video {
                        self.start_pasted();
                    } else {
                        self.go(Page::Downloads);
                    }
                }
            }
        }
    }

    /// Opens the Convert panel for this file.
    pub(crate) fn open_convert(&mut self, file: PathBuf) {
        if is_torrent_file(&file) {
            torrent::open(self, torrent::Source::File(file));
            return;
        }
        // The reason an earlier install failed says nothing about this file.
        if self.installing.as_ref().is_some_and(|install| install.result().is_some()) {
            self.installing = None;
        }
        self.convert = Some(crate::ui::convert::Form::new(file));
    }

    pub(crate) fn start_conversion(&mut self, file: PathBuf, to: Format, quality: Quality) {
        let programs = Programs {
            ffmpeg: tools::path(Tool::Ffmpeg),
            mutool: tools::path(Tool::Mupdf),
        };
        let conversion = self.converter.add(file, to, quality, programs);
        self.conversions.insert(0, conversion);
        self.go(Page::Convert);
    }

    /// How many conversions run or wait.
    pub(crate) fn converting(&self) -> usize {
        self.conversions
            .iter()
            .filter(|one| matches!(one.state(), State::Waiting | State::Running(_)))
            .count()
    }

    /// Announces each conversion once, when it ends.
    fn poll_conversions(&mut self) {
        for index in 0..self.conversions.len() {
            let one = &self.conversions[index];
            if self.announced.contains(&one.id) {
                continue;
            }
            let name = crate::ui::convert::file_name(&one.source);
            let (title, card, line, bad) = match one.state() {
                State::Waiting | State::Running(_) => continue,
                State::Stopped => {
                    self.announced.insert(one.id);
                    continue;
                }
                State::Done(result) => {
                    let result = crate::ui::convert::file_name(&result);
                    let line = format!("{result} is ready.");
                    ("Conversion complete", result, line, false)
                }
                State::Failed(reason) => {
                    let line = format!("{name} wasn't converted. {reason}.");
                    ("Conversion failed", name, line, true)
                }
            };
            self.announced.insert(one.id);
            self.notify(line, bad);
            if self.hidden {
                self.notifier.show(title, &card, bad);
            }
        }
    }

    /// Asks for a file to convert.
    pub(crate) fn browse_file(&mut self) {
        self.pick(Picking::FileToConvert);
    }

    /// Asks where downloads should go.
    pub(crate) fn browse_folder(&mut self) {
        self.pick(Picking::DownloadFolder);
    }

    /// Asks where the download in the New download sheet should go.
    pub(crate) fn browse_sheet_folder(&mut self) {
        self.pick(Picking::SheetFolder);
    }

    fn pick(&mut self, what: Picking) {
        if self.picking.is_some() {
            return;
        }
        let owner = self.window.as_ref().map_or(0, |window| window.handle());
        let start = PathBuf::from(self.settings.folder.trim());
        let answer = match what {
            Picking::FileToConvert => crate::picker::pick_file(owner, &start),
            Picking::DownloadFolder | Picking::SheetFolder => {
                crate::picker::pick_folder(owner, &start)
            }
        };
        self.picking = Some((what, answer));
    }

    fn poll_picker(&mut self) {
        let Some((what, answer)) = &self.picking else { return };
        let chosen = match answer.try_recv() {
            Err(TryRecvError::Empty) => return,
            answer => answer.ok().flatten(),
        };
        match (what, chosen) {
            (Picking::FileToConvert, Some(file)) => self.open_convert(file),
            (Picking::DownloadFolder, Some(folder)) => {
                self.settings.folder = folder.display().to_string();
                self.dirty = true;
            }
            (Picking::SheetFolder, Some(folder)) => self.add.folder = folder.display().to_string(),
            (_, None) => {}
        }
        self.picking = None;
    }

    pub(crate) fn filtered_rows(&self) -> Vec<u64> {
        let needle = self.search.trim().to_lowercase();
        let mut rows: Vec<u64> = self
            .manager
            .jobs
            .iter()
            .filter(|job| self.filter.holds(job.status))
            .filter(|job| {
                needle.is_empty()
                    || job.display_name().to_lowercase().contains(&needle)
                    || job.url.to_lowercase().contains(&needle)
            })
            .map(|job| job.id)
            .collect();
        rows.reverse();
        rows
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(120));
        // The window is looked up until a live handle is held: at start-up it can
        // not be found yet, and a handle kept from an earlier window goes stale.
        // Without one, the frame styles are never stripped and the edges never
        // resize, which both need this handle.
        if self.window.as_ref().map_or(true, |window| !window.alive()) {
            self.window = crate::tray::AppWindow::find();
        }
        self.resize_edges(ctx);
        // winit keeps the caption and resize styles on a frameless window and only
        // hides the non-client area in WM_NCCALCSIZE. Windows still lays the drawn
        // surface out inside that frame, which shifted and clipped the interface, so
        // the styles are stripped here (a no-op once they are already gone).
        if let Some(window) = self.window.as_ref() {
            window.strip_frame();
        }
        // A click on the window is the user asking for it to be in front. A
        // borderless window can be activated yet left behind a covering one, so
        // the z-order is insisted on here rather than assumed. The focus edge
        // covers alt-tab and the tray, where there is no click to catch.
        let focused = ctx.input(|input| input.focused);
        let pressed = ctx.input(|input| input.pointer.any_pressed());
        if !self.hidden && (pressed || (focused && !self.focused)) {
            if let Some(window) = self.window.as_ref() {
                window.raise();
            }
        }
        self.focused = focused;
        self.handle_tray(ctx);
        self.handle_close(ctx);
        brand::paint_background(ctx);

        let completed = self.manager.tick();
        let mut finished: Vec<String> = Vec::new();
        for job in completed {
            finished.push(job.display_name());
            // What the person wants is inside it.
            if is_torrent_file(&job.path()) {
                torrent::open(self, torrent::Source::File(job.path()));
            }
            self.settings
                .history
                .insert(0, store::HistoryEntry::of(&job));
            self.settings.history.truncate(40);
            self.dirty = true;
        }
        match finished.len() {
            0 => {}
            1 => self.notify(format!("{} downloaded.", finished[0]), false),
            count => self.notify(format!("{count} downloads finished."), false),
        }
        // The in-app toast cannot be seen while the window is parked, so a job
        // that ends out of sight also gets a card above the tray icon.
        if self.hidden {
            for name in &finished {
                self.notifier.show("Download complete", name, false);
            }
        }

        // Failures are not part of the completed list. Each job is announced
        // once, and again only if it leaves the failed state and comes back.
        let jobs = &self.manager.jobs;
        self.failed_seen.retain(|id| {
            jobs.iter()
                .any(|job| job.id == *id && job.status == Status::Failed)
        });
        let mut failed_now: Vec<String> = Vec::new();
        for job in jobs {
            if job.status != Status::Failed {
                self.failed_seen.remove(&job.id);
                continue;
            }
            if self.failed_seen.insert(job.id) {
                failed_now.push(job.display_name());
            }
        }
        if self.hidden {
            for name in failed_now {
                self.notifier.show("Download failed", &name, true);
            }
        }

        // One bar for the whole batch on the taskbar button, so the tray icon or
        // a glance at the taskbar is enough to see how far along it all is.
        if self.taskbar_at.elapsed() >= Duration::from_millis(400) {
            self.taskbar_at = Instant::now();
            let (done, total) = self.manager.batch_progress();
            match self.window.as_ref().filter(|_| total > 0) {
                Some(window) => self.taskbar.set(
                    window.handle(),
                    done,
                    total,
                    self.manager.downloading_count() == 0,
                ),
                None => self.taskbar.clear(),
            }
        }

        let (weekday, minute) = store::local_now();
        self.manager
            .set_allowed(self.settings.schedule.allows(weekday, minute));

        self.pump_api(ctx);
        self.poll_clipboard();
        self.poll_probe();
        self.poll_conversions();
        self.poll_picker();
        self.poll_updates(ctx);
        torrent::tick(self, ctx);

        // The whole machine's traffic, each direction on its own, so the
        // headline reads like a network monitor even while Pookye is idle.
        (self.system_down, self.system_up) = self.net.sample();
        if self.net_history_at.elapsed().as_secs_f32() >= 1.0 {
            for (history, value) in [
                (&mut self.net_down, self.system_down),
                (&mut self.net_up, self.system_up),
            ] {
                history.push(value as f32);
                if history.len() > 90 {
                    history.remove(0);
                }
            }
            self.net_history_at = Instant::now();
        }

        // The byte map is written while anything is unfinished, so a crash or a
        // kill leaves enough behind to carry on; two seconds of lost progress is
        // the most that can be.
        // Once more after the last one has ended, or a kill would bring it back.
        let unfinished = self.manager.has_unfinished();
        if (unfinished || self.queue_on_disk)
            && self.queue_saved_at.elapsed() >= Duration::from_secs(2)
        {
            self.manager.save_queue();
            self.queue_on_disk = unfinished;
            self.queue_saved_at = Instant::now();
        }

        if self.hidden {
            // Nothing is drawn, but the queue, the workers and the bridge run.
            if self.dirty && self.saved_at.elapsed() > Duration::from_millis(800) {
                store::save(&self.settings);
                self.dirty = false;
                self.saved_at = Instant::now();
            }
            return;
        }

        if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
            if self.torrents.is_open() {
                // Its window looks at the key itself.
            } else if self.convert.is_some() {
                self.convert = None;
            } else if self.show_quick {
                self.show_quick = false;
            } else if self.video.is_some() {
                // With a list open, Escape closes only that.
                if !ctx.memory(|memory| memory.any_popup_open()) {
                    self.close_video();
                }
            } else if self.show_add {
                self.show_add = false;
            } else if !self.selected.is_empty() {
                self.selected.clear();
            }
        }
        let new = ctx.input(|input| input.modifiers.command && input.key_pressed(egui::Key::N));
        if new && self.video.is_none() && !self.torrents.is_open() {
            self.open_quick(ctx);
        }

        self.poll_gone();
        self.title_bar(ctx);
        self.status_bar(ctx);
        self.sidebar(ctx);

        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .inner_margin(Margin {
                        left: brand::PAGE_PAD,
                        right: brand::PAGE_PAD,
                        top: 14,
                        bottom: 12,
                    })
                    .fill(Color32::TRANSPARENT),
            )
            .show(ctx, |ui| pages::draw(self, ui));

        dialog::draw(self, ctx);
        crate::ui::video::draw(self, ctx);
        crate::ui::quick::draw(self, ctx);
        torrent::draw(self, ctx);
        crate::ui::convert::draw(self, ctx);
        self.toast(ctx);

        if self.dirty && self.saved_at.elapsed() > Duration::from_millis(800) {
            store::save(&self.settings);
            self.dirty = false;
            self.saved_at = Instant::now();
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.bridge.closing.store(true, std::sync::atomic::Ordering::Relaxed);
        store::save(&self.settings);
        // An empty queue clears the file, so a clean exit leaves nothing to
        // resume and the next launch starts with a blank list.
        self.manager.save_queue();
        // Stopped conversions remove what they had written so far, on their own thread.
        for one in &self.conversions {
            one.stop();
        }
        // Its thread stops the program that reads the page, and looks every tenth of a second.
        if self.video.take().is_some() {
            std::thread::sleep(Duration::from_millis(150));
        }
        for install in self.installing.iter().chain(&self.installing_tool) {
            install.stop();
        }
        let asked = Instant::now();
        while (self.manager.stop_programs()
            || self.converting() > 0
            || self.fetching_tools())
            && asked.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
