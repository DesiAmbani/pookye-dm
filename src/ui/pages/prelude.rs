//! Imports shared by the page modules.

pub(super) use eframe::egui::{self, Color32, CornerRadius, Margin, RichText, Sense};

pub(super) use crate::actions::{self, Action};
pub(super) use crate::engine::{self, format_bytes, format_speed, Status};
pub(super) use crate::widgets::{
    self as w, card, chip, hint, host_of, metric, name_row, page_heading, page_scroll, pill, setting, Pill,
};
pub(super) use crate::{brand, App, Page};

pub(super) const REPO_URL: &str = "https://github.com/DesiAmbani/pookye-dm";
