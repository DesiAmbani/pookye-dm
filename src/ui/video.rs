//! The video window: what a video page holds, and what to take from it.
//!
//! Every video link ends up here, whichever way it came in. The page is read on
//! a thread of its own, and the window shows one of four things meanwhile: the
//! offer to install the tools, the reading itself, a reason, or the choices.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, Align, Align2, Color32, ColorImage, CornerRadius, CursorIcon, EventFilter,
    FontId, Frame, Id, Key, Label, Layout, Margin, Modifiers, Pos2, Rect, RichText, ScrollArea,
    Sense, Stroke, StrokeKind, TextureHandle, Ui, UiBuilder, Vec2,
};

use crate::engine::tools::Tool;
use crate::engine::{
    self, format_bytes, format_clock, AudioKind, PlaylistEntry, RequestContext, Status,
    SubtitleChoice, VideoChoice, VideoPage,
};
use crate::ui::install;
use crate::widgets::{self, Pill};
use crate::{brand, picker, App, Page};

const TOOLS: [Tool; 3] = [Tool::YtDlp, Tool::Ffmpeg, Tool::Deno];

/// The window while it has little to say.
const SMALL: f32 = 480.0;
const ROW: f32 = 36.0;
const ENTRY: f32 = 40.0;

pub(crate) struct VideoWindow {
    url: String,
    /// Cookies and headers, when the browser handed the link over.
    context: RequestContext,
    pub(crate) folder: String,
    needs_tools: bool,
    reading: Option<Reading>,
    error: Option<String>,
    sheet: Option<Sheet>,
    browse: Option<Receiver<Option<PathBuf>>>,
    /// True until the first frame, which takes the caret out of the page behind.
    fresh: bool,
    /// When the current contents appeared, for the fade.
    since: Instant,
    /// Height of the card on the last frame, and the place it was first given.
    height: f32,
    top: Option<(Rect, f32)>,
}

type PageAnswer = Result<(VideoPage, Option<ColorImage>), String>;

struct Reading {
    answer: Receiver<PageAnswer>,
    stop: Arc<AtomicBool>,
}

impl Drop for Reading {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Reading {
    fn start(url: String, proxy: Option<String>) -> Self {
        let (tx, answer) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            let page = engine::read_page(&url, proxy.as_deref(), &stopped).map(|mut page| {
                let picture = page.thumbnail.take().and_then(|png| decode(&png));
                (page, picture)
            });
            let _ = tx.send(page);
        });
        Self { answer, stop }
    }
}

fn decode(png: &[u8]) -> Option<ColorImage> {
    let image = image::load_from_memory_with_format(png, image::ImageFormat::Png).ok()?;
    let image = image.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, image.as_raw()))
}

/// The page and everything chosen on it.
struct Sheet {
    page: VideoPage,
    picture: Option<TextureHandle>,
    audio_only: bool,
    quality: usize,
    kind: AudioKind,
    part: bool,
    /// The two time fields as typed, and the last times that made sense.
    from: String,
    to: String,
    range: (u32, u32),
    subtitles: bool,
    language: usize,
    inside: bool,
    /// One flag per playlist entry; empty for a page that is one video.
    ticked: Vec<bool>,
    /// The playlist entry the rest of the window is about.
    shown: usize,
}

impl Sheet {
    fn new(mut page: VideoPage, picture: Option<TextureHandle>, url: &str) -> Self {
        let mut ticked = Vec::new();
        let mut shown = 0;
        if let Some(list) = page.playlist.as_mut().filter(|list| !list.entries.is_empty()) {
            // A link to one video of a list means that video. A link to the list
            // itself means all of it.
            if let Some(id) = video_id(url) {
                let place = list.entries.iter().position(|entry| video_id(&entry.url) == Some(id));
                shown = place.unwrap_or_else(|| {
                    let linked = PlaylistEntry {
                        url: url.to_string(),
                        title: page.title.clone(),
                        seconds: page.seconds,
                    };
                    list.entries.insert(0, linked);
                    0
                });
                ticked = vec![false; list.entries.len()];
                ticked[shown] = true;
            } else {
                ticked = vec![true; list.entries.len()];
            }
        }
        let length = page.seconds.unwrap_or(0).min(u32::MAX as u64) as u32;
        // Full HD is what most people want; anything above is one click away.
        let quality = page
            .qualities
            .iter()
            .position(|quality| quality.height <= 1080)
            .unwrap_or(page.qualities.len().saturating_sub(1));
        Self {
            page,
            picture,
            audio_only: false,
            quality,
            kind: AudioKind::Mp3,
            part: false,
            from: clock(0),
            to: if length > 0 { clock(length) } else { String::new() },
            range: (0, length),
            subtitles: false,
            language: 0,
            inside: true,
            ticked,
            shown,
        }
    }

    fn length(&self) -> Option<u32> {
        (self.range_end() > 0).then(|| self.range_end())
    }

    fn range_end(&self) -> u32 {
        self.page.seconds.unwrap_or(0).min(u32::MAX as u64) as u32
    }

    fn count(&self) -> usize {
        if self.ticked.is_empty() {
            1
        } else {
            self.ticked.iter().filter(|on| **on).count()
        }
    }

    /// Whether the only video to download is the one the window describes. Its
    /// size, length and subtitles say nothing about any other.
    fn only_shown(&self) -> bool {
        self.ticked.is_empty()
            || (self.count() == 1 && self.ticked.get(self.shown).copied().unwrap_or(false))
    }

    /// The part to download, or why the times are not right yet.
    fn times(&self) -> Result<(u32, u32), String> {
        let wrong = "Use mm:ss or h:mm:ss".to_string();
        let (Some(from), Some(to)) = (seconds_of(&self.from), seconds_of(&self.to)) else {
            return Err(wrong);
        };
        match self.length() {
            Some(length) if from.max(to) > length => Err(format!("It ends at {}", clock(length))),
            _ if from >= to => Err("The end comes first".to_string()),
            _ => Ok((from, to)),
        }
    }

    fn choice(&self) -> VideoChoice {
        let alone = self.only_shown();
        VideoChoice {
            height: self.page.qualities.get(self.quality).map(|quality| quality.height),
            audio: self.audio_only.then_some(self.kind),
            part: self.times().ok().filter(|_| self.part && alone),
            subtitles: self
                .page
                .subtitles
                .get(self.language)
                .filter(|_| self.subtitles && alone && !self.audio_only)
                .map(|subtitle| SubtitleChoice {
                    code: subtitle.code.clone(),
                    automatic: subtitle.automatic,
                    inside: self.inside,
                }),
        }
    }

