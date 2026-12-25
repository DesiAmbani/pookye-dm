//! Turns a file into another format, offline: ffmpeg for media, MuPDF's mutool
//! for documents. Both run as separate programs, so a damaged file can't take
//! the app down with it.
//!
//! Results are made in a work folder next to the original and only get their
//! name once they are whole. One conversion runs at a time.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use super::download::{cut_name, move_unique};
use super::tools::{command, kill};
use super::video::clear_leftovers;
use super::{epub, now_secs};

/// How the name of a work folder starts.
const SCRATCH: &str = ".pookye-convert-";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    Mp3,
    M4a,
    Wav,
    Flac,
    Ogg,
    Opus,
    Mp4,
    Mkv,
    Webm,
    Mov,
    Avi,
    Gif,
    Jpg,
    Png,
    Webp,
    Bmp,
    Tiff,
    Avif,
    Pdf,
    Epub,
    Txt,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group {
    Audio,
    Video,
    Image,
    Document,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[allow(dead_code)] // Chosen on the Convert page (Task 4).
pub enum Quality {
    Small,
    Balanced,
    Best,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine {
    Ffmpeg,
    Mupdf,
}

pub struct Programs {
    pub ffmpeg: Option<PathBuf>,
    pub mutool: Option<PathBuf>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum State {
    Waiting,
    Running(f32),
    /// The new file, or the new folder for a PDF with several pages.
    Done(PathBuf),
    Failed(String),
    Stopped,
}

pub struct Conversion {
    pub id: u64,
    pub source: PathBuf,
    pub to: Format,
    pub quality: Quality,
    state: Mutex<State>,
    stopping: AtomicBool,
    /// The programs complained about the source, and still made something of it.
    doubtful: AtomicBool,
}

/// What a file is, by its extension.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Video,
    Audio,
    Picture,
    Pdf,
    Book,
    Text,
}

fn extension(file: &Path) -> String {
    file.extension()
        .map(|ext| ext.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

fn kind(file: &Path) -> Option<Kind> {
    Some(match extension(file).as_str() {
        "mp4" | "mkv" | "webm" | "mov" | "avi" | "m4v" | "flv" | "wmv" | "mpg" | "ts" => Kind::Video,
        "mp3" | "m4a" | "wav" | "flac" | "ogg" | "opus" | "aac" | "wma" => Kind::Audio,
        "jpg" | "jpeg" | "png" | "webp" | "bmp" | "tiff" | "gif" | "avif" => Kind::Picture,
        "pdf" => Kind::Pdf,
        "epub" | "mobi" | "fb2" => Kind::Book,
        "txt" => Kind::Text,
        _ => return None,
    })
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::Mp3 => "MP3",
            Format::M4a => "M4A",
            Format::Wav => "WAV",
            Format::Flac => "FLAC",
            Format::Ogg => "OGG",
            Format::Opus => "OPUS",
            Format::Mp4 => "MP4",
            Format::Mkv => "MKV",
            Format::Webm => "WEBM",
            Format::Mov => "MOV",
            Format::Avi => "AVI",
            Format::Gif => "GIF",
            Format::Jpg => "JPG",
            Format::Png => "PNG",
            Format::Webp => "WEBP",
            Format::Bmp => "BMP",
            Format::Tiff => "TIFF",
            Format::Avif => "AVIF",
            Format::Pdf => "PDF",
            Format::Epub => "EPUB",
            Format::Txt => "TXT",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Format::Mp3 => "mp3",
            Format::M4a => "m4a",
            Format::Wav => "wav",
            Format::Flac => "flac",
            Format::Ogg => "ogg",
            Format::Opus => "opus",
            Format::Mp4 => "mp4",
            Format::Mkv => "mkv",
            Format::Webm => "webm",
            Format::Mov => "mov",
            Format::Avi => "avi",
            Format::Gif => "gif",
            Format::Jpg => "jpg",
            Format::Png => "png",
            Format::Webp => "webp",
            Format::Bmp => "bmp",
            Format::Tiff => "tiff",
            Format::Avif => "avif",
            Format::Pdf => "pdf",
            Format::Epub => "epub",
            Format::Txt => "txt",
        }
    }

    /// GIF counts as video here; `targets` lists it with the pictures for a picture.
    pub fn group(self) -> Group {
        match self {
            Format::Mp3 | Format::M4a | Format::Wav | Format::Flac | Format::Ogg | Format::Opus => Group::Audio,
            Format::Mp4 | Format::Mkv | Format::Webm | Format::Mov | Format::Avi | Format::Gif => Group::Video,
            Format::Jpg | Format::Png | Format::Webp | Format::Bmp | Format::Tiff | Format::Avif => Group::Image,
            Format::Pdf | Format::Epub | Format::Txt => Group::Document,
        }
    }

    /// Whether `Quality` changes the result. GIF only has one from a video, and
    /// PNG only from a PDF, where it sets the size of the page.
    pub fn has_quality(self) -> bool {
        !matches!(
            self,
            Format::Wav
                | Format::Flac
                | Format::Mkv
                | Format::Png
                | Format::Bmp
                | Format::Tiff
                | Format::Pdf
                | Format::Epub
                | Format::Txt
        )
    }
}

/// What this file can become, by its extension, in the order shown. Empty when
/// it can't be converted.
pub fn targets(file: &Path) -> Vec<(Group, Vec<Format>)> {
    use Format::*;
    let sounds = (Group::Audio, vec![Mp3, M4a, Wav, Flac, Ogg, Opus]);
    let mut offered = match kind(file) {
        Some(Kind::Video) => vec![sounds, (Group::Video, vec![Mp4, Mkv, Webm, Mov, Avi, Gif])],
        Some(Kind::Audio) => vec![sounds],
        Some(Kind::Picture) => vec![
            (Group::Image, vec![Jpg, Png, Webp, Bmp, Tiff, Gif, Avif]),
            (Group::Document, vec![Pdf]),
        ],
        Some(Kind::Pdf) => vec![(Group::Image, vec![Jpg, Png]), (Group::Document, vec![Epub, Txt])],
        Some(Kind::Book) => vec![(Group::Document, vec![Pdf, Txt])],
        Some(Kind::Text) => vec![(Group::Document, vec![Pdf])],
        None => Vec::new(),
    };
    let own = extension(file).replace("jpeg", "jpg");
    for (_, formats) in &mut offered {
        formats.retain(|format| format.extension() != own);
    }
    offered
}

/// Pictures mutool can put into a PDF by itself.
fn mutool_reads(picture: &Path) -> bool {
    matches!(extension(picture).as_str(), "jpg" | "jpeg" | "png")
}

/// The engines one conversion needs.
pub fn needs(file: &Path, to: Format) -> Vec<Engine> {
    match (kind(file), to) {
        (None, _) => Vec::new(),
        (Some(Kind::Picture), Format::Pdf) if mutool_reads(file) => vec![Engine::Mupdf],
        (Some(Kind::Picture), Format::Pdf) | (Some(Kind::Pdf), Format::Jpg) => vec![Engine::Ffmpeg, Engine::Mupdf],
        (Some(Kind::Video | Kind::Audio | Kind::Picture), _) => vec![Engine::Ffmpeg],
        (Some(Kind::Pdf | Kind::Book | Kind::Text), _) => vec![Engine::Mupdf],
    }
}

impl Conversion {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn state(&self) -> State {
        self.lock().clone()
    }

    /// What to know about a result that may not be whole.
    pub fn note(&self) -> Option<&'static str> {
        self.doubtful
            .load(Ordering::Relaxed)
            .then_some("The original looks cut off or damaged, so this may be too")
    }

    pub fn stop(&self) {
        self.stopping.store(true, Ordering::Relaxed);
        let mut state = self.lock();
        if *state == State::Waiting {
            *state = State::Stopped;
        }
    }

    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Relaxed)
    }
}

pub struct Converter {
    queue: mpsc::Sender<(Arc<Conversion>, Programs)>,
}

impl Converter {
    pub fn new() -> Self {
        let (queue, waiting) = mpsc::channel::<(Arc<Conversion>, Programs)>();
        thread::spawn(move || {
            for (conversion, programs) in waiting {
                {
                    let mut state = conversion.lock();
                    if *state != State::Waiting {
                        continue;
                    }
                    *state = State::Running(0.0);
                }
                let state = match convert(&conversion, &programs) {
                    Ok(result) => State::Done(result),
                    Err(_) if conversion.stopping() => State::Stopped,
                    Err(reason) => State::Failed(reason),
                };
                *conversion.lock() = state;
            }
        });
        Converter { queue }
    }

