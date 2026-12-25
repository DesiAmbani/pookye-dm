//! The rows of the Downloads page: downloads in the list, and past ones.
//!
//! A row is a flat line in a list, the way QDM's are: no card around it and a
//! hairline underneath. A finished download is its name, size and date; one that
//! is not has a progress bar, the pieces under it and a facts line as well.
//! Per-stream tracks, the statistics tiles and the speed chart live behind the
//! chevron. Every row ends in the same column of buttons: the one action its
//! state calls for, its folder, `···` with the rest, and the chevron.

use super::prelude::*;
use crate::engine::convert::targets;
use super::{
    bars::{progress, segment, sparkline},
    controls::{check, control, pill, pill_sized, Pill},
    files::host_of,
    icons::{icon, Icon},
    surfaces::section_label,
};
use crate::engine::adapters::short_name;
use crate::store::HistoryEntry;

/// The width every row's main button has at least, so they line up.
const MAIN_W: f32 = 92.0;
/// The side of a square icon button, and of the tile a row starts with.
const ICON_W: f32 = brand::CONTROL_H;
const TILE: f32 = 40.0;

/// `colours` holds one per network the job uses. `picking` is true while any row
/// is selected, and then every row shows its tick.
pub(crate) fn download_row(
    ui: &mut Ui,
    job: &Job,
    colours: &[Color32],
    selected: bool,
    picking: bool,
    expanded: bool,
) -> Option<Action> {
    let mut action = None;

    let (surface, height_id) = surface(ui, egui::Id::new(("row-surface", job.id)));
    let hovered = ui
        .ctx()
        .pointer_hover_pos()
        .is_some_and(|pointer| surface.rect.contains(pointer));
    // QDM selects a row wherever it is clicked. The row's own controls draw
    // after this and override the action when one of them took the click.
    if surface.clicked() {
        action = Some(Action::Toggle(job.id));
    }

    let mut buttons = None;
    // QDM's list is a list, not a stack of cards: the row sits flat on the page
    // and a hairline closes it, so twenty downloads read as twenty lines.
    let row = egui::Frame::new()
        .fill(if selected {
            brand::mix(brand::glass(), brand::ROSE_DEEP, 1.0)
        } else {
            Color32::TRANSPARENT
        })
        .inner_margin(ROW_MARGIN)
        .show(ui, |ui| {
            let name = job.display_name();
            let (detail, tint) = detail_line(job);
            head(
                ui,
                &name,
                &detail,
                tint,
                |ui| {
                    let (rect, _) = ui.allocate_exact_size(Vec2::splat(TILE), Sense::hover());
                    // The tick is always there for the keyboard; the tile covers
                    // it until it is wanted.
                    let tick = ui.put(rect, |ui: &mut Ui| check(ui, job.id, selected));
                    if tick.clicked() {
                        action = Some(Action::Toggle(job.id));
                    }
                    if !(hovered || picking || tick.has_focus()) {
                        file_tile(ui, rect, &name);
                    }
                },
                |ui| {
                    if let Some(chosen) = row_actions(ui, job, expanded) {
                        buttons = Some(chosen);
                    }
                },
            );
            if buttons.is_some() {
                action = buttons;
            }

            if job.status != Status::Completed {
                ui.add_space(8.0);
                progress(
                    ui,
                    egui::Id::new(("row-progress", job.id)),
                    job.percent().unwrap_or(0.0),
                    6.0,
                    match job.status {
                        Status::Paused | Status::Cancelled => {
                            brand::mix(brand::ACCENT, brand::BG, 0.45)
                        }
                        Status::Failed => Color32::from_rgb(0xD9, 0x70, 0x5F),
                        _ => brand::ACCENT,
                    },
                );
            }

            // QDM shows the ranges at work under the bar; the expanded row has
            // the same tracks with their labels, so only one copy is drawn.
            if !expanded && job.status == Status::Downloading {
                let segments = job.progress.snapshot_segments();
                if segments.len() > 1 {
                    ui.add_space(4.0);
                    segment_strip(ui, job.id, &segments, colours, 2.0);
                    legend(ui, job, colours);
                }
            }

            if job.status != Status::Completed {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let total = job.progress.total();
                    let bytes = job.progress.bytes();
                    let mut facts = Vec::new();
                    if total > 0 {
                        facts.push(format!("{} of {}", format_bytes(bytes), format_bytes(total)));
                    } else if bytes > 0 {
                        facts.push(format!("{} downloaded", format_bytes(bytes)));
                    }
                    if job.status == Status::Downloading {
                        if let Some(left) = job.seconds_left() {
                            let eta = format_eta(left);
                            if !eta.is_empty() {
                                facts.push(eta);
                            }
                        }
                    }
                    if let Some(error) = &job.error {
                        facts.push(error.clone());
                    }
                    let facts = facts.join("  ·  ");
                    // The state first, so that a long reason gives way to it.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(
                            RichText::new(state_label(job.status, job.percent()))
                                .font(brand::medium(brand::SMALL))
                                .color(brand::MUTED),
                        );
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let colour = if job.error.is_some() { brand::BAD } else { brand::DIM };
                            let line = RichText::new(&facts).size(brand::SMALL).color(colour);
                            ui.add(egui::Label::new(line).truncate()).on_hover_text(&facts);
                        });
                    });
                });
            }

            if expanded {
                ui.add_space(12.0);
                if job.missing {
                    missing_banner(ui, &job.path());
                    ui.add_space(12.0);
                }
                let segments = job.progress.snapshot_segments();
                if segments.len() > 1 {
                    section_label(ui, "Pieces of the file");
                    segment_strip(ui, job.id, &segments, colours, 4.0);
                    legend(ui, job, colours);
                    ui.add_space(12.0);
                }
                // QDM's strip: what the file weighs, what carried it, and the
                // speeds and time it took. Tiles share the width so a long
                // adapter name truncates instead of pushing the strip apart.
                let tiles = [
                    ("Size", size_label(job.progress.total())),
                    ("Networks", networks_label(&job.networks)),
                    ("Peak", format_speed(job.peak)),
                    ("Average", format_speed(job.average_speed())),
                    ("Time", format_duration(job.elapsed_secs())),
                ];
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let width = (ui.available_width()
                        - 8.0 * (tiles.len() as f32 - 1.0))
                        / tiles.len() as f32;
                    for (label, value) in tiles {
                        stat(ui, width, label, value);
                    }
                });
                if job.history.len() > 1 {
                    ui.add_space(12.0);
                    section_label(ui, "Speed over the transfer");
                    sparkline(ui, &job.history, 58.0);
                }
            }
        });

    ui.ctx()
        .data_mut(|data| data.insert_temp(height_id, row.response.rect.height()));

    let mut menu_action = None;
    surface.context_menu(|ui| {
        menu_action = row_menu(ui, job);
    });
    if let Some(chosen) = menu_action {
        action = Some(chosen);
    }

    close_row(ui, row.response.rect);
    action
}

