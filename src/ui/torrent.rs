//! The torrent window: a magnet link or a `.torrent` file, what is in it, which
//! of its files to download and where they land.
//!
//! One window is in front at a time. A magnet link can go on looking in the
//! background, and whatever is opened meanwhile waits for its turn.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, Label, Layout, Margin, Order, Pos2, Rect,
    RichText, Sense, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, WidgetType,
};

use crate::engine::tools::Tool;
use crate::engine::torrent::{self, TorrentChoice, TorrentFile, TorrentInfo};
use crate::handover::is_torrent_file;
use crate::engine::{format_bytes, RequestContext, Status};
use crate::ui::install;
use crate::widgets::{self, Pill};
use crate::{brand, picker, App, Page};

/// The sheet's width, and the height of everything in it but the file list.
const WIDTH: f32 = 720.0;
const AROUND_LIST: f32 = 260.0;
const ROW: f32 = 32.0;
/// More files than this get a filter field.
const FILTER_FROM: usize = 20;
/// Deeper folders are drawn as part of the name, so a torrent made of nothing
/// but folders cannot fill the memory.
const DEEPEST: usize = 16;
/// One byte more than the engine takes is enough for it to refuse.
const READ_AT_MOST: u64 = torrent::MAX_TORRENT + 1;

/// What the window is opened with.
#[derive(Clone, PartialEq)]
pub(crate) enum Source {
    Magnet(String),
    File(PathBuf),
}

/// The windows there are: the one in front, and those looking or waiting behind it.
#[derive(Default)]
pub(crate) struct Torrents {
    front: Option<Form>,
    behind: Vec<Form>,
}

struct Form {
    source: Source,
    step: Step,
    folder: String,
    /// The system's dialog, asked for another folder.
    picking: Option<Receiver<Option<PathBuf>>>,
    free: Option<u64>,
    measuring: Option<Receiver<Option<u64>>>,
}

enum Step {
    Start,
    Reading(Reading),
    Failed(String),
    Choosing(Choosing),
}

struct Reading {
    since: Instant,
    found: Receiver<Result<Choosing, String>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

struct Choosing {
    name: String,
    total: u64,
    data: Vec<u8>,
    tree: Tree,
    filter: String,
    /// The filter field had the keyboard, so Escape belongs to it.
    typing: bool,
    keeping: Option<Receiver<Result<PathBuf, String>>>,
    error: Option<String>,
}

impl Choosing {
    fn new((info, data): (TorrentInfo, Vec<u8>)) -> Self {
        Self {
            tree: Tree::new(&info.files),
            name: info.name,
            total: info.total,
            data,
            filter: String::new(),
            typing: false,
            keeping: None,
            error: None,
        }
    }
}

impl Torrents {
    pub(crate) fn is_open(&self) -> bool {
        self.front.is_some()
    }
}

impl Form {
    fn new(source: Source, folder: &str) -> Self {
        let mut form = Self {
            source,
            step: Step::Start,
            folder: folder.trim().to_string(),
            picking: None,
            free: None,
            measuring: None,
        };
        form.measure();
        form
    }

    /// Asks how much room the folder's disk has, on a thread: a network drive
    /// can take its time to answer.
    fn measure(&mut self) {
        let (tx, rx) = channel();
        let folder = PathBuf::from(&self.folder);
        std::thread::spawn(move || {
            let _ = tx.send(free_space(&folder));
        });
        self.free = None;
        self.measuring = Some(rx);
    }

    fn read(&mut self, binds: Vec<std::net::IpAddr>) {
        let (tx, found) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let (source, stopped) = (self.source.clone(), stop.clone());
        std::thread::spawn(move || {
            let result = match source {
                Source::Magnet(link) => torrent::read_magnet(&link, &binds, &stopped),
                Source::File(path) => read_disk(&path),
            };
            let _ = tx.send(result.map(Choosing::new));
        });
        self.step = Step::Reading(Reading {
            since: Instant::now(),
            found,
            stop,
        });
    }

    /// Takes in what the threads found. True when a reading has just ended.
    fn poll(&mut self) -> bool {
        if let Some(answer) = answer(&mut self.measuring) {
            self.free = answer.flatten();
        }
        if let Some(Some(Some(folder))) = answer(&mut self.picking) {
            self.folder = folder.display().to_string();
            self.measure();
        }
        let Step::Reading(reading) = &self.step else {
            return false;
        };
        self.step = match reading.found.try_recv() {
            Ok(Ok(choosing)) => Step::Choosing(choosing),
            Ok(Err(reason)) => Step::Failed(reason),
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Step::Failed("Reading this torrent stopped before it was done".to_string())
            }
        };
        true
    }
}