    pub fn add(&mut self, source: PathBuf, to: Format, quality: Quality, programs: Programs) -> Arc<Conversion> {
        // Shared by all converters, because work folders are named after it.
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let conversion = Arc::new(Conversion {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            source,
            to,
            quality,
            state: Mutex::new(State::Waiting),
            stopping: AtomicBool::new(false),
            doubtful: AtomicBool::new(false),
        });
        let _ = self.queue.send((conversion.clone(), programs));
        conversion
    }
}

fn damaged(source: &Path) -> String {
    format!(
        "This file is damaged or isn't really a {} file",
        extension(source).to_ascii_uppercase()
    )
}

fn cannot_save(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::StorageFull {
        return "The disk is full".to_string();
    }
    format!("Can't save in this folder: {error}")
}

/// Whether the last KB of a file has these words, also in UTF-16. True when it can't be
/// read, since that is not a reason to call it cut off.
fn ends_with(file: &Path, words: &str) -> bool {
    let read = || -> io::Result<Vec<u8>> {
        let mut file = File::open(file)?;
        let length = file.metadata()?.len();
        file.seek(SeekFrom::Start(length.saturating_sub(1024)))?;
        let mut end = Vec::new();
        file.take(1024).read_to_end(&mut end)?;
        end.retain(|byte| *byte != 0);
        Ok(end)
    };
    read().map_or(true, |end| end.windows(words.len()).any(|part| part == words.as_bytes()))
}

/// Makes the new file in a work folder, then gives it a free name.
fn convert(conversion: &Conversion, programs: &Programs) -> Result<PathBuf, String> {
    let cannot_open = |error: io::Error| format!("Can't open this file: {error}");
    let source = std::path::absolute(&conversion.source).map_err(cannot_open)?;
    let to = conversion.to;
    if !targets(&source).iter().any(|(_, formats)| formats.contains(&to)) {
        return Err(format!("This file can't become {}", to.label()));
    }
    let length = File::open(&source).and_then(|file| file.metadata()).map_err(cannot_open)?.len();
    if length == 0 || kind(&source) == Some(Kind::Book) && extension(&source) == "fb2" && !ends_with(&source, "FictionBook>") {
        return Err(damaged(&source));
    }
    let (Some(folder), Some(stem)) = (source.parent(), source.file_stem()) else {
        return Err(damaged(&source));
    };
    clear_leftovers(folder, SCRATCH);
    let dir = folder.join(format!("{SCRATCH}{}-{}-{}", std::process::id(), now_secs(), conversion.id));
    fs::create_dir(&dir).map_err(cannot_save)?;
    let job = Job { conversion, programs, source: &source, dir: &dir };
    let result = job.make().and_then(|made| {
        if conversion.stopping() {
            return Err(String::new());
        }
        // Leaves room for the longest addition, " pages (9999)", and the ending.
        publish(&made, folder, cut_name(&stem.to_string_lossy(), 255 - 24), to)
    });
    tidy(&dir);
    result
}

/// Moves a finished result to its name, which is claimed first so that nothing
/// that turns up in the meantime is replaced.
fn publish(made: &Path, folder: &Path, stem: &str, to: Format) -> Result<PathBuf, String> {
    if made.is_dir() {
        // Not `unique_path`: a folder has no extension to put the number before.
        let name = format!("{stem} pages");
        let mut target = folder.join(&name);
        let mut n = 1;
        loop {
            // The second look is for a name that was taken in between.
            if !target.exists() {
                match fs::rename(made, &target) {
                    Ok(()) => return Ok(target),
                    Err(error) if !target.exists() => return Err(cannot_save(error)),
                    Err(_) => {}
                }
            }
            target = folder.join(format!("{name} ({n})"));
            n += 1;
        }
    }
    move_unique(made, folder, &format!("{stem}.{}", to.extension())).map_err(cannot_save)
}

/// Windows can hold on to the files of a stopped program for a moment.
fn tidy(dir: &Path) {
    for _ in 0..10 {
        if fs::remove_dir_all(dir).is_ok() || !dir.exists() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
}

/// Lays a picture over white, for formats that can't be see-through.
const ON_WHITE: &str =
    "format=rgba,split[a][b];[a]drawbox=c=white:t=fill:replace=1[w];[w][b]overlay=format=auto";
/// GIF holds 256 colours: pick the ones this picture uses.
const PALETTE: &str = "split[a][b];[a]palettegen[p];[b][p]paletteuse";
/// Without this, ffmpeg refuses the 5.1 layout most films use.
const OPUS_LAYOUTS: &str = "aformat=channel_layouts=7.1|6.1|5.1|5.0|quad|3.0|stereo|mono";
/// Converted sizes must be even for these encoders.
const EVEN: &str = "scale=trunc(iw/2)*2:trunc(ih/2)*2";

// What the programs say about a file that ends too soon or has pieces missing,
// while still reporting success.
const CUT_MEDIA: &[&str] = &["partial file", "File ended prematurely"];
/// These formats have no fixed end, so what is there is kept, with a note.
const DOUBTFUL_MEDIA: &[&str] =
    &["corrupt", "damaged at", "filesize and duration do not match", "Invalid data found"];
const CUT_PICTURE: &[&str] = &["overread ", "LZW decode failed"];
const CUT_PDF: &[&str] = &["page tree"];
const CUT_JPEG: &[&str] = &["premature end of file in jpeg"];

/// What ffmpeg says about a video or sound file.
#[derive(Default)]
struct About {
    seconds: Option<f64>,
    /// The length is only a guess from the file's size.
    guessed: bool,
    /// The codecs of the first picture and sound track.
    picture: Option<String>,
    sound: Option<String>,
}

impl About {
    fn read(&mut self, line: &str) {
        if line.contains("Estimating duration from bitrate") {
            self.guessed = true;
        } else if let Some(rest) = line.strip_prefix("Duration: ") {
            self.seconds = rest.split(',').next().and_then(seconds).filter(|seconds| *seconds > 0.0);
        } else if line.starts_with("Stream #0:") {
            let codec = |mark: &str| {
                let (_, rest) = line.split_once(mark)?;
                rest.split([' ', ',']).next().map(str::to_string)
            };
            // A cover picture inside a sound file is not a video.
            if self.picture.is_none() && !line.contains("(attached pic)") {
                self.picture = codec(": Video: ");
            }
            if self.sound.is_none() {
                self.sound = codec(": Audio: ");
            }
        }
    }
}

/// Reads `00:01:02.50`.
fn seconds(time: &str) -> Option<f64> {
    time.split(':')
        .try_fold(0.0, |total, part| Some(total * 60.0 + part.trim().parse::<f64>().ok()?))
}

struct Job<'a> {
    conversion: &'a Conversion,
    programs: &'a Programs,
    /// Absolute, so it is never taken for an option and the programs can run in `dir`.
    source: &'a Path,
    /// The programs run in here and write plain relative names, so a `%` in the
    /// person's own names is never read as a pattern.
    dir: &'a Path,
}

