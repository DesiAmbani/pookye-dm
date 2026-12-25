//! The Convert panel: what a file can become, over whichever page is open.

use std::path::{Path, PathBuf};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Label, Order, Pos2, Rect, RichText, Sense, Shape, Stroke,
    Ui, Vec2,
};

use crate::engine::convert::{needs, targets, Engine, Format, Group, Quality};
use crate::engine::format_bytes;
use crate::engine::tools::Tool;
use crate::ui::install;
use crate::widgets::{self, Pill};
use crate::{brand, App};

const WIDTH: f32 = 408.0;

pub(crate) struct Form {
    file: PathBuf,
    /// "412 MB video".
    facts: String,
    /// None when this file can't be converted.
    to: Option<Format>,
    quality: Quality,
    /// Set by "Install and convert", so the end of the install starts the conversion.
    go: bool,
    /// The frame it was first drawn in, whose click is still the one that opened it.
    opened: Option<f64>,
}

impl Form {
    pub(crate) fn new(file: PathBuf) -> Self {
        let found = std::fs::metadata(&file).ok();
        let is_file = found.as_ref().is_some_and(|found| found.is_file());
        let to = targets(&file)
            .first()
            .and_then(|(_, formats)| formats.first().copied())
            .filter(|_| is_file);
        let facts = match found {
            Some(found) if is_file => {
                format!("{} {}", format_bytes(found.len()), kind(&file)).trim_end().to_string()
            }
            Some(_) => "Folder".to_string(),
            None => "This file is no longer there".to_string(),
        };
        Self { file, facts, to, quality: Quality::Balanced, go: false, opened: None }
    }
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// What a file is, in a word. Empty for one that can't be converted.
fn kind(file: &Path) -> &'static str {
    let groups = targets(file);
    let ext = file.extension().unwrap_or_default().to_ascii_lowercase();
    match (groups.first(), ext.to_str()) {
        (None, _) => "",
        (_, Some("pdf")) => "PDF",
        (_, Some("txt")) => "text",
        (Some((Group::Document, _)), _) => "ebook",
        (Some((Group::Image, _)), _) => "picture",
        _ if groups.len() > 1 => "video",
        _ => "audio",
    }
}

/// The heading over the quality choice, or None when this format has none.
fn quality_heading(file: &Path, group: Group, to: Format) -> Option<&'static str> {
    match group {
        // It sets how large the page is drawn.
        _ if kind(file) == "PDF" && group == Group::Image => Some("Picture quality"),
        Group::Audio if to.has_quality() => Some("Sound quality"),
        Group::Video if to.has_quality() => Some("Video quality"),
        // A picture turned into a GIF has no quality, a video has.
        Group::Image if to.has_quality() && to != Format::Gif => Some("Picture quality"),
        _ => None,
    }
}

/// What the person would otherwise only find out from the result.
fn note(file: &Path, to: Format) -> &'static str {
    match (kind(file), to) {
        ("video", Format::Gif) => "Keeps the first 30 seconds",
        ("PDF", Format::Epub) => "Best for books that are mostly text",
        ("PDF", Format::Jpg | Format::Png) => "One picture per page, in a folder of their own",
        _ => "Saved next to the original",
    }
}

fn tools_for(file: &Path, to: Format) -> Vec<Tool> {
    needs(file, to)
        .into_iter()
        .map(|engine| match engine {
            Engine::Ffmpeg => Tool::Ffmpeg,
            Engine::Mupdf => Tool::Mupdf,
        })
        .collect()
}

pub(crate) fn draw(app: &mut App, ctx: &egui::Context) {
    drop_target(app, ctx);
    let Some(mut form) = app.convert.take() else { return };

    let screen = ctx.screen_rect();
    // Below the title bar, so the window can still be moved and closed.
    let page = Rect::from_min_max(screen.min + Vec2::new(0.0, brand::TITLE_H), screen.max);
    let outside = egui::Area::new(egui::Id::new("convert-dim"))
        .order(Order::Middle)
        .fixed_pos(page.min)
        .show(ctx, |ui| {
            ui.painter().with_clip_rect(screen).rect_filled(
                screen,
                CornerRadius::ZERO,
                Color32::from_black_alpha(140),
            );
            ui.allocate_response(page.size(), Sense::click()).clicked()
        })
        .inner;

    let now = ctx.input(|input| input.time);
    let outside = *form.opened.get_or_insert(now) != now && outside;

    // Held at the top, so what was clicked stays put when the choice below changes.
    let top = ((screen.height() - 390.0) * 0.5).max(brand::TITLE_H + 12.0);
    let mut close = outside;
    let mut start = None;
    egui::Window::new("convert-panel")
        .title_bar(false)
        .resizable(false)
        .order(Order::Foreground)
        .fixed_size(Vec2::new(WIDTH, 0.0))
        .anchor(Align2::CENTER_TOP, Vec2::new(0.0, top))
        .frame(brand::window_frame())
        .show(ctx, |ui| {
            ui.set_width(WIDTH);
            (close, start) = panel(app, ui, &mut form);
            close |= outside;
        });

    if let Some(to) = start {
        app.start_conversion(form.file, to, form.quality);
    } else if !close {
        app.convert = Some(form);
    }
}