    /// Why the button is off, when it is.
    fn blocked(&self) -> Option<&'static str> {
        if self.count() == 0 {
            Some("Tick a video first")
        } else if self.part && self.only_shown() && self.times().is_err() {
            Some("The part's times aren't right yet")
        } else {
            None
        }
    }

    fn button(&self) -> String {
        let size = if self.only_shown() && self.blocked().is_none() {
            engine::estimate(&self.page, &self.choice())
        } else {
            None
        };
        button_text(self.count(), self.audio_only, size)
    }

    /// Link and title of every video to download.
    fn wanted(&self, url: &str) -> Vec<(String, String)> {
        match &self.page.playlist {
            Some(list) if !self.ticked.is_empty() => list
                .entries
                .iter()
                .zip(&self.ticked)
                .filter(|(_, on)| **on)
                .map(|(entry, _)| (entry.url.clone(), entry.title.clone()))
                .collect(),
            _ => vec![(url.to_string(), self.page.title.clone())],
        }
    }
}

fn button_text(count: usize, audio_only: bool, size: Option<u64>) -> String {
    match (count, size) {
        (0 | 1, Some(bytes)) => format!("Download {}", format_bytes(bytes)),
        (0 | 1, None) => "Download".to_string(),
        _ if audio_only => format!("Download {count} audio files"),
        _ => format!("Download {count} videos"),
    }
}

/// Reads `mm:ss` or `h:mm:ss`.
fn seconds_of(text: &str) -> Option<u32> {
    let parts: Vec<&str> = text.trim().split(':').collect();
    let number = |part: &str, digits: std::ops::RangeInclusive<usize>| {
        (digits.contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()))
            .then(|| part.parse::<u32>().ok())
            .flatten()
    };
    let (hours, minutes, seconds) = match parts.as_slice() {
        [minutes, seconds] => (0, number(minutes, 1..=3)?, number(seconds, 2..=2)?),
        [hours, minutes, seconds] => {
            let minutes = number(minutes, 2..=2).filter(|minutes| *minutes < 60)?;
            (number(hours, 1..=3)?, minutes, number(seconds, 2..=2)?)
        }
        _ => return None,
    };
    (seconds < 60).then_some(hours * 3600 + minutes * 60 + seconds)
}

/// `02:10` or `1:02:10`, the way the time fields are written.
fn clock(seconds: u32) -> String {
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{rest:02}")
    } else {
        format!("{minutes:02}:{rest:02}")
    }
}

/// `18 min 42 s`, for the line under the title.
fn length_in_words(seconds: u64) -> String {
    let (hours, minutes, rest) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    match (hours, minutes) {
        (0, 0) => format!("{rest} s"),
        (0, _) => format!("{minutes} min {rest} s"),
        _ => format!("{hours} h {minutes} min"),
    }
}

/// The video a YouTube link names, if it names one.
fn video_id(url: &str) -> Option<&str> {
    let end = |text: &'static str| url.find(text).map(|at| at + text.len());
    let start = end("?v=")
        .or_else(|| end("&v="))
        .or_else(|| end("youtu.be/"))
        .or_else(|| end("/shorts/"))?;
    let id = url.get(start..)?.split(['&', '?', '#', '/']).next()?;
    (!id.is_empty()).then_some(id)
}

impl App {
    /// Opens the video window on a link. While one is open the link waits, so
    /// nothing chosen there is lost.
    pub(crate) fn open_video(&mut self, url: String, context: RequestContext) {
        if let Some(open) = &self.video {
            if open.url != url && !self.video_waiting.iter().any(|(waiting, _)| *waiting == url) {
                self.video_waiting.push((url, context));
                self.notify("The next video opens when this window closes", false);
            }
            return;
        }
        self.video = Some(VideoWindow {
            url,
            context,
            folder: self.settings.folder.clone(),
            needs_tools: false,
            reading: None,
            error: None,
            sheet: None,
            browse: None,
            fresh: true,
            since: Instant::now(),
            height: 0.0,
            top: None,
        });
    }

    pub(crate) fn close_video(&mut self) {
        self.video = None;
        if !self.video_waiting.is_empty() {
            let (url, context) = self.video_waiting.remove(0);
            self.open_video(url, context);
        }
    }
}

impl VideoWindow {
    /// Swaps the contents: they fade in, and the card finds its place again.
    fn turn(&mut self) {
        self.since = Instant::now();
        self.top = None;
        self.height = 0.0;
    }

    fn poll(&mut self, app: &App, ctx: &egui::Context) {
        if self.fresh {
            self.fresh = false;
            self.needs_tools = !install::missing(&TOOLS).is_empty();
            ctx.memory_mut(|memory| memory.stop_text_input());
        }
        if let Some(answer) = self.browse.as_ref().map(Receiver::try_recv) {
            if let Ok(Some(folder)) = &answer {
                self.folder = folder.display().to_string();
            }
            if answer != Err(TryRecvError::Empty) {
                self.browse = None;
            }
        }
        let idle = self.reading.is_none() && self.error.is_none() && self.sheet.is_none();
        if idle && !self.needs_tools {
            self.reading = Some(Reading::start(self.url.clone(), app.settings.active_proxy()));
        }
        let answer = match self.reading.as_ref().map(|reading| reading.answer.try_recv()) {
            None | Some(Err(TryRecvError::Empty)) => return,
            Some(Ok(answer)) => answer,
            Some(Err(TryRecvError::Disconnected)) => Err("The page couldn't be read".to_string()),
        };
        self.reading = None;
        self.turn();
        match answer {
            Ok((page, picture)) => {
                let picture = picture.map(|image| {
                    ctx.load_texture("video-picture", image, egui::TextureOptions::LINEAR)
                });
                self.sheet = Some(Sheet::new(page, picture, &self.url));
            }
            // A tool that went missing meanwhile is offered again, not reported.
            Err(_) if !install::missing(&TOOLS).is_empty() => self.needs_tools = true,
            Err(reason) => self.error = Some(reason),
        }
    }