/// The area of the row about to be drawn, for a right-click anywhere on it. It
/// comes from the row's last measured height and is registered before the row's
/// own controls draw, so those keep first claim on their clicks. The second value
/// is where the row puts its height for the next frame.
fn surface(ui: &Ui, id: egui::Id) -> (Response, egui::Id) {
    let height_id = id.with("height");
    let height = ui
        .ctx()
        .data(|data| data.get_temp::<f32>(height_id))
        .unwrap_or(TILE + 24.0);
    let size = Vec2::new(ui.available_width(), height);
    let area = Rect::from_min_size(ui.cursor().min, size);
    (ui.interact(area, id, Sense::click()), height_id)
}

/// A download from an earlier run, or one that was cleared from the list: the
/// same row as a finished download, read from the history. `index` is its place
/// there.
pub(crate) fn past_row(
    ui: &mut Ui,
    entry: &HistoryEntry,
    index: usize,
    gone: bool,
    expanded: bool,
) -> Option<Action> {
    let mut action = None;
    // Named by what it is, not by its place, which shifts when one is removed.
    let id = egui::Id::new(("past-row", entry.finished_at, &entry.url));
    let (surface, height_id) = surface(ui, id);
    let row = egui::Frame::new().inner_margin(ROW_MARGIN).show(ui, |ui| {
        let (detail, tint) = finished_line(entry.bytes, entry.finished_at, &entry.url, gone);
        head(
            ui,
            &entry.file_name,
            &detail,
            tint,
            |ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::splat(TILE), Sense::hover());
                file_tile(ui, rect, &entry.file_name);
            },
            |ui| {
                if chevron(ui, expanded).clicked() {
                    action = Some(Action::ToggleDetails(entry.finished_at));
                }
                if let Some(chosen) = overflow(ui, |ui| past_menu(ui, entry, index, gone)) {
                    action = Some(chosen);
                }
                if icon_action(ui, Icon::Folder, "Show in folder") {
                    action = Some(Action::ShowPast(index));
                }
                if gone {
                    if pill_sized(ui, "Download again", Pill::Quiet, MAIN_W) {
                        action = Some(Action::PastAgain(index));
                    }
                } else {
                    if pill_sized(ui, "Open", Pill::Quiet, MAIN_W) {
                        action = Some(Action::OpenPast(index));
                    }
                    if can_convert(&entry.file_name) && pill(ui, "Convert", Pill::Quiet) {
                        action = Some(Action::ConvertPast(index));
                    }
                }
            },
        );
        if expanded {
            ui.add_space(8.0);
            for (label, value) in [("Saved in", &entry.folder), ("Link", &entry.url)] {
                ui.horizontal(|ui| {
                    ui.add_space(TILE + 12.0);
                    ui.label(RichText::new(label).size(brand::SMALL).color(brand::DIM));
                    ui.add(
                        egui::Label::new(RichText::new(value).size(brand::SMALL).color(brand::MUTED))
                            .truncate(),
                    );
                });
            }
        }
    });
    ui.ctx()
        .data_mut(|data| data.insert_temp(height_id, row.response.rect.height()));
    surface.context_menu(|ui| {
        if let Some(chosen) = past_menu(ui, entry, index, gone) {
            action = Some(chosen);
        }
    });
    close_row(ui, row.response.rect);
    action
}