/// Whether to close the panel, and the format to start with.
fn panel(app: &mut App, ui: &mut Ui, form: &mut Form) -> (bool, Option<Format>) {
    let mut close = false;
    let mut start = None;
    let name = file_name(&form.file);
    ui.spacing_mut().item_spacing.y = 4.0;
    ui.add(
        Label::new(
            RichText::new(format!("Convert {name}"))
                .font(brand::medium(16.0))
                .color(brand::INK),
        )
        .truncate(),
    )
    .on_hover_text(name);
    ui.label(RichText::new(&form.facts).size(12.0).color(brand::DIM));

    let Some(to) = form.to else {
        ui.add_space(16.0);
        ui.label(
            RichText::new(
                "This can't be converted. Videos, sound, pictures, PDFs, ebooks (EPUB, MOBI, FB2) \
                 and plain text can.",
            )
            .color(brand::MUTED),
        );
        ui.add_space(12.0);
        install::footer(ui, "", |ui| close = widgets::pill(ui, "Close", Pill::Quiet));
        return (close, None);
    };

    let mut group_of_choice = to.group();
    let mut chosen = to;
    for (group, formats) in targets(&form.file) {
        ui.add_space(12.0);
        widgets::section_label(
            ui,
            match group {
                Group::Audio => "Audio",
                Group::Video => "Video",
                Group::Image => "Picture",
                Group::Document => "Document",
            },
        );
        chips(ui, |ui| {
            for format in formats {
                if format == to {
                    group_of_choice = group;
                }
                if widgets::chip(ui, format.label(), format == to) {
                    chosen = format;
                }
            }
        });
    }
    if let Some(heading) = quality_heading(&form.file, group_of_choice, to) {
        ui.add_space(12.0);
        widgets::section_label(ui, heading);
        chips(ui, |ui| {
            for (quality, label) in [
                (Quality::Small, "Small"),
                (Quality::Balanced, "Balanced"),
                (Quality::Best, "Best"),
            ] {
                if widgets::chip(ui, label, form.quality == quality) {
                    form.quality = quality;
                }
            }
        });
    }

    ui.add_space(16.0);
    widgets::divider(ui);
    ui.add_space(12.0);
    let tools = tools_for(&form.file, to);
    if install::missing(&tools).is_empty() {
        install::footer(ui, note(&form.file, to), |ui| {
            if widgets::pill(ui, &format!("Convert to {}", to.label()), Pill::Primary) {
                start = Some(to);
            }
        });
    } else {
        let idle = app.installing.is_none();
        let ready = install::prompt(app, ui, &tools, "Install and convert");
        if ready && form.go {
            start = Some(to);
        }
        form.go = app.installing.is_some() && (form.go || idle);
    }
    form.to = Some(chosen);
    (close, start)
}

fn chips(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(8.0);
        add(ui);
    });
}

/// A file dropped anywhere opens the panel. While it is held, the window says so.
fn drop_target(app: &mut App, ctx: &egui::Context) {
    let (held, dropped) = ctx.input(|input| {
        let dropped: Vec<PathBuf> =
            input.raw.dropped_files.iter().filter_map(|file| file.path.clone()).collect();
        (!input.raw.hovered_files.is_empty(), dropped)
    });
    if dropped.len() > 1 {
        app.notify("Files are converted one at a time. Drop the others after this one.", false);
    }
    if let Some(file) = dropped.into_iter().next() {
        app.open_convert(file);
    } else if held {
        let screen = ctx.screen_rect();
        let layer = egui::LayerId::new(Order::Tooltip, egui::Id::new("convert-drop"));
        let painter = ctx.layer_painter(layer);
        painter.rect_filled(screen, CornerRadius::ZERO, Color32::from_black_alpha(210));
        dashed(&painter, screen.shrink(16.0), brand::ACCENT);
        painter.text(
            screen.center(),
            Align2::CENTER_CENTER,
            "Drop to convert this file",
            brand::medium(18.0),
            brand::INK,
        );
    }
}

/// The dashed outline of a place to drop files.
pub(crate) fn dashed(painter: &egui::Painter, rect: Rect, colour: Color32) {
    const RADIUS: f32 = 10.0;
    let mut outline = Vec::new();
    for (corner, turn) in [
        (rect.right_top() + Vec2::new(-RADIUS, RADIUS), -1.0),
        (rect.right_bottom() - Vec2::splat(RADIUS), 0.0),
        (rect.left_bottom() + Vec2::new(RADIUS, -RADIUS), 1.0),
        (rect.left_top() + Vec2::splat(RADIUS), 2.0),
    ] {
        for step in 0..=6 {
            let angle = (turn + step as f32 / 6.0) * std::f32::consts::FRAC_PI_2;
            outline.push(corner + Vec2::angled(angle) * RADIUS);
        }
    }
    outline.push(outline.first().copied().unwrap_or(Pos2::ZERO));
    painter.extend(Shape::dashed_line(&outline, Stroke::new(1.0_f32, colour), 5.0, 4.0));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_named_by_what_they_are() {
        for (file, word) in [
            ("a.MP4", "video"),
            ("a.flac", "audio"),
            ("a.gif", "picture"),
            ("a.PDF", "PDF"),
            ("a.mobi", "ebook"),
            ("a.txt", "text"),
            ("a.zip", ""),
        ] {
            assert_eq!(kind(Path::new(file)), word, "{file}");
        }
    }

    #[test]
    fn quality_is_asked_only_where_it_changes_the_result() {
        assert_eq!(quality_heading(Path::new("a.png"), Group::Audio, Format::Mp3), Some("Sound quality"));
        assert_eq!(quality_heading(Path::new("a.png"), Group::Audio, Format::Wav), None);
        assert_eq!(quality_heading(Path::new("a.png"), Group::Video, Format::Gif), Some("Video quality"));
        assert_eq!(quality_heading(Path::new("a.png"), Group::Image, Format::Gif), None);
        let page = Path::new("a.pdf");
        assert_eq!(quality_heading(page, Group::Image, Format::Png), Some("Picture quality"));
        assert_eq!(quality_heading(Path::new("a.png"), Group::Document, Format::Pdf), None);
    }
}