    /// Queues what was chosen. False when something still has to be sorted out.
    fn start(&mut self, app: &mut App) -> bool {
        let Some(sheet) = self.sheet.as_mut().filter(|sheet| sheet.blocked().is_none()) else {
            return false;
        };
        if !install::missing(&TOOLS).is_empty() {
            self.needs_tools = true;
            self.turn();
            return false;
        }
        let folder = PathBuf::from(self.folder.trim());
        let context = RequestContext {
            video: Some(sheet.choice()),
            ..self.context.clone()
        };
        let (binds, labels) = app.network_binds();
        let wanted = sheet.wanted(&self.url);
        let count = wanted.len();
        for (url, title) in wanted {
            // The title goes along, so a waiting row already has its name.
            let name = (!title.trim().is_empty()).then(|| format!("{title}.mp4"));
            let added = app.manager.add_bound(
                url.clone(),
                name,
                &folder,
                app.settings.connections,
                binds.clone(),
                labels.clone(),
                context.clone(),
            );
            if let Err(reason) = added {
                app.notify(reason, true);
                return false;
            }
            // Added ones lose their tick, so trying again doesn't add them twice.
            if let Some(list) = &sheet.page.playlist {
                if let Some(at) = list.entries.iter().position(|entry| entry.url == url) {
                    if let Some(on) = sheet.ticked.get_mut(at) {
                        *on = false;
                    }
                }
            }
        }
        if app.settings.folder != self.folder {
            app.settings.folder = self.folder.clone();
            app.dirty = true;
        }
        app.go(Page::Downloads);
        app.notify(
            if count == 1 {
                "Added to the queue".to_string()
            } else {
                format!("{count} downloads added to the queue")
            },
            false,
        );
        true
    }
}

pub(crate) fn draw(app: &mut App, ctx: &egui::Context) {
    // Taken out while it is drawn, because the install prompt needs the app too.
    let Some(mut window) = app.video.take() else {
        return;
    };
    window.poll(app, ctx);

    // The title bar stays clear, so the app can still be moved and closed.
    let mut space = ctx.screen_rect();
    space.min.y += brand::TITLE_H;
    let area = egui::Area::new(Id::new("video-window"))
        .order(egui::Order::Middle)
        .fixed_pos(space.min)
        .constrain(false)
        .default_size(space.size());
    // A modal layer also keeps the Tab key in this window. It would block the
    // title bar as well, so it is let go while the pointer is up there.
    let above = ctx.input(|i| i.pointer.hover_pos().is_some_and(|at| at.y < space.min.y));
    if !above {
        ctx.memory_mut(|memory| memory.set_modal_layer(area.layer()));
    }

    // Enter is the gold button, unless a control holds the keyboard. Asked before
    // drawing, because a field lets go of the keyboard on Enter.
    let enter = ctx.input(|i| i.key_pressed(Key::Enter))
        && ctx.memory(|memory| memory.focused().is_none() && !memory.any_popup_open());

    let answer = area
        .show(ctx, |ui| {
            ui.allocate_rect(space, Sense::click_and_drag());
            ui.painter().rect_filled(space, CornerRadius::ZERO, Color32::from_black_alpha(150));
            ui.spacing_mut().item_spacing = Vec2::ZERO;
            let shown = window.since.elapsed().as_secs_f32() / 0.14;
            if shown < 1.0 {
                ctx.request_repaint();
            }
            // Unseen until its height is known, which takes one frame.
            ui.set_opacity(if window.height > 0.0 { shown.min(1.0) } else { 0.0 });
            if window.needs_tools {
                offer(&mut window, app, ui, space)
            } else if window.sheet.is_some() {
                sheet(&mut window, app, ui, space)
            } else {
                wait(&mut window, ui, space)
            }
        })
        .inner;

    let close = match answer {
        Answer::Stay if enter && window.sheet.is_some() && !window.needs_tools => window.start(app),
        Answer::Stay => false,
        Answer::Cancel => true,
        Answer::Download => window.start(app),
    };
    app.video = Some(window);
    if close {
        app.close_video();
    }
}

enum Answer {
    Stay,
    Cancel,
    Download,
}

/// Draws one card of the window and returns its height.
fn card(ui: &mut Ui, at: Pos2, width: f32, pad: i8, add: impl FnOnce(&mut Ui)) -> f32 {
    let room = Rect::from_min_size(at, Vec2::new(width, 10_000.0));
    let mut ui = ui.new_child(UiBuilder::new().max_rect(room).layout(Layout::top_down(Align::Min)));
    brand::window_frame()
        .inner_margin(Margin::same(pad))
        .show(&mut ui, |ui| {
            ui.set_width(width - pad as f32 * 2.0 - 2.0);
            add(ui);
        })
        .response
        .rect
        .height()
}

impl VideoWindow {
    /// Centred when it appears. After that the top stays put, so a control does
    /// not move away under the pointer when the card grows or shrinks.
    fn place(&mut self, space: Rect, width: f32) -> Pos2 {
        let left = (space.center().x - width * 0.5).max(space.left());
        let lowest = space.bottom() - 16.0 - self.height;
        let top = match self.top {
            Some((seen, top)) if seen == space => top,
            _ => {
                let top = space.center().y - self.height * 0.5;
                if self.height > 0.0 {
                    self.top = Some((space, top));
                }
                top
            }
        };
        Pos2::new(left, top.min(lowest).max(space.top() + 16.0)).round()
    }

    /// Notes how tall the card came out. A change shows on the next frame.
    fn settle(&mut self, height: f32, ctx: &egui::Context) {
        if (self.height - height).abs() > 0.5 {
            self.height = height;
            ctx.request_repaint();
        }
    }
}

fn heading(ui: &mut Ui, text: &str, link: &str) {
    ui.label(RichText::new(text).font(brand::medium(16.0)).color(brand::INK));
    ui.add_space(4.0);
    ui.add(Label::new(RichText::new(link).size(12.0).color(brand::DIM)).truncate());
    ui.add_space(20.0);
}

fn offer(window: &mut VideoWindow, app: &mut App, ui: &mut Ui, space: Rect) -> Answer {
    let mut answer = Answer::Stay;
    let at = window.place(space, SMALL);
    let mut ready = false;
    let height = card(ui, at, SMALL, 24, |ui| {
        ui.horizontal_top(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                if widgets::pill(ui, "Cancel", Pill::Quiet) {
                    answer = Answer::Cancel;
                }
                ui.add_space(16.0);
                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                    heading(ui, "Videos need these tools", &window.url);
                });
            });
        });
        ready = install::prompt(app, ui, &TOOLS, "Install and continue");
    });
    window.settle(height, ui.ctx());
    if ready {
        window.needs_tools = false;
        window.turn();
    }
    answer
}

/// The page is being read, or could not be.
fn wait(window: &mut VideoWindow, ui: &mut Ui, space: Rect) -> Answer {
    let mut answer = Answer::Stay;
    let mut again = false;
    let at = window.place(space, SMALL);
    let height = card(ui, at, SMALL, 24, |ui| {
        if let Some(reason) = &window.error {
            heading(ui, "This page can't be used", &window.url);
            let colour = widgets::status_colour(Status::Failed);
            ui.add(Label::new(RichText::new(reason).color(colour)).wrap());
        } else {
            heading(ui, "Reading the page", &window.url);
            busy_line(ui);
        }
        ui.add_space(20.0);
        ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if window.error.is_some() {
                again = widgets::pill(ui, "Try again", Pill::Primary);
            }
            if widgets::pill(ui, "Cancel", Pill::Quiet) {
                answer = Answer::Cancel;
            }
        });
    });
    window.settle(height, ui.ctx());
    if again {
        window.error = None;
        window.fresh = true;
        window.turn();
    }
    answer
}

