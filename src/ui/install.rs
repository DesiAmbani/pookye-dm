//! The offer to install the programs a feature needs, drawn inside its window.

use std::cell::Cell;
use std::time::{Duration, Instant};

use eframe::egui::{self, Align, Label, Layout, RichText, Vec2};

use crate::engine::tools::{self, Tool};
use crate::engine::Status;
use crate::widgets::{self, Pill};
use crate::{brand, App};

/// How long an answer about what is installed is used before looking again.
const FRESH: Duration = Duration::from_secs(1);

/// How many tools there are.
const TOOLS: usize = Tool::Aria2 as usize + 1;

thread_local! {
    /// The last answers. They are asked for on every frame, while finding one can
    /// mean going through every folder of PATH.
    static SEEN: Cell<[Option<(Instant, bool)>; TOOLS]> = const { Cell::new([None; TOOLS]) };
}

/// The tools from this list that are missing.
pub(crate) fn missing(tools: &[Tool]) -> Vec<Tool> {
    tools.iter().copied().filter(|tool| !is_there(*tool)).collect()
}

fn is_there(tool: Tool) -> bool {
    let mut seen = SEEN.get();
    let place = &mut seen[tool as usize];
    match *place {
        Some((at, there)) if at.elapsed() < FRESH => there,
        _ => {
            let there = tools::path(tool).is_some();
            *place = Some((Instant::now(), there));
            SEEN.set(seen);
            there
        }
    }
}

/// Draws "Needs ffmpeg, 91 MB, once. After that it works offline", the button, then
/// progress and Stop, then a reason with Try again. True once everything is installed.
pub(crate) fn prompt(app: &mut App, ui: &mut egui::Ui, tools: &[Tool], button: &str) -> bool {
    // A finished install is done with, whichever window started it.
    if app.installing.as_ref().is_some_and(|install| install.result() == Some(Ok(()))) {
        app.installing = None;
        SEEN.set([None; TOOLS]);
    }
    let missing = missing(tools);
    if missing.is_empty() {
        return true;
    }

    let mut start = false;
    let mut stop = false;
    match app.installing.as_ref().map(|install| (install, install.result())) {
        Some((install, None)) => {
            let fraction = install.fraction();
            widgets::progress(ui, egui::Id::new("install-progress"), fraction, 4.0, brand::ACCENT);
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            let name = install.tool().map(Tool::name).unwrap_or_default();
            let line = format!("Installing {name}  {:.0}%", fraction * 100.0);
            footer(ui, &line, |ui| stop = widgets::pill(ui, "Stop", Pill::Quiet));
        }
        Some((_, Some(Err(reason)))) => {
            ui.label(RichText::new(reason).size(12.0).color(widgets::status_colour(Status::Failed)));
            footer(ui, &needs(&missing), |ui| {
                start = widgets::pill(ui, "Try again", Pill::Primary);
            });
        }
        _ => footer(ui, &needs(&missing), |ui| {
            start = widgets::pill(ui, button, Pill::Primary);
        }),
    }
    if start {
        app.installing = Some(tools::install(&missing, app.settings.active_proxy()));
    }
    if stop {
        // It cleans up on its own thread, and its answer is of no more interest.
        if let Some(install) = app.installing.take() {
            install.stop();
        }
    }
    false
}

/// A window's bottom row: a quiet line on the left, its buttons on the right.
pub(crate) fn footer(ui: &mut egui::Ui, line: &str, buttons: impl FnOnce(&mut egui::Ui)) {
    let size = Vec2::new(ui.available_width(), 36.0);
    ui.allocate_ui_with_layout(size, Layout::right_to_left(Align::Center), |ui| {
        buttons(ui);
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.add(Label::new(RichText::new(line).size(12.0).color(brand::DIM)).wrap());
        });
    });
}

fn needs(tools: &[Tool]) -> String {
    let size: u32 = tools.iter().map(|tool| tool.megabytes()).sum();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name()).collect();
    let names = match names.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => names.concat(),
    };
    // Two of them are there to fetch from the web.
    let offline = if tools.contains(&Tool::YtDlp) || tools.contains(&Tool::Aria2) {
        ""
    } else {
        ". After that it works offline"
    };
    format!("Needs {names}, {size} MB, once{offline}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_offer_names_the_tools_and_their_size() {
        assert_eq!(
            needs(&[Tool::Ffmpeg]),
            "Needs ffmpeg, 91 MB, once. After that it works offline"
        );
        assert_eq!(
            needs(&[Tool::Ffmpeg, Tool::Mupdf]),
            "Needs ffmpeg and MuPDF, 122 MB, once. After that it works offline"
        );
        assert_eq!(
            needs(&[Tool::YtDlp, Tool::Ffmpeg, Tool::Deno]),
            "Needs yt-dlp, ffmpeg and Deno, 156 MB, once"
        );
    }
}