const ROW_MARGIN: egui::Margin = egui::Margin::symmetric(12, 12);

/// The hairline that closes a row off from the next.
fn close_row(ui: &Ui, row: Rect) {
    ui.painter().hline(
        row.x_range(),
        row.bottom() - 0.5,
        Stroke::new(1.0_f32, brand::hairline()),
    );
}

/// A row's first two lines beside its tile, and the buttons at its right edge.
/// The buttons take their room first, and a long name gives way to them; egui
/// shows all of it on hover once it is cut.
fn head(
    ui: &mut Ui,
    name: &str,
    detail: &str,
    tint: Color32,
    tile: impl FnOnce(&mut Ui),
    buttons: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 12.0;
        tile(ui);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                buttons(ui);
            });
            ui.with_layout(egui::Layout::top_down(egui::Align::Min), |ui| {
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.add_space(2.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(name)
                            .font(brand::medium(13.5))
                            .color(brand::INK),
                    )
                    .truncate(),
                );
                ui.add(egui::Label::new(RichText::new(detail).size(brand::SMALL).color(tint)).truncate());
            });
        });
    });
}

/// The quiet line under a job's name, and its colour.
fn detail_line(job: &Job) -> (String, Color32) {
    if job.status == Status::Completed {
        let finished = job.finished_at.unwrap_or_default();
        return finished_line(job.progress.bytes(), finished, &job.url, job.missing);
    }
    if let Some((people, sharing)) = job.swarm() {
        let mut line = "Torrent".to_string();
        if job.status == Status::Downloading {
            line += &match people {
                0 => " · looking for people who have it".to_string(),
                1 => " · 1 person".to_string(),
                count => format!(" · {count} people"),
            };
            if sharing > 0.0 {
                line += &format!(" · sharing at {}", format_speed(sharing));
            }
        }
        return (line, brand::DIM);
    }
    let over = match job.networks.len() {
        0 | 1 => String::new(),
        count => format!(" on {count} networks"),
    };
    let line = format!(
        "{} · {} · {} stream{}{over}",
        host_of(&job.url),
        job.category.label(),
        job.connections,
        if job.connections == 1 { "" } else { "s" }
    );
    (line, brand::DIM)
}

/// The line under a finished download: size, date and site. A file that is not
/// where it was saved says so first.
fn finished_line(bytes: u64, finished: u64, url: &str, gone: bool) -> (String, Color32) {
    let when = crate::store::when_label(finished);
    let facts = [format_bytes(bytes), when, host_of(url)];
    let mut line: Vec<&str> = facts.iter().map(String::as_str).collect();
    line.retain(|fact| !fact.is_empty());
    if gone {
        line.insert(0, "Moved or deleted");
        return (line.join(" · "), brand::WARN);
    }
    (line.join(" · "), brand::DIM)
}