/// A short piece that travels along a thin line: something is going on, and
/// nobody knows how long it takes.
fn busy_line(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 4.0), Sense::hover());
    let radius = CornerRadius::same(2);
    ui.painter().rect_filled(rect, radius, brand::SURFACE_RAISED);
    let time = ui.input(|i| i.time) as f32;
    let turn = 0.5 - 0.5 * (time * 1.8).cos();
    let piece = rect.width() * 0.25;
    let left = rect.left() + (rect.width() - piece) * turn;
    let piece = Rect::from_min_size(Pos2::new(left, rect.top()), Vec2::new(piece, 4.0));
    ui.painter().rect_filled(piece, radius, brand::ROSE);
    ui.ctx().request_repaint_after(Duration::from_millis(16));
}

fn sheet(window: &mut VideoWindow, app: &App, ui: &mut Ui, space: Rect) -> Answer {
    let list = window.sheet.as_ref().is_some_and(|sheet| !sheet.ticked.is_empty());
    let tight = space.width() < 1000.0 || space.height() < 600.0;
    let (pad, gap, side, edge) = if tight { (20, 16.0, 264.0, 16.0) } else { (24, 24.0, 352.0, 24.0) };
    let beside = if list { side + gap } else { 0.0 };
    let width = (space.width() - edge * 2.0 - beside).min(720.0);
    let at = window.place(space, width + beside);
    // Border and padding, the rule with its space, and the bottom row.
    let fixed = 2.0 + pad as f32 * 2.0 + 41.0 + ROW;
    let room = (space.height() - 32.0 - fixed).max(120.0);

    let mut answer = Answer::Stay;
    let height = card(ui, at, width, pad, |ui| {
        let Some(sheet) = window.sheet.as_mut() else {
            return;
        };
        scroll(ui, "video-choices", room, |ui| {
            about(sheet, ui, tight);
            ui.add_space(20.0);
            choices(sheet, ui);
        });
        rule(ui);
        answer = bottom(sheet, &mut window.folder, &mut window.browse, app, ui);
    });
    if let Some(sheet) = window.sheet.as_mut().filter(|_| list) {
        let at = Pos2::new(at.x + width + gap, at.y);
        // As tall as the main card, so a long list scrolls within that height.
        playlist(sheet, ui, at, side, window.height);
    }
    window.settle(height, ui.ctx());
    answer
}

/// Scrolls its contents once they are taller than `most`. The bar stands in the
/// card's padding, clear of the figures on the right.
fn scroll(ui: &mut Ui, id: &str, most: f32, add: impl FnOnce(&mut Ui)) {
    let width = ui.available_width();
    let mut room = ui.available_rect_before_wrap();
    room.max.x += 14.0;
    let mut wide = ui.new_child(UiBuilder::new().max_rect(room));
    // Always visible: it is the only sign that there is more below.
    wide.spacing_mut().scroll.dormant_handle_opacity = 0.6;
    let content = ScrollArea::vertical()
        .id_salt(id)
        .max_height(most)
        .auto_shrink([false, true])
        .show(&mut wide, |ui| {
            ui.set_max_width(width);
            add(ui);
        })
        .content_size
        .y;
    ui.allocate_space(Vec2::new(width, content.min(most)));
}

fn rule(ui: &mut Ui) {
    ui.add_space(20.0);
    widgets::divider(ui);
    ui.add_space(20.0);
}

/// The picture, the title and what is known about the video.
fn about(sheet: &mut Sheet, ui: &mut Ui, tight: bool) {
    let size = if tight { Vec2::new(192.0, 108.0) } else { Vec2::new(256.0, 144.0) };
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        picture(sheet, ui, rect);
        ui.add_space(20.0);
        ui.vertical(|ui| {
            let mut title = LayoutJob::simple(
                sheet.page.title.clone(),
                brand::medium(16.0),
                brand::INK,
                ui.available_width(),
            );
            title.wrap.max_rows = 2;
            // The whole title appears on hover when it does not fit.
            ui.add(Label::new(title));
            if let Some(channel) = &sheet.page.channel {
                ui.add_space(4.0);
                ui.add(Label::new(RichText::new(channel).color(brand::MUTED)).truncate());
            }
            let uploaded = sheet.page.uploaded.as_ref().map(|day| format!("uploaded {day}"));
            let length = sheet.page.seconds.filter(|seconds| *seconds > 0).map(length_in_words);
            let facts: Vec<String> = length.into_iter().chain(uploaded).collect();
            if !facts.is_empty() {
                ui.add_space(4.0);
                ui.label(RichText::new(facts.join(", ")).size(12.0).color(brand::DIM));
            }
            ui.add_space(if tight { 12.0 } else { 20.0 });
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if choice(ui, "Video", !sheet.audio_only) {
                    sheet.audio_only = false;
                }
                if choice(ui, "Audio only", sheet.audio_only) {
                    sheet.audio_only = true;
                }
            });
        });
    });
}

fn picture(sheet: &Sheet, ui: &Ui, rect: Rect) {
    let painter = ui.painter();
    let radius = CornerRadius::same(8);
    if let Some(texture) = &sheet.picture {
        // Filled, never stretched: whatever has another shape loses its edges.
        let shape = texture.size_vec2();
        let scale = (rect.width() / shape.x).max(rect.height() / shape.y);
        let part = Vec2::new(rect.width() / (shape.x * scale), rect.height() / (shape.y * scale));
        egui::Image::from_texture((texture.id(), rect.size()))
            .uv(Rect::from_center_size(Pos2::new(0.5, 0.5), part))
            .corner_radius(radius)
            .paint_at(ui, rect);
    } else {
        painter.rect_filled(rect, radius, brand::SURFACE_RAISED);
        let c = rect.center();
        let play = vec![c + Vec2::new(-8.0, -11.0), c + Vec2::new(11.0, 0.0), c + Vec2::new(-8.0, 11.0)];
        painter.add(egui::Shape::convex_polygon(play, brand::ROSE, Stroke::NONE));
    }
    if let Some(seconds) = sheet.page.seconds.filter(|seconds| *seconds > 0) {
        let text = painter.layout_no_wrap(
            format_clock(seconds as f64),
            FontId::proportional(11.0),
            brand::INK,
        );
        let size = Vec2::new(text.size().x + 12.0, 18.0);
        let badge = Rect::from_min_size(rect.max - size - Vec2::splat(8.0), size);
        painter.rect_filled(badge, CornerRadius::same(4), Color32::from_black_alpha(190));
        painter.galley(badge.center() - text.size() * 0.5, text, brand::INK);
    }
}