/// What a thread sent, once: None while it is still at work, Some(None) when it
/// ended without a word.
fn answer<T>(waiting: &mut Option<Receiver<T>>) -> Option<Option<T>> {
    let result = match waiting.as_ref()?.try_recv() {
        Ok(value) => Some(value),
        Err(TryRecvError::Empty) => return None,
        Err(TryRecvError::Disconnected) => None,
    };
    *waiting = None;
    Some(result)
}

fn read_disk(path: &Path) -> Result<(TorrentInfo, Vec<u8>), String> {
    let mut data = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| file.take(READ_AT_MOST).read_to_end(&mut data))
        .map_err(|_| "This file could not be read".to_string())?;
    Ok((torrent::read_file(&data)?, data))
}

/// Opens the window on this torrent. A search in front goes on in the background;
/// files being chosen are not interrupted, the new one then waits.
pub(crate) fn open(app: &mut App, source: Source) {
    let torrents = &mut app.torrents;
    if torrents.front.as_ref().is_some_and(|form| form.source == source) {
        return;
    }
    let form = match torrents.behind.iter().position(|form| form.source == source) {
        Some(index) => torrents.behind.remove(index),
        None => Form::new(source, &app.settings.folder),
    };
    match &torrents.front {
        Some(front) if !matches!(front.step, Step::Reading(_)) => {
            torrents.behind.push(form);
            app.notify("The next torrent opens after this one", false);
        }
        _ => {
            if let Some(looking) = torrents.front.replace(form) {
                torrents.behind.push(looking);
            }
        }
    }
}

fn owner(app: &App) -> isize {
    app.window.as_ref().map_or(0, |window| window.handle())
}

/// Runs on every frame, also while the window is hidden.
pub(crate) fn tick(app: &mut App, ctx: &egui::Context) {
    // Other dropped files are left for whoever wants them.
    let mut dropped = Vec::new();
    ctx.input_mut(|input| {
        input.raw.dropped_files.retain(|file| match &file.path {
            Some(path) if is_torrent_file(path) => {
                dropped.push(path.clone());
                false
            }
            _ => true,
        });
    });
    for path in dropped {
        open(app, Source::File(path));
    }

    // A magnet link in the New download sheet belongs here, whole as it was pasted.
    if app.show_add && torrent::is_magnet(app.add.url.trim()) {
        app.show_add = false;
        let link = app.add.url.trim().to_string();
        open(app, Source::Magnet(link));
    }

    let busy = app.show_add || app.show_quick;
    let torrents = &mut app.torrents;
    if let Some(form) = &mut torrents.front {
        form.poll();
    }
    for form in &mut torrents.behind {
        if form.poll() && app.hidden {
            match &form.step {
                Step::Choosing(found) => app.notifier.show("Torrent found", &found.name, false),
                _ => app.notifier.show("Torrent not found", "Nobody answered for this link", true),
            }
        }
    }
    if torrents.front.is_none() && !busy {
        let ready = |form: &Form| !matches!(form.step, Step::Reading(_));
        if let Some(index) = torrents.behind.iter().position(ready) {
            torrents.front = Some(torrents.behind.remove(index));
        }
    }
}

/// What the person asked for in the window.
#[derive(Default)]
struct Asked {
    close: bool,
    background: bool,
    again: bool,
    browse: bool,
    download: bool,
}

