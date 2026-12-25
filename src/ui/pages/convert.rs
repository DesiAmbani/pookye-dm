//! Convert page: a place to drop a file, and this session's conversions.

use std::path::Path;

use super::prelude::*;
use crate::engine::convert::{Conversion, State};
use crate::ui::convert::{dashed, file_name};
use crate::widgets::Icon;

/// What a row asked for, done once the list is drawn.
enum Wish {
    Open(std::path::PathBuf),
    Show(std::path::PathBuf),
    Again(std::path::PathBuf),
}

pub(super) fn draw(app: &mut App, ui: &mut egui::Ui) {
    page_heading(ui, "Convert", "Turn a file into another format, on this PC");
    ui.add_space(14.0);
    drop_area(app, ui);
    ui.add_space(16.0);

    let mut wish = None;
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for conversion in &app.conversions {
                wish = row(ui, conversion).or(wish.take());
            }
        });
    match wish {
        Some(Wish::Open(path) | Wish::Show(path)) if !path.exists() => {
            app.notify(format!("{} was moved or deleted.", file_name(&path)), true);
        }
        Some(Wish::Open(path)) => w::open_file(&path),
        Some(Wish::Show(path)) => w::show_in_folder(&path),
        Some(Wish::Again(source)) => app.open_convert(source),
        None => {}
    }
}

fn drop_area(app: &mut App, ui: &mut egui::Ui) {
    let size = egui::vec2(ui.available_width(), 104.0);
    let (rect, area) = ui.allocate_exact_size(size, Sense::click());
    let area = area.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hover = ui.ctx().animate_bool_with_time(area.id, area.hovered(), 0.12);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(brand::R_CARD),
        brand::mix(brand::BG, brand::SURFACE, 0.6 + hover * 0.4),
    );
    dashed(painter, rect, brand::mix(brand::ROSE, brand::ACCENT, hover));

    let mut line = egui::text::LayoutJob::default();
    for (text, colour) in [
        ("Drop any file here, or ", brand::MUTED),
        ("browse", brand::mix(brand::ACCENT, brand::ACCENT_BRIGHT, hover)),
    ] {
        line.append(text, 0.0, egui::TextFormat::simple(brand::medium(13.5), colour));
    }
    let line = painter.layout_job(line);
    let at = rect.center() - egui::vec2(line.size().x * 0.5, line.size().y + 2.0);
    painter.galley(at, line, brand::MUTED);
    painter.text(
        rect.center() + egui::vec2(0.0, 4.0),
        egui::Align2::CENTER_TOP,
        "Works offline. Your original file is never changed",
        egui::FontId::proportional(12.0),
        brand::DIM,
    );
    if area.clicked() {
        app.browse_file();
    }
}

fn row(ui: &mut egui::Ui, conversion: &Conversion) -> Option<Wish> {
    let mut wish = None;
    let state = conversion.state();
    let to = conversion.to.label();
    let (name, line, colour) = match &state {
        State::Waiting => (&conversion.source, format!("To {to}, waiting"), brand::DIM),
        State::Running(part) => (
            &conversion.source,
            format!("To {to}, {:.0}%", part * 100.0),
            brand::MUTED,
        ),
        State::Done(result) => (
            result,
            match conversion.note() {
                Some(note) => note.to_string(),
                None => format!("From {}", file_name(&conversion.source)),
            },
            if conversion.note().is_some() { brand::ACCENT } else { brand::DIM },
        ),
        State::Failed(reason) => (
            &conversion.source,
            format!("To {to}. {reason}"),
            w::status_colour(Status::Failed),
        ),
        State::Stopped => (&conversion.source, format!("To {to}, stopped"), brand::DIM),
    };
    let name = file_name(name);

    w::divider(ui);
    ui.add_space(12.0);
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 36.0),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            match &state {
                State::Waiting | State::Running(_) => {
                    if pill(ui, "Stop", Pill::Quiet) {
                        conversion.stop();
                    }
                }
                State::Done(result) => {
                    if w::icon_action(ui, Icon::Folder, "Show in folder") {
                        wish = Some(Wish::Show(result.clone()));
                    }
                    if pill(ui, "Open", Pill::Quiet) {
                        wish = Some(Wish::Open(result.clone()));
                    }
                }
                State::Failed(_) | State::Stopped => {
                    if pill(ui, "Try again", Pill::Quiet) {
                        wish = Some(Wish::Again(conversion.source.clone()));
                    }
                }
            }
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                let (tile, _) = ui.allocate_exact_size(egui::Vec2::splat(40.0), Sense::hover());
                w::file_tile(ui, tile, tile_name(&name));
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    let title = RichText::new(&name).font(brand::medium(13.5)).color(brand::INK);
                    ui.add(egui::Label::new(title).truncate()).on_hover_text(&name);
                    let detail = RichText::new(&line).size(12.0).color(colour);
                    ui.add(egui::Label::new(detail).truncate()).on_hover_text(&line);
                });
            });
        },
    );
    if let State::Running(part) = state {
        ui.add_space(8.0);
        let id = egui::Id::new(("conversion", conversion.id));
        w::progress(ui, id, part, 4.0, brand::ACCENT);
    }
    ui.add_space(12.0);
    wish
}

/// A folder of pages has no extension to show on its tile.
fn tile_name(name: &str) -> &str {
    if Path::new(name).extension().is_some() {
        name
    } else {
        ".Pages"
    }
}
