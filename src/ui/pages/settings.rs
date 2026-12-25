//! Settings page: folder, streams, slow mode, proxy, behaviour and tools.

use super::prelude::*;
use super::tools;

/// The widths controls share, so they line up down the page.
const SWITCH_W: f32 = 36.0;
const SLIDER_W: f32 = 280.0;

/// Ends one row of a card and starts the next.
fn rule(ui: &mut egui::Ui) {
    ui.add_space(4.0);
    w::divider(ui);
    ui.add_space(4.0);
}

fn toggle(ui: &mut egui::Ui, title: &str, explain: &str, on: &mut bool) -> bool {
    setting(ui, title, explain, SWITCH_W, |ui| {
        let clicked = w::switch(ui, *on).clicked();
        *on ^= clicked;
        clicked
    })
}

pub(super) fn draw(app: &mut App, ui: &mut egui::Ui) {
    page_heading(ui, "Settings", "Where downloads go and how hard they push");
    ui.add_space(16.0);
    let mut changed = false;

    page_scroll(ui, |ui| {
        card(ui, |ui| {
            w::card_title(ui, "Downloads");
            ui.add_space(4.0);
            changed |= folder(app, ui);
            rule(ui);
            changed |= setting(
                ui,
                "Streams per network",
                "Parallel connections on each network. Use one for sites that block more",
                SLIDER_W,
                |ui| {
                    let range = egui::Slider::new(&mut app.settings.connections, 1..=32);
                    w::slider(ui, range, SLIDER_W).changed()
                },
            );
            rule(ui);
            changed |= setting(
                ui,
                "Downloads at once",
                "The rest wait their turn",
                SLIDER_W,
                |ui| {
                    let range = egui::Slider::new(&mut app.settings.max_concurrent, 1..=10);
                    w::slider(ui, range, SLIDER_W).changed()
                },
            );
        });

        ui.add_space(12.0);
        card(ui, |ui| {
            w::card_title(ui, "Connection");
            ui.add_space(4.0);
            changed |= toggle(
                ui,
                "Slow mode",
                "Holds all downloads to one gentle speed, for a call or a game",
                &mut app.settings.slow_mode,
            );
            if app.settings.slow_mode {
                let mut mb = app.settings.slow_mode_speed as f64 / (1024.0 * 1024.0);
                changed |= setting(ui, "Slow mode speed", "Shared by every download", SLIDER_W, |ui| {
                    let range = egui::Slider::new(&mut mb, 0.25..=20.0)
                        .suffix(" MB/s")
                        .fixed_decimals(2);
                    let moved = w::slider(ui, range, SLIDER_W).changed();
                    if moved {
                        app.settings.slow_mode_speed = (mb * 1024.0 * 1024.0) as usize;
                    }
                    moved
                });
            }
            rule(ui);
            changed |= toggle(
                ui,
                "Proxy",
                "Your own SOCKS5 or HTTP proxy, for the next downloads. Everything goes through it, so use one you trust",
                &mut app.settings.proxy_on,
            );
            if app.settings.proxy_on {
                let width = ui.available_width();
                changed |= w::field(ui, &mut app.settings.proxy, "socks5://10.0.0.1:1080", width)
                    .changed();
                match engine::proxy_is_valid(&app.settings.proxy) {
                    Ok(()) => {
                        hint(ui, "Downloads start through this proxy");
                    }
                    Err(message) => {
                        ui.label(RichText::new(message).size(brand::SMALL).color(brand::BAD));
                    }
                }
            }
        });

        ui.add_space(12.0);
        card(ui, |ui| {
            w::card_title(ui, "App");
            ui.add_space(4.0);
            if toggle(
                ui,
                "Close to the tray",
                "Closing the window hides it, and downloads and the browser extension keep working",
                &mut app.settings.close_to_tray,
            ) {
                app.sync_tray();
                changed = true;
            }
            rule(ui);
            if toggle(
                ui,
                "Watch the clipboard",
                "Offers a link you copied in the paste bar",
                &mut app.settings.clipboard,
            ) {
                if app.settings.clipboard && app.clipboard.is_none() {
                    app.clipboard = arboard::Clipboard::new().ok();
                }
                changed = true;
            }
            rule(ui);
            if toggle(
                ui,
                "Open magnet links and torrent files",
                "A click on one in Windows or the browser opens it in Pookye",
                &mut app.settings.open_torrents,
            ) {
                changed = true;
                match crate::handover::register(app.settings.open_torrents) {
                    // Another program has them, and only the person may change that.
                    Ok(true) => {
                        ui.ctx().open_url(egui::OpenUrl::new_tab("ms-settings:defaultapps"));
                        app.notify("Choose Pookye for magnet links in the window that opens.", false);
                    }
                    Ok(false) => {}
                    Err(reason) => {
                        app.settings.open_torrents = false;
                        app.notify(reason, true);
                    }
                }
            }
            rule(ui);
            changed |= toggle(
                ui,
                "Check for updates",
                "Asks GitHub once a day whether there is a newer version",
                &mut app.settings.check_updates,
            );
            rule(ui);
            let kept = match app.settings.history.len() {
                0 => "Empty".to_string(),
                1 => "1 finished download is remembered".to_string(),
                count => format!("{count} finished downloads are remembered"),
            };
            setting(ui, "History", &kept, 128.0, |ui| {
                if !app.settings.history.is_empty() && pill(ui, "Clear history", Pill::Quiet) {
                    app.settings.history.clear();
                    changed = true;
                }
            });
        });

        ui.add_space(12.0);
        card(ui, |ui| tools::card(app, ui));
        ui.add_space(12.0);
        hint(ui, "Changes are saved as you make them");
    });

    if changed {
        app.apply_limits();
    }
}

/// The folder field with Browse beside it. True when the folder was typed; the answer of
/// the Windows dialog arrives on another frame.
fn folder(app: &mut App, ui: &mut egui::Ui) -> bool {
    ui.label(
        RichText::new("Download folder")
            .font(brand::medium(brand::BODY))
            .color(brand::INK),
    );
    let changed = ui
        .horizontal(|ui| {
            const BROWSE_W: f32 = 88.0;
            let width = ui.available_width() - BROWSE_W - ui.spacing().item_spacing.x;
            let field = w::field(ui, &mut app.settings.folder, "Your Downloads folder", width);
            if w::pill_sized(ui, "Browse", Pill::Quiet, BROWSE_W) {
                app.browse_folder();
            }
            field.changed()
        })
        .inner;
    hint(ui, "A folder that is missing is created");
    changed
}
