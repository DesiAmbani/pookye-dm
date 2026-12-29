//! Sidebar navigation rows and the toggle switch.

use super::prelude::*;
use super::{
    controls::control,
    icons::{icon, Icon},
};


pub(crate) fn nav(ui: &mut Ui, kind: Icon, label: &str, active: bool, badge: Option<usize>) -> bool {
    let width = ui.available_width();
    let (rect, response) = ui.allocate_exact_size(Vec2::new(width, brand::CONTROL_H), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id, active, 0.2);
    let hover = ui
        .ctx()
        .animate_bool_with_time(response.id.with("h"), response.hovered(), 0.12);
    let radius = CornerRadius::same(brand::R_PILL);
    let painter = ui.painter();

    painter.rect_filled(
        rect,
        radius,
        brand::mix(Color32::TRANSPARENT, brand::SURFACE_RAISED, hover),
    );
    if t > 0.01 {
        painter.rect_filled(rect, radius, brand::ROSE_DEEP);
        let bar = Rect::from_min_size(
            Pos2::new(rect.left(), rect.center().y - 7.0),
            Vec2::new(3.0, 14.0),
        );
        painter.rect_filled(bar, CornerRadius::same(2), brand::ACCENT);
    }

    let tint = brand::mix(brand::mix(brand::MUTED, brand::INK, hover), brand::INK, t);
    let icon_rect = Rect::from_center_size(
        Pos2::new(rect.left() + 20.0, rect.center().y),
        Vec2::splat(16.0),
    );
    icon(
        painter,
        icon_rect,
        kind,
        brand::mix(tint, brand::ACCENT_BRIGHT, t * 0.5),
    );

    painter.text(
        Pos2::new(rect.left() + 36.0, rect.center().y),
        egui::Align2::LEFT_CENTER,
        label,
        brand::medium(brand::BODY),
        tint,
    );

    if let Some(count) = badge.filter(|count| *count > 0) {
        painter.text(
            Pos2::new(rect.right() - 12.0, rect.center().y),
            egui::Align2::RIGHT_CENTER,
            count,
            brand::medium(brand::SMALL),
            brand::mix(brand::DIM, brand::MUTED, t),
        );
    }

    control(ui, &response, egui::WidgetType::SelectableLabel, label);
    response.clicked()
}

/// A flat toggle switch, animated on change.
pub(crate) fn switch(ui: &mut Ui, on: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(36.0, 20.0), Sense::click());
    let t = ui
        .ctx()
        .animate_bool_with_time(response.id, on, 0.18);
    let radius = CornerRadius::same(brand::R_PILL);
    let painter = ui.painter();
    painter.rect_filled(
        rect,
        radius,
        brand::mix(brand::SURFACE_RAISED, brand::ACCENT, t),
    );
    painter.rect_stroke(
        rect,
        radius,
        Stroke::new(1.0_f32, brand::mix(brand::hairline(), brand::ACCENT, t)),
        StrokeKind::Inside,
    );
    let knob = Rect::from_center_size(
        Pos2::new(
            rect.left() + 10.0 + (rect.width() - 20.0) * t,
            rect.center().y,
        ),
        Vec2::splat(12.0),
    );
    painter.rect_filled(
        knob,
        CornerRadius::same(4),
        brand::mix(brand::MUTED, brand::ON_ACCENT, t),
    );
    control(ui, &response, egui::WidgetType::Checkbox, if on { "On" } else { "Off" });
    response
}
