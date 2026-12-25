//! Downloads page: the paste bar, filters, batch actions and the rows.

use super::prelude::*;

pub(super) fn draw(app: &mut App, ui: &mut egui::Ui) {
    let mut actions: Vec<Action> = Vec::new();

    headline(app, ui, &mut actions);
    ui.add_space(8.0);

    // One thin line for the whole queue, like the original's header rule. Averaged
    // over the jobs actually running: dividing by every listed row made a single
    // download look like a sliver next to finished ones.
    let running: Vec<f32> = app
        .manager
        .jobs
        .iter()
        .filter(|job| job.status.is_active())
        .map(|job| {
            let total = job.progress.total();
            if total == 0 {
                0.0
            } else {
                job.progress.bytes() as f32 / total as f32
            }
        })
        .collect();
    let share = if running.is_empty() {
        0.0
    } else {
        running.iter().sum::<f32>() / running.len() as f32
    };
    w::progress(
        ui,
        egui::Id::new("queue-line"),
        share,
        3.0,
        brand::ACCENT_BRIGHT,
    );

    ui.add_space(16.0);

    let mut paste = false;
    card(ui, |ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            // The field's own padding and border, the gap, and the button.
            let field_width = (ui.available_width() - 28.0 - 8.0 - 132.0).max(140.0);
            egui::Frame::new()
                .fill(Color32::from_rgb(0x0E, 0x0D, 0x0F))
                .stroke(egui::Stroke::new(1.0_f32, brand::hairline()))
                .corner_radius(CornerRadius::same(brand::R_PILL))
                .inner_margin(Margin::symmetric(13, 5))
                .show(ui, |ui| {
                    let edit = ui.add_sized(
                        [field_width, 24.0],
                        egui::TextEdit::singleline(&mut app.url_input)
                            .frame(false)
                            .hint_text(RichText::new("Paste a link to a file").color(brand::DIM)),
                    );
                    if edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                        paste = true;
                    }
                });
            // One gold button: while a card or the sheet is open, it has it.
            let kind = if app.show_quick || app.show_add {
                Pill::Quiet
            } else {
                Pill::Primary
            };
            if w::pill_sized(ui, "Start download", kind, 132.0) {
                paste = true;
            }
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if pill(ui, "Change", Pill::Quiet) {
                    app.go(Page::Settings);
                }
                ui.label(
                    RichText::new(format!("{} streams per network", app.settings.connections))
                        .size(11.5)
                        .color(brand::DIM),
                );
                ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                    ui.label(RichText::new("Save to").size(11.5).color(brand::DIM));
                    ui.add(
                        egui::Label::new(
                            RichText::new(app.settings.folder.as_str())
                                .size(11.5)
                                .color(brand::MUTED),
                        )
                        .truncate(),
                    );
                });
            });
        });
    });
    if paste {
        app.start_pasted();
    }

    let empty = app.manager.jobs.is_empty() && app.settings.history.is_empty();
    if !empty {
        ui.add_space(16.0);
        list_heading(app, ui, &mut actions);
        ui.add_space(4.0);
    }

    let rows = app.filtered_rows();
    let past = app.past_rows();
    if rows.is_empty() && past.is_empty() {
        nothing(app, ui, empty);
    } else {
        let picking = !app.selected.is_empty();
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Rows are flat lines closed by a hairline, so they sit flush
                // against each other with no gap between them.
                ui.spacing_mut().item_spacing.y = 0.0;
                for id in &rows {
                    if let Some(job) = app.manager.jobs.iter().find(|job| job.id == *id) {
                        let selected = app.selected.contains(id);
                        let expanded = app.expanded.contains(id);
                        let colours = app.network_colours(job);
                        if let Some(action) =
                            w::download_row(ui, job, &colours, selected, picking, expanded)
                        {
                            actions.push(action);
                        }
                    }
                }
                if past.is_empty() {
                    return;
                }
                if !rows.is_empty() {
                    ui.add_space(24.0);
                }
                ui.label(
                    RichText::new("Past downloads")
                        .font(brand::medium(12.5))
                        .color(brand::MUTED),
                );
                ui.add_space(4.0);
                for index in past {
                    if let Some(entry) = app.settings.history.get(index) {
                        let gone = app.gone.contains(&entry.path());
                        let expanded = app.expanded.contains(&entry.finished_at);
                        if let Some(action) = w::past_row(ui, entry, index, gone, expanded) {
                            actions.push(action);
                        }
                    }
                }
            });
    }

    for action in actions {
        actions::apply(app, action);
    }
}