pub(crate) fn draw(app: &mut App, ctx: &egui::Context) {
    // Out of the app while it is drawn: the install prompt wants all of the app.
    let Some(mut form) = app.torrents.front.take() else {
        looking_behind(app, ctx);
        return;
    };

    // Dims everything, and keeps clicks from everything but the title bar.
    let screen = ctx.screen_rect();
    egui::Area::new(egui::Id::new("torrent-dim"))
        .order(Order::Middle)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            ui.painter()
                .rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(110));
            let below = screen.with_min_y(screen.top() + brand::TITLE_H);
            ui.allocate_rect(below, Sense::click_and_drag());
        });

    let mut asked = Asked {
        close: ctx.input(|input| input.key_pressed(egui::Key::Escape))
            && !matches!(&form.step, Step::Choosing(choosing) if choosing.typing),
        ..Default::default()
    };
    let choosing = matches!(form.step, Step::Choosing(_));
    let width = if choosing { WIDTH } else { 560.0 };
    egui::Area::new(egui::Id::new(("torrent", choosing)))
        .order(Order::Foreground)
        // In the middle of what the title bar leaves.
        .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, brand::TITLE_H * 0.5))
        .show(ctx, |ui| {
            brand::window_frame()
                .inner_margin(Margin::same(24))
                .show(ui, |ui| {
                    ui.set_width(width.min(screen.width() - 32.0) - 48.0);
                    ui.spacing_mut().item_spacing.y = 4.0;
                    sheet(app, ui, &mut form, &mut asked);
                });
        });

    if asked.browse {
        form.picking = Some(picker::pick_folder(owner(app), Path::new(&form.folder)));
    }
    if asked.again {
        form.step = Step::Start;
    }
    if asked.download {
        if let Step::Choosing(choosing) = &mut form.step {
            let (tx, rx) = channel();
            let data = choosing.data.clone();
            std::thread::spawn(move || {
                let _ = tx.send(torrent::keep(&data));
            });
            choosing.keeping = Some(rx);
            choosing.error = None;
        }
    }
    let done = kept(&mut form).is_some_and(|file| add(app, &mut form, file));
    if asked.background {
        app.torrents.behind.push(form);
    } else if !asked.close && !done {
        app.torrents.front = Some(form);
    }
}

/// The torrent's own data, once it is safely beside the queue.
fn kept(form: &mut Form) -> Option<PathBuf> {
    let Step::Choosing(choosing) = &mut form.step else {
        return None;
    };
    match answer(&mut choosing.keeping)? {
        Some(Ok(file)) => Some(file),
        Some(Err(reason)) => {
            choosing.error = Some(reason);
            None
        }
        None => {
            choosing.error = Some("The torrent could not be saved".to_string());
            None
        }
    }
}

/// Puts the ticked files in the queue. True when that worked.
fn add(app: &mut App, form: &mut Form, file: PathBuf) -> bool {
    let Step::Choosing(choosing) = &mut form.step else {
        return false;
    };
    let url = match &form.source {
        Source::Magnet(link) => link.clone(),
        Source::File(path) => path.display().to_string(),
    };
    let context = RequestContext {
        torrent: Some(TorrentChoice {
            file,
            files: choosing.tree.chosen(),
        }),
        ..Default::default()
    };
    let (binds, labels) = app.network_binds();
    let connections = app.settings.connections;
    let folder = PathBuf::from(&form.folder);
    match app
        .manager
        .add_bound(url, Some(choosing.name.clone()), &folder, connections, binds, labels, context)
    {
        Ok(_) => {
            app.settings.folder = form.folder.clone();
            app.dirty = true;
            app.go(Page::Downloads);
            app.notify("Added to the queue.", false);
            true
        }
        Err(reason) => {
            choosing.error = Some(reason);
            false
        }
    }
}

fn sheet(app: &mut App, ui: &mut Ui, form: &mut Form, asked: &mut Asked) {
    if let Step::Start = form.step {
        ui.horizontal(|ui| {
            title(ui, "Torrents need one more program");
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                asked.close |= widgets::text_link(ui, "Cancel");
            });
        });
        ui.add_space(12.0);
        if !install::prompt(app, ui, &[Tool::Aria2], "Install and continue") {
            return;
        }
        if app.settings.active_proxy().is_some() {
            form.step = Step::Failed(torrent::NO_PROXY.to_string());
            return;
        }
        let (binds, _) = app.network_binds();
        form.read(binds.into_iter().flatten().collect());
    }
    match &mut form.step {
        Step::Start => {}
        Step::Reading(reading) => {
            let magnet = matches!(form.source, Source::Magnet(_));
            title(
                ui,
                if magnet {
                    "Looking for people who have it"
                } else {
                    "Reading the torrent"
                },
            );
            quiet(ui, &shown(&form.source), brand::MUTED);
            ui.add_space(16.0);
            sweep(ui);
            ui.add_space(12.0);
            let passed = seconds(reading.since.elapsed().as_secs());
            install::footer(ui, &passed, |ui| {
                asked.close |= widgets::pill(ui, "Cancel", Pill::Quiet);
                if magnet {
                    asked.background |= widgets::pill(ui, "Go on in the background", Pill::Quiet);
                }
            });
        }
        Step::Failed(reason) => {
            title(ui, "This torrent could not be opened");
            quiet(ui, &shown(&form.source), brand::MUTED);
            ui.add_space(12.0);
            ui.label(RichText::new(reason.as_str()).size(13.0).color(bad()));
            ui.add_space(16.0);
            install::footer(ui, "", |ui| {
                asked.again |= widgets::pill(ui, "Try again", Pill::Primary);
                asked.close |= widgets::pill(ui, "Cancel", Pill::Quiet);
            });
        }
        Step::Choosing(choosing) => choose(ui, choosing, &form.folder, form.free, asked),
    }
}

