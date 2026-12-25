//! The New download dialog: link, probe result, name, folder and networks.
//!
//! Drawn as a frameless sheet over a dimmed backdrop so it reads like a panel
//! over the window rather than a separate OS window.

use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use eframe::egui::{self, Align2, Color32, CornerRadius, RichText, Ui, Vec2};

use crate::store;
use crate::widgets::{self, Pill};
use crate::{brand, engine, App, Page};

const WIDTH: f32 = 540.0;
const BUTTON_W: f32 = 104.0;

pub(crate) struct ProbeForm {
    pub(crate) url: String,
    pub(crate) name: String,
    pub(crate) folder: String,
    /// Streams per selected network; 0 means auto (eight).
    pub(crate) per_network: usize,
    /// One flag per adapter in `App::adapters`.
    pub(crate) networks: Vec<bool>,
    pub(crate) checking: bool,
    pub(crate) rx: Option<Receiver<Result<engine::ProbeInfo, String>>>,
    pub(crate) info: Option<engine::ProbeInfo>,
    pub(crate) error: Option<String>,
}

impl ProbeForm {
    pub(crate) fn new(settings: &store::Settings, adapters: &[engine::Adapter]) -> Self {
        let networks = adapters
            .iter()
            .map(|adapter| {
                let ip = adapter.ip.to_string();
                !settings.networks_off.iter().any(|off| off == &ip)
            })
            .collect();
        Self {
            url: String::new(),
            name: String::new(),
            folder: settings.folder.clone(),
            per_network: settings.connections,
            networks,
            checking: false,
            rx: None,
            info: None,
            error: None,
        }
    }
}