/// What the right end of a job's facts line says about its state.
fn state_label(status: Status, percent: Option<f32>) -> String {
    let state = match status {
        Status::Downloading | Status::Completed => return format_percent(percent),
        Status::Queued => return "Waiting for a free slot".to_string(),
        Status::Paused => "Paused",
        Status::Failed => "Failed",
        Status::Cancelled => "Stopped",
    };
    match percent {
        Some(_) => format!("{state} at {}", format_percent(percent)),
        None => state.to_string(),
    }
}

/// Which colour is which network, and what each has fetched so far. One network
/// needs no telling apart.
fn legend(ui: &mut Ui, job: &Job, colours: &[Color32]) {
    if job.networks.len() < 2 {
        return;
    }
    ui.add_space(4.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        for ((name, bytes), colour) in job.networks.iter().zip(job.network_bytes()).zip(colours) {
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 4.0, *colour);
            ui.label(RichText::new(short_name(name)).size(brand::SMALL).color(brand::MUTED))
                .on_hover_text(name);
            ui.label(RichText::new(format_bytes(bytes)).size(brand::SMALL).color(brand::DIM));
            ui.add_space(8.0);
        }
    });
}

/// The width of each range's track and the gap between them, for a strip
/// `available` wide. Gaps shrink so they never take more than a fifth of it,
/// and a range too short to see still gets a pixel.
///
/// shortcut: a strip runs off the row past about one range per pixel, merge
/// neighbouring ranges if a download ever holds that many.
fn strip_widths(lengths: &[u64], available: f32, gap: f32) -> (Vec<f32>, f32) {
    let count = lengths.len() as f32;
    let gap = gap.min(available * 0.2 / (count - 1.0));
    let mut room = (available - gap * (count - 1.0)) as f64;
    let least = (room / count as f64).min(1.0);
    let mut bytes: f64 = lengths.iter().map(|length| *length as f64).sum();

    // Shortest first, so what the shortest are topped up with comes out of the
    // longer ones, which keep their proportions.
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|index| lengths[*index]);
    let mut widths = vec![0.0; lengths.len()];
    for index in order {
        let length = lengths[index] as f64;
        let width = (room * length / bytes.max(1.0)).max(least);
        widths[index] = width as f32;
        room -= width;
        bytes -= length;
    }
    (widths, gap)
}

/// A job's ranges as one thin track each, every one at its own place and length
/// in the file: the strip under a running download's bar, and the same tracks in
/// the expanded row under their heading. `gap` is the most space between tracks.
fn segment_strip(
    ui: &mut Ui,
    job_id: u64,
    segments: &[(u64, u64, u64, usize)],
    colours: &[Color32],
    gap: f32,
) {
    ui.horizontal(|ui| {
        let lengths: Vec<u64> = segments.iter().map(|(length, ..)| *length).collect();
        let (widths, gap) = strip_widths(&lengths, ui.available_width(), gap);
        ui.spacing_mut().item_spacing.x = gap;
        for ((length, done, start, network), width) in segments.iter().zip(widths) {
            let part = if *length == 0 {
                0.0
            } else {
                *done as f32 / *length as f32
            };
            // Keyed by its first byte, so a range keeps its track when others are
            // added before it, and by its length, so one that is split snaps to its
            // new share instead of sliding back.
            let id = egui::Id::new(("row-seg", job_id, *start, *length));
            let colour = colours.get(*network).copied().unwrap_or(brand::ACCENT);
            segment(ui, id, part, width, colour);
        }
    });
}

fn can_convert(name: &str) -> bool {
    !targets(Path::new(name)).is_empty()
}

/// A job's buttons, from the right edge inwards: what every row has comes first,
/// so it is at the same place in all of them, and the speed is left of them.
fn row_actions(ui: &mut Ui, job: &Job, expanded: bool) -> Option<Action> {
    let mut action = None;
    if chevron(ui, expanded).clicked() {
        action = Some(Action::ToggleDetails(job.id));
    }
    if let Some(chosen) = overflow(ui, |ui| row_menu(ui, job)) {
        action = Some(chosen);
    }
    if icon_action(ui, Icon::Folder, "Show in folder") {
        action = Some(Action::OpenFolder(job.id));
    }
    let (label, main) = match job.status {
        Status::Downloading | Status::Queued => ("Pause", Action::Pause(job.id)),
        Status::Paused => ("Resume", Action::Resume(job.id)),
        Status::Failed | Status::Cancelled => ("Try again", Action::Retry(job.id)),
        Status::Completed if job.missing => ("Download again", Action::DownloadAgain(job.id)),
        Status::Completed => ("Open", Action::OpenFile(job.id)),
    };
    if pill_sized(ui, label, Pill::Quiet, MAIN_W) {
        action = Some(main);
    }
    if job.status == Status::Completed
        && !job.missing
        && can_convert(&job.display_name())
        && pill(ui, "Convert", Pill::Quiet)
    {
        action = Some(Action::Convert(job.id));
    }
    if job.status == Status::Downloading {
        ui.add_space(8.0);
        ui.label(
            RichText::new(format_speed(job.speed))
                .font(brand::medium(brand::BODY))
                .color(brand::ACCENT_BRIGHT),
        );
    }
    action
}

