//! The New download popup: a paste field, opened where it was asked for.
//!
//! The sheet in `dialog` is for naming a file and picking networks. Most
//! downloads are one link and one click, so the New download button opens this
//! small card instead. A video link still falls through to the sheet, because
//! it needs a quality before anything is queued.

use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};

use crate::widgets::{self, Pill};
use crate::{brand, App};

const WIDTH: f32 = 512.0;

pub(crate) fn draw(app: &mut App, ctx: &egui::Context) {
    if !app.show_quick {
        return;
    }
    let mut close = false;
    let mut start = false;
    let mut more = false;
    let mut change = false;

    let screen = ctx.screen_rect();
    let wanted = app
        .quick_pos
        .unwrap_or_else(|| screen.center() - Vec2::new(WIDTH * 0.5, 80.0));
    let position = egui::pos2(
        wanted.x.clamp(
            screen.left() + 12.0,
            (screen.right() - WIDTH - 12.0).max(screen.left() + 12.0),
        ),
        wanted
            .y
            .clamp(screen.top() + 12.0, (screen.bottom() - 190.0).max(screen.top() + 12.0)),
    );

    let area = egui::Area::new(egui::Id::new("quick-add"))
        .order(egui::Order::Foreground)
        .fixed_pos(position)
        .show(ctx, |ui| {
            brand::window_frame().show(ui, |ui| {
                ui.set_width(WIDTH);
                ui.horizontal(|ui| {
                    let button = 128.0;
                    let field = (ui.available_width() - button - 12.0).max(120.0);
                    let response = Frame::new()
                        .fill(Color32::from_rgb(0x0E, 0x0D, 0x0F))
                        .stroke(Stroke::new(1.0_f32, brand::hairline()))
                        .corner_radius(CornerRadius::same(brand::R_PILL))
                        .inner_margin(Margin::symmetric(12, 6))
                        .show(ui, |ui| {
                            ui.add_sized(
                                [field, 24.0],
                                egui::TextEdit::singleline(&mut app.url_input)
                                    .frame(false)
                                    .hint_text(
                                        RichText::new("Paste a link to a file").color(brand::DIM),
                                    ),
                            )
                        })
                        .inner;
                    // The popup exists to be typed into, so it takes the caret
                    // as it opens; the request is repeated until focus lands.
                    if app.quick_fresh {
                        response.request_focus();
                    }
                    if response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        start = true;
                    }
                    ui.add_space(4.0);
                    if widgets::pill_sized(ui, "Start download", Pill::Primary, button) {
                        start = true;
                    }
                });

                ui.add_space(7.0);
                ui.horizontal(|ui| {
                    // The buttons first, so that a long folder gives way to them.
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if widgets::pill(ui, "Change", Pill::Quiet) {
                            change = true;
                        }
                        if widgets::text_link(ui, "More options") {
                            more = true;
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.label(
                                RichText::new("Save to")
                                    .size(brand::SMALL)
                                    .color(brand::DIM),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(app.settings.folder.as_str())
                                        .size(brand::SMALL)
                                        .color(brand::MUTED),
                                )
                                .truncate(),
                            );
                        });
                    });
                });

                ui.add_space(3.0);
                ui.label(
                    RichText::new("Enter starts · Esc closes")
                        .size(brand::SMALL)
                        .color(brand::DIM),
                );
            });
        });

    // A click anywhere else is the user dismissing it. The frame the popup
    // opened is skipped: the click that opened it is still happening.
    let rect = area.response.rect;
    let pressed = ctx.input(|input| input.pointer.any_pressed());
    let inside = ctx
        .input(|input| input.pointer.interact_pos())
        .is_some_and(|point| rect.contains(point));
    if app.quick_fresh {
        app.quick_fresh = false;
        ctx.request_repaint();
    } else if pressed && !inside {
        close = true;
    }
    if ctx.input(|input| input.key_pressed(egui::Key::Escape)) {
        close = true;
    }

    if change {
        app.go(crate::Page::Settings);
        close = true;
    }
    if more {
        let url = app.url_input.trim().to_string();
        app.open_add();
        app.add.url = url;
        if !app.add.url.is_empty() {
            app.check_link();
        }
        close = true;
    }
    if start {
        app.start_pasted();
        close = true;
    }
    if close {
        app.show_quick = false;
    }
}
