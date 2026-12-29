//! Flat buttons, chips, fields, sliders and the round selection control.

use super::prelude::*;


#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pill {
    Primary,
    Glass,
    Quiet,
}

/// What a control drawn by hand owes besides its look: the hand cursor, a ring for people
/// who move by keyboard, and its name for screen readers.
pub(super) fn control(ui: &Ui, response: &Response, kind: egui::WidgetType, label: &str) {
    if response.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect,
            CornerRadius::same(brand::R_PILL),
            Stroke::new(1.5_f32, brand::ACCENT_BRIGHT),
            StrokeKind::Outside,
        );
    }
    response.widget_info(|| egui::WidgetInfo::labeled(kind, true, label));
}

pub(crate) fn pill(ui: &mut Ui, label: &str, kind: Pill) -> bool {
    pill_sized(ui, label, kind, 0.0)
}

pub(crate) fn pill_sized(ui: &mut Ui, label: &str, kind: Pill, min_width: f32) -> bool {
    let font = brand::medium(brand::BODY);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let size = Vec2::new((galley.size().x + 32.0).max(min_width), brand::CONTROL_H);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hover = ui
        .ctx()
        .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.13);
    let pressed = response.is_pointer_button_down_on();
    let radius = CornerRadius::same(brand::R_PILL);

    // Flat fills only: gold for the one primary action, bronze for a secondary one,
    // and an outline for everything else.
    let (fill, text, border) = match kind {
        Pill::Primary => (
            brand::mix(brand::ACCENT, brand::ACCENT_BRIGHT, hover * 0.6),
            brand::ON_ACCENT,
            None,
        ),
        Pill::Glass => (
            brand::mix(brand::ROSE, brand::ACCENT, hover * 0.15),
            brand::INK,
            None,
        ),
        Pill::Quiet => (
            brand::mix(Color32::TRANSPARENT, brand::SURFACE_RAISED, hover),
            brand::mix(brand::MUTED, brand::INK, hover),
            Some(brand::hairline()),
        ),
    };

    let painter = ui.painter();
    painter.rect_filled(rect, radius, fill);
    if let Some(colour) = border {
        painter.rect_stroke(
            rect,
            radius,
            Stroke::new(1.0_f32, colour),
            StrokeKind::Inside,
        );
    }
    if pressed {
        painter.rect_filled(rect, radius, Color32::from_black_alpha(40));
    }

    let text_pos = rect.center() - galley.size() * 0.5;
    painter.galley(text_pos, galley, text);

    control(ui, &response, egui::WidgetType::Button, label);
    response.clicked()
}

/// A bare text action, the way QDM labels `Clear list` beside a list heading.
pub(crate) fn text_link(ui: &mut Ui, label: &str) -> bool {
    let galley = ui.painter().layout_no_wrap(
        label.to_owned(),
        brand::medium(brand::SMALL),
        Color32::PLACEHOLDER,
    );
    let size = Vec2::new(galley.size().x + 8.0, 24.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id, response.hovered(), 0.12);
    ui.painter().galley(
        rect.center() - galley.size() * 0.5,
        galley,
        brand::mix(brand::MUTED, brand::INK, t),
    );
    control(ui, &response, egui::WidgetType::Link, label);
    response.clicked()
}

pub(crate) fn chip(ui: &mut Ui, label: &str, active: bool) -> bool {
    let font = brand::medium(brand::SMALL);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let size = Vec2::new(galley.size().x + 24.0, 28.0);
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id, active, 0.16);
    let hover = ui
        .ctx()
        .animate_bool_with_time(response.id.with("h"), response.hovered(), 0.12);
    let radius = CornerRadius::same(brand::R_PILL);

    let painter = ui.painter();
    painter.rect_filled(
        rect,
        radius,
        brand::mix(
            brand::mix(brand::SURFACE_RAISED, brand::ROSE_DEEP, hover * 0.5),
            brand::ROSE_DEEP,
            t,
        ),
    );
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, brand::mix(brand::hairline(), brand::ROSE, t)),
        StrokeKind::Inside,
    );
    let color = brand::mix(brand::mix(brand::MUTED, brand::INK, hover), brand::INK, t);
    painter.galley(rect.center() - galley.size() * 0.5, galley, color);
    control(ui, &response, egui::WidgetType::SelectableLabel, label);
    response.clicked()
}

/// A field `width` wide, its frame included. Lines up with the buttons beside it.
pub(crate) fn field(ui: &mut Ui, value: &mut String, hint: &str, width: f32) -> Response {
    let frame = brand::field_frame().show(ui, |ui| {
        // The frame's own margin and rule.
        ui.add_sized(
            [width - 26.0, 22.0],
            egui::TextEdit::singleline(value)
                .frame(false)
                .margin(Vec2::ZERO)
                .vertical_align(egui::Align::Center)
                .hint_text(hint),
        )
    });
    if frame.inner.has_focus() {
        ui.painter().rect_stroke(
            frame.response.rect,
            CornerRadius::same(brand::R_PILL),
            Stroke::new(1.0_f32, brand::ACCENT),
            StrokeKind::Inside,
        );
    }
    frame.inner
}

/// A slider `width` wide, its value box included. The box is centred on the rail and as
/// wide for every value, so sliders under each other line up.
pub(crate) fn slider(ui: &mut Ui, slider: egui::Slider<'_>, width: f32) -> Response {
    const VALUE_W: f32 = 96.0;
    let row = egui::Layout::left_to_right(egui::Align::Center);
    ui.allocate_ui_with_layout(Vec2::new(width, brand::CONTROL_H), row, |ui| {
        let spacing = ui.spacing_mut();
        spacing.item_spacing.x = 12.0;
        spacing.slider_width = width - VALUE_W - 12.0;
        spacing.interact_size = Vec2::new(VALUE_W, brand::CONTROL_H);
        ui.add(slider).on_hover_cursor(egui::CursorIcon::PointingHand)
    })
    .inner
}

/// A round selection control, in place of egui's square checkbox.
pub(crate) fn check(ui: &mut Ui, salt: impl std::hash::Hash, selected: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::splat(20.0), Sense::click());
    let t = ui.ctx().animate_bool_with_time(
        egui::Id::new(("check", salt, response.id)),
        selected,
        0.15,
    );
    let centre = rect.center();
    let radius = 9.0;
    let painter = ui.painter();
    painter.circle_filled(
        centre,
        radius,
        brand::mix(Color32::TRANSPARENT, brand::ACCENT, t),
    );
    painter.circle_stroke(
        centre,
        radius,
        Stroke::new(
            1.2_f32,
            brand::mix(
                Color32::from_rgba_unmultiplied(255, 243, 219, 92),
                brand::ACCENT_BRIGHT,
                t,
            ),
        ),
    );
    if t > 0.05 {
        let arm = 4.0 * t;
        let dot = Stroke::new(1.7_f32, brand::mix(brand::ACCENT, brand::ON_ACCENT, t));
        painter.add(egui::Shape::line(
            vec![
                centre + Vec2::new(-arm, 0.0),
                centre + Vec2::new(-arm * 0.3, arm * 0.75),
                centre + Vec2::new(arm, -arm * 0.85),
            ],
            dot,
        ));
    }
    control(ui, &response, egui::WidgetType::Checkbox, "Select");
    response
}