fn choices(sheet: &mut Sheet, ui: &mut Ui) {
    let alone = sheet.only_shown();
    let size = |bytes: Option<u64>| bytes.filter(|_| alone).map(format_bytes).unwrap_or_default();
    ui.label(RichText::new(if sheet.audio_only { "Format" } else { "Quality" }).color(brand::MUTED));
    ui.add_space(8.0);
    if sheet.audio_only {
        let kinds = [
            (AudioKind::Mp3, "MP3", "Plays everywhere"),
            (AudioKind::M4a, "M4A", "Closest to the original"),
        ];
        let rows = kinds.map(|(kind, name, note)| {
            let choice = VideoChoice { audio: Some(kind), ..Default::default() };
            (name.to_string(), note, size(engine::estimate(&sheet.page, &choice)))
        });
        let mut chosen = kinds.iter().position(|(kind, ..)| *kind == sheet.kind).unwrap_or(0);
        rows_to_pick(ui, "video-kinds", &rows, &mut chosen);
        sheet.kind = kinds[chosen.min(1)].0;
    } else if sheet.page.qualities.is_empty() {
        // Some pages offer one file and say nothing about it.
        let only = [("Best available".to_string(), "", String::new())];
        rows_to_pick(ui, "video-qualities", &only, &mut 0);
    } else {
        let rows: Vec<_> = sheet
            .page
            .qualities
            .iter()
            .map(|quality| {
                let name = format!("{}p", quality.height);
                // The engine's note for 1440p says the height again.
                let note = quality.note.trim_start_matches(name.as_str()).trim_start();
                (name, note, size(quality.bytes))
            })
            .collect();
        rows_to_pick(ui, "video-qualities", &rows, &mut sheet.quality);
    }

    rule(ui);
    if !alone {
        let line = if sheet.count() == 1 {
            "For a part or subtitles of this one, paste its own link"
        } else {
            "A part or subtitles can be chosen when one video is ticked"
        };
        ui.add(Label::new(RichText::new(line).size(12.0).color(brand::DIM)).wrap());
        return;
    }
    part(sheet, ui);
    if !sheet.audio_only && !sheet.page.subtitles.is_empty() {
        ui.add_space(12.0);
        subtitles(sheet, ui);
    }
}

fn part(sheet: &mut Sheet, ui: &mut Ui) {
    let length = sheet.length();
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 32.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            if tick(ui, sheet.part, "Only download a part") {
                sheet.part = !sheet.part;
            }
            if !sheet.part {
                return;
            }
            let wrong = sheet.times().err();
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let wide = if length.map_or(true, |length| length >= 3600) { 60.0 } else { 44.0 };
                let to = time_field(ui, &mut sheet.to, wide, wrong.is_some());
                ui.label(RichText::new("to").size(12.0).color(brand::DIM));
                let from = time_field(ui, &mut sheet.from, wide, wrong.is_some());
                if let Some(reason) = &wrong {
                    let text = RichText::new(reason).size(12.0).color(brand::WARN);
                    ui.add(Label::new(text).truncate());
                }
                if let Ok(times) = sheet.times() {
                    sheet.range = times;
                    // Written out in full once the caret has left.
                    if from {
                        sheet.from = clock(times.0);
                    }
                    if to {
                        sheet.to = clock(times.1);
                    }
                }
            });
        },
    );
    if let Some(length) = length.filter(|length| sheet.part && *length > 1) {
        ui.add_space(8.0);
        if track(ui, &mut sheet.range, length) {
            sheet.from = clock(sheet.range.0);
            sheet.to = clock(sheet.range.1);
        }
    }
}

fn subtitles(sheet: &mut Sheet, ui: &mut Ui) {
    ui.allocate_ui_with_layout(
        Vec2::new(ui.available_width(), 32.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            if tick(ui, sheet.subtitles, "Subtitles") {
                sheet.subtitles = !sheet.subtitles;
            }
            if !sheet.subtitles {
                return;
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let place = |inside: bool| if inside { "Inside the video" } else { "Separate file" };
                picker_box(ui, "video-subtitle-place", 148.0, place(sheet.inside), |ui| {
                    for inside in [true, false] {
                        if entry(ui, sheet.inside == inside, place(inside)) {
                            sheet.inside = inside;
                        }
                    }
                });
                let name = |subtitle: &engine::Subtitle| {
                    if subtitle.automatic {
                        format!("{}, automatic", subtitle.name)
                    } else {
                        subtitle.name.clone()
                    }
                };
                let chosen = sheet.page.subtitles.get(sheet.language).map(name).unwrap_or_default();
                picker_box(ui, "video-subtitle-language", 172.0, &chosen, |ui| {
                    for (index, subtitle) in sheet.page.subtitles.iter().enumerate() {
                        if entry(ui, sheet.language == index, &name(subtitle)) {
                            sheet.language = index;
                        }
                    }
                });
            });
        },
    );
}

fn picker_box(ui: &mut Ui, id: &str, width: f32, chosen: &str, add: impl FnOnce(&mut Ui)) {
    ui.spacing_mut().interact_size.y = 32.0;
    ui.spacing_mut().button_padding = Vec2::new(12.0, 6.0);
    let response = egui::ComboBox::from_id_salt(id)
        .width(width)
        .height(240.0)
        .truncate()
        .selected_text(RichText::new(chosen).color(brand::MUTED))
        .show_ui(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.set_min_width(width);
            add(ui);
        })
        .response;
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    if response.has_focus() {
        focus_ring(ui, response.rect, brand::R_PILL);
    }
}

fn entry(ui: &mut Ui, on: bool, text: &str) -> bool {
    ui.selectable_label(on, text).on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn bottom(
    sheet: &Sheet,
    folder: &mut String,
    browse: &mut Option<Receiver<Option<PathBuf>>>,
    app: &App,
    ui: &mut Ui,
) -> Answer {
    let mut answer = Answer::Stay;
    let blocked = sheet.blocked();
    let size = Vec2::new(ui.available_width(), ROW);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        // What a control that is off fades into. The theme's is see-through, and
        // egui draws nothing at all then.
        ui.visuals_mut().widgets.noninteractive.weak_bg_fill = brand::SURFACE;
        let button = ui.add_enabled_ui(blocked.is_none(), |ui| {
            if widgets::pill(ui, &sheet.button(), Pill::Primary) {
                answer = Answer::Download;
            }
        });
        if let Some(reason) = blocked {
            button.response.on_hover_text(reason);
        }
        if widgets::pill(ui, "Cancel", Pill::Quiet) {
            answer = Answer::Cancel;
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.label(RichText::new("Save to").size(12.0).color(brand::DIM));
            ui.scope(|ui| {
                // Room for Browse, which follows the folder however long it is.
                ui.set_max_width((ui.available_width() - 96.0).max(0.0));
                let name = RichText::new(folder.as_str()).color(brand::MUTED);
                ui.add(Label::new(name).truncate());
            });
            if widgets::pill(ui, "Browse", Pill::Quiet) && browse.is_none() {
                let owner = app.window.as_ref().map_or(0, |window| window.handle());
                *browse = Some(picker::pick_folder(owner, Path::new(folder.trim())));
            }
        });
    });
    answer
}

