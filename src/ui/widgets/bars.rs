//! Progress bars and per-stream tracks.

use super::prelude::*;


pub(crate) fn progress(ui: &mut Ui, id: egui::Id, fraction: f32, height: f32, tint: Color32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    paint_progress(ui, rect, id, fraction, tint);
}

fn paint_progress(ui: &Ui, rect: Rect, id: egui::Id, fraction: f32, tint: Color32) {
    let value = ui
        .ctx()
        .animate_value_with_time(id, fraction.clamp(0.0, 1.0), 0.38);
    let radius = CornerRadius::same((rect.height() * 0.5).round() as u8);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, brand::SURFACE_RAISED);
    if value <= 0.001 {
        return;
    }
    let width = (rect.width() * value).max(rect.height());
    let fill = Rect::from_min_size(rect.min, Vec2::new(width.min(rect.width()), rect.height()));
    painter.rect_filled(fill, radius, tint);
}

/// A smooth filled curve of sampled speeds, one sample per second.
pub(crate) fn sparkline(ui: &mut Ui, samples: &[f32], height: f32) {
    chart(ui, samples, &[], brand::ACCENT, height);
}

/// The machine's traffic over the same 90 seconds: downloads in gold, uploads
/// in grey, on one scale so the two can be compared at a glance.
pub(crate) fn network_chart(ui: &mut Ui, down: &[f32], up: &[f32], height: f32) {
    chart(ui, down, up, brand::ACCENT, height);
}

fn chart(ui: &mut Ui, down: &[f32], up: &[f32], tint: Color32, height: f32) {
    let width = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width, height), Sense::hover());
    let background = Color32::from_rgb(0x0E, 0x0D, 0x0F);
    let painter = ui.painter();
    painter.rect_filled(rect, CornerRadius::same(brand::R_TILE), background);
    if down.len() < 2 {
        return;
    }
    let top = rect.top() + 10.0;
    let bottom = rect.bottom() - 4.0;
    let peak = down
        .iter()
        .chain(up.iter())
        .copied()
        .fold(0.0_f32, f32::max)
        .max(1.0);
    let downloads = curve(down, rect, top, bottom, peak);
    let uploads = (up.len() >= 2).then(|| curve(up, rect, top, bottom, peak));

    // The download wash is opaque, so the upload line is drawn after it: a
    // fill of its own would be a comb of one-pixel columns this close to the
    // baseline, and would still sit under the download area.
    fill_under(
        painter,
        &downloads,
        bottom,
        brand::mix(background, tint, 0.18),
    );
    if let Some(points) = &uploads {
        painter.add(egui::Shape::line(
            points.clone(),
            Stroke::new(1.3_f32, brand::MUTED),
        ));
    }
    painter.add(egui::Shape::line(
        downloads.clone(),
        Stroke::new(
            4.0_f32,
            Color32::from_rgba_unmultiplied(0xD9, 0xB4, 0x73, 30),
        ),
    ));
    painter.add(egui::Shape::line(downloads, Stroke::new(1.4_f32, tint)));
}

/// The smooth curve for one series, in screen coordinates.
fn curve(samples: &[f32], rect: Rect, top: f32, bottom: f32, peak: f32) -> Vec<Pos2> {
    // A weighted three-sample average first: one stalled second would otherwise
    // put a spike in a line that is meant to read as a trend.
    let eased: Vec<f32> = (0..samples.len())
        .map(|index| {
            let before = samples[index.saturating_sub(1)];
            let after = samples[(index + 1).min(samples.len() - 1)];
            (before + samples[index] * 2.0 + after) / 4.0
        })
        .collect();
    let step = rect.width() / (eased.len() - 1) as f32;
    let at = |index: usize, value: f32| {
        Pos2::new(
            rect.left() + index as f32 * step,
            bottom - (value / peak).clamp(0.0, 1.0) * (bottom - top),
        )
    };

    // Catmull-Rom through the samples: the line leaves and enters every point
    // on the same tangent, so there are no corners left to see.
    let last = eased.len() - 1;
    let mut points = Vec::with_capacity(eased.len() * SMOOTH_STEPS);
    points.push(at(0, eased[0]));
    for index in 0..last {
        let before = index.saturating_sub(1);
        let after = (index + 2).min(last);
        let (p0, p1) = (at(before, eased[before]), at(index, eased[index]));
        let (p2, p3) = (at(index + 1, eased[index + 1]), at(after, eased[after]));
        for part in 1..=SMOOTH_STEPS {
            let t = part as f32 / SMOOTH_STEPS as f32;
            let t2 = t * t;
            let t3 = t2 * t;
            let blend = |a: f32, b: f32, c: f32, d: f32| {
                0.5 * ((2.0 * b)
                    + (-a + c) * t
                    + (2.0 * a - 5.0 * b + 4.0 * c - d) * t2
                    + (-a + 3.0 * b - 3.0 * c + d) * t3)
            };
            points.push(Pos2::new(
                blend(p0.x, p1.x, p2.x, p3.x).clamp(rect.left(), rect.right()),
                blend(p0.y, p1.y, p2.y, p3.y).clamp(top, bottom),
            ));
        }
    }
    points
}

/// The wash under a curve: a column per point rather than a polygon, which
/// would show as triangles wherever the line dips. The colour is pre-blended
/// against the plate, so the overlapping columns stay flat.
fn fill_under(painter: &egui::Painter, points: &[Pos2], bottom: f32, wash: Color32) {
    for pair in points.windows(2) {
        let column = (pair[1].x - pair[0].x).max(0.8) + 1.0;
        painter.line_segment(
            [Pos2::new(pair[1].x, bottom), pair[1]],
            Stroke::new(column, wash),
        );
    }
}

/// Sub-points drawn between two samples; four is past the point of seeing.
const SMOOTH_STEPS: usize = 4;

/// One range track: a thin, rounded bar that animates to its own share.
pub(crate) fn segment(ui: &mut Ui, id: egui::Id, fraction: f32, width: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(width.max(3.0), 5.0), Sense::hover());
    let value = ui
        .ctx()
        .animate_value_with_time(id, fraction.clamp(0.0, 1.0), 0.38);
    let radius = CornerRadius::same(2);
    let painter = ui.painter();
    painter.rect_filled(rect, radius, brand::SURFACE_RAISED);
    if value > 0.002 {
        let fill = Rect::from_min_size(
            rect.min,
            Vec2::new((rect.width() * value).max(3.0), rect.height()),
        );
        painter.rect_filled(fill, radius, brand::ACCENT);
    }
}
