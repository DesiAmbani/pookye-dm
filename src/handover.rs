//! What reaches the app from outside: a program argument, a second copy, or a
//! click in Windows on a magnet link or a torrent file.

use std::path::PathBuf;

/// Something to open, already checked, waiting for its window in `App::opened`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Opened {
    Magnet(String),
    TorrentFile(PathBuf),
    /// An `http://` or `https://` link.
    Link(String),
}