/// The page's one large figure: what Pookye is fetching right now, what that is
/// next to everything this PC is receiving, and the PC's own two speeds beside
/// it, small and named, so neither is taken for the other.
fn headline(app: &App, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
    let speed = app.manager.total_speed();
    let has = |status: Status| app.manager.jobs.iter().any(|job| job.status == status);
    ui.spacing_mut().item_spacing.y = 4.0;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let text = format_speed(speed);
        let (figure, unit) = text.split_once(' ').unwrap_or((text.as_str(), ""));
        let (ink, quiet) = if speed > 0.0 {
            (brand::INK, brand::MUTED)
        } else {
            (brand::DIM, brand::DIM)
        };
        ui.label(RichText::new(figure).font(brand::medium(44.0)).color(ink));
        ui.vertical(|ui| {
            ui.add_space(24.0);
            ui.label(RichText::new(unit).font(brand::medium(17.0)).color(quiet));
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if has(Status::Paused) && pill(ui, "Resume all", Pill::Quiet) {
                actions.push(Action::ResumeAll);
            }
            if (has(Status::Downloading) || has(Status::Queued))
                && pill(ui, "Pause all", Pill::Quiet)
            {
                actions.push(Action::PauseAll);
            }
            ui.add_space(16.0);
            // As wide as its longest speed, so nothing moves when a figure grows.
            ui.allocate_ui(egui::vec2(120.0, 60.0), |ui| ui.vertical(|ui| {
                ui.set_width(120.0);
                ui.spacing_mut().item_spacing.y = 4.0;
                ui.label(RichText::new("Whole PC").size(11.5).color(brand::DIM));
                for (label, value) in [("Down", app.system_down), ("Up", app.system_up)] {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(label).size(12.5).color(brand::DIM));
                        ui.label(
                            RichText::new(format_speed(value)).size(12.5).color(brand::MUTED),
                        );
                    });
                }
            }));
        });
    });
    ui.label(
        RichText::new(headline_note(
            speed,
            app.system_down,
            app.manager.downloading_count(),
            app.manager.queued_count(),
            app.manager.completed_count(),
            app.settings.slow_mode,
        ))
        .size(12.5)
        .color(brand::MUTED),
    );
}

/// What the headline speed is made of, and what it is next to the whole PC's.
fn headline_note(
    speed: f64,
    pc: f64,
    running: usize,
    waiting: usize,
    done: usize,
    slow: bool,
) -> String {
    let waiting = match waiting {
        0 => String::new(),
        count => format!(", {count} waiting"),
    };
    if running == 0 {
        let done = match done {
            0 => String::new(),
            count => format!(", {count} finished"),
        };
        return format!("Nothing downloading{waiting}{done}");
    }
    let share = speed / pc.max(speed).max(1.0);
    let share = match (share * 20.0).round() as u32 * 5 {
        // Without a reading for the PC there is nothing to compare to.
        _ if speed <= 0.0 || pc <= 0.0 => return format!("Pookye, {running} downloading{waiting}"),
        0 => "a small part".to_string(),
        100 => "all".to_string(),
        percent => format!("about {percent}%"),
    };
    let slow = if slow { ", held back by slow mode" } else { "" };
    format!("Pookye, {share} of what this PC is receiving{slow} · {running} downloading{waiting}")
}