fn choose(ui: &mut Ui, choosing: &mut Choosing, folder: &str, free: Option<u64>, asked: &mut Asked) {
    let files = choosing.tree.files;
    title(ui, &choosing.name);
    let facts = format!("{}, {}", format_bytes(choosing.total), count(files));
    quiet(ui, &facts, brand::DIM);
    ui.add_space(12.0);

    if files > 1 {
        ui.horizontal(|ui| {
            ui.set_height(32.0);
            if files > FILTER_FROM {
                let field = widgets::field(ui, &mut choosing.filter, "Filter files", 200.0);
                choosing.typing = field.has_focus();
                if field.changed() {
                    choosing.tree.filter(&choosing.filter);
                }
            }
            if widgets::text_link(ui, "Select all") {
                choosing.tree.tick(None, true);
            }
            if widgets::text_link(ui, "Select none") {
                choosing.tree.tick(None, false);
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let line = format!("{} of {files} selected", choosing.tree.ticked);
                ui.label(RichText::new(line).size(12.0).color(brand::DIM));
            });
        });
        ui.add_space(4.0);
    }
    // As high as the whole tree, so the window keeps its size while filtering.
    let room = (ui.ctx().screen_rect().height() - brand::TITLE_H - 24.0 - AROUND_LIST).clamp(ROW, 12.0 * ROW);
    list(ui, &mut choosing.tree, room);

    ui.add_space(12.0);
    widgets::divider(ui);
    ui.add_space(12.0);
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 32.0),
        Layout::right_to_left(Align::Center),
        |ui| {
            if let Some(free) = free {
                let (line, colour) = if choosing.tree.bytes > free {
                    (format!("Only {} free on this disk", format_bytes(free)), bad())
                } else {
                    (format!("{} free on this disk", format_bytes(free)), brand::DIM)
                };
                ui.label(RichText::new(line).size(12.0).color(colour));
            }
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.label(RichText::new("Save to").size(12.0).color(brand::DIM));
                // The button follows the path, and stays when the path is long.
                let path = RichText::new(folder).size(13.0).color(brand::MUTED);
                let room = (ui.available_width() - 90.0).max(40.0);
                ui.scope(|ui| {
                    ui.set_max_width(room);
                    ui.add(Label::new(path).truncate());
                });
                asked.browse |= widgets::pill(ui, "Browse", Pill::Quiet);
            });
        },
    );
    if let Some(error) = &choosing.error {
        ui.add(Label::new(RichText::new(error.as_str()).size(12.0).color(bad())).wrap());
    }
    ui.add_space(12.0);
    let line = "Pieces are shared with others while this downloads. \
                Sharing stops when it is finished";
    install::footer(ui, line, |ui| {
        let ready = choosing.tree.ticked > 0 && choosing.keeping.is_none();
        ui.add_enabled_ui(ready, |ui| {
            let label = button_text(choosing.tree.bytes);
            asked.download |= widgets::pill(ui, &label, Pill::Primary);
        });
        asked.close |= widgets::pill(ui, "Cancel", Pill::Quiet);
    });
}

/// The searches that go on without a window, and the way back to them.
fn looking_behind(app: &mut App, ctx: &egui::Context) {
    let looking = |form: &Form| match &form.step {
        Step::Reading(reading) => Some(reading.since.elapsed().as_secs()),
        _ => None,
    };
    let ages: Vec<u64> = app.torrents.behind.iter().filter_map(looking).collect();
    let line = match ages[..] {
        [] => return,
        [age] => format!("Looking for people who have it, {}", seconds(age)),
        _ => format!("Looking for {} torrents", ages.len()),
    };
    let above_status = Vec2::new(-f32::from(brand::PAGE_PAD), -brand::STATUS_H - 12.0);
    let mut show = false;
    egui::Area::new(egui::Id::new("torrent-behind"))
        .order(Order::Middle)
        .anchor(Align2::RIGHT_BOTTOM, above_status)
        .show(ctx, |ui| {
            brand::tile_frame().show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(line).size(12.0).color(brand::MUTED));
                    show = widgets::text_link(ui, "Show");
                });
            });
        });
    if show {
        let first = app.torrents.behind.iter().position(|form| looking(form).is_some());
        app.torrents.front = first.map(|index| app.torrents.behind.remove(index));
    }
}

