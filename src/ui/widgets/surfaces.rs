//! Cards, tiles, headings, metrics, rows and rules.

use super::prelude::*;

/// A card as wide as the page, whatever is in it.
pub(crate) fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    brand::card_frame()
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add(ui)
        })
        .inner
}

/// A page that scrolls. The bar runs in the page's margin, so it never lies on a card.
pub(crate) fn page_scroll<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    let width = ui.available_width();
    let mut area = ui.available_rect_before_wrap();
    area.max.x += brand::PAGE_PAD as f32 - 4.0;
    ui.allocate_new_ui(egui::UiBuilder::new().max_rect(area), |ui| {
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.set_max_width(width);
                add(ui)
            })
            .inner
    })
    .inner
}

/// Dims the app behind a sheet and keeps clicks from it. True when it was clicked.
pub(crate) fn backdrop(ctx: &egui::Context, id: &str) -> bool {
    let screen = ctx.screen_rect();
    // Below the title bar, so the window can still be moved and closed.
    let page = Rect::from_min_max(screen.min + Vec2::new(0.0, brand::TITLE_H), screen.max);
    egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Middle)
        .fixed_pos(page.min)
        .show(ctx, |ui| {
            ui.painter().with_clip_rect(screen).rect_filled(
                screen,
                CornerRadius::ZERO,
                Color32::from_black_alpha(140),
            );
            ui.allocate_response(page.size(), Sense::click()).clicked()
        })
        .inner
}

pub(crate) fn page_heading(ui: &mut Ui, title: &str, subtitle: &str) {
    ui.label(
        RichText::new(title)
            .font(brand::semi(brand::TITLE))
            .color(brand::INK),
    );
    hint(ui, subtitle);
}

/// The name of a card or of a group of rows.
pub(crate) fn card_title(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(brand::medium(brand::HEAD))
            .color(brand::INK),
    );
}

/// A line that explains what is beside it.
pub(crate) fn hint(ui: &mut Ui, text: impl Into<String>) -> Response {
    ui.label(RichText::new(text).size(brand::SMALL).color(brand::DIM))
}

pub(crate) fn metric(ui: &mut Ui, label: &str, value: String) {
    brand::tile_frame().show(ui, |ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;
            ui.label(RichText::new(label).size(brand::SMALL).color(brand::MUTED));
            ui.label(RichText::new(value).font(brand::semi(16.0)).color(brand::INK));
        });
    });
}

/// One setting: its name and what it does on the left, its control on the right. The
/// text wraps before the control, and a row is never shorter than its neighbours.
pub(crate) fn setting<R>(
    ui: &mut Ui,
    title: &str,
    explain: &str,
    control_width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    let width = ui.available_width();
    let text_width = (width - control_width - 24.0).max(80.0);
    let lay =
        |text: &str, font, colour| ui.painter().layout(text.to_owned(), font, colour, text_width);
    let title = lay(title, brand::medium(brand::BODY), brand::INK);
    let explain = lay(explain, egui::FontId::proportional(brand::SMALL), brand::DIM);
    let text_height = title.size().y + 4.0 + explain.size().y;
    let (rect, _) =
        ui.allocate_exact_size(Vec2::new(width, text_height.max(36.0)), Sense::hover());

    let text = Rect::from_min_size(
        Pos2::new(rect.left(), rect.center().y - text_height * 0.5),
        Vec2::new(text_width, text_height),
    );
    let mut left = ui.new_child(egui::UiBuilder::new().max_rect(text));
    left.spacing_mut().item_spacing.y = 4.0;
    left.label(title);
    left.label(explain);
    let side = egui::UiBuilder::new()
        .max_rect(Rect::from_min_max(
            Pos2::new(rect.right() - control_width, rect.top()),
            rect.max,
        ))
        .layout(egui::Layout::right_to_left(egui::Align::Center));
    add(&mut ui.new_child(side))
}

/// A file's name with something at the right end of the same line. The name gives way,
/// and is whole in its tooltip.
pub(crate) fn name_row(ui: &mut Ui, name: &str, right: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            right(ui);
            ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.add(
                    egui::Label::new(
                        RichText::new(name)
                            .font(brand::medium(brand::BODY))
                            .color(brand::INK),
                    )
                    .truncate(),
                )
                .on_hover_text(name);
            });
        });
    });
}

/// A faint rule used to separate blocks inside a card.
pub(crate) fn divider(ui: &mut Ui) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, 1.0), Sense::hover());
    ui.painter()
        .rect_filled(rect, CornerRadius::ZERO, brand::hairline());
}

pub(crate) fn section_label(ui: &mut Ui, text: &str) {
    ui.label(
        RichText::new(text)
            .font(brand::medium(brand::SMALL))
            .color(brand::MUTED),
    );
}