/// One square icon button: quiet until the pointer or the keyboard is on it.
pub(crate) fn icon_action(ui: &mut Ui, kind: Icon, tip: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(ICON_W), Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.10);
    control(ui, &response, egui::WidgetType::Button, tip);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(brand::R_PILL),
        brand::mix(Color32::TRANSPARENT, brand::SURFACE_RAISED, hover),
    );
    icon(
        painter,
        rect.shrink(6.0),
        kind,
        brand::mix(brand::MUTED, brand::INK, hover),
    );
    response.on_hover_text(tip).clicked()
}

/// The `···` control that holds every per-row action, so the compact row needs
/// no button deck of its own.
fn overflow(ui: &mut Ui, menu: impl FnOnce(&mut Ui) -> Option<Action>) -> Option<Action> {
    let mut action = None;
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = Vec2::new(6.0, 1.0);
        ui.spacing_mut().interact_size.y = ICON_W;
        let widgets = &mut ui.style_mut().visuals.widgets;
        widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
        widgets.inactive.bg_stroke = Stroke::NONE;
        widgets.inactive.corner_radius = CornerRadius::same(6);
        widgets.hovered.weak_bg_fill = brand::SURFACE_RAISED;
        widgets.hovered.bg_stroke = Stroke::NONE;
        widgets.hovered.corner_radius = CornerRadius::same(6);
        widgets.active.weak_bg_fill = brand::ROSE;
        widgets.active.bg_stroke = Stroke::NONE;
        widgets.active.corner_radius = CornerRadius::same(6);
        let label = RichText::new("···").font(brand::medium(14.0)).color(brand::MUTED);
        ui.menu_button(label, |ui| {
            action = menu(ui);
        })
        .response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("More");
    });
    action
}

/// The menu behind `···`: the same actions the row used to spell out as pills.
fn row_menu(ui: &mut Ui, job: &Job) -> Option<Action> {
    let mut action = None;
    menu_style(ui);

    match job.status {
        Status::Downloading | Status::Queued => {
            if item(ui, "Pause") {
                action = Some(Action::Pause(job.id));
            }
        }
        Status::Paused => {
            if item(ui, "Resume") {
                action = Some(Action::Resume(job.id));
            }
        }
        _ => {}
    }
    if job.status.is_active() && item(ui, "Stop") {
        action = Some(Action::Cancel(job.id));
    }
    if item(ui, "Show in folder") {
        action = Some(Action::OpenFolder(job.id));
    }
    if job.status == Status::Completed && !job.missing && item(ui, "Open file") {
        action = Some(Action::OpenFile(job.id));
    }
    if job.status == Status::Completed
        && !job.missing
        && can_convert(&job.display_name())
        && item(ui, "Convert")
    {
        action = Some(Action::Convert(job.id));
    }
    if matches!(job.status, Status::Failed | Status::Cancelled) && item(ui, "Try again") {
        action = Some(Action::Retry(job.id));
    }
    if job.status == Status::Completed && item(ui, "Download again") {
        action = Some(Action::DownloadAgain(job.id));
    }
    if item(ui, "Copy link") {
        action = Some(Action::CopyLink(job.url.clone()));
    }
    if job.status.is_finished() {
        ui.separator();
        if item(ui, "Delete file") {
            action = Some(Action::Delete(job.id));
        }
    }
    if !job.status.is_active() && item(ui, "Remove from list") {
        action = Some(Action::Remove(job.id));
    }
    if action.is_some() {
        ui.close_menu();
    }
    action
}