fn title(ui: &mut Ui, text: &str) {
    let text = RichText::new(text).font(brand::medium(16.0)).color(brand::INK);
    ui.add(Label::new(text).truncate());
}

fn quiet(ui: &mut Ui, text: &str, colour: Color32) {
    ui.add(Label::new(RichText::new(text).size(12.0).color(colour)).truncate());
}

fn bad() -> Color32 {
    widgets::status_colour(Status::Failed)
}

fn shown(source: &Source) -> String {
    match source {
        Source::Magnet(link) => link.clone(),
        Source::File(path) => path.display().to_string(),
    }
}

/// A line with a gold piece going back and forth: at work, no telling how long.
fn sweep(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
    let radius = CornerRadius::same(2);
    ui.painter().rect_filled(rect, radius, brand::SURFACE_RAISED);
    let time = ui.input(|input| input.time);
    let at = (0.5 - 0.5 * (time * 1.6).cos()) as f32;
    let width = rect.width() * 0.2;
    let left = rect.left() + (rect.width() - width) * at;
    let piece = Rect::from_min_size(Pos2::new(left, rect.top()), Vec2::new(width, rect.height()));
    ui.painter().rect_filled(piece, radius, brand::ACCENT);
    ui.ctx().request_repaint_after(Duration::from_millis(33));
}

/// The file tree. Only the rows in view are laid out, so 50 000 files cost as
/// much as ten.
fn list(ui: &mut Ui, tree: &mut Tree, room: f32) {
    let height = (tree.nodes.len() as f32 * ROW).min(room);
    let mut clicked = None;
    let mut folded = None;
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        if tree.rows.is_empty() {
            let (rect, _) =
                ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                "No file has that in its name",
                egui::FontId::proportional(12.0),
                brand::DIM,
            );
            return;
        }
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .min_scrolled_height(height)
            .max_height(height)
            .show_rows(ui, ROW, tree.rows.len(), |ui, range| {
                for at in tree.rows.get(range).unwrap_or_default() {
                    let (row, fold) = row(ui, tree, *at);
                    if row {
                        clicked = Some(*at);
                    }
                    if fold {
                        folded = Some(*at);
                    }
                }
            });
    });
    if let Some(at) = folded {
        tree.fold(at);
    } else if let Some(at) = clicked {
        tree.toggle(at);
    }
}

/// One line of the tree. True for a click on it, and on its arrow.
fn row(ui: &mut Ui, tree: &Tree, at: usize) -> (bool, bool) {
    let node = &tree.nodes[at];
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), ROW), Sense::click());
    let all = node.ticked == node.files;
    response.widget_info(|| {
        WidgetInfo::selected(WidgetType::Checkbox, ui.is_enabled(), all, &node.name)
    });
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        ui.painter()
            .rect_filled(rect, CornerRadius::same(brand::R_PILL), brand::SURFACE_RAISED);
    }

    let mut left = rect.left() + 8.0 + f32::from(node.depth.min(8)) * 20.0;
    let mut fold = false;
    if tree.folders {
        if node.is_folder() {
            let arrow = Rect::from_center_size(Pos2::new(left + 6.0, rect.center().y), Vec2::splat(20.0));
            let response = ui.interact(arrow, response.id.with("fold"), Sense::click());
            fold = response.clicked();
            chevron(ui, arrow.center(), node.open || tree.filtering, response.hovered());
        }
        left += 20.0;
    }

    let square = Rect::from_center_size(Pos2::new(left + 8.0, rect.center().y), Vec2::splat(16.0));
    tick_box(ui, square, node.ticked > 0, all, response.has_focus());

    let painter = ui.painter();
    let size = painter.text(
        Pos2::new(rect.right() - 12.0, rect.center().y),
        Align2::RIGHT_CENTER,
        format_bytes(node.bytes),
        egui::FontId::proportional(12.0),
        brand::DIM,
    );
    let from = square.right() + 8.0;
    let ink = if node.ticked > 0 { brand::INK } else { brand::MUTED };
    let mut job = egui::text::LayoutJob::simple_singleline(
        node.name.clone(),
        egui::FontId::proportional(13.0),
        ink,
    );
    job.wrap = egui::text::TextWrapping::truncate_at_width((size.left() - from - 12.0).max(0.0));
    let name = painter.layout_job(job);
    let elided = name.elided;
    painter.galley(Pos2::new(from, rect.center().y - name.size().y * 0.5), name, ink);
    let row = response.clicked();
    if elided {
        response.on_hover_text(&node.name);
    }
    (row, fold)
}

