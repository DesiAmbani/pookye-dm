//! The left sidebar: new download, filters, pages, networks and the slow-mode switch.
//!
//! Painted edge to edge on its own surface, with no card around it, so the page
//! beside it is the first and only framed block in the window. New download and
//! the foot of the column stay where they are; what is between them scrolls once
//! a window is too short for it.

use super::prelude::*;

/// One clickable network row: its colour, its name, and what it carries now.
/// Clicking it leaves the adapter out of future downloads, or puts it back.
fn net_row(
    ui: &mut egui::Ui,
    adapter: &crate::engine::Adapter,
    colour: Color32,
    enabled: bool,
    speed: f64,
) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), brand::CONTROL_H), Sense::click());
    let on = response.hovered() || response.has_focus();
    let hover = ui.ctx().animate_bool_with_time(response.id, on, 0.12);
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        CornerRadius::same(brand::R_PILL),
        brand::mix(Color32::TRANSPARENT, brand::SURFACE_RAISED, hover),
    );
    // The dot stands under the icons of the rows above it. A network that is left
    // out keeps its colour as a ring.
    let dot = Pos2::new(rect.left() + 20.0, rect.center().y);
    if enabled {
        painter.circle_filled(dot, 4.0, colour);
    } else {
        painter.circle_stroke(dot, 3.5, Stroke::new(1.0_f32, colour));
    }

    let right = if !enabled {
        "Left out".to_string()
    } else if speed > 1.0 {
        format_speed(speed)
    } else {
        String::new()
    };
    let right = painter.layout_no_wrap(right, brand::medium(brand::SMALL), brand::DIM);
    let right_at = Pos2::new(
        rect.right() - 12.0 - right.size().x,
        rect.center().y - right.size().y * 0.5,
    );
    // The name ends where the figure starts; all of it is in the tooltip.
    let mut name = egui::text::LayoutJob::simple_singleline(
        adapter.name.clone(),
        brand::medium(brand::BODY),
        if enabled { brand::MUTED } else { brand::DIM },
    );
    name.wrap = egui::text::TextWrapping::truncate_at_width(right_at.x - 44.0 - rect.left());
    let name = painter.layout_job(name);
    painter.galley(
        Pos2::new(rect.left() + 36.0, rect.center().y - name.size().y * 0.5),
        name,
        brand::MUTED,
    );
    painter.galley(right_at, right, brand::DIM);

    let mut about = adapter.label();
    if let Some(why) = adapter.route_hint() {
        about.push_str(&format!("\nThis is {why}"));
    }
    about.push_str(if enabled {
        "\nClick to leave it out of new downloads"
    } else {
        "\nLeft out of new downloads, click to use it again"
    });
    response.on_hover_text(about)
}

impl App {
    pub(crate) fn sidebar(&mut self, ctx: &egui::Context) {
        egui::SidePanel::left("sidebar")
            .resizable(false)
            .exact_width(brand::SIDEBAR_W)
            .frame(
                egui::Frame::new()
                    .fill(brand::PANEL)
                    .inner_margin(Margin::same(12)),
            )
            .show(ctx, |ui| {
                ui.spacing_mut().item_spacing = Vec2::new(8.0, 2.0);
                if widgets::pill_sized(
                    ui,
                    "New download",
                    widgets::Pill::Quiet,
                    ui.available_width(),
                ) {
                    self.open_quick(ui.ctx());
                }
                ui.add_space(8.0);
                egui::TopBottomPanel::bottom("sidebar-foot")
                    .show_separator_line(false)
                    .frame(egui::Frame::new())
                    .show_inside(ui, |ui| self.sidebar_foot(ui));
                egui::ScrollArea::vertical()
                    .id_salt("sidebar-scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        widgets::section_label(ui, "Downloads");
                        for (filter, icon) in [
                            (Filter::All, widgets::Icon::Download),
                            (Filter::Active, widgets::Icon::Speed),
                            (Filter::Finished, widgets::Icon::Check),
                            (Filter::Failed, widgets::Icon::Alert),
                        ] {
                            let count = self.count_of(filter);
                            let active = self.page == Page::Downloads && self.filter == filter;
                            if widgets::nav(ui, icon, filter.label(), active, Some(count)) {
                                self.filter = filter;
                                self.go(Page::Downloads);
                            }
                        }

                        ui.add_space(16.0);
                        widgets::section_label(ui, "App");
                        let converting = self.converting();
                        for (page, icon, label) in [
                            (Page::Convert, widgets::Icon::Convert, "Convert"),
                            (Page::Settings, widgets::Icon::Settings, "Settings"),
                            (Page::Schedule, widgets::Icon::Clock, "Schedule"),
                            (Page::Speed, widgets::Icon::Speed, "Speed"),
                            (Page::Networks, widgets::Icon::Network, "Networks"),
                            (Page::Games, widgets::Icon::Game, "Arcade"),
                            (Page::About, widgets::Icon::Info, "About"),
                        ] {
                            let badge = (page == Page::Convert).then_some(converting);
                            if widgets::nav(ui, icon, label, self.page == page, badge) {
                                self.go(page);
                            }
                        }

                        ui.add_space(16.0);
                        widgets::section_label(ui, "Networks");
                        if self.adapters.is_empty() {
                            ui.label(
                                RichText::new("No connection found")
                                    .size(brand::BODY)
                                    .color(brand::DIM),
                            );
                            if widgets::text_link(ui, "Look again") {
                                self.adapters = crate::engine::adapters::list();
                            }
                        }
                        for (index, adapter) in self.adapters.clone().iter().enumerate() {
                            let enabled = self.adapter_enabled(adapter);
                            let speed = self.network_speed(adapter);
                            let colour = brand::network(index);
                            if net_row(ui, adapter, colour, enabled, speed).clicked() {
                                self.toggle_adapter(adapter);
                            }
                        }
                        ui.add_space(8.0);
                    });
            });
    }

    /// The part that never scrolls away: the time left and slow mode.
    fn sidebar_foot(&mut self, ui: &mut egui::Ui) {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);
        widgets::divider(ui);
        ui.add_space(4.0);
        if let Some(left) = self.manager.time_left() {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Time left").size(brand::BODY).color(brand::DIM));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(crate::engine::format_clock(left))
                            .font(brand::medium(brand::HEAD))
                            .color(brand::INK),
                    );
                });
            });
        }
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(
                    RichText::new("Slow mode")
                        .font(brand::medium(brand::BODY))
                        .color(brand::MUTED),
                );
                ui.label(
                    RichText::new(format!(
                        "At most {}",
                        format_speed(self.settings.slow_mode_speed as f64)
                    ))
                    .size(brand::SMALL)
                    .color(brand::DIM),
                );
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if widgets::switch(ui, self.settings.slow_mode).clicked() {
                    self.settings.slow_mode = !self.settings.slow_mode;
                    self.dirty = true;
                    self.apply_limits();
                }
            });
        });
    }
}