/// The same menu for a past download.
fn past_menu(ui: &mut Ui, entry: &HistoryEntry, index: usize, gone: bool) -> Option<Action> {
    let mut action = None;
    menu_style(ui);
    if !gone && item(ui, "Open file") {
        action = Some(Action::OpenPast(index));
    }
    if !gone && can_convert(&entry.file_name) && item(ui, "Convert") {
        action = Some(Action::ConvertPast(index));
    }
    if item(ui, "Show in folder") {
        action = Some(Action::ShowPast(index));
    }
    if item(ui, "Download again") {
        action = Some(Action::PastAgain(index));
    }
    if item(ui, "Copy link") {
        action = Some(Action::CopyLink(entry.url.clone()));
    }
    ui.separator();
    if item(ui, "Remove from list") {
        action = Some(Action::RemovePast(index));
    }
    if action.is_some() {
        ui.close_menu();
    }
    action
}

fn menu_style(ui: &mut Ui) {
    ui.set_min_width(168.0);
    ui.spacing_mut().item_spacing.y = 2.0;
    ui.spacing_mut().button_padding = Vec2::new(8.0, 6.0);
    ui.visuals_mut().widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    ui.visuals_mut().widgets.inactive.bg_stroke = Stroke::NONE;
}

/// One entry across the whole width of a row's menu.
fn item(ui: &mut Ui, label: &str) -> bool {
    let text = RichText::new(label).font(brand::medium(brand::BODY));
    ui.with_layout(egui::Layout::top_down_justified(egui::Align::Min), |ui| {
        ui.button(text)
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    })
    .inner
}

/// QDM's amber note on an expanded row: the saved file is gone from its folder.
fn missing_banner(ui: &mut Ui, path: &Path) {
    let frame = egui::Frame::new()
        .fill(brand::mix(brand::glass(), brand::WARN, 0.10))
        .stroke(Stroke::new(
            1.0_f32,
            brand::mix(brand::glass(), brand::WARN, 0.40),
        ))
        .corner_radius(CornerRadius::same(brand::R_TILE))
        .inner_margin(egui::Margin::symmetric(12, 9));
    frame.show(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (dot, _) = ui.allocate_exact_size(Vec2::splat(16.0), Sense::hover());
            ui.painter().circle_filled(dot.center(), 3.4, brand::WARN);
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new("This file is no longer where it was saved")
                        .font(brand::medium(brand::SMALL))
                        .color(brand::WARN),
                );
                ui.label(
                    RichText::new("It may have been moved or deleted.")
                        .size(10.4)
                        .color(brand::mix(brand::WARN, brand::DIM, 0.55)),
                );
                ui.label(
                    RichText::new(path.display().to_string())
                        .size(10.2)
                        .color(brand::DIM),
                );
            });
        });
    });
}

/// One tile in the expanded row's statistics strip, held to a shared width.
fn stat(ui: &mut Ui, width: f32, label: &str, value: String) {
    brand::tile_frame().show(ui, |ui| {
        // The frame's own margin and rule.
        ui.set_width((width - 26.0).max(40.0));
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(RichText::new(label).size(brand::SMALL).color(brand::DIM));
            ui.add(
                egui::Label::new(
                    RichText::new(value.clone())
                        .font(brand::semi(15.5))
                        .color(brand::INK),
                )
                .truncate(),
            )
            .on_hover_text(value);
        });
    });
}

/// The file's full size, or a dash while the server has not said it yet.
fn size_label(total: u64) -> String {
    if total == 0 {
        "Unknown".to_string()
    } else {
        format_bytes(total)
    }
}

/// The adapters that carried the job: one name, or how many shared it.
fn networks_label(networks: &[String]) -> String {
    match networks {
        [] => "Default route".to_string(),
        [one] => short_name(one).to_string(),
        many => format!("{} networks", many.len()),
    }
}

/// The disclosure arrow that opens a row's statistics, as in QDM.
fn chevron(ui: &mut Ui, expanded: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(ICON_W), Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(response.id, response.hovered(), 0.12);
    let tip = if expanded { "Hide details" } else { "Details" };
    control(ui, &response, egui::WidgetType::Button, tip);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(6),
        brand::mix(Color32::TRANSPARENT, brand::SURFACE_RAISED, hover),
    );
    let c = rect.center();
    let stroke = Stroke::new(1.5_f32, brand::mix(brand::MUTED, brand::INK, hover));
    // Symmetric arms: a collapsed arrow whose right arm stops short of its left
    // one reads as a stray tick rather than a chevron.
    let (tip_y, end_y) = if expanded { (-2.6, 1.6) } else { (2.6, -1.6) };
    painter.line_segment([c + Vec2::new(-5.0, end_y), c + Vec2::new(0.0, tip_y)], stroke);
    painter.line_segment([c + Vec2::new(0.0, tip_y), c + Vec2::new(5.0, end_y)], stroke);
    response.on_hover_text(tip)
}