fn playlist(sheet: &mut Sheet, ui: &mut Ui, at: Pos2, width: f32, most: f32) {
    let Some(list) = &sheet.page.playlist else {
        return;
    };
    let ticked = &mut sheet.ticked;
    let count = ticked.iter().filter(|on| **on).count();
    let caption = "One quality for every ticked video. One that doesn't have it gets the next below";
    card(ui, at, width, 20, |ui| {
        ui.horizontal(|ui| {
            ui.label(RichText::new("Playlist").font(brand::medium(16.0)).color(brand::INK))
                .on_hover_text(&list.title);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                let line = format!("{count} of {} selected", ticked.len());
                ui.label(RichText::new(line).size(12.0).color(brand::DIM));
            });
        });
        ui.add_space(8.0);
        // Header, links and caption around the rows, with the card's padding.
        let room = (most - 190.0).max(ENTRY * 4.0);
        scroll(ui, "video-playlist", room, |ui| {
            // Only the rows in sight are laid out: a list can hold hundreds.
            let (all, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), ENTRY * list.entries.len() as f32),
                Sense::hover(),
            );
            let seen = ui.clip_rect();
            let first = ((seen.top() - all.top()) / ENTRY).max(0.0) as usize;
            let last = ((seen.bottom() - all.top()) / ENTRY).max(0.0).ceil() as usize;
            for index in first..last.min(list.entries.len()).min(ticked.len()) {
                let min = all.min + Vec2::new(0.0, ENTRY * index as f32);
                let row = Rect::from_min_size(min, Vec2::new(all.width(), ENTRY));
                if playlist_row(ui, row, index, &list.entries[index], ticked[index]) {
                    ticked[index] = !ticked[index];
                }
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if widgets::pill(ui, "Select all", Pill::Quiet) {
                ticked.fill(true);
            }
            if widgets::pill(ui, "None", Pill::Quiet) {
                ticked.fill(false);
            }
        });
        ui.add_space(12.0);
        ui.add(Label::new(RichText::new(caption).size(12.0).color(brand::DIM)).wrap());
    });
}

