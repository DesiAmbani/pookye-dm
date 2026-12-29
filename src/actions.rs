//! Every mutation the UI can request, applied after the page has been drawn.

use crate::handover::is_torrent_file;
use crate::ui::torrent;
use crate::widgets::{open_file, show_in_folder};
use crate::{store, App};

pub(crate) enum Action {
    Toggle(u64),
    Pause(u64),
    Resume(u64),
    Cancel(u64),
    Retry(u64),
    Remove(u64),
    Delete(u64),
    OpenFolder(u64),
    OpenFile(u64),
    Convert(u64),
    CopyLink(String),
    PauseAll,
    ResumeAll,
    PauseSelected,
    ResumeSelected,
    RemoveSelected,
    ClearList,
    ToggleDetails(u64),
    DownloadAgain(u64),
    /// The five below name a past download by its place in the stored history.
    OpenPast(usize),
    ConvertPast(usize),
    ShowPast(usize),
    PastAgain(usize),
    RemovePast(usize),
}

/// Drops the stored entry of a finished row that is taken off the list, so it
/// does not come back as a past download.
fn forget(app: &mut App, id: u64) {
    if let Some(job) = app.manager.jobs.iter().find(|job| job.id == id) {
        app.settings.history.retain(|entry| !entry.is(job));
        app.dirty = true;
    }
}

/// A torrent file opens here, anything else in the program Windows has for it.
fn open(app: &mut App, file: std::path::PathBuf) {
    if is_torrent_file(&file) {
        torrent::open(app, torrent::Source::File(file));
    } else {
        open_file(&file);
    }
}

pub(crate) fn apply(app: &mut App, action: Action) {
    match action {
        Action::Toggle(id) => {
            if !app.selected.remove(&id) {
                app.selected.insert(id);
            }
        }
        Action::Pause(id) => app.manager.pause(id),
        Action::Resume(id) => app.manager.resume(id),
        Action::Cancel(id) => app.manager.cancel(id),
        Action::Retry(id) => app.manager.retry(id),
        Action::Remove(id) => {
            forget(app, id);
            app.manager.remove(id);
            app.selected.remove(&id);
        }
        Action::Delete(id) => {
            forget(app, id);
            app.manager.remove_with_file(id);
            app.selected.remove(&id);
        }
        Action::OpenFolder(id) => {
            if let Some(job) = app.manager.jobs.iter().find(|job| job.id == id) {
                show_in_folder(&job.path());
            }
        }
        Action::OpenFile(id) => {
            if let Some(job) = app.manager.jobs.iter().find(|job| job.id == id) {
                let file = job.path();
                open(app, file);
            }
        }
        Action::Convert(id) => {
            if let Some(job) = app.manager.jobs.iter().find(|job| job.id == id) {
                let file = job.path();
                app.open_convert(file);
            }
        }
        Action::CopyLink(url) => {
            if let Some(clipboard) = app.clipboard.as_mut() {
                let _ = clipboard.set_text(url);
                app.notify("Link copied.", false);
            } else {
                app.notify("The clipboard isn't available.", true);
            }
        }
        Action::PauseAll => app.manager.pause_all(),
        Action::ResumeAll => app.manager.resume_all(),
        Action::PauseSelected => {
            for id in app.selected.iter().copied().collect::<Vec<_>>() {
                app.manager.pause(id);
            }
        }
        Action::ResumeSelected => {
            for id in app.selected.iter().copied().collect::<Vec<_>>() {
                app.manager.resume(id);
            }
        }
        Action::RemoveSelected => {
            let ids: Vec<u64> = app.selected.iter().copied().collect();
            for id in ids {
                forget(app, id);
                app.manager.remove(id);
            }
            app.selected.clear();
        }
        Action::ClearList => {
            app.selected.clear();
            app.manager.clear_finished();
        }
        Action::ToggleDetails(id) => {
            if !app.expanded.remove(&id) {
                app.expanded.insert(id);
            }
        }
        Action::DownloadAgain(id) => {
            if let Some(job) = app.manager.jobs.iter().find(|job| job.id == id) {
                let entry = store::HistoryEntry::of(job);
                app.download_again(entry);
            }
        }
        Action::OpenPast(index) => {
            if let Some(entry) = app.settings.history.get(index) {
                let file = entry.path();
                open(app, file);
            }
        }
        Action::ConvertPast(index) => {
            if let Some(entry) = app.settings.history.get(index) {
                let file = entry.path();
                app.open_convert(file);
            }
        }
        Action::ShowPast(index) => {
            if let Some(entry) = app.settings.history.get(index) {
                show_in_folder(&entry.path());
            }
        }
        Action::PastAgain(index) => {
            if let Some(entry) = app.settings.history.get(index) {
                let entry = entry.clone();
                app.download_again(entry);
            }
        }
        Action::RemovePast(index) => {
            if index < app.settings.history.len() {
                app.settings.history.remove(index);
                app.dirty = true;
            }
        }
    }
}
