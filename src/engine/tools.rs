//! Placeholder with the agreed signatures, until the real module is merged.

use std::path::PathBuf;
use std::sync::Arc;

#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool {
    YtDlp,
    Ffmpeg,
    Deno,
    Mupdf,
}

impl Tool {
    pub fn name(self) -> &'static str {
        match self {
            Tool::YtDlp => "yt-dlp",
            Tool::Ffmpeg => "ffmpeg",
            Tool::Deno => "Deno",
            Tool::Mupdf => "MuPDF",
        }
    }

    pub fn megabytes(self) -> u32 {
        match self {
            Tool::YtDlp => 23,
            Tool::Ffmpeg => 91,
            Tool::Deno => 42,
            Tool::Mupdf => 31,
        }
    }
}

pub fn path(_tool: Tool) -> Option<PathBuf> {
    None
}

pub struct Installing;

impl Installing {
    pub fn tool(&self) -> Option<Tool> {
        None
    }

    pub fn fraction(&self) -> f32 {
        0.0
    }

    pub fn result(&self) -> Option<Result<(), String>> {
        Some(Err("Installing is not part of this build yet".to_string()))
    }

    pub fn stop(&self) {}
}

pub fn install(_tools: &[Tool], _proxy: Option<String>) -> Arc<Installing> {
    Arc::new(Installing)
}
