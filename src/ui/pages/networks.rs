//! Networks page: what each network carries, and the ranges under it.

use super::prelude::*;

/// The ranges still being fetched, as `(length, done, start, network)`. One of
/// unknown size always reads as full, so it counts until the job completes.
fn open_ranges(
    status: Status,
    total: u64,
    segments: &[(u64, u64, u64, usize)],
) -> Vec<(u64, u64, u64, usize)> {
    segments
        .iter()
        .filter(|(length, done, ..)| status != Status::Completed && (done < length || total == 0))
        .copied()
        .collect()
}

/// The columns every row on this page shares: the network's name on the left, two
/// figures and a third one on the right. The bar takes what is between.
const NAME_W: f32 = 120.0;
const FIGURE_W: [f32; 3] = [120.0, 48.0, 80.0];
const ROW_H: f32 = 24.0;

/// One network's or one piece's line: its colour and name, its bar, and its figures,
/// each at the right end of its column.
fn lane_row(
    ui: &mut egui::Ui,
    id: egui::Id,
    (name, tint): (&str, Color32),
    share: f32,
    figures: [&str; 3],
    tip: &str,
) {
    let (rect, response) =
        ui.allocate_exact_size(egui::vec2(ui.available_width(), ROW_H), Sense::hover());
    let middle = rect.center().y;
    let painter = ui.painter();
    painter.circle_filled(egui::pos2(rect.left() + 4.0, middle), 3.0, tint);

    let mut line = egui::text::LayoutJob::simple_singleline(
        name.to_owned(),
        egui::FontId::proportional(brand::SMALL),
        brand::MUTED,
    );
    line.wrap = egui::text::TextWrapping::truncate_at_width(NAME_W - 16.0);
    let line = painter.layout_job(line);
    painter.galley(
        egui::pos2(rect.left() + 16.0, middle - line.size().y * 0.5),
        line,
        brand::MUTED,
    );

    let mut right = rect.right();
    for (figure, width) in figures.iter().zip(FIGURE_W).rev() {
        painter.text(
            egui::pos2(right, middle),
            egui::Align2::RIGHT_CENTER,
            figure,
            egui::FontId::proportional(brand::SMALL),
            brand::MUTED,
        );
        right -= width;
    }

    let left = rect.left() + NAME_W + 12.0;
    let bar = egui::Rect::from_min_max(egui::pos2(left, middle - 2.5), egui::pos2(right, middle + 2.5));
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(bar));
    w::segment(&mut child, id, share, bar.width(), tint);
    response.on_hover_text(tip);
}

pub(super) fn draw(app: &mut App, ui: &mut egui::Ui) {
    page_heading(ui, "Networks", "Which network fetches which piece of each download");
    ui.add_space(16.0);

    let mut shown = 0;
    page_scroll(ui, |ui| {
        for job in &app.manager.jobs {
            let segments = job.progress.snapshot_segments();
            if segments.is_empty() {
                continue;
            }
            shown += 1;
            let open = open_ranges(job.status, job.progress.total(), &segments);
            // Each lane's label and colour, by its place on this PC rather than in this job.
            let lane = |index: usize| {
                let label = job.networks.get(index).map_or("Default route", String::as_str);
                let place = engine::adapters::place(&app.adapters, label, index);
                (label, engine::adapters::short_name(label), brand::network(place))
            };
            card(ui, |ui| {
                name_row(ui, &job.display_name(), |ui| {
                    w::status_pill(ui, job.status);
                    if !open.is_empty() {
                        let plural = if open.len() == 1 { "" } else { "s" };
                        hint(ui, format!("{} piece{plural} left", open.len()));
                    }
                });

                let total: u64 = segments.iter().map(|(length, _, _, _)| *length).sum();
                let mut done_by_net = vec![0u64; job.networks.len().max(1)];
                for (_length, done, _start, network) in &segments {
                    let lane = (*network).min(done_by_net.len() - 1);
                    done_by_net[lane] += *done;
                }

                ui.add_space(8.0);
                ui.spacing_mut().item_spacing.y = 0.0;
                for (index, done) in done_by_net.iter().enumerate() {
                    let (label, name, tint) = lane(index);
                    let share = if total == 0 {
                        0.0
                    } else {
                        *done as f32 / total as f32
                    };
                    let speed = job.net_speed.get(index).copied().unwrap_or(0.0);
                    let speed = if job.status == Status::Downloading && speed > 1.0 {
                        format_speed(speed)
                    } else {
                        String::new()
                    };
                    lane_row(
                        ui,
                        egui::Id::new(("net-share", job.id, index)),
                        (name, tint),
                        share,
                        [&format_bytes(*done), &format!("{:.0}%", share * 100.0), &speed],
                        label,
                    );
                }

                if open.is_empty() {
                    return;
                }
                ui.add_space(12.0);
                w::divider(ui);
                ui.add_space(12.0);
                w::section_label(ui, "Pieces still being fetched");
                ui.add_space(4.0);
                for (length, done, start, network) in open {
                    let part = if length == 0 {
                        0.0
                    } else {
                        (done as f32 / length as f32).clamp(0.0, 1.0)
                    };
                    let (label, name, tint) = lane(network);
                    lane_row(
                        ui,
                        egui::Id::new(("net", job.id, start, length)),
                        (name, tint),
                        part,
                        [
                            &format!("{} of {}", format_bytes(done), format_bytes(length)),
                            "",
                            &format!("at {}", format_bytes(start)),
                        ],
                        &format!("{label}\nStarts {} into the file", format_bytes(start)),
                    );
                }
            });
            ui.add_space(12.0);
        }
        if shown == 0 {
            ui.vertical_centered(|ui| {
                ui.add_space(72.0);
                w::card_title(ui, "Nothing is being fetched");
                hint(ui, "Start a download and its networks appear here");
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_pieces_still_being_fetched_are_open() {
        let (full, half) = ((100, 100, 0, 0), (100, 50, 100, 1));
        assert_eq!(open_ranges(Status::Downloading, 200, &[full, half]), [half]);
        assert_eq!(open_ranges(Status::Paused, 200, &[full, half]), [half]);
        assert!(open_ranges(Status::Completed, 200, &[full, half]).is_empty());
    }

    #[test]
    fn a_piece_of_unknown_size_is_open_until_the_job_completes() {
        let unknown = (700, 700, 0, 0);
        assert_eq!(open_ranges(Status::Downloading, 0, &[unknown]), [unknown]);
        assert!(open_ranges(Status::Completed, 0, &[unknown]).is_empty());
    }
}
