//! Pookye Download Manager - a fast, segmented download manager.
//!
//! Everything lives in a small module: the engine in `engine`, settings and the
//! local API in `store`/`api`, and the interface under `ui` (pages, widgets and
//! window shell). This file only declares them and starts the window.

// Debug builds keep the console for their messages.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod actions;
mod api;
mod app;
mod engine;
mod handover;
mod netstat;
mod notify;
mod picker;
mod single;
mod store;
mod taskbar;
mod tray;
mod ui;
mod update;
#[cfg(windows)]
mod winmsg;

pub(crate) use app::{App, Filter, Page};
pub(crate) use ui::{brand, dialog, pages, widgets};

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui;

fn main() -> eframe::Result {
    let opened = handover::from_args(std::env::args_os());
    // The first copy may be closing, or not listening yet, so this tries for a while.
    let started = Instant::now();
    while !single::claim() {
        if single::ask_to_show(opened.as_ref()) || started.elapsed() >= Duration::from_secs(3) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }

    let settings = store::load();
    let bridge = Arc::new(api::Bridge::new());
    api::spawn(bridge.clone(), engine::VERSION.to_string());

    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([1160.0, 700.0])
        .with_min_inner_size([880.0, 540.0])
        .with_decorations(false)
        .with_resizable(true)
        .with_title("Pookye Download Manager");
    if let Some(icon) = brand::window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        // A window parked off-screen must not be restored there next launch.
        persist_window: false,
        ..Default::default()
    };

    let result = eframe::run_native(
        "Pookye Download Manager",
        options,
        Box::new(move |cc| {
            let mut app = App::new(cc, settings, bridge);
            app.opened.extend(opened);
            Ok(Box::new(app))
        }),
    );
    update::finish();
    result
}