fn chevron(ui: &Ui, centre: Pos2, open: bool, hovered: bool) {
    let stroke = Stroke::new(1.5_f32, if hovered { brand::INK } else { brand::DIM });
    let points = if open {
        [Vec2::new(-4.0, -2.0), Vec2::new(0.0, 2.0), Vec2::new(4.0, -2.0)]
    } else {
        [Vec2::new(-2.0, -4.0), Vec2::new(2.0, 0.0), Vec2::new(-2.0, 4.0)]
    };
    ui.painter().line(points.map(|point| centre + point).to_vec(), stroke);
}

/// A square tick box: filled with a tick, or with a dash when only a part of a
/// folder is ticked.
fn tick_box(ui: &Ui, rect: Rect, any: bool, all: bool, focused: bool) {
    let painter = ui.painter();
    let radius = CornerRadius::same(4);
    let dark = Stroke::new(1.6_f32, Color32::from_rgb(0x15, 0x12, 0x0C));
    let centre = rect.center();
    if any {
        painter.rect_filled(rect, radius, brand::ACCENT);
        let mark = if all {
            vec![Vec2::new(-3.5, 0.0), Vec2::new(-1.0, 2.5), Vec2::new(3.5, -2.5)]
        } else {
            vec![Vec2::new(-3.5, 0.0), Vec2::new(3.5, 0.0)]
        };
        painter.line(mark.into_iter().map(|point| centre + point).collect(), dark);
    } else {
        let border = Stroke::new(1.0_f32, brand::ROSE);
        painter.rect_stroke(rect, radius, border, StrokeKind::Inside);
    }
    if focused {
        let ring = Stroke::new(1.0_f32, brand::ACCENT_BRIGHT);
        painter.rect_stroke(rect.expand(2.0), CornerRadius::same(6), ring, StrokeKind::Outside);
    }
}

fn button_text(bytes: u64) -> String {
    if bytes == 0 {
        "Download".to_string()
    } else {
        format!("Download {}", format_bytes(bytes))
    }
}

fn count(files: usize) -> String {
    if files == 1 {
        "1 file".to_string()
    } else {
        format!("{files} files")
    }
}

fn seconds(passed: u64) -> String {
    if passed < 60 {
        format!("{passed} s so far")
    } else {
        format!("{} min {} s so far", passed / 60, passed % 60)
    }
}

/// Free bytes on the disk that holds this folder, or will: the nearest folder
/// above it that is there answers for one that isn't yet.
fn free_space(folder: &Path) -> Option<u64> {
    let there = folder.ancestors().find(|folder| folder.is_dir())?;
    free_bytes(there)
}

#[cfg(windows)]
fn free_bytes(folder: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            folder: *const u16,
            free_to_caller: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let wide: Vec<u16> = folder.as_os_str().encode_wide().chain(Some(0)).collect();
    let (mut free, none) = (0, std::ptr::null_mut());
    let known = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, none, none) } != 0;
    known.then_some(free)
}

/// The app is for Windows; elsewhere `df` is good enough to run it.
#[cfg(not(windows))]
fn free_bytes(folder: &Path) -> Option<u64> {
    let output = std::process::Command::new("df").arg("-Pk").arg(folder).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let kilobytes = text.lines().nth(1)?.split_whitespace().nth(3)?;
    kilobytes.parse::<u64>().ok()?.checked_mul(1024)
}

/// A file or a folder of the torrent.
struct Node {
    name: String,
    /// The number aria2 knows the file by, 0 for a folder.
    index: usize,
    parent: Option<usize>,
    depth: u8,
    /// Where the next node that is not inside this one is.
    end: usize,
    bytes: u64,
    /// Files in it, and how many of those are ticked; a file counts itself.
    files: usize,
    ticked: usize,
    open: bool,
    /// Passes the filter, or holds something that does.
    shown: bool,
}

impl Node {
    fn is_folder(&self) -> bool {
        self.index == 0
    }
}

/// The torrent's files as they are drawn: folders before what they hold, sorted
/// by name.
struct Tree {
    nodes: Vec<Node>,
    /// The nodes on the list now, without what is folded away or filtered out.
    rows: Vec<usize>,
    filtering: bool,
    folders: bool,
    files: usize,
    ticked: usize,
    /// Bytes of the ticked files.
    bytes: u64,
}