pub(crate) fn draw(app: &mut App, ctx: &egui::Context) {
    if !app.show_add {
        return;
    }

    let fade = ctx.animate_bool_with_time(egui::Id::new("add-fade"), true, 0.22);
    if fade <= 0.001 {
        ctx.request_repaint();
    }

    // Dim the window behind the sheet.
    let screen = ctx.screen_rect();
    ctx.layer_painter(egui::LayerId::new(
        egui::Order::Middle,
        egui::Id::new("add-dim"),
    ))
    .rect_filled(
        screen,
        CornerRadius::ZERO,
        Color32::from_black_alpha((110.0 * fade) as u8),
    );

    let mut close = false;
    let mut check = false;
    let mut start: Option<(String, Option<String>)> = None;

    let per = |streams: usize| if streams == 0 { 8 } else { streams };
    egui::Window::new("new-download")
        .title_bar(false)
        .resizable(false)
        .collapsible(false)
        .fixed_size(Vec2::new(WIDTH, 0.0))
        .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, (1.0 - fade) * 14.0))
        .frame(brand::window_frame())
        .show(ctx, |ui| {
            ui.set_width(WIDTH);
            ui.spacing_mut().item_spacing.y = 8.0;
            widgets::card_title(ui, "New download");

            // What is between the title and the buttons scrolls in a small window.
            egui::ScrollArea::vertical()
                .max_height((screen.height() - 200.0).max(160.0))
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.set_width(WIDTH - 12.0);
                    let action = |ui: &Ui| ui.available_width() - BUTTON_W - 8.0;
                    ui.spacing_mut().item_spacing = Vec2::new(8.0, 4.0);

                    widgets::section_label(ui, "Link");
                    ui.horizontal(|ui| {
                        let width = action(ui);
                        let link = &mut app.add.url;
                        let field = widgets::field(ui, link, "https://example.com/file.iso", width);
                        let entered = field.lost_focus()
                            && ui.input(|input| input.key_pressed(egui::Key::Enter));
                        let label = if app.add.checking { "Checking" } else { "Check link" };
                        check |= widgets::pill_sized(ui, label, Pill::Quiet, BUTTON_W) || entered;
                    });
                    let (line, colour) = if app.add.checking {
                        ("Asking the site".to_string(), brand::MUTED)
                    } else if let Some(error) = &app.add.error {
                        (error.clone(), brand::BAD)
                    } else if let Some(info) = &app.add.info {
                        let size = info
                            .total
                            .map(engine::format_bytes)
                            .unwrap_or_else(|| "Unknown size".to_string());
                        let ranges = if info.ranges {
                            "can be fetched in pieces"
                        } else {
                            "comes in one piece, and can't resume after the app closes"
                        };
                        (format!("{size} · {ranges}"), brand::MUTED)
                    } else {
                        ("Checking shows the size and name. It is optional".to_string(), brand::DIM)
                    };
                    ui.label(RichText::new(line).size(brand::SMALL).color(colour));

                    ui.add_space(8.0);
                    widgets::section_label(ui, "File name");
                    let width = ui.available_width();
                    widgets::field(ui, &mut app.add.name, "Taken from the link", width);
                    ui.add_space(8.0);
                    widgets::section_label(ui, "Save in");
                    ui.horizontal(|ui| {
                        let width = action(ui);
                        widgets::field(ui, &mut app.add.folder, "Your Downloads folder", width);
                        if widgets::pill_sized(ui, "Browse", Pill::Quiet, BUTTON_W) {
                            app.browse_sheet_folder();
                        }
                    });

                    ui.add_space(8.0);
                    widgets::section_label(ui, "Networks");
                    if app.adapters.is_empty() {
                        widgets::hint(ui, "None found, so Windows picks the way out");
                    }
                    for index in 0..app.adapters.len() {
                        let adapter = &app.adapters[index];
                        let Some(on) = app.add.networks.get_mut(index) else { break };
                        ui.horizontal(|ui| {
                            ui.checkbox(on, RichText::new(&adapter.name).color(brand::INK))
                                .on_hover_text(adapter.label())
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            widgets::hint(ui, adapter.ip.to_string());
                        });
                    }

                    ui.add_space(8.0);
                    widgets::section_label(ui, "Streams per network");
                    ui.horizontal_wrapped(|ui| {
                        for option in [0usize, 4, 8, 16, 32] {
                            let label = match option {
                                0 => "Auto".to_string(),
                                option => option.to_string(),
                            };
                            if widgets::chip(ui, &label, app.add.per_network == option) {
                                app.add.per_network = option;
                            }
                        }
                    });
                });

            ui.add_space(4.0);
            let chosen = app.add.networks.iter().filter(|on| **on).count().max(1);
            ui.horizontal(|ui| {
                widgets::hint(
                    ui,
                    format!(
                        "{chosen} network{} · {} streams",
                        if chosen == 1 { "" } else { "s" },
                        chosen * per(app.add.per_network)
                    ),
                );
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::pill(ui, "Start download", Pill::Primary) {
                        start = Some((app.add.url.clone(), Some(app.add.name.clone())));
                    }
                    if widgets::pill(ui, "Cancel", Pill::Quiet) {
                        close = true;
                    }
                });
            });
        });

    if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
        close = true;
    }
    // Checking a video link closes this sheet and opens the video window.
    if start.as_ref().is_some_and(|(url, _)| engine::is_video_url(url)) {
        start = None;
        check = true;
    }
    if check {
        app.check_link();
    }
    if let Some((url, name)) = start {
        let folder = PathBuf::from(app.add.folder.trim());
        let name = name.filter(|name| !name.trim().is_empty());
        let mut binds = Vec::new();
        let mut labels = Vec::new();
        for (index, adapter) in app.adapters.iter().enumerate() {
            if app.add.networks.get(index).copied().unwrap_or(false) {
                binds.push(Some(std::net::IpAddr::V4(adapter.ip)));
                labels.push(adapter.label());
            }
        }
        let per = per(app.add.per_network);
        match app
            .manager
            .add_bound(url, name, &folder, per, binds, labels, engine::RequestContext::default())
        {
            Ok(_) => {
                app.settings.folder = app.add.folder.clone();
                app.settings.connections = per;
                // Remember what was left out, so the next download starts the same way.
                app.settings.networks_off = app
                    .adapters
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| {
                        !app.add.networks.get(*index).copied().unwrap_or(true)
                    })
                    .map(|(_, adapter)| adapter.ip.to_string())
                    .collect();
                app.dirty = true;
                app.go(Page::Downloads);
                app.notify("Added to the queue.", false);
                close = true;
            }
            Err(message) => app.add.error = Some(message),
        }
    }
    if close {
        app.show_add = false;
    }
}
