//! About page: version, updates, the browser extension and lineage.

use super::prelude::*;
use crate::update::{self, State};

pub(super) fn draw(app: &mut App, ui: &mut egui::Ui) {
    page_heading(ui, "About", "Version, updates and where this project comes from");
    ui.add_space(16.0);

    page_scroll(ui, |ui| {
        card(ui, |ui| {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(egui::vec2(64.0, 64.0), Sense::hover());
                if let Some(logo) = &app.logo {
                    ui.painter().image(
                        logo.id(),
                        rect,
                        egui::Rect::from_min_max(egui::Pos2::ZERO, egui::Pos2::new(1.0, 1.0)),
                        Color32::WHITE,
                    );
                }
                ui.add_space(8.0);
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 4.0;
                    w::card_title(ui, "Pookye Download Manager");
                    ui.label(
                        RichText::new(format!("Version {}", engine::VERSION))
                            .size(brand::SMALL)
                            .color(brand::MUTED),
                    );
                    hint(ui, "Free and open source, under the MIT licence");
                });
            });
        });

        ui.add_space(12.0);
        card(ui, |ui| {
            w::card_title(ui, "Updates");
            ui.add_space(4.0);
            updates(app, ui);
        });

        // Only beside an installed or portable copy, not in a build from source.
        if let Some(folder) = update::extension() {
            ui.add_space(12.0);
            card(ui, |ui| {
                w::card_title(ui, "Browser extension");
                ui.add_space(4.0);
                let explain = "In Chrome or Edge, open the extensions page, turn on Developer \
                               mode, choose Load unpacked and pick this folder";
                setting(ui, &folder.display().to_string(), explain, 128.0, |ui| {
                    if pill(ui, "Show folder", Pill::Quiet) {
                        w::show_in_folder(&folder);
                    }
                });
            });
        }

        ui.add_space(12.0);
        card(ui, |ui| {
            w::card_title(ui, "Lineage");
            ui.add_space(4.0);
            ui.label(
                RichText::new(
                    "The idea of fetching one file in pieces over several networks, with a queue \
                     and a browser extension, follows QDM (PBhadoo/QDM), which is MIT licensed. \
                     Pookye DM is an independent Rust implementation: its engine, interface, \
                     local API and browser extension are original code.",
                )
                .size(brand::SMALL)
                .color(brand::MUTED),
            );
            ui.add_space(8.0);
            ui.hyperlink_to(
                RichText::new(REPO_URL).size(brand::SMALL).color(brand::ACCENT_BRIGHT),
                REPO_URL,
            );
        });
    });
}

/// One line about the newest version, and the one thing to do about it.
fn updates(app: &mut App, ui: &mut egui::Ui) {
    const BUTTON_W: f32 = 168.0;
    let state = app.updates.state();
    let (title, explain) = match &state {
        State::Idle if app.settings.check_updates => {
            ("Checked once a day".to_string(), "Nothing newer is known".to_string())
        }
        State::Idle => (
            "Not checked by itself".to_string(),
            "The daily check is off in the settings".to_string(),
        ),
        State::Checking => ("Asking GitHub".to_string(), "This takes a moment".to_string()),
        State::Newest => (
            "You have the newest version".to_string(),
            format!("Version {}", engine::VERSION),
        ),
        State::Ready(version) if update::installed() => (
            format!("Version {version} is ready"),
            "Pookye closes, installs it and opens again. Downloads carry on, videos start over".to_string(),
        ),
        State::Ready(version) => (
            format!("Version {version} is ready"),
            "This copy was not installed, so the new one is downloaded by hand".to_string(),
        ),
        State::Downloading(version, _) => {
            (format!("Downloading version {version}"), "Installing comes after it".to_string())
        }
        State::Downloaded(installer) => (
            format!("Version {} is downloaded", installer.version),
            if app.converting() > 0 {
                "Pookye has to close. Downloads carry on and videos start over, but a conversion is lost"
            } else if app.busy() {
                "Pookye has to close. Downloads carry on afterwards, and videos start over"
            } else {
                "Pookye closes, installs it and opens again"
            }
            .to_string(),
        ),
        State::Failed(reason, _) => ("That did not work".to_string(), reason.clone()),
    };
    let proxy = app.settings.active_proxy();
    setting(ui, &title, &explain, BUTTON_W, |ui| match state {
        State::Checking => {}
        State::Downloading(_, part) => {
            hint(ui, format!("{:.0}%", part * 100.0));
            w::progress(ui, egui::Id::new("update"), part, 4.0, brand::ACCENT);
        }
        State::Ready(version) if update::installed() => {
            if pill(ui, "Update now", Pill::Primary) {
                app.updates.download(version, proxy);
            }
        }
        State::Ready(version) => {
            if pill(ui, "Open download page", Pill::Primary) {
                ui.ctx().open_url(egui::OpenUrl::new_tab(update::release_page(&version)));
            }
        }
        State::Downloaded(_) => {
            if pill(ui, "Install now", Pill::Primary) {
                app.install_update(ui.ctx());
            }
        }
        State::Failed(_, Some(version)) => {
            if pill(ui, "Try again", Pill::Quiet) {
                app.updates.download(version, proxy);
            }
        }
        State::Idle | State::Newest | State::Failed(_, None) => {
            if pill(ui, "Check for updates", Pill::Quiet) {
                app.updates.check_now(proxy);
            }
        }
    });
}