impl Tree {
    /// Every file ticked, every folder open.
    fn new(files: &[TorrentFile]) -> Self {
        let mut sorted: Vec<(Vec<(String, &str)>, &TorrentFile)> = files
            .iter()
            .map(|file| {
                let parts = file.path.splitn(DEEPEST, '/');
                (parts.map(|part| (part.to_lowercase(), part)).collect(), file)
            })
            .collect();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));

        let mut nodes: Vec<Node> = Vec::with_capacity(files.len());
        // The folders the last file was in.
        let mut inside: Vec<usize> = Vec::new();
        for (parts, file) in &sorted {
            let Some((name, folders)) = parts.split_last() else {
                continue;
            };
            let same = inside
                .iter()
                .zip(folders)
                .take_while(|(at, folder)| nodes[**at].name == folder.1)
                .count();
            inside.truncate(same);
            let mut push = |part: &str, index, bytes, inside: &[usize]| {
                nodes.push(Node {
                    name: part.to_string(),
                    index,
                    parent: inside.last().copied(),
                    depth: inside.len() as u8,
                    end: nodes.len() + 1,
                    bytes,
                    files: usize::from(index != 0),
                    ticked: usize::from(index != 0),
                    open: true,
                    shown: true,
                });
                nodes.len() - 1
            };
            for folder in &folders[same..] {
                let at = push(folder.1, 0, 0, &inside);
                inside.push(at);
            }
            push(name.1, file.index, file.bytes, &inside);
        }
        // What a folder holds comes after it, so going backwards adds it all up.
        for at in (0..nodes.len()).rev() {
            let (end, bytes, files) = (nodes[at].end, nodes[at].bytes, nodes[at].files);
            if let Some(parent) = nodes[at].parent {
                let parent = &mut nodes[parent];
                parent.end = parent.end.max(end);
                parent.bytes = parent.bytes.saturating_add(bytes);
                parent.files += files;
            }
        }
        let mut tree = Self {
            rows: Vec::new(),
            filtering: false,
            folders: nodes.iter().any(Node::is_folder),
            files: nodes.iter().filter(|node| !node.is_folder()).count(),
            nodes,
            ticked: 0,
            bytes: 0,
        };
        tree.recount();
        tree.arrange();
        tree
    }

    fn recount(&mut self) {
        (self.ticked, self.bytes) = (0, 0);
        for at in (0..self.nodes.len()).rev() {
            let node = &self.nodes[at];
            let ticked = node.ticked;
            if !node.is_folder() && ticked > 0 {
                self.ticked += 1;
                self.bytes = self.bytes.saturating_add(node.bytes);
            }
            if let Some(parent) = node.parent {
                self.nodes[parent].ticked += ticked;
            }
        }
    }

    /// Ticks or unticks the files in this folder, or every file. A filter keeps
    /// what it hides as it is.
    fn tick(&mut self, folder: Option<usize>, on: bool) {
        let range = folder.map_or(0..self.nodes.len(), |at| at..self.nodes[at].end);
        for (at, node) in self.nodes.iter_mut().enumerate() {
            if node.is_folder() {
                node.ticked = 0;
            } else if node.shown && range.contains(&at) {
                node.ticked = usize::from(on);
            }
        }
        self.recount();
    }

    /// A click on a line: ticks what is missing in it, or unticks it when nothing is.
    fn toggle(&mut self, at: usize) {
        let all = self.nodes[at..self.nodes[at].end]
            .iter()
            .filter(|node| !node.is_folder() && node.shown)
            .all(|node| node.ticked > 0);
        self.tick(Some(at), !all);
    }

    fn fold(&mut self, at: usize) {
        self.nodes[at].open = !self.nodes[at].open;
        self.arrange();
    }

    /// Shows the files with this in their name or in a folder above them.
    fn filter(&mut self, text: &str) {
        let text = text.trim().to_lowercase();
        self.filtering = !text.is_empty();
        for at in 0..self.nodes.len() {
            let above = self.nodes[at].parent.is_some_and(|parent| self.nodes[parent].shown);
            self.nodes[at].shown = above || self.nodes[at].name.to_lowercase().contains(&text);
        }
        for at in (0..self.nodes.len()).rev() {
            if let Some(parent) = self.nodes[at].parent {
                self.nodes[parent].shown |= self.nodes[at].shown;
            }
        }
        self.arrange();
    }

    fn arrange(&mut self) {
        self.rows.clear();
        let mut at = 0;
        while let Some(node) = self.nodes.get(at) {
            if node.shown {
                self.rows.push(at);
            }
            // While filtering, nothing that was found stays folded away.
            let inside = node.shown && (node.open || self.filtering);
            at = if inside { at + 1 } else { node.end };
        }
    }

    /// The ticked files by aria2's numbers; none means all of them.
    fn chosen(&self) -> Vec<usize> {
        if self.ticked == self.files {
            return Vec::new();
        }
        let ticked = self.nodes.iter().filter(|node| !node.is_folder() && node.ticked > 0);
        let mut chosen: Vec<usize> = ticked.map(|node| node.index).collect();
        chosen.sort_unstable();
        chosen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[(&str, u64)]) -> Tree {
        let files: Vec<TorrentFile> = files
            .iter()
            .enumerate()
            .map(|(at, (path, bytes))| TorrentFile { index: at + 1, path: path.to_string(), bytes: *bytes })
            .collect();
        Tree::new(&files)
    }

    fn shown(tree: &Tree) -> Vec<(&str, u8)> {
        tree.rows.iter().map(|at| (tree.nodes[*at].name.as_str(), tree.nodes[*at].depth)).collect()
    }

    fn at(tree: &Tree, name: &str) -> usize {
        tree.nodes.iter().position(|node| node.name == name).unwrap()
    }

    #[test]
    fn folders_hold_their_files_and_sums() {
        let mut tree = tree(&[("b.txt", 1), ("maps/two.png", 4), ("maps/One.png", 2), ("a/x/deep", 8)]);
        let order = [("a", 0), ("x", 1), ("deep", 2), ("b.txt", 0), ("maps", 0), ("One.png", 1), ("two.png", 1)];
        assert_eq!(shown(&tree), order);
        assert_eq!((tree.files, tree.ticked, tree.bytes), (4, 4, 15));
        assert!(tree.chosen().is_empty());

        let maps = at(&tree, "maps");
        assert_eq!((tree.nodes[maps].bytes, tree.nodes[maps].files), (6, 2));
        tree.toggle(maps);
        assert_eq!((tree.chosen(), tree.bytes), (vec![1, 4], 9));
        // A folder that is only partly ticked gets the rest.
        tree.toggle(at(&tree, "two.png"));
        tree.toggle(maps);
        assert!(tree.chosen().is_empty());
        tree.tick(None, false);
        assert_eq!((tree.ticked, tree.bytes), (0, 0));

        tree.fold(at(&tree, "a"));
        assert_eq!(shown(&tree)[..2], [("a", 0), ("b.txt", 0)]);
    }

    #[test]
    fn a_filter_shows_the_way_to_what_it_finds_and_ticks_only_that() {
        let mut tree = tree(&[("maps/two.png", 4), ("maps/one.png", 2), ("b.txt", 1)]);
        tree.tick(None, false);
        tree.fold(at(&tree, "maps"));
        tree.filter(" TWO ");
        assert_eq!(shown(&tree), [("maps", 0), ("two.png", 1)]);
        tree.tick(None, true);
        assert_eq!(tree.chosen(), [1]);
        tree.filter("nothing like it");
        assert!(tree.rows.is_empty());
        tree.filter("");
        assert_eq!(shown(&tree), [("b.txt", 0), ("maps", 0)]);
    }

    #[test]
    fn a_huge_or_very_deep_torrent_stays_quick() {
        let deep = "d/".repeat(5000) + "end";
        assert!(tree(&[(&deep, 1)]).nodes.len() <= DEEPEST);
        let names: Vec<String> = (0..50_000).map(|n| format!("folder {}/file {n}", n % 500)).collect();
        let files: Vec<(&str, u64)> = names.iter().map(|name| (name.as_str(), 1)).collect();
        let started = Instant::now();
        let mut tree = tree(&files);
        tree.filter("file 4");
        assert_eq!(tree.files, 50_000);
        assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    }

    #[test]
    fn the_button_says_what_arrives() {
        assert_eq!(button_text(0), "Download");
        assert_eq!(button_text(5 * 1024 * 1024), "Download 5.0 MB");
        assert_eq!((count(1), count(2)), ("1 file".to_string(), "2 files".to_string()));
        assert_eq!((seconds(5), seconds(65)), ("5 s so far".to_string(), "1 min 5 s so far".to_string()));
    }
}