/// A rounded tile holding the file's extension, like an app icon.
pub(crate) fn file_tile(ui: &Ui, rect: Rect, name: &str) {
    let ext = name
        .rsplit_once('.')
        .map(|(_, ext)| ext.chars().take(4).collect::<String>().to_uppercase())
        .unwrap_or_else(|| "FILE".to_string());
    let painter = ui.painter();
    let corner = CornerRadius::same(brand::R_TILE);
    painter.rect_filled(rect, corner, brand::SURFACE_RAISED);
    painter.rect_stroke(
        rect,
        corner,
        Stroke::new(1.0_f32, brand::hairline()),
        StrokeKind::Inside,
    );
    painter.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        ext,
        brand::medium(10.5),
        brand::MUTED,
    );
}

/// A status label as actually laid out at `size`, so a badge or pill sizes
/// itself to its text instead of a character-count guess.
fn label_width(ui: &Ui, status: Status, size: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(status.label().to_owned(), brand::medium(size), status_colour(status))
        .size()
        .x
}

pub(crate) fn status_pill(ui: &mut Ui, status: Status) {
    let color = status_colour(status);
    let (rect, _) = ui.allocate_exact_size(
        Vec2::new(label_width(ui, status, 10.5) + 26.0, 22.0),
        Sense::hover(),
    );
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(11),
        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 26),
    );
    painter.circle_filled(
        Pos2::new(rect.left() + 12.0, rect.center().y),
        2.6,
        color,
    );
    painter.text(
        Pos2::new(rect.left() + 20.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        status.label(),
        brand::medium(10.5),
        color,
    );
}

pub(crate) fn status_colour(status: Status) -> Color32 {
    match status {
        Status::Downloading => brand::ACCENT_BRIGHT,
        Status::Queued | Status::Paused | Status::Cancelled => brand::MUTED,
        Status::Completed => Color32::from_rgb(0x8F, 0xC9, 0xA8),
        Status::Failed => brand::BAD,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drawn(widths: &[f32], gap: f32) -> f32 {
        widths.iter().sum::<f32>() + gap * (widths.len() as f32 - 1.0)
    }

    #[test]
    fn tracks_are_as_wide_as_their_ranges_are_long() {
        assert_eq!(strip_widths(&[100, 300], 404.0, 4.0), (vec![100.0, 300.0], 4.0));
    }

    #[test]
    fn a_file_that_is_gone_says_so_first() {
        let url = "https://example.test/a.zip";
        let (here, _) = finished_line(2048, 0, url, false);
        let when = crate::store::when_label(0);
        assert_eq!(here, format!("2.0 KB · {when} · example.test"));
        let (gone, tint) = finished_line(2048, 0, url, true);
        assert_eq!(gone, format!("Moved or deleted · {here}"));
        assert_eq!(tint, brand::WARN);
    }

    #[test]
    fn a_row_says_its_state_in_words() {
        assert_eq!(state_label(Status::Downloading, Some(0.43)), "43%");
        assert_eq!(state_label(Status::Paused, Some(0.43)), "Paused at 43%");
        assert_eq!(state_label(Status::Failed, None), "Failed");
        assert_eq!(state_label(Status::Queued, Some(0.0)), "Waiting for a free slot");
    }

    #[test]
    fn many_ranges_still_fit_the_strip() {
        let (widths, gap) = strip_widths(&[1_000; 200], 400.0, 4.0);
        assert_eq!(widths.len(), 200);
        assert!(drawn(&widths, gap) <= 400.5);
        assert!(widths.iter().all(|width| *width > 0.0));
        assert!(gap < 4.0);
    }

    #[test]
    fn a_tiny_range_stays_visible_without_pushing_the_rest_out() {
        let (widths, gap) = strip_widths(&[3_000_000, 1, 1_000_000, 0], 407.0, 2.0);
        assert_eq!((widths[1], widths[3]), (1.0, 1.0));
        assert!((widths[0] / widths[2] - 3.0).abs() < 0.01);
        assert!((drawn(&widths, gap) - 407.0).abs() < 0.5);
    }
}