impl Job<'_> {
    fn make(&self) -> Result<PathBuf, String> {
        let to = self.conversion.to;
        let out = format!("out.{}", to.extension());
        match (kind(self.source), to) {
            (Some(Kind::Picture), Format::Pdf) => self.picture_to_pdf(&out)?,
            (Some(Kind::Picture), _) => {
                self.copy_source()?;
                self.picture("source", to, &out)?;
            }
            (Some(Kind::Pdf), Format::Epub) => {
                let mutool = self.programs.mutool.as_ref().ok_or("This needs MuPDF")?;
                self.pages()?;
                let title = self.source.file_stem().unwrap_or_default().to_string_lossy();
                let progress = |part: f32| self.progress(part.into());
                let stop = &self.conversion.stopping;
                epub::from_pdf(mutool, self.source, &self.dir.join(&out), &title, stop, &progress)?;
            }
            (Some(Kind::Pdf), Format::Txt) => {
                let pages = self.pages()?;
                self.text(&out, Some(pages))?;
            }
            (Some(Kind::Pdf), _) => return self.pages_to_pictures(),
            (Some(Kind::Book), Format::Txt) => self.text(&out, None)?,
            (Some(Kind::Book | Kind::Text), _) => {
                let mut cmd = self.mutool("convert")?;
                // Without this, a long word runs off the page and is lost.
                fs::write(self.dir.join("wrap.css"), "body,pre,p{overflow-wrap:break-word}")
                    .map_err(cannot_save)?;
                cmd.args(["-U", "wrap.css", "-o", &out]).arg(self.source);
                self.book(cmd, |_| {})?;
            }
            _ => self.media(&out)?,
        }
        let made = self.dir.join(out);
        // ffmpeg reports success even when there was nothing to write.
        if fs::metadata(&made).map_or(true, |made| made.len() == 0) {
            return Err(damaged(self.source));
        }
        Ok(made)
    }

    fn pick(&self, small_balanced_best: [&'static str; 3]) -> &'static str {
        small_balanced_best[match self.conversion.quality {
            Quality::Small => 0,
            Quality::Balanced => 1,
            Quality::Best => 2,
        }]
    }

    fn progress(&self, part: f64) {
        *self.conversion.lock() = State::Running(part.clamp(0.0, 1.0) as f32);
    }

    fn ffmpeg(&self) -> Result<Command, String> {
        let program = self.programs.ffmpeg.as_ref().ok_or("This needs ffmpeg")?;
        let mut cmd = command(program);
        cmd.arg("-hide_banner");
        Ok(cmd)
    }

    fn mutool(&self, tool: &str) -> Result<Command, String> {
        let program = self.programs.mutool.as_ref().ok_or("This needs MuPDF")?;
        let mut cmd = command(program);
        cmd.arg(tool);
        Ok(cmd)
    }

    /// Runs a program in the work folder and hands over every line it prints.
    /// The flag says whether it was error output. Returns whether it succeeded, with the last lines of its error output.
    fn run(&self, mut cmd: Command, mut each: impl FnMut(&str, bool)) -> Result<(bool, Vec<String>), String> {
        if self.conversion.stopping() {
            return Err(String::new());
        }
        let mut child = cmd
            .current_dir(self.dir)
            .spawn()
            .map_err(|error| format!("Couldn't start the converter: {error}"))?;
        // Each pipe gets its own reader: a program blocks when either is full.
        let (sender, lines) = mpsc::sync_channel(256);
        if let Some(pipe) = child.stdout.take() {
            send_lines(pipe, false, sender.clone());
        }
        if let Some(pipe) = child.stderr.take() {
            send_lines(pipe, true, sender.clone());
        }
        drop(sender);

        let source = self.source.to_string_lossy();
        let mut last = VecDeque::new();
        loop {
            if self.conversion.stopping() {
                kill(child.id());
                let _ = child.kill();
                let _ = child.wait();
                return Err(String::new());
            }
            match lines.recv_timeout(Duration::from_millis(100)) {
                Ok((is_error, line)) => {
                    // The name goes first, so its words are never taken for a message.
                    let line = line.replace(&*source, "the file");
                    let line = line.trim();
                    each(line, is_error);
                    if is_error && !line.is_empty() {
                        if last.len() == 20 {
                            last.pop_front();
                        }
                        last.push_back(line.to_string());
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        }
        let status = child.wait().map_err(|error| format!("The converter stopped: {error}"))?;
        Ok((status.success(), last.into()))
    }

    /// Runs a program that must succeed, and must not say any of `cut`.
    fn must(&self, cmd: Command, cut: &[&str], mut each: impl FnMut(&str)) -> Result<(), String> {
        let mut incomplete = false;
        let (ok, last) = self.run(cmd, |line, is_error| {
            // The rest can hold the title of a book, which may say anything.
            incomplete |= is_error && cut.iter().any(|words| line.contains(words));
            each(line);
        })?;
        if incomplete {
            return Err(damaged(self.source));
        }
        if !ok {
            return Err(reason(&last, self.source));
        }
        Ok(())
    }

    fn media(&self, out: &str) -> Result<(), String> {
        let to = self.conversion.to;
        let mut about = About::default();
        let mut cmd = self.ffmpeg()?;
        cmd.arg("-i").arg(self.source);
        // Always "fails", because it is given nothing to make.
        self.run(cmd, |line, _| about.read(line))?;
        if about.picture.is_none() && about.sound.is_none() {
            return Err(damaged(self.source));
        }

        let copies = match to {
            Format::Mkv => true,
            Format::Mp4 | Format::Mov => {
                self.conversion.quality != Quality::Small
                    && matches!(about.picture.as_deref(), Some("h264" | "hevc"))
                    && matches!(about.sound.as_deref(), None | Some("aac" | "mp3"))
            }
            _ => false,
        };
        let mut cmd = self.ffmpeg()?;
        cmd.args(["-loglevel", "warning", "-progress", "pipe:1", "-nostats"]);
        if copies {
            // AVI files don't store the times that MKV insists on.
            cmd.args(["-fflags", "+genpts"]);
        }
        if to == Format::Gif {
            cmd.args(["-t", "30"]);
        }
        cmd.arg("-i").arg(self.source);
        if to.group() == Group::Audio {
            if about.sound.is_none() {
                return Err("This file has no sound".to_string());
            }
            cmd.args(["-vn", "-map", "0:a:0"]);
        } else {
            if about.picture.is_none() {
                return Err("This file has no picture".to_string());
            }
            cmd.args(["-map", "0:V:0"]);
            if to != Format::Gif {
                cmd.args(["-map", "0:a:0?"]);
            }
        }
        match to {
            Format::Mp3 => cmd.args(["-c:a", "libmp3lame", "-q:a", self.pick(["5", "2", "0"])]),
            Format::M4a => cmd.args(["-c:a", "aac", "-b:a", self.pick(["128k", "192k", "256k"])]),
            Format::Wav => cmd.args(["-c:a", "pcm_s16le", "-rf64", "auto"]),
            Format::Flac => cmd.args(["-c:a", "flac"]),
            Format::Ogg => cmd.args(["-c:a", "libvorbis", "-q:a", self.pick(["3", "5", "8"])]),
            Format::Opus => cmd
                .args(["-af", OPUS_LAYOUTS, "-c:a", "libopus"])
                .args(["-b:a", self.pick(["64k", "128k", "192k"])]),
            Format::Webm => cmd
                .args(["-c:v", "libvpx-vp9", "-crf", self.pick(["38", "32", "26"]), "-b:v", "0"])
                .args(["-deadline", "good", "-cpu-used", "5", "-row-mt", "1"])
                .args(["-af", OPUS_LAYOUTS, "-c:a", "libopus"]),
            Format::Avi => cmd
                .args(["-c:v", "mpeg4", "-q:v", self.pick(["7", "4", "2"])])
                .args(["-c:a", "libmp3lame"]),
            Format::Gif => {
                let width = self.pick(["360", "640", "960"]);
                cmd.args(["-vf", &format!("fps=12,scale='min({width},iw)':-1:flags=lanczos,{PALETTE}")])
            }
            _ if copies => cmd.args(["-c", "copy"]),
            _ => cmd
                .args(["-c:v", "libx264", "-crf", self.pick(["28", "23", "18"]), "-preset", "veryfast"])
                .args(["-pix_fmt", "yuv420p", "-vf", EVEN, "-c:a", "aac", "-b:a", "192k"]),
        };
        if matches!(to, Format::Mp4 | Format::Mov) {
            cmd.args(["-movflags", "+faststart"]);
            if copies && about.picture.as_deref() == Some("hevc") {
                // Apple's players open HEVC only under this name.
                cmd.args(["-tag:v", "hvc1"]);
            }
        }
        cmd.arg(out);

        let whole = about.seconds.map(|seconds| if to == Format::Gif { seconds.min(30.0) } else { seconds });
        let mut reached = None;
        self.must(cmd, CUT_MEDIA, |line| {
            if DOUBTFUL_MEDIA.iter().any(|words| line.contains(words)) {
                self.conversion.doubtful.store(true, Ordering::Relaxed);
            }
            let Some(time) = line.strip_prefix("out_time_us=").and_then(|time| time.parse::<f64>().ok()) else {
                return;
            };
            reached = Some(time / 1e6);
            if let Some(whole) = whole {
                self.progress(time / 1e6 / whole);
            }
        })?;
        // Some sound formats end early without a word. Films are left out: one of
        // their tracks may well be shorter than the file.
        if let (Some(Kind::Audio), false, Some(whole), Some(reached)) =
            (kind(self.source), about.guessed, whole, reached)
        {
            if reached + 1.0 < whole * 0.9 {
                return Err(damaged(self.source));
            }
            if reached + 1.0 < whole {
                self.conversion.doubtful.store(true, Ordering::Relaxed);
            }
        }
        Ok(())
    }

    /// ffmpeg reads a picture's name as a pattern, and trusts its extension over
    /// its content. A copy with a plain name avoids both.
    fn copy_source(&self) -> Result<(), String> {
        let mut from = File::open(self.source).map_err(|error| format!("Can't open this file: {error}"))?;
        let mut to = File::create(self.dir.join("source")).map_err(cannot_save)?;
        io::copy(&mut from, &mut to).map_err(cannot_save)?;
        Ok(())
    }

    fn picture(&self, from: &str, to: Format, out: &str) -> Result<(), String> {
        let mut cmd = self.ffmpeg()?;
        cmd.args(["-loglevel", "error", "-i", from, "-frames:v", "1"]);
        match to {
            Format::Jpg => {
                cmd.args(["-q:v", self.pick(["8", "3", "1"]), "-vf", &format!("{ON_WHITE},format=yuvj420p")])
            }
            Format::Bmp => cmd.args(["-vf", &format!("{ON_WHITE},format=bgr24")]),
            Format::Gif => cmd.args(["-vf", PALETTE]),
            Format::Webp => cmd.args(["-c:v", "libwebp", "-quality", self.pick(["60", "80", "95"])]),
            Format::Avif => cmd
                .args(["-vf", &format!("{ON_WHITE},format=yuv420p"), "-c:v", "libaom-av1"])
                .args(["-still-picture", "1", "-cpu-used", "6", "-crf", self.pick(["40", "30", "20"])]),
            _ => &mut cmd,
        };
        cmd.arg(out);
        self.must(cmd, CUT_PICTURE, |_| {})
    }

    fn picture_to_pdf(&self, out: &str) -> Result<(), String> {
        let mut cmd = self.mutool("convert")?;
        cmd.args(["-o", out]);
        // A picture is not always what its name says, and mutool goes by the name.
        let mut start = [0; 3];
        let _ = File::open(self.source).and_then(|mut file| file.read_exact(&mut start));
        let as_named = match extension(self.source).as_str() {
            "png" => start == *b"\x89PN",
            _ => start == [0xFF, 0xD8, 0xFF],
        };
        if mutool_reads(self.source) && as_named {
            cmd.arg(self.source);
        } else {
            self.copy_source()?;
            self.picture("source", Format::Png, "in.png")?;
            cmd.arg("in.png");
        }
        self.must(cmd, &[], |_| {})?;
        // A JPG goes in unread, so only drawing the page shows that half is missing.
        let mut cmd = self.mutool("draw")?;
        cmd.args(["-r", "10", out]);
        self.must(cmd, CUT_JPEG, |_| {})
    }

    /// Counts a PDF's pages, which also shows whether it can be opened at all.
    fn pages(&self) -> Result<u32, String> {
        let mut cmd = self.mutool("info")?;
        cmd.arg("-M").arg(self.source);
        let mut pages = 0;
        let mut repaired = false;
        self.must(cmd, CUT_PDF, |line| {
            repaired |= line.contains("trying to repair broken xref");
            if let Some(count) = line.strip_prefix("Pages: ").and_then(|count| count.parse().ok()) {
                pages = count;
            }
        })?;
        // Many whole PDFs need a repair, but one without its end lost pages too.
        if pages == 0 || repaired && !ends_with(self.source, "%%EOF") {
            return Err(damaged(self.source));
        }
        Ok(pages)
    }

    /// shortcut: starts mutool once per page, so only one big PNG is on the disk at
    /// a time. Draw in batches if books of thousands of pages turn out slow.
    fn pages_to_pictures(&self) -> Result<PathBuf, String> {
        let to = self.conversion.to;
        let pages = self.pages()?;
        let folder = self.dir.join("pages");
        fs::create_dir(&folder).map_err(cannot_save)?;
        for page in 1..=pages {
            let png = format!("pages/page {page:03}.png");
            let mut cmd = self.mutool("draw")?;
            cmd.args(["-r", self.pick(["100", "150", "300"]), "-o", &png]).arg(self.source).arg(page.to_string());
            self.must(cmd, CUT_PDF, |_| {})?;
            if to == Format::Jpg {
                self.picture(&png, to, &format!("pages/page {page:03}.jpg"))?;
                fs::remove_file(self.dir.join(&png)).map_err(cannot_save)?;
            }
            self.progress(f64::from(page) / f64::from(pages));
        }
        if pages == 1 {
            return Ok(folder.join(format!("page 001.{}", to.extension())));
        }
        Ok(folder)
    }

    fn text(&self, out: &str, pages: Option<u32>) -> Result<(), String> {
        let mut cmd = self.mutool("draw")?;
        cmd.args(["-F", "txt", "-o", out]).arg(self.source);
        let mut drawn = 0;
        self.book(cmd, |line| {
            if let (Some(pages), true) = (pages, line.starts_with("page ")) {
                drawn += 1;
                self.progress(f64::from(drawn) / f64::from(pages));
            }
        })?;
        let text = fs::read(self.dir.join(out)).map_err(cannot_save)?;
        if text.iter().all(u8::is_ascii_whitespace) {
            return Err("This file has no text".to_string());
        }
        Ok(())
    }

    /// Runs mutool on a document, and refuses a book it can only read as noise.
    fn book(&self, cmd: Command, mut each: impl FnMut(&str)) -> Result<(), String> {
        let protected = || Err("This book is copy-protected".to_string());
        if extension(self.source) == "mobi" && mobi_is_locked(self.source) {
            return protected();
        }
        // Scrambled fonts alone give the first message too, so both are needed.
        let (mut locked, mut noise) = (false, false);
        self.must(cmd, CUT_PDF, |line| {
            locked |= line.contains("locked by DRM");
            noise |= line.contains("syntax error in XHTML") || line.contains("nothing to layout");
            each(line);
        })?;
        if locked && noise {
            return protected();
        }
        Ok(())
    }
}

/// Whether a MOBI file says its text is encrypted: a number in its first record,
/// whose place is in the file's header.
fn mobi_is_locked(file: &Path) -> bool {
    let read = || -> io::Result<u16> {
        let mut file = File::open(file)?;
        let mut place = [0; 4];
        file.seek(SeekFrom::Start(78))?;
        file.read_exact(&mut place)?;
        let mut encryption = [0; 2];
        file.seek(SeekFrom::Start(u64::from(u32::from_be_bytes(place)) + 12))?;
        file.read_exact(&mut encryption)?;
        Ok(u16::from_be_bytes(encryption))
    };
    matches!(read(), Ok(1 | 2))
}

fn send_lines(pipe: impl Read + Send + 'static, is_error: bool, lines: mpsc::SyncSender<(bool, String)>) {
    thread::spawn(move || {
        let mut pipe = BufReader::new(pipe);
        let mut line = Vec::new();
        // Not `lines()`: that ends at the first text that isn't UTF-8.
        while pipe.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            if lines.send((is_error, String::from_utf8_lossy(&line).into_owned())).is_err() {
                return;
            }
            line.clear();
        }
    });
}

/// Why a program failed, in plain words where the cause is known.
fn reason(last: &[String], source: &Path) -> String {
    const UNREADABLE: &[&str] = &[
        "Invalid data found",
        "Decode error rate",
        "cannot recognize zip archive",
        "cannot find end of central directory",
        "cannot detect document format",
        "cannot tell in file",
        "no objects found",
        "invalid key in dict",
        "premature end",
        "unknown image file format",
    ];
    // Follow-ups that only repeat that something went wrong.
    const EMPTY_WORDS: &[&str] = &[
        "warning: ",
        "Guessed Channel Layout",
        "Estimating duration",
        "deprecated",
        "Conversion failed!",
        "Error while filtering",
        "Error submitting",
        "Error marking filters",
        "Error sending frames",
        "Error muxing",
        "Error closing file",
        "Nothing was written",
        "Task finished with error",
        "Terminating thread",
        "cannot draw 'the file'",
    ];
    let said = |words: &str| last.iter().any(|line| line.contains(words));
    if said("No space left on device") {
        return "The disk is full".to_string();
    }
    if said("cannot authenticate password") {
        return "This PDF is locked with a password".to_string();
    }
    if UNREADABLE.iter().any(|words| said(words)) {
        return damaged(source);
    }
    let Some(line) = last.iter().rev().find(|line| !EMPTY_WORDS.iter().any(|words| line.contains(words))) else {
        return "The conversion stopped without a reason".to_string();
    };
    // `[libx264 @ 0x55d5e74f7100] text` and `error: text` become `text`.
    let line = match line.split_once("] ") {
        Some((mark, rest)) if mark.starts_with('[') => rest,
        _ => line,
    };
    line.trim_start_matches("error: ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::process::Command;
    use std::time::{Duration, Instant};
    use Format::*;

    /// The two programs from PATH, or a note that this test had nothing to run.
    fn programs() -> Option<Programs> {
        let find = |stem: &str| {
            let name = format!("{stem}{}", std::env::consts::EXE_SUFFIX);
            std::env::split_paths(&std::env::var_os("PATH")?)
                .map(|dir| dir.join(&name))
                .find(|path| path.is_file())
        };
        let found = Programs {
            ffmpeg: find("ffmpeg"),
            mutool: find("mutool"),
        };
        if found.ffmpeg.is_none() || found.mutool.is_none() {
            println!("skipped: ffmpeg and mutool are not both on PATH");
            return None;
        }
        Some(found)
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("pookye-convert-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        names
    }

    /// Runs ffmpeg to make a source; `args` are split at spaces.
    fn ffmpeg(args: &str, out: &Path) {
        let output = Command::new("ffmpeg")
            .args(["-y", "-loglevel", "error"])
            .args(args.split(' '))
            .arg(out)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    }

    const CLIP: &str = "-f lavfi -i testsrc=d=1:s=64x48 -f lavfi -i sine=d=1 -pix_fmt yuv420p";
    const PICTURE: &str = "-f lavfi -i testsrc=d=1:s=65x48 -frames:v 1";

    /// A PDF with this many pages.
    fn pdf(path: &Path, pages: usize) {
        let html = path.with_extension("html");
        let body = ["<p>Pookye page</p>"].repeat(pages).join("<p style=\"page-break-before:always\"></p>");
        fs::write(&html, format!("<html><body>{body}</body></html>")).unwrap();
        let output = Command::new("mutool").args(["convert", "-o"]).arg(path).arg(&html).output().unwrap();
        assert!(output.status.success());
        fs::remove_file(html).unwrap();
    }

    /// A zip with uncompressed members, which is all an EPUB needs.
    fn zip(members: &[(&str, &[u8])]) -> Vec<u8> {
        let (mut out, mut index) = (Vec::new(), Vec::new());
        for (name, data) in members {
            let mut crc = !0u32;
            for byte in *data {
                crc ^= u32::from(*byte);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg());
                }
            }
            let mut common = vec![20, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            common.extend((!crc).to_le_bytes());
            common.extend((data.len() as u32).to_le_bytes());
            common.extend((data.len() as u32).to_le_bytes());
            common.extend((name.len() as u16).to_le_bytes());
            common.extend([0, 0]);
            index.extend(b"PK\x01\x02\x14\x00");
            index.extend(&common);
            index.extend([0; 10]);
            index.extend((out.len() as u32).to_le_bytes());
            index.extend(name.as_bytes());
            out.extend(b"PK\x03\x04");
            out.extend(&common);
            out.extend(name.as_bytes());
            out.extend(*data);
        }
        let start = out.len() as u32;
        out.extend(&index);
        out.extend(b"PK\x05\x06\0\0\0\0");
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((members.len() as u16).to_le_bytes());
        out.extend((index.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    fn epub(chapter: &[u8], extra: &[(&str, &[u8])]) -> Vec<u8> {
        let mut members: Vec<(&str, &[u8])> = vec![
            ("mimetype", b"application/epub+zip"),
            (
                "META-INF/container.xml",
                br#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="b.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ),
            (
                "b.opf",
                br#"<?xml version="1.0"?><package version="2.0" xmlns="http://www.idpf.org/2007/opf"><metadata/><manifest><item id="a" href="a.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="a"/></spine></package>"#,
            ),
            ("a.xhtml", chapter),
        ];
        members.extend(extra);
        zip(&members)
    }

    const CHAPTER: &str = r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><body><p>Pookye page</p></body></html>"#;

    fn mobi(encryption: u8) -> Vec<u8> {
        let text = b"<html><body><p>Pookye page</p></body></html>";
        let mut out = vec![0u8; 60];
        out[..4].copy_from_slice(b"Book");
        out.extend(b"BOOKMOBI");
        out.extend([0; 8]);
        out.extend([0, 2]);
        let first = 78 + 2 * 8;
        for offset in [first, first + 16] {
            out.extend((offset as u32).to_be_bytes());
            out.extend([0; 4]);
        }
        out.extend([0, 1, 0, 0]);
        out.extend((text.len() as u32).to_be_bytes());
        out.extend([0, 1, 16, 0, 0, encryption, 0, 0]);
        out.extend(text);
        out
    }

    fn finish(conversion: &Conversion) -> State {
        let start = Instant::now();
        loop {
            match conversion.state() {
                State::Waiting | State::Running(_) => {}
                state => return state,
            }
            assert!(start.elapsed() < Duration::from_secs(60), "never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn convert(source: &Path, to: Format, quality: Quality) -> State {
        let programs = programs().unwrap();
        finish(&Converter::new().add(source.to_path_buf(), to, quality, programs))
    }

    fn done(source: &Path, to: Format) -> PathBuf {
        match convert(source, to, Quality::Balanced) {
            State::Done(path) => path,
            state => panic!("{} to {to:?}: {state:?}", source.display()),
        }
    }

    fn assert_is(file: &Path, format: Format) {
        let bytes = fs::read(file).unwrap();
        let head = &bytes[..bytes.len().min(100)];
        let at = |index: usize, magic: &[u8]| head.get(index..index + magic.len()) == Some(magic);
        let has = |magic: &[u8]| head.windows(magic.len()).any(|part| part == magic);
        let right = match format {
            Mp3 => at(0, b"ID3") || (at(0, &[0xFF]) && head[1] & 0xE0 == 0xE0),
            M4a => at(4, b"ftypM4A"),
            Wav => at(0, b"RIFF") && at(8, b"WAVE"),
            Flac => at(0, b"fLaC"),
            Ogg => at(0, b"OggS") && has(b"vorbis"),
            Opus => at(0, b"OggS") && has(b"OpusHead"),
            Mp4 => at(4, b"ftypisom"),
            Mov => at(4, b"ftypqt"),
            Mkv => at(0, &[0x1A, 0x45, 0xDF, 0xA3]) && has(b"matroska"),
            Webm => at(0, &[0x1A, 0x45, 0xDF, 0xA3]) && has(b"webm"),
            Avi => at(0, b"RIFF") && at(8, b"AVI "),
            Gif => at(0, b"GIF89a"),
            Jpg => at(0, &[0xFF, 0xD8, 0xFF]),
            Png => at(0, b"\x89PNG"),
            Webp => at(0, b"RIFF") && at(8, b"WEBP"),
            Bmp => at(0, b"BM"),
            Tiff => at(0, b"II*\0"),
            Avif => at(4, b"ftypavif"),
            Pdf => at(0, b"%PDF-"),
            Txt => has(b"Pookye page"),
            Epub => at(0, b"PK\x03\x04") && has(b"application/epub+zip"),
        };
        assert!(right, "{} is not {format:?}: {:?}", file.display(), String::from_utf8_lossy(head));
        assert_eq!(file.extension().unwrap().to_str().unwrap(), format.extension());
    }

    /// Converts one source to everything it offers, and leaves nothing else behind.
    fn converts_to_everything(source: &Path, expected: usize) {
        let mut made = 0;
        for to in targets(source).into_iter().flat_map(|(_, formats)| formats) {
            assert_is(&done(source, to), to);
            made += 1;
        }
        assert_eq!(made, expected, "{}", source.display());
        assert_eq!(names(source.parent().unwrap()).len(), made + 1);
    }

    macro_rules! every_target {
        ($($test:ident: $args:expr, [$($ext:literal => $count:literal),+];)+) => {$(
            #[test]
            fn $test() {
                if programs().is_none() { return; }
                $({
                    let dir = folder(concat!(stringify!($test), $ext));
                    let source = dir.join(concat!("a.", $ext));
                    ffmpeg($args, &source);
                    converts_to_everything(&source, $count);
                    fs::remove_dir_all(dir).unwrap();
                })+
            }
        )+};
    }

    every_target! {
        mp4_becomes_everything: CLIP, ["mp4" => 11];
        mkv_becomes_everything: CLIP, ["mkv" => 11];
        webm_becomes_everything: CLIP, ["webm" => 11];
        mov_becomes_everything: CLIP, ["mov" => 11];
        avi_becomes_everything: CLIP, ["avi" => 11];
        m4v_becomes_everything: CLIP, ["m4v" => 12];
        flv_becomes_everything: CLIP, ["flv" => 12];
        wmv_becomes_everything: CLIP, ["wmv" => 12];
        mpg_becomes_everything: CLIP, ["mpg" => 12];
        ts_becomes_everything: CLIP, ["ts" => 12];
        sound_becomes_every_sound: "-f lavfi -i sine=d=1", ["mp3" => 5, "m4a" => 5, "wav" => 5, "flac" => 5];
        more_sound_becomes_every_sound: "-f lavfi -i sine=d=1", ["ogg" => 5, "opus" => 5, "aac" => 6, "wma" => 6];
        pictures_become_every_picture: PICTURE, ["jpg" => 7, "jpeg" => 7, "png" => 7, "webp" => 7];
        more_pictures_become_every_picture: PICTURE, ["bmp" => 7, "tiff" => 7, "gif" => 7, "avif" => 7];
    }

    #[test]
    fn documents_become_everything() {
        if programs().is_none() {
            return;
        }
        let fb2 = r#"<?xml version="1.0"?><FictionBook xmlns="http://www.gribuser.ru/xml/fictionbook/2.0"><body><section><p>Pookye page</p></section></body></FictionBook>"#;
        for (name, bytes, expected) in [
            ("a.epub", epub(CHAPTER.as_bytes(), &[]), 2),
            ("a.mobi", mobi(0), 2),
            ("a.fb2", fb2.as_bytes().to_vec(), 2),
            ("a.txt", b"Pookye page".to_vec(), 1),
            ("a.pdf", Vec::new(), 4),
        ] {
            let dir = folder(&format!("documents-{name}"));
            let source = dir.join(name);
            if bytes.is_empty() {
                pdf(&source, 1);
            } else {
                fs::write(&source, bytes).unwrap();
            }
            converts_to_everything(&source, expected);
            fs::remove_dir_all(dir).unwrap();
        }
    }

    /// Pages first and what is on them last, with no table of contents: the layout of
    /// which half still opens, as blank pages.
    #[test]
    fn a_cut_pdf_is_refused_and_a_sloppy_whole_one_is_not() {
        let Some(_) = programs() else { return };
        let mut pdf = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Count 3/Kids[3 0 R 4 0 R 5 0 R]>>endobj\n".to_string();
        for page in 0..3 {
            pdf += &format!("{} 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]/Resources<</Font<</F 9 0 R>>>>/Contents {} 0 R>>endobj\n", page + 3, page + 6);
        }
        pdf += "9 0 obj<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>endobj\n";
        for page in 0..3 {
            let content = "BT /F 12 Tf 20 100 Td (Pookye page) Tj ET\n".repeat(20);
            pdf += &format!("{} 0 obj<</Length {}>>stream\n{content}endstream endobj\n", page + 6, content.len());
        }
        pdf += "trailer<</Root 1 0 R/Size 10>>\n%%EOF\n";
        let dir = folder("cut-pdf");
        fs::write(dir.join("whole.pdf"), &pdf).unwrap();
        fs::write(dir.join("cut.pdf"), &pdf[..pdf.len() * 6 / 10]).unwrap();
        for to in [Png, Txt, Epub] {
            assert!(matches!(convert(&dir.join("cut.pdf"), to, Quality::Best), State::Failed(_)), "{to:?}");
        }
        done(&dir.join("whole.pdf"), Txt);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn half_an_fb2_is_refused() {
        let Some(_) = programs() else { return };
        let dir = folder("cut-fb2");
        let book = r#"<?xml version="1.0"?><FictionBook><body><section><p>Pookye page</p></section></body></FictionBook>"#;
        let wide: Vec<u8> = book.encode_utf16().flat_map(u16::to_le_bytes).collect();
        fs::write(dir.join("wide.fb2"), wide).unwrap();
        fs::write(dir.join("cut.fb2"), &book[..book.len() - 20]).unwrap();
        assert!(ends_with(&dir.join("wide.fb2"), "FictionBook>"));
        assert!(matches!(convert(&dir.join("cut.fb2"), Txt, Quality::Best), State::Failed(_)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_name_as_long_as_allowed_still_gets_its_number() {
        let Some(_) = programs() else { return };
        let dir = folder("long-name");
        let source = dir.join(format!("{}.wav", "n".repeat(251)));
        ffmpeg("-f lavfi -i sine=d=1", &source);
        assert_ne!(done(&source, Flac), done(&source, Flac));
        let book = dir.join(format!("{}.pdf", "p".repeat(251)));
        pdf(&dir.join("short.pdf"), 2);
        fs::rename(dir.join("short.pdf"), &book).unwrap();
        assert_ne!(done(&book, Png), done(&book, Png));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_word_wider_than_the_page_is_kept_whole() {
        let Some(_) = programs() else { return };
        let dir = folder("wide-word");
        fs::write(dir.join("a.txt"), "Q".repeat(3000)).unwrap();
        let text = done(&done(&dir.join("a.txt"), Pdf), Txt);
        assert_eq!(fs::read_to_string(text).unwrap().matches('Q').count(), 3000);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sound_that_was_cut_off_is_kept_with_a_note() {
        let Some(_) = programs() else { return };
        let dir = folder("note");
        for name in ["a.mp3", "a.wav"] {
            let source = dir.join(name);
            ffmpeg("-f lavfi -i sine=d=60", &source);
            for (part, noted) in [(100, false), (95, true)] {
                let bytes = fs::read(&source).unwrap();
                fs::write(&source, &bytes[..bytes.len() * part / 100]).unwrap();
                let made = Converter::new().add(source.clone(), Flac, Quality::Best, programs().unwrap());
                assert!(matches!(finish(&made), State::Done(_)), "{name} {part}: {:?}", made.state());
                assert_eq!(made.note().is_some(), noted, "{name} {part}");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_picture_with_the_wrong_name_becomes_a_pdf() {
        let Some(_) = programs() else { return };
        let dir = folder("misnamed");
        ffmpeg(PICTURE, &dir.join("a.webp"));
        fs::rename(dir.join("a.webp"), dir.join("a.jpg")).unwrap();
        assert_is(&done(&dir.join("a.jpg"), Pdf), Pdf);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn every_quality_works_and_changes_the_size() {
        let Some(_) = programs() else { return };
        let dir = folder("quality");
        let (clip, picture) = (dir.join("a.mkv"), dir.join("b.png"));
        ffmpeg("-f lavfi -i testsrc2=d=1:s=1000x100:r=10,noise=alls=20:allf=t -f lavfi -i anoisesrc=d=1 -pix_fmt yuv420p", &clip);
        ffmpeg("-f lavfi -i testsrc2=d=1:s=640x480 -frames:v 1", &picture);
        for (source, to) in [
            (&clip, Mp3), (&clip, M4a), (&clip, Ogg), (&clip, Opus), (&clip, Avi), (&clip, Gif),
            (&picture, Jpg), (&picture, Webp), (&picture, Avif),
        ] {
            assert!(to.has_quality());
            let [small, balanced, best] = [Quality::Small, Quality::Balanced, Quality::Best].map(|quality| {
                match convert(source, to, quality) {
                    State::Done(file) => fs::metadata(file).unwrap().len(),
                    state => panic!("{to:?} {quality:?}: {state:?}"),
                }
            });
            assert!(small < balanced && balanced < best, "{to:?}: {small} {balanced} {best}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    fn offered(name: &str) -> Vec<(Group, Vec<Format>)> {
        targets(Path::new(name))
    }

    #[test]
    fn each_kind_of_file_offers_its_row_of_the_table() {
        let sounds = vec![Mp3, M4a, Wav, Flac, Ogg, Opus];
        let films = vec![Mp4, Mkv, Webm, Mov, Avi, Gif];
        let pictures = vec![Jpg, Png, Webp, Bmp, Tiff, Gif, Avif];
        let without = |list: &[Format], own: &str| -> Vec<Format> {
            list.iter().copied().filter(|format| format.extension() != own).collect()
        };
        for ext in ["mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "mpg", "ts"] {
            let expected = vec![(Group::Audio, sounds.clone()), (Group::Video, without(&films, ext))];
            assert_eq!(offered(&format!("a.{ext}")), expected);
        }
        for ext in ["mp3", "m4a", "wav", "flac", "ogg", "opus", "aac", "wma"] {
            assert_eq!(offered(&format!("a.{ext}")), vec![(Group::Audio, without(&sounds, ext))]);
        }
        for ext in ["jpg", "jpeg", "png", "webp", "bmp", "tiff", "gif", "avif"] {
            let own = if ext == "jpeg" { "jpg" } else { ext };
            let expected = vec![(Group::Image, without(&pictures, own)), (Group::Document, vec![Pdf])];
            assert_eq!(offered(&format!("a.{ext}")), expected);
        }
        assert_eq!(offered("a.pdf"), vec![(Group::Image, vec![Jpg, Png]), (Group::Document, vec![Epub, Txt])]);
        for ext in ["epub", "mobi", "fb2"] {
            assert_eq!(offered(&format!("a.{ext}")), vec![(Group::Document, vec![Pdf, Txt])]);
        }
        assert_eq!(offered("a.txt"), vec![(Group::Document, vec![Pdf])]);
        assert_eq!(offered("A.B.JPEG"), offered("a.jpg"));
        for name in ["a", "a.", ".mp4", "a.exe", ""] {
            assert!(offered(name).is_empty(), "{name:?}");
        }
    }

    #[test]
    fn only_the_engines_a_conversion_uses_are_needed() {
        use Engine::*;
        for (name, to, expected) in [
            ("a.mp4", Mp3, vec![Ffmpeg]),
            ("a.png", Jpg, vec![Ffmpeg]),
            ("a.JPEG", Pdf, vec![Mupdf]),
            ("a.webp", Pdf, vec![Ffmpeg, Mupdf]),
            ("a.pdf", Png, vec![Mupdf]),
            ("a.pdf", Jpg, vec![Ffmpeg, Mupdf]),
            ("a.epub", Txt, vec![Mupdf]),
        ] {
            assert_eq!(needs(Path::new(name), to), expected, "{name}");
        }
        let nothing = Programs { ffmpeg: None, mutool: None };
        let dir = folder("needs");
        let source = dir.join("a.wav");
        fs::write(&source, "x").unwrap();
        let conversion = Converter::new().add(source, Mp3, Quality::Best, nothing);
        assert_eq!(finish(&conversion), State::Failed("This needs ffmpeg".into()));
        fs::remove_dir_all(dir).unwrap();
    }

    fn middle_pixel(file: &Path) -> Vec<u8> {
        let output = Command::new("ffmpeg")
            .args(["-loglevel", "error", "-i"])
            .arg(file)
            .args(["-vf", "format=rgb24,crop=1:1", "-frames:v", "1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
            .output()
            .unwrap();
        output.stdout
    }

    #[test]
    fn a_see_through_picture_lands_on_white() {
        let Some(_) = programs() else { return };
        let dir = folder("see-through");
        let source = dir.join("a.png");
        ffmpeg("-f lavfi -i color=c=red@0.5:s=64x64,format=rgba -frames:v 1", &source);
        for to in [Jpg, Bmp, Avif] {
            let pixel = middle_pixel(&done(&source, to));
            assert_eq!(pixel.len(), 3);
            for (got, want) in pixel.iter().zip([255u8, 128, 127]) {
                assert!(got.abs_diff(want) <= 4, "{to:?}: {pixel:?}");
            }
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn odd_names_convert() {
        let Some(_) = programs() else { return };
        // The folder is as odd as the files, and names that look like patterns
        // have files beside them that the pattern would match.
        let dir = folder("odd").join("100% %03d {a,b} \u{9aa}\u{9c1}\u{995}\u{9bf}");
        fs::create_dir_all(&dir).unwrap();
        for stem in ["50% & caf\u{e9}'s %03d", "-i", "[a] {1,2} %d", "\u{9ac}\u{9be}\u{982}\u{9b2}\u{9be} \u{4e2d}\u{6587}"] {
            let clip = dir.join(format!("{stem}.mp4"));
            ffmpeg(CLIP, &dir.join("clip.mp4"));
            fs::rename(dir.join("clip.mp4"), &clip).unwrap();
            assert_eq!(done(&clip, Mp3), dir.join(format!("{stem}.mp3")));

            let picture = dir.join(format!("{stem}.png"));
            ffmpeg(PICTURE, &dir.parent().unwrap().join("p.png"));
            fs::rename(dir.parent().unwrap().join("p.png"), &picture).unwrap();
            assert_eq!(done(&picture, Jpg), dir.join(format!("{stem}.jpg")));
            assert_is(&dir.join(format!("{stem}.jpg")), Jpg);
            assert_eq!(done(&picture, Pdf), dir.join(format!("{stem}.pdf")));
            fs::remove_file(dir.join(format!("{stem}.pdf"))).unwrap();

            let book = dir.join(format!("{stem}.pdf"));
            pdf(&dir.join("book.pdf"), 2);
            fs::rename(dir.join("book.pdf"), &book).unwrap();
            let pages = done(&book, Png);
            assert_eq!(pages, dir.join(format!("{stem} pages")));
            assert_eq!(names(&pages), ["page 001.png", "page 002.png"]);
        }
        fs::remove_dir_all(dir.parent().unwrap()).unwrap();
    }

    #[test]
    fn nothing_is_ever_replaced() {
        let Some(_) = programs() else { return };
        let dir = folder("twice");
        let source = dir.join("a.wav");
        ffmpeg("-f lavfi -i sine=d=1", &source);
        let book = dir.join("v1.2.pdf");
        pdf(&book, 2);
        let look = || (fs::read(&source).unwrap(), fs::metadata(&source).unwrap().modified().unwrap());
        let before = look();
        assert_eq!(done(&source, Mp3), dir.join("a.mp3"));
        let first = fs::read(dir.join("a.mp3")).unwrap();
        assert_eq!(done(&source, Mp3), dir.join("a (1).mp3"));
        assert_eq!(fs::read(dir.join("a.mp3")).unwrap(), first);
        assert_eq!(look(), before);
        assert_eq!(done(&book, Png), dir.join("v1.2 pages"));
        assert_eq!(done(&book, Png), dir.join("v1.2 pages (1)"));
        assert_eq!(names(&dir), ["a (1).mp3", "a.mp3", "a.wav", "v1.2 pages", "v1.2 pages (1)", "v1.2.pdf"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_bad_file_gives_a_reason_and_no_result() {
        let Some(_) = programs() else { return };
        let make = folder("bad-make");
        let made = |args: &str, name: &str| {
            ffmpeg(args, &make.join(name));
            fs::read(make.join(name)).unwrap()
        };
        let half = |bytes: Vec<u8>| bytes[..bytes.len() / 2].to_vec();
        pdf(&make.join("a.pdf"), 3);
        let output = Command::new("mutool")
            .args(["clean", "-E", "aes-256", "-U", "secret", "-O", "owner"])
            .args([make.join("a.pdf"), make.join("locked.pdf")])
            .output()
            .unwrap();
        assert!(output.status.success());
        let html = b"<html><body>Sign in to continue</body></html>".to_vec();
        let noise: Vec<u8> = (0..40_000u32).map(|n| (n.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let damaged = |ext: &str| format!("This file is damaged or isn't really a {ext} file");
        let silent = "-f lavfi -i testsrc=d=1:s=64x48 -pix_fmt yuv420p";
        let fast = format!("{CLIP} -movflags +faststart");
        let long = "-f lavfi -i sine=d=10";
        for (name, bytes, to, expected) in [
            ("a.mp4", Vec::new(), Mp3, damaged("MP4")),
            ("a.png", Vec::new(), Jpg, damaged("PNG")),
            ("a.pdf", Vec::new(), Txt, damaged("PDF")),
            ("a.txt", Vec::new(), Pdf, damaged("TXT")),
            ("a.mp4", half(made(CLIP, "a.mp4")), Mkv, damaged("MP4")),
            ("a.mp4", half(made(&fast, "b.mp4")), Avi, damaged("MP4")),
            ("a.mkv", half(made(CLIP, "a.mkv")), Mp4, damaged("MKV")),
            ("a.flac", half(made(long, "a.flac")), Mp3, damaged("FLAC")),
            ("a.jpg", half(made(PICTURE, "a.jpg")), Png, damaged("JPG")),
            ("a.jpg", half(made(PICTURE, "b.jpg")), Pdf, damaged("JPG")),
            ("a.png", half(made(PICTURE, "a.png")), Pdf, damaged("PNG")),
            ("a.gif", half(made(PICTURE, "a.gif")), Png, damaged("GIF")),
            ("a.webp", half(made(PICTURE, "a.webp")), Pdf, damaged("WEBP")),
            ("a.pdf", half(fs::read(make.join("a.pdf")).unwrap()), Jpg, damaged("PDF")),
            ("a.epub", half(epub(CHAPTER.as_bytes(), &[])), Pdf, damaged("EPUB")),
            ("a.pdf", html.clone(), Png, damaged("PDF")),
            ("a.mp4", html.clone(), Mp3, damaged("MP4")),
            ("a.jpg", html.clone(), Pdf, damaged("JPG")),
            ("a.mobi", html, Txt, damaged("MOBI")),
            ("a.mp4", made(silent, "silent.mp4"), Mp3, "This file has no sound".into()),
            ("a.mkv", made("-f lavfi -i sine=d=1", "sound.mkv"), Mp4, "This file has no picture".into()),
            ("a.pdf", fs::read(make.join("locked.pdf")).unwrap(), Jpg, "This PDF is locked with a password".into()),
            ("a.pdf", fs::read(make.join("locked.pdf")).unwrap(), Txt, "This PDF is locked with a password".into()),
            ("a.epub", epub(&noise, &[("META-INF/encryption.xml", b"<encryption/>")]), Pdf, "This book is copy-protected".into()),
            ("a.mobi", mobi(2), Pdf, "This book is copy-protected".into()),
        ] {
            let dir = folder("bad");
            fs::write(dir.join(name), &bytes).unwrap();
            assert_eq!(convert(&dir.join(name), to, Quality::Balanced), State::Failed(expected), "{name} to {to:?}");
            assert_eq!(names(&dir), [name]);
            assert_eq!(fs::read(dir.join(name)).unwrap(), bytes);
        }
        let _ = fs::remove_dir_all(folder("bad"));
        fs::remove_dir_all(make).unwrap();
    }

    /// Fonts are scrambled in many books that anyone may convert.
    #[test]
    fn a_book_with_only_its_fonts_scrambled_converts() {
        let Some(_) = programs() else { return };
        let dir = folder("fonts");
        fs::write(dir.join("a.epub"), epub(CHAPTER.as_bytes(), &[("META-INF/encryption.xml", b"<encryption/>")])).unwrap();
        assert_is(&done(&dir.join("a.epub"), Txt), Txt);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_missing_file_gives_a_reason() {
        let Some(_) = programs() else { return };
        let dir = folder("missing");
        let State::Failed(reason) = convert(&dir.join("a.mp4"), Mp3, Quality::Best) else { panic!() };
        assert!(reason.starts_with("Can't open this file"), "{reason}");
        assert!(names(&dir).is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_programs_own_words_are_the_last_resort() {
        let source = Path::new("/home/me/my films/a.webp");
        let say = |lines: &[&str]| {
            reason(&lines.iter().map(|line| line.to_string()).collect::<Vec<_>>(), source)
        };
        assert_eq!(
            say(&[
                "[libwebp @ 0x5625] Picture size is too large. Max is 16383x16383.",
                "[vost#0:0/libwebp @ 0x5625] Error submitting video frame to the encoder",
                "Error while filtering: Invalid argument",
                "Conversion failed!",
            ]),
            "Picture size is too large. Max is 16383x16383."
        );
        assert_eq!(say(&["error: cannot use the file", "warning: dropping"]), "cannot use the file");
        assert_eq!(
            say(&["page a.pdf 1error: cannot fwrite: No space left on device", "error: cannot draw 'the file'"]),
            "The disk is full"
        );
        assert_eq!(say(&[]), "The conversion stopped without a reason");
    }

    #[test]
    fn stopping_ends_within_a_second_and_leaves_nothing() {
        let Some(found) = programs() else { return };
        let dir = folder("stop");
        let (long, short) = (dir.join("long.mp4"), dir.join("short.wav"));
        ffmpeg("-f lavfi -i testsrc=d=20:s=640x360 -c:v libx264 -preset ultrafast -pix_fmt yuv420p", &long);
        ffmpeg("-f lavfi -i sine=d=1", &short);
        let mut converter = Converter::new();
        let running = converter.add(long.clone(), Webm, Quality::Best, found);
        let waiting = converter.add(long, Mkv, Quality::Best, programs().unwrap());
        let last = converter.add(short, Mp3, Quality::Best, programs().unwrap());
        assert_ne!(running.id, waiting.id);

        let start = Instant::now();
        while !matches!(running.state(), State::Running(part) if part > 0.0) {
            assert!(start.elapsed() < Duration::from_secs(20), "{:?}", running.state());
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(waiting.state(), State::Waiting);
        waiting.stop();
        assert_eq!(waiting.state(), State::Stopped);

        let start = Instant::now();
        running.stop();
        assert_eq!(finish(&running), State::Stopped);
        assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());

        assert_eq!(finish(&last), State::Done(dir.join("short.mp3")));
        assert_eq!(waiting.state(), State::Stopped);
        assert_eq!(names(&dir), ["long.mp4", "short.mp3", "short.wav"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_folder_that_cannot_be_written_gives_a_reason() {
        use std::os::unix::fs::PermissionsExt;
        let Some(_) = programs() else { return };
        let dir = folder("read-only");
        let source = dir.join("a.wav");
        ffmpeg("-f lavfi -i sine=d=1", &source);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        // Root may write anywhere, so it needs the stronger lock.
        let lock = |flag: &str| Command::new("chattr").arg(flag).arg(&dir).output().is_ok_and(|output| output.status.success());
        let locked = lock("+i");
        if fs::write(dir.join("probe"), "").is_ok() {
            println!("skipped: this user can write to every folder");
        } else {
            let State::Failed(reason) = convert(&source, Mp3, Quality::Best) else { panic!() };
            assert!(reason.starts_with("Can't save in this folder"), "{reason}");
            assert_eq!(names(&dir), ["a.wav"]);
        }
        if locked {
            lock("-i");
        }
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pages_go_into_a_folder_of_their_own() {
        let Some(_) = programs() else { return };
        let dir = folder("pages");
        pdf(&dir.join("Tide tables.pdf"), 3);
        pdf(&dir.join("one.pdf"), 1);
        let pages = done(&dir.join("Tide tables.pdf"), Jpg);
        assert_eq!(pages, dir.join("Tide tables pages"));
        assert_eq!(names(&pages), ["page 001.jpg", "page 002.jpg", "page 003.jpg"]);
        assert_is(&pages.join("page 003.jpg"), Jpg);
        assert_eq!(done(&dir.join("one.pdf"), Jpg), dir.join("one.jpg"));
        assert_eq!(names(&dir), ["Tide tables pages", "Tide tables.pdf", "one.jpg", "one.pdf"]);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_gif_keeps_the_first_thirty_seconds() {
        let Some(_) = programs() else { return };
        let dir = folder("gif");
        let source = dir.join("a.mp4");
        ffmpeg("-f lavfi -i testsrc=d=40:s=64x48:r=5 -pix_fmt yuv420p", &source);
        let output = Command::new("ffmpeg").arg("-i").arg(done(&source, Gif)).output().unwrap();
        let said = String::from_utf8_lossy(&output.stderr).to_string();
        assert!(said.contains("Duration: 00:00:30.0"), "{said}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn picture_and_sound_that_fit_are_kept_untouched() {
        let Some(_) = programs() else { return };
        let dir = folder("copy");
        let source = dir.join("a.mkv");
        ffmpeg(&format!("{CLIP} -c:v libx264 -c:a aac"), &source);
        let hash = |file: &Path| {
            let output = Command::new("ffmpeg")
                .args(["-loglevel", "error", "-i"])
                .arg(file)
                .args(["-map", "0:v", "-f", "md5", "-"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&output.stdout).to_string()
        };
        assert_eq!(hash(&done(&source, Mp4)), hash(&source));
        assert_eq!(hash(&done(&source, Mov)), hash(&source));
        let State::Done(small) = convert(&source, Mp4, Quality::Small) else { panic!() };
        assert_ne!(hash(&small), hash(&source));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn surround_sound_becomes_opus() {
        let Some(_) = programs() else { return };
        let dir = folder("surround");
        let source = dir.join("a.mkv");
        ffmpeg("-f lavfi -i sine=d=1 -af aformat=channel_layouts=5.1(side) -c:a ac3", &source);
        assert_is(&done(&source, Opus), Opus);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pdf_of_pictures_has_no_text_to_give() {
        let Some(_) = programs() else { return };
        let dir = folder("scan");
        ffmpeg(PICTURE, &dir.join("a.png"));
        let scan = done(&dir.join("a.png"), Pdf);
        assert_eq!(convert(&scan, Txt, Quality::Best), State::Failed("This file has no text".into()));
        fs::remove_dir_all(dir).unwrap();
    }

    /// A program that fills one pipe while the other is being read must not hang,
    /// and output that isn't UTF-8 must not end the reading.
    #[cfg(unix)]
    #[test]
    fn a_program_that_prints_a_lot_never_blocks() {
        use std::os::unix::fs::PermissionsExt;
        let dir = folder("chatty");
        let noisy = dir.join("mutool");
        let script = "#!/bin/sh\nprintf '\\377\\n' >&2\nyes no | head -c 600000 >&2\nyes no | head -c 500000\necho \"error: cannot use $6\" >&2\nexit 1\n";
        fs::write(&noisy, script).unwrap();
        fs::set_permissions(&noisy, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("a.txt"), "x").unwrap();
        let fake = Programs { ffmpeg: None, mutool: Some(noisy) };
        let conversion = Converter::new().add(dir.join("a.txt"), Pdf, Quality::Best, fake);
        assert_eq!(finish(&conversion), State::Failed("cannot use the file".into()));
        fs::remove_dir_all(dir).unwrap();
    }
}