fn playlist_row(ui: &mut Ui, row: Rect, index: usize, entry: &PlaylistEntry, on: bool) -> bool {
    let response = ui
        .interact(row, Id::new(("video-entry", index)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    let hover = ui.ctx().animate_bool_with_time(response.id, response.hovered(), 0.12);
    let middle = row.center().y;
    tick_box(ui, Pos2::new(row.left() + 8.0, middle), on, hover);
    let painter = ui.painter();
    let mut end = row.right();
    if let Some(seconds) = entry.seconds.filter(|seconds| *seconds > 0) {
        let length = painter.layout_no_wrap(
            format_clock(seconds as f64),
            FontId::proportional(12.0),
            brand::DIM,
        );
        end -= length.size().x;
        painter.galley(Pos2::new(end, middle - length.size().y * 0.5), length, brand::DIM);
        end -= 12.0;
    }
    let ink = if on { brand::INK } else { brand::mix(brand::MUTED, brand::INK, hover) };
    let left = row.left() + 24.0;
    let body = FontId::proportional(13.0);
    let mut title = LayoutJob::simple(entry.title.clone(), body, ink, (end - left).max(24.0));
    title.wrap.max_rows = 1;
    title.wrap.break_anywhere = true;
    let title = painter.layout_job(title);
    let cut = title.elided;
    painter.galley(Pos2::new(left, middle - title.size().y * 0.5), title, ink);
    if response.has_focus() {
        focus_ring(ui, row.expand2(Vec2::new(6.0, -4.0)), brand::R_PILL);
        response.scroll_to_me(None);
    }
    let clicked = response.clicked();
    if cut {
        response.on_hover_text(&entry.title);
    }
    clicked
}

/// One of a few answers side by side.
fn choice(ui: &mut Ui, label: &str, on: bool) -> bool {
    let text = ui.painter().layout_no_wrap(
        label.to_owned(),
        FontId::proportional(13.0),
        Color32::PLACEHOLDER,
    );
    let size = Vec2::new(text.size().x + 26.0, 32.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let hover = ui.ctx().animate_bool_with_time(response.id, response.hovered(), 0.12);
    let (fill, border, ink) = if on {
        (brand::ROSE_DEEP, brand::ROSE, brand::INK)
    } else {
        (
            brand::SURFACE_RAISED,
            brand::mix(brand::hairline(), brand::ROSE, hover),
            brand::mix(brand::MUTED, brand::INK, hover),
        )
    };
    let radius = CornerRadius::same(8);
    ui.painter().rect(rect, radius, fill, Stroke::new(1.0_f32, border), StrokeKind::Inside);
    ui.painter().galley(rect.center() - text.size() * 0.5, text, ink);
    if response.has_focus() {
        focus_ring(ui, rect, 8);
    }
    response.clicked()
}

/// A list to pick one row from: name, note, and a figure on the right. It is one
/// control, so the arrow keys move the choice instead of the keyboard focus.
fn rows_to_pick(ui: &mut Ui, id: &str, rows: &[(String, &str, String)], chosen: &mut usize) {
    if rows.is_empty() {
        return;
    }
    let size = Vec2::new(ui.available_width(), ROW * rows.len() as f32);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let response = ui.interact(rect, Id::new(id), Sense::click());
    let row_at = |at: Pos2| (((at.y - rect.top()) / ROW).max(0.0) as usize).min(rows.len() - 1);
    let row_rect = |index: usize| {
        let min = rect.min + Vec2::new(0.0, ROW * index as f32);
        Rect::from_min_size(min, Vec2::new(rect.width(), ROW))
    };
    if let Some(at) = response.interact_pointer_pos().filter(|_| response.clicked()) {
        *chosen = row_at(at);
    }

    let focused = response.has_focus();
    if focused {
        let filter = EventFilter { vertical_arrows: true, ..Default::default() };
        ui.memory_mut(|memory| memory.set_focus_lock_filter(response.id, filter));
    }
    let free = ui.memory(|memory| memory.focused().is_none() && !memory.any_popup_open());
    if focused || free {
        let (up, down) = ui.input_mut(|i| {
            let up = i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp);
            (up, i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown))
        });
        if up + down > 0 {
            *chosen = (*chosen + down).saturating_sub(up).min(rows.len() - 1);
            ui.scroll_to_rect(row_rect(*chosen), None);
        }
    }

    let hovered = response.hover_pos().map(row_at);
    if hovered.is_some() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    let painter = ui.painter();
    for (index, (name, note, figure)) in rows.iter().enumerate() {
        let row = row_rect(index);
        let on = index == *chosen;
        if on {
            painter.rect_filled(row, CornerRadius::same(8), brand::ROSE_DEEP);
        } else if hovered == Some(index) {
            painter.rect_filled(row, CornerRadius::same(8), brand::SURFACE_RAISED);
        }
        if on && focused {
            focus_ring(ui, row, 8);
        }
        let ink = if on || hovered == Some(index) { brand::INK } else { brand::MUTED };
        let body = FontId::proportional(13.0);
        let middle = row.center().y;
        let left = Pos2::new(row.left() + 12.0, middle);
        let name = painter.text(left, Align2::LEFT_CENTER, name, body.clone(), ink);
        let beside = Pos2::new(name.right() + 12.0, middle);
        painter.text(beside, Align2::LEFT_CENTER, note, FontId::proportional(12.0), brand::DIM);
        let right = Pos2::new(row.right() - 12.0, middle);
        painter.text(right, Align2::RIGHT_CENTER, figure, body, ink);
    }
}

/// A tick box with its label; clicking either counts.
fn tick(ui: &mut Ui, on: bool, label: &str) -> bool {
    let font = FontId::proportional(13.0);
    let text = ui.painter().layout_no_wrap(label.to_owned(), font, brand::INK);
    let size = Vec2::new(24.0 + text.size().x, 32.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let hover = ui.ctx().animate_bool_with_time(response.id, response.hovered(), 0.12);
    tick_box(ui, Pos2::new(rect.left() + 8.0, rect.center().y), on, hover);
    let at = Pos2::new(rect.left() + 24.0, rect.center().y - text.size().y * 0.5);
    ui.painter().galley(at, text, brand::INK);
    if response.has_focus() {
        focus_ring(ui, rect.expand2(Vec2::new(6.0, 0.0)), brand::R_PILL);
    }
    response.clicked()
}

fn tick_box(ui: &Ui, centre: Pos2, on: bool, hover: f32) {
    let rect = Rect::from_center_size(centre, Vec2::splat(16.0));
    let radius = CornerRadius::same(4);
    let painter = ui.painter();
    if on {
        painter.rect_filled(rect, radius, brand::mix(brand::ACCENT, brand::ACCENT_BRIGHT, hover * 0.6));
        let mark = [(-3.5, 0.2), (-1.0, 2.8), (3.8, -2.8)].map(|(x, y)| centre + Vec2::new(x, y));
        let ink = Color32::from_rgb(0x15, 0x12, 0x0C);
        painter.add(egui::Shape::line(mark.to_vec(), Stroke::new(1.6_f32, ink)));
    } else {
        let border = Stroke::new(1.0_f32, brand::mix(brand::ROSE, brand::ACCENT, hover));
        painter.rect_stroke(rect, radius, border, StrokeKind::Inside);
    }
}

fn focus_ring(ui: &Ui, rect: Rect, radius: u8) {
    let ring = Stroke::new(1.0_f32, brand::ACCENT);
    ui.painter().rect_stroke(rect, CornerRadius::same(radius), ring, StrokeKind::Inside);
}

/// True when the caret has just left the field.
fn time_field(ui: &mut Ui, text: &mut String, width: f32, wrong: bool) -> bool {
    let border = if wrong { brand::WARN } else { brand::hairline() };
    Frame::new()
        .fill(brand::SURFACE_RAISED)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(Margin::symmetric(8, 7))
        .show(ui, |ui| {
            ui.add(
                egui::TextEdit::singleline(text)
                    .frame(false)
                    .margin(Margin::ZERO)
                    .horizontal_align(Align::Center)
                    .char_limit(9)
                    .hint_text(RichText::new("mm:ss").color(brand::DIM))
                    .desired_width(width),
            )
        })
        .inner
        .lost_focus()
}

/// The length of the video with a handle at each end of the part. True when one
/// of them moved.
fn track(ui: &mut Ui, range: &mut (u32, u32), length: u32) -> bool {
    let before = *range;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::hover());
    let line = Rect::from_center_size(rect.center(), Vec2::new(rect.width() - 12.0, 4.0));
    let x_of = |second: u32| line.left() + line.width() * (second as f32 / length as f32).min(1.0);
    let second_at = |x: f32| {
        let share = ((x - line.left()) / line.width()).clamp(0.0, 1.0);
        (share * length as f32).round() as u32
    };
    let move_to = |range: &mut (u32, u32), end: bool, second: u32| {
        if end {
            range.1 = second.clamp(range.0.saturating_add(1).min(length), length);
        } else {
            range.0 = second.min(range.1.saturating_sub(1));
        }
    };

    // A click beside the handles brings the nearer one there.
    let whole = ui.interact(rect, Id::new("video-part"), Sense::click());
    if let Some(at) = whole.interact_pointer_pos().filter(|_| whole.clicked()) {
        let end = (at.x - x_of(range.1)).abs() < (at.x - x_of(range.0)).abs();
        move_to(range, end, second_at(at.x));
    }
    if whole.hovered() {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    // The one with more room to move goes on top, so two handles in one place
    // can still be pulled apart.
    let order = if (range.0 as u64 + range.1 as u64) > length as u64 { [true, false] } else { [false, true] };
    let mut handles = Vec::new();
    for end in order {
        let at = Pos2::new(x_of(if end { range.1 } else { range.0 }), line.center().y);
        let grip = Rect::from_center_size(at, Vec2::splat(24.0));
        let handle = ui.interact(grip, Id::new(("video-part", end)), Sense::click_and_drag());
        if let Some(at) = handle.interact_pointer_pos().filter(|_| handle.dragged()) {
            move_to(range, end, second_at(at.x));
        }
        if handle.has_focus() {
            let filter = EventFilter { horizontal_arrows: true, ..Default::default() };
            let (back, on) = ui.input_mut(|i| {
                let back = i.count_and_consume_key(Modifiers::NONE, Key::ArrowLeft);
                (back, i.count_and_consume_key(Modifiers::NONE, Key::ArrowRight))
            });
            ui.memory_mut(|memory| memory.set_focus_lock_filter(handle.id, filter));
            let now = if end { range.1 } else { range.0 };
            move_to(range, end, (now + on as u32).saturating_sub(back as u32));
        }
        if handle.hovered() || handle.dragged() {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
        }
        handles.push((end, handle));
    }

    let painter = ui.painter();
    let radius = CornerRadius::same(2);
    painter.rect_filled(line, radius, brand::SURFACE_RAISED);
    let mut taken = line;
    taken.min.x = x_of(range.0);
    taken.max.x = x_of(range.1);
    painter.rect_filled(taken, radius, brand::ACCENT);
    for (end, handle) in handles {
        let at = Pos2::new(x_of(if end { range.1 } else { range.0 }), line.center().y);
        let live = handle.hovered() || handle.dragged();
        let grown = ui.ctx().animate_bool_with_time(handle.id, live, 0.12);
        painter.circle_filled(at, 6.0 + grown, brand::INK);
        if handle.has_focus() {
            painter.circle_stroke(at, 9.0, Stroke::new(1.0_f32, brand::ACCENT));
        }
    }
    *range != before
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{Playlist, Subtitle, VideoQuality};

    fn page() -> VideoPage {
        let quality = |height, bytes| VideoQuality { height, note: "", bytes: Some(bytes) };
        VideoPage {
            title: "Sailing the north coast".into(),
            seconds: Some(1122),
            qualities: vec![quality(2160, 2000), quality(1080, 400), quality(720, 200)],
            subtitles: vec![Subtitle { code: "en".into(), name: "English".into(), automatic: false }],
            ..Default::default()
        }
    }

    fn with_playlist() -> VideoPage {
        let entry = |id: &str| PlaylistEntry {
            url: format!("https://www.youtube.com/watch?v={id}"),
            title: id.to_uppercase(),
            seconds: Some(60),
        };
        let entries = vec![entry("a"), entry("b"), entry("c")];
        VideoPage { playlist: Some(Playlist { title: "Boats".into(), entries }), ..page() }
    }

    #[test]
    fn a_time_is_read_as_minutes_or_hours() {
        assert_eq!(seconds_of("02:10"), Some(130));
        assert_eq!(seconds_of(" 2:10 "), Some(130));
        assert_eq!(seconds_of("75:00"), Some(4500));
        assert_eq!(seconds_of("1:02:10"), Some(3730));
        for wrong in ["", "130", "2:1", "2:60", "1:60:00", "1:2:03", "a:10", "-1:10", "1:2:3:4", "٢:10", ":10"] {
            assert_eq!(seconds_of(wrong), None, "{wrong}");
        }
        for seconds in [0, 59, 130, 3599, 3600, 45_296] {
            assert_eq!(seconds_of(&clock(seconds)), Some(seconds));
        }
        assert_eq!(clock(585), "09:45");
        assert_eq!(clock(3730), "1:02:10");
    }

    #[test]
    fn a_length_reads_like_a_sentence() {
        assert_eq!(length_in_words(42), "42 s");
        assert_eq!(length_in_words(1122), "18 min 42 s");
        assert_eq!(length_in_words(3840), "1 h 4 min");
    }

    #[test]
    fn the_button_says_what_it_does() {
        assert_eq!(button_text(1, false, Some(412 << 20)), "Download 412 MB");
        assert_eq!(button_text(1, false, None), "Download");
        assert_eq!(button_text(0, false, None), "Download");
        assert_eq!(button_text(3, false, None), "Download 3 videos");
        assert_eq!(button_text(3, true, None), "Download 3 audio files");
    }

    #[test]
    fn a_page_opens_on_full_hd_or_the_nearest_below() {
        assert_eq!(Sheet::new(page(), None, "x").choice().height, Some(1080));
        let mut large = page();
        large.qualities.truncate(1);
        assert_eq!(Sheet::new(large, None, "x").choice().height, Some(2160));
        let mut unknown = page();
        unknown.qualities.clear();
        assert_eq!(Sheet::new(unknown, None, "x").choice().height, None);
    }

    #[test]
    fn a_wrong_time_keeps_the_button_off() {
        let mut sheet = Sheet::new(page(), None, "x");
        sheet.part = true;
        assert_eq!(sheet.times(), Ok((0, 1122)));
        (sheet.from, sheet.to) = ("02:10".into(), "09:45".into());
        assert_eq!(sheet.choice().part, Some((130, 585)));
        assert_eq!(sheet.blocked(), None);
        for (from, to) in [("02:10", "02:10"), ("09:45", "02:10"), ("02:10", "18:43"), ("02:10", "9")] {
            (sheet.from, sheet.to) = (from.into(), to.into());
            assert!(sheet.blocked().is_some(), "{from} to {to}");
        }
        sheet.part = false;
        assert_eq!(sheet.blocked(), None);
        assert_eq!(sheet.choice().part, None);
    }

    #[test]
    fn a_link_into_a_playlist_ticks_that_video_only() {
        let sheet = Sheet::new(with_playlist(), None, "https://www.youtube.com/watch?v=b&list=L");
        assert_eq!(sheet.ticked, [false, true, false]);
        assert!(sheet.only_shown());
        assert_eq!(sheet.wanted("link")[0].1, "B");

        let sheet = Sheet::new(with_playlist(), None, "https://www.youtube.com/playlist?list=L");
        assert_eq!(sheet.count(), 3);

        // Past the entries that were read, so it is put in front of them.
        let link = "https://youtu.be/z?list=L";
        let sheet = Sheet::new(with_playlist(), None, link);
        assert_eq!(sheet.ticked, [true, false, false, false]);
        assert_eq!(sheet.wanted("link"), [(link.to_string(), "Sailing the north coast".to_string())]);
    }

    #[test]
    fn a_part_and_subtitles_are_for_the_video_shown() {
        let mut sheet = Sheet::new(with_playlist(), None, "https://www.youtube.com/watch?v=b&list=L");
        (sheet.part, sheet.subtitles) = (true, true);
        assert!(sheet.choice().part.is_some() && sheet.choice().subtitles.is_some());
        sheet.ticked[2] = true;
        assert!(sheet.choice().part.is_none() && sheet.choice().subtitles.is_none());
        assert_eq!(sheet.button(), "Download 2 videos");
        sheet.ticked[1] = false;
        assert!(sheet.choice().part.is_none() && sheet.choice().subtitles.is_none());
        assert_eq!(sheet.button(), "Download");
        sheet.ticked[2] = false;
        assert!(sheet.blocked().is_some());
    }

    #[test]
    fn sound_only_takes_no_subtitles() {
        let mut sheet = Sheet::new(page(), None, "x");
        (sheet.audio_only, sheet.subtitles) = (true, true);
        let choice = sheet.choice();
        assert_eq!((choice.audio, choice.subtitles), (Some(AudioKind::Mp3), None));
    }
}
