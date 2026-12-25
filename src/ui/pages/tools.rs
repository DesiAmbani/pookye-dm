//! The Tools card on the Settings page: the programs Pookye uses, which version of each
//! is here, and one button to install or update it.

use std::sync::{Arc, Mutex};

use super::prelude::*;
use crate::engine::tools::{self, Installing, Tool};

const TOOLS: [(Tool, &str); 5] = [
    (Tool::YtDlp, "Reads video pages"),
    (Tool::Ffmpeg, "Joins and converts sound and video"),
    (Tool::Deno, "Runs the scripts video pages need"),
    (Tool::Mupdf, "Reads PDF files"),
    (Tool::Aria2, "Downloads torrents"),
];

#[derive(Clone)]
enum Found {
    Missing,
    /// It is here but does not start.
    Broken,
    Version(String),
}

/// Kept in egui's memory: only this card needs it, and only while the app is open.
#[derive(Clone, Default)]
struct Card {
    /// What is installed, None until the first look has ended.
    found: Arc<Mutex<Option<Vec<Found>>>>,
    looked: bool,
    installing: Option<Arc<Installing>>,
    /// Which one is installing, or failed to and why.
    which: usize,
    error: Option<String>,
    drawn_at: f64,
}

/// The version alone, from the line a program prints about itself.
fn short_version(line: &str) -> &str {
    // A build of ffmpeg may be named `N-1234-gabc`, so the word before it is looked for first.
    let mut after = line.split_whitespace().skip_while(|word| *word != "version").skip(1);
    after
        .next()
        .or_else(|| {
            line.split_whitespace()
                .find(|word| word.starts_with(|first: char| first.is_ascii_digit()))
        })
        .unwrap_or(line)
}

/// Starting four programs takes seconds, so they are asked on a thread of their own.
fn look(found: &Arc<Mutex<Option<Vec<Found>>>>) {
    let found = found.clone();
    std::thread::spawn(move || {
        let list = TOOLS
            .iter()
            .map(|(tool, _)| match tools::path(*tool) {
                None => Found::Missing,
                Some(_) => tools::version(*tool).map_or(Found::Broken, |line| {
                    Found::Version(short_version(&line).to_string())
                }),
            })
            .collect();
        if let Ok(mut slot) = found.lock() {
            *slot = Some(list);
        }
    });
}

pub(super) fn card(app: &mut App, ui: &mut egui::Ui) {
    let id = egui::Id::new("tools-card");
    let mut card = ui.data_mut(|data| data.get_temp_mut_or_default::<Card>(id).clone());

    // Another look each time the page is opened: a tool can come or go meanwhile.
    let now = ui.input(|input| input.time);
    if !card.looked || now - card.drawn_at > 1.0 {
        card.looked = true;
        look(&card.found);
    }
    card.drawn_at = now;
    if let Some(result) = card.installing.as_ref().and_then(|installing| installing.result()) {
        card.installing = None;
        card.error = result.err().filter(|reason| reason != "Stopped");
        look(&card.found);
    }
    let found = card.found.lock().ok().and_then(|found| found.clone());

    w::card_title(ui, "Tools");
    hint(ui, "Programs by other people that Pookye uses for videos, converting and torrents");
    ui.add_space(4.0);
    for (index, (tool, purpose)) in TOOLS.iter().enumerate() {
        if index > 0 {
            ui.add_space(4.0);
            w::divider(ui);
            ui.add_space(4.0);
        }
        let here = found.as_ref().and_then(|found| found.get(index));
        let state = match here {
            None => "looking for it".to_string(),
            Some(Found::Missing) => "not installed".to_string(),
            Some(Found::Broken) => "installed, but it does not start".to_string(),
            Some(Found::Version(version)) => version.clone(),
        };
        let explain = format!("{purpose} · {state} · {} MB", tool.megabytes());
        let busy = card.installing.clone().filter(|_| card.which == index);
        let idle = card.installing.is_none();
        w::setting(ui, tool.name(), &explain, 144.0, |ui| {
            if let Some(installing) = busy {
                if pill(ui, "Stop", Pill::Quiet) {
                    installing.stop();
                }
                let done = installing.fraction();
                hint(ui, format!("{:.0}%", done * 100.0));
                w::progress(ui, id.with(index), done, 4.0, brand::ACCENT);
                return;
            }
            let label = match here {
                None => return,
                Some(Found::Version(_)) => "Update",
                Some(_) => "Install",
            };
            // One at a time, so the other buttons wait.
            if idle && pill(ui, label, Pill::Quiet) {
                let proxy = app.settings.active_proxy();
                let installing = tools::install(&[*tool], proxy);
                app.installing_tool = Some(installing.clone());
                card.installing = Some(installing);
                card.which = index;
                card.error = None;
            }
        });
        if let Some(error) = card.error.as_ref().filter(|_| card.which == index) {
            ui.label(RichText::new(error).size(brand::SMALL).color(brand::BAD));
        }
    }
    ui.data_mut(|data| data.insert_temp(id, card));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_is_read_from_what_a_program_prints() {
        for (line, version) in [
            ("2026.11.12", "2026.11.12"),
            ("ffmpeg version 8.0.1-essentials Copyright (c) 2000", "8.0.1-essentials"),
            ("ffmpeg version N-118-gabc Copyright (c) 2000", "N-118-gabc"),
            ("deno 2.5.0 (stable, release, x86_64)", "2.5.0"),
            ("mutool version 1.26.0", "1.26.0"),
            ("odd", "odd"),
        ] {
            assert_eq!(short_version(line), version);
        }
    }
}