/// The list's name and count, its search and Clear finished. While rows are
/// selected it holds what can be done with them, so the list stays where it is.
fn list_heading(app: &mut App, ui: &mut egui::Ui, actions: &mut Vec<Action>) {
    ui.allocate_ui_with_layout(
        egui::vec2(ui.available_width(), 32.0),
        egui::Layout::left_to_right(egui::Align::Center),
        |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if !app.selected.is_empty() {
                ui.label(
                    RichText::new(format!("{} selected", app.selected.len()))
                        .font(brand::medium(14.0))
                        .color(brand::INK),
                );
                ui.add_space(8.0);
                if pill(ui, "Pause", Pill::Quiet) {
                    actions.push(Action::PauseSelected);
                }
                if pill(ui, "Resume", Pill::Quiet) {
                    actions.push(Action::ResumeSelected);
                }
                if pill(ui, "Remove", Pill::Quiet) {
                    actions.push(Action::RemoveSelected);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if pill(ui, "Clear selection (Esc)", Pill::Quiet) {
                        app.selected.clear();
                    }
                });
                return;
            }
            ui.label(
                RichText::new(app.filter.label())
                    .font(brand::medium(14.0))
                    .color(brand::INK),
            );
            ui.label(
                RichText::new(app.count_of(app.filter).to_string())
                    .size(12.5)
                    .color(brand::DIM),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgb(0x0E, 0x0D, 0x0F))
                    .stroke(egui::Stroke::new(1.0_f32, brand::hairline()))
                    .corner_radius(CornerRadius::same(brand::R_PILL))
                    .inner_margin(Margin::symmetric(12, 3))
                    .show(ui, |ui| {
                        ui.add_sized(
                            [180.0, 24.0],
                            egui::TextEdit::singleline(&mut app.search)
                                .frame(false)
                                .hint_text(RichText::new("Search").color(brand::DIM)),
                        );
                    });
                let finished = app.manager.jobs.iter().any(|job| job.status.is_finished());
                if finished && w::text_link(ui, "Clear finished") {
                    actions.push(Action::ClearList);
                }
            });
        },
    );
}

/// What the page shows instead of rows.
fn nothing(app: &mut App, ui: &mut egui::Ui, empty: bool) {
    let (title, line) = if empty {
        (
            "No downloads yet",
            "Paste a link above, or let the browser extension send one here",
        )
    } else if app.search.trim().is_empty() {
        ("Nothing here", "No download is in this state right now")
    } else {
        ("Nothing found", "No download has this in its name or link")
    };
    ui.vertical_centered(|ui| {
        // A little above the middle of what is left of the page.
        ui.add_space(((ui.available_height() - 150.0) * 0.42).max(8.0));
        if let (Some(logo), true) = (&app.logo, empty) {
            let (rect, _) = ui.allocate_exact_size(egui::vec2(72.0, 72.0), Sense::hover());
            ui.painter().image(
                logo.id(),
                rect,
                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                Color32::from_white_alpha(90),
            );
            ui.add_space(8.0);
        }
        ui.spacing_mut().item_spacing.y = 4.0;
        ui.label(
            RichText::new(title)
                .font(brand::medium(17.0))
                .color(brand::INK),
        );
        ui.label(RichText::new(line).size(12.5).color(brand::DIM));
        if !empty {
            ui.add_space(12.0);
            if pill(ui, "Show all downloads", Pill::Quiet) {
                app.filter = crate::Filter::All;
                app.search.clear();
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_headline_says_what_it_compares_to() {
        let note = |speed, pc, running, waiting| headline_note(speed, pc, running, waiting, 3, false);
        assert_eq!(note(0.0, 900.0, 0, 0), "Nothing downloading, 3 finished");
        assert_eq!(note(0.0, 0.0, 0, 2), "Nothing downloading, 2 waiting, 3 finished");
        assert_eq!(
            note(600.0, 1000.0, 3, 1),
            "Pookye, about 60% of what this PC is receiving · 3 downloading, 1 waiting"
        );
        // The two are sampled at different moments, so ours can read higher.
        assert_eq!(
            note(1200.0, 1000.0, 1, 0),
            "Pookye, all of what this PC is receiving · 1 downloading"
        );
        assert_eq!(
            note(1.0, 1000.0, 1, 0),
            "Pookye, a small part of what this PC is receiving · 1 downloading"
        );
        assert_eq!(note(0.0, 0.0, 1, 0), "Pookye, 1 downloading");
        assert_eq!(note(900.0, 0.0, 1, 0), "Pookye, 1 downloading");
    }
}
