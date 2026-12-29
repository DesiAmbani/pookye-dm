# Converter Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Convert finished downloads and any other file to common formats, offline, inside the app.

**Architecture:** Two external programs do the work: ffmpeg for media, MuPDF's `mutool` for documents. `tools.rs` installs and finds them, `convert.rs` decides what a file can become and runs one conversion at a time, `epub.rs` turns MuPDF's page text into an EPUB. The interface only shows state and sends requests.

**Tech Stack:** Rust 2021, reqwest 0.12 (blocking), `ring` for SHA-256 (already compiled for TLS), eframe/egui 0.31.

**Spec:** `docs/superpowers/specs/2026-12-24-converter-design.md`

## Global Constraints

- New direct dependency allowed: `ring = "0.17"` only. It is already in the lock file through rustls. Nothing else.
- Rust edition 2021, no language or library feature newer than 1.81.
- The release build uses `panic = "abort"`: no `unwrap`/`expect`/slicing on data from a file, a program or a site outside tests.
- External programs start through one helper that hides the console window (see `command` in `src/engine/video.rs`), take paths as separate arguments, never through a shell, and never inherit stdin.
- The original file is only read. Results are written under a temporary name in the target folder, then renamed to a free name (`unique_path`). Stopping or failing removes the temporary files.
- Code style: follow the file you are in. Comments say why, in one line where possible. A shortcut with a known limit is marked `shortcut: <the limit>, <when to upgrade>`.
- Interface text is plain, sentence case, no exclamation marks. Button and label text has no trailing period.
- Smallest change that fully works. No options or settings beyond this plan.
- Tests: `cargo test`. Windows check: `cargo check --target x86_64-pc-windows-gnu` with 0 warnings. Add no warnings on Linux (the baseline is 3).
- Tests that need ffmpeg or mutool look for them on PATH and pass with a printed note when they are missing. Both are installed on this machine (ffmpeg 6.1, mutool 1.23), so here they must really run. A test finishes in under 5 seconds.
- Do not touch `docs/`, version numbers, or files a task does not list.
- CHANGELOG entries go under `## [Unreleased]`.

## Review Focus

1. **File names with spaces, quotes, `&`, `%`, a leading `-`, or non-Latin letters:** convert correctly, never read as an option or a pattern (`%03d` in ffmpeg and mutool output names). (Convert engine)
2. **A damaged, empty, locked or mislabelled file** (a `.pdf` that is a web page): a clear reason, no result file, no crash, no hang. (Convert engine)
3. **The disk fills up or the folder is read-only:** the reason is shown and nothing half-written stays. (Convert engine)
4. **A tool download that is cut off, changed, or answered with an error page:** never installed, and trying again works. (Tools)
5. **A book of several hundred pages:** progress moves, Stop works within a second, memory stays reasonable. (EPUB)

---

### Task 1: Install and find the tools

**Files:**
- Create: `src/engine/tools.rs`
- Modify: `Cargo.toml`, `src/engine/mod.rs`, `src/engine/video.rs` (`find_tools`, share `command` and `kill`), `README.md` (Videos), `CHANGELOG.md`

**Interfaces:**
- Produces:

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tool { YtDlp, Ffmpeg, Deno, Mupdf }
impl Tool {
    pub fn name(self) -> &'static str;       // "yt-dlp", "ffmpeg", "Deno", "MuPDF"
    pub fn megabytes(self) -> u32;           // 23, 91, 42, 31
}
/// Where a usable copy is: the app's own folder, then `tools` beside the app, then PATH.
pub fn path(tool: Tool) -> Option<PathBuf>;
/// First line the program prints about its version, or None when it does not run.
pub fn version(tool: Tool) -> Option<String>;

pub struct Installing { /* shared state */ }
impl Installing {
    pub fn tool(&self) -> Option<Tool>;                      // the one being fetched now
    pub fn fraction(&self) -> f32;                           // over all requested tools, by size
    pub fn result(&self) -> Option<Result<(), String>>;      // None while running
    pub fn stop(&self);
}
/// Installs the given tools one after the other on its own thread.
pub fn install(tools: &[Tool], proxy: Option<String>) -> Arc<Installing>;

pub(crate) fn command(program: &Path) -> Command;            // moved from video.rs
pub(crate) fn kill(pid: u32);                                // moved from video.rs
```

**Sources:**

| Tool | Address | Check |
| --- | --- | --- |
| yt-dlp | `https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe` | line for `yt-dlp.exe` in `SHA2-256SUMS` beside it (`<hash>  <file>`) |
| ffmpeg | `https://github.com/yt-dlp/FFmpeg-Builds/releases/latest/download/ffmpeg-master-latest-win64-gpl-shared.zip` | its line in `checksums.sha256` beside it (`<hash>  <file>`) |
| Deno | `https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip` | same address plus `.sha256sum`, which is PowerShell output: `Hash      : <64 upper-case hex>` |
| MuPDF | `https://github.com/ArtifexSoftware/mupdf-downloads/releases/download/1.27.0/mupdf-1.27.0-windows.zip`, bytes 61178038 to 93471867 only | the unpacked `mutool.exe` has SHA-256 `2a2520e7e39f79d39b86faef8e47cdd865c67f11c8d071d4acbe5baa43281d73` |

- The MuPDF range is one entry of the zip. Windows' `tar.exe` unpacks it from the start of the file, but exits with an error because the zip's index is missing, so its exit code is ignored and the hash decides. A 200 answer to the ranged request (the whole zip) is also fine: the hash still decides.
- Unpack with `%SystemRoot%\System32\tar.exe`, by full path, into a new empty folder. On Linux use `bsdtar` when present; it is on this machine.
- The app's own folder is `dirs::data_local_dir()/PookyeDM/tools`, one folder per tool. ffmpeg needs its `bin` folder complete (programs and DLLs). A tool is swapped in by renaming its finished folder, the old one removed first; when the old one is in use, the reason is "Close other downloads or conversions that use <name>, then try again".
- After installing, `version(tool)` must answer, otherwise the tool is removed again and the reason is `<name> was downloaded but doesn't start on this PC`.
- "latest" can change between the checksum and the file: when they disagree, fetch both once more before giving up.
- `find_tools` in `video.rs` uses `path(Tool::YtDlp)` and `path(Tool::Ffmpeg)`; the two no longer have to share a folder.

- [ ] **Step 1: Write the failing tests:**
  - `a_checksum_is_found_in_every_format`: `<hash>  <file>` with several lines and similar names (`yt-dlp.exe`, `yt-dlp_x86.exe`), the PowerShell form, and none when missing or not 64 hex digits.
  - `a_tool_is_installed_only_when_its_fingerprint_matches`: against a local server (see `src/engine/testsite.rs`), with sources passed in rather than the real table. A right file lands in the folder; a wrong hash, a cut-off answer and a 404 page each end with a reason and leave the folder as it was.
  - `a_slice_of_a_zip_is_enough`: a zip with two files made in the test, only one entry's bytes served.
  - `stopping_an_install_leaves_nothing_behind`.
  - `the_apps_own_copy_comes_first`: the lookup order, with folders passed in.
- [ ] **Step 2: Run them.** Expected: FAIL.
- [ ] **Step 3: Implement.** Read answers in blocks, so `fraction` moves and `stop` works within a second. Send no cookies, no names, only the app's user agent.
- [ ] **Step 4: Check the real table once by hand from this machine:** fetch each checksum file and confirm it parses, and install MuPDF for real into a temporary folder and compare the hash (it cannot run here). Put the output in the report. Do not add network tests.
- [ ] **Step 5: All tests, Windows check, README and CHANGELOG, commit.**

---

### Task 2: The convert engine

**Files:**
- Create: `src/engine/convert.rs`
- Modify: `src/engine/mod.rs` (module line and exports), `CHANGELOG.md`

**Interfaces:**
- Consumes: `unique_path` from `download.rs`. It needs `command` and `kill`, which another task is moving from `video.rs` to `tools.rs`: make both `pub(crate)` in `video.rs` and use them from there; the merge fixes the path.
- Produces:

```rust
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format { Mp3, M4a, Wav, Flac, Ogg, Opus, Mp4, Mkv, Webm, Mov, Avi, Gif,
                  Jpg, Png, Webp, Bmp, Tiff, Avif, Pdf, Epub, Txt }
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Group { Audio, Video, Image, Document }
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Quality { Small, Balanced, Best }
impl Format {
    pub fn label(self) -> &'static str;          // "MP3"
    pub fn extension(self) -> &'static str;      // "mp3"
    pub fn group(self) -> Group;                 // Gif is Video for a video, Image for a picture: see `targets`
    pub fn has_quality(self) -> bool;
}
/// What this file can become, by its extension, in the order shown. Empty: no Convert button.
pub fn targets(file: &Path) -> Vec<(Group, Vec<Format>)>;
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Engine { Ffmpeg, Mupdf }
/// The engines one conversion needs (a WEBP to PDF needs both).
pub fn needs(file: &Path, to: Format) -> Vec<Engine>;

pub struct Programs { pub ffmpeg: Option<PathBuf>, pub mutool: Option<PathBuf> }
#[derive(Clone, PartialEq, Debug)]
pub enum State { Waiting, Running(f32), Done(PathBuf), Failed(String), Stopped }
pub struct Conversion { pub id: u64, pub source: PathBuf, pub to: Format, pub quality: Quality, /* shared state */ }
impl Conversion { pub fn state(&self) -> State; pub fn stop(&self); }

pub struct Converter { /* one worker thread */ }
impl Converter {
    pub fn new() -> Self;
    pub fn add(&mut self, source: PathBuf, to: Format, quality: Quality, programs: Programs) -> Arc<Conversion>;
}
```

  `Done` holds the new file, or the new folder for a PDF with several pages.
  `Epub` is listed by `targets` for a PDF. Until Task 3 is merged, converting to it fails with "Not available yet"; Task 4 connects it.

**Settings,** Small / Balanced / Best. All of these were tried on this machine and work:

| To | ffmpeg arguments |
| --- | --- |
| MP3 | `-vn -map 0:a:0 -c:a libmp3lame -q:a` 5 / 2 / 0 |
| M4A | `-vn -map 0:a:0 -c:a aac -b:a` 128k / 192k / 256k |
| OGG | `-vn -map 0:a:0 -c:a libvorbis -q:a` 3 / 5 / 8 |
| OPUS | `-vn -map 0:a:0 -c:a libopus -b:a` 64k / 128k / 192k |
| WAV, FLAC | `pcm_s16le`, `flac`; no quality |
| MP4, MOV | copy when the source is h264 or hevc with aac, mp3 or no sound, plus `-movflags +faststart`. Otherwise `libx264 -crf` 28 / 23 / 18 `-preset veryfast -pix_fmt yuv420p`, even sizes with `scale=trunc(iw/2)*2:trunc(ih/2)*2`, `aac -b:a 192k`. Small always converts |
| MKV | copy, first picture and first sound track; no quality |
| WEBM | `libvpx-vp9 -crf` 38 / 32 / 26 `-b:v 0 -deadline good -cpu-used 5 -row-mt 1`, `libopus` |
| AVI | `mpeg4 -q:v` 7 / 4 / 2, `libmp3lame` |
| GIF from video | `-t 30`, `fps=12,scale='min(W,iw)':-1:flags=lanczos,split[a][b];[a]palettegen[p];[b][p]paletteuse` with W 360 / 640 / 960 |
| JPG | `-frames:v 1 -q:v` 8 / 3 / 1, over white: `format=rgba,split[a][b];[a]drawbox=c=white:t=fill:replace=1[w];[w][b]overlay=format=auto,format=yuvj420p` |
| WEBP | `-frames:v 1 -c:v libwebp -quality` 60 / 80 / 95 |
| AVIF | `-frames:v 1 -c:v libaom-av1 -still-picture 1 -cpu-used 6 -crf` 40 / 30 / 20 |
| PNG, BMP, TIFF, GIF from a picture | `-frames:v 1`; no quality; BMP over white like JPG |

Documents, with `mutool`: PDF to pictures with `draw -r` 100 / 150 / 300 as PNG (then ffmpeg for JPG); TXT with `draw -F txt`; EPUB, MOBI, FB2, TXT and JPG or PNG pictures to PDF with `convert -o`; other pictures become PNG first.

- Progress: ffmpeg with `-progress pipe:1 -nostats`, against `Duration:` in what it prints about the source. mutool by pages, against `Pages:` from `mutool info`. Unknown stays at 0.
- Read both output pipes at once, so a full pipe never blocks the program. Keep the last useful line as the reason, without the file's full path.
- Reasons in plain words for: no sound in the file ("This file has no sound"), a locked PDF ("This PDF is locked with a password"), and a file the program cannot read ("This file is damaged or isn't really a <EXT> file"). Anything else shows the program's own last line.
- [ ] **Step 1: Write the failing tests,** with small sources made by ffmpeg and mutool in the test:
  - `targets` for each row of the spec's table, upper-case extensions, no extension, an unknown one, and that a file's own format is missing (`.jpeg` offers no JPG).
  - Every pair in the table really converts and the result is what it says, checked by its first bytes. Split so each test stays under 5 seconds.
  - `a_see_through_picture_lands_on_white`: a half-clear red PNG becomes JPG; its middle pixel is within 4 of (255, 128, 127).
  - `odd_names_convert`: `-i "50% & café's %03d.mp4`-style names (leave out characters Windows forbids), for a video, a picture and a PDF with two pages.
  - `nothing_is_ever_replaced`: converting twice gives `a.mp3` and `a (1).mp3`; the original's bytes and time are unchanged.
  - `a_bad_file_gives_a_reason_and_no_result`: empty, cut in half, HTML named `.pdf`, video without sound to MP3, a locked PDF (make one with mutool). The folder holds only the source afterwards.
  - `stopping_ends_within_a_second_and_leaves_nothing`: a long conversion, and one still waiting.
  - `a_folder_that_cannot_be_written_gives_a_reason`.
  - `pages_go_into_a_folder_of_their_own`: three pages give `name pages/page 001.jpg` to `003`; one page gives `name.jpg`.
- [ ] **Step 2: Run them.** Expected: FAIL.
- [ ] **Step 3: Implement.**
- [ ] **Step 4: All tests, Windows check, CHANGELOG line, commit.**

---

### Task 3: PDF to EPUB

**Files:**
- Create: `src/engine/epub.rs`
- Modify: `src/engine/mod.rs` (module line only)

**Interfaces:**
- Consumes: `command`/`kill` from `video.rs` as in Task 2.
- Produces: `pub(crate) fn from_pdf(mutool: &Path, pdf: &Path, out: &Path, title: &str, stop: &AtomicBool, progress: &dyn Fn(f32)) -> Result<(), String>`. `out` is a temporary name chosen by the caller.

How it works: `mutool draw -F xhtml -O preserve-images,dehyphenate` gives one `<div id="pageN">` per page holding `h1` to `h3`, `p`, `b`, `i` and `<img src="data:image/…;base64,…"/>`. Run it page range by page range (50 pages at a time), so progress moves, Stop works and memory stays bounded.

- MuPDF picks heading levels by absolute size, so 12-point text comes out as `h3`. Find the level that holds the most text in the whole book: that is body text (`p`). Levels above it become headings, the biggest first. Levels below it are body text too.
- Drop a line that is only a page number at the top or bottom of a page, and a first or last line that repeats on more than half of the pages of a book with at least 6 pages.
- Join a paragraph that runs over a page break: the last one has no closing punctuation and the next starts with a lower-case letter.
- Start a new chapter file at every top heading, or every 50 pages when there is none. The table of contents lists the headings, or "Page 1", "Page 51" and so on.
- Pictures are decoded and stored as files, each once.
- EPUB 3 with `nav.xhtml`, `content.opf` (title from the caller, a random-enough identifier, language from the PDF or `en`) and a small stylesheet. `mimetype` first and uncompressed. The zip is written without compression: `shortcut:` text is stored as it is, add deflate when books get too big.
- No text at all: `This PDF holds pictures of pages, not text. Convert it to JPG instead`.

- [ ] **Step 1: Write the failing tests.** Make PDFs with mutool from small HTML or EPUB sources in the test:
  - `body_text_is_not_a_heading`: a book in 12-point text with 24-point titles gives `p` and `h1`, no `h3`.
  - `a_page_break_does_not_split_a_sentence`, `page_numbers_and_running_titles_are_dropped`, `chapters_are_listed`.
  - `the_book_opens`: the result converts back to text with mutool, holds every source paragraph once and in order, and its pictures are there. Check the zip by hand: `mimetype` first, stored, right CRCs.
  - `odd_text_survives`: `<`, `&`, accents, curly quotes, Bengali text.
  - `a_scan_is_refused`, `a_locked_pdf_is_refused`, `stopping_works`.
  - `a_long_book_stays_quick`: 600 pages in under 5 seconds.
- [ ] **Step 2: Run them.** Expected: FAIL.
- [ ] **Step 3: Implement.** Parse mutool's output with a small tag reader made for what it prints; unknown tags are dropped, their text kept.
- [ ] **Step 4: All tests, Windows check, commit.**

---

### Task 4: The Convert page, panel and button

**Files:**
- Create: `src/ui/convert.rs` (the panel), `src/ui/pages/convert.rs`, `src/picker.rs` (the Windows file dialog)
- Modify: `src/ui/mod.rs`, `src/ui/pages/mod.rs`, `src/ui/shell/sidebar.rs`, `src/ui/widgets/rows.rs`, `src/ui/widgets/icons.rs`, `src/actions.rs`, `src/app.rs`, `src/main.rs`, `src/engine/convert.rs` (connect EPUB), `src/ui/pages/about.rs`, `README.md`, `CHANGELOG.md`

**Interfaces:**
- Consumes: everything above. Written after Tasks 1 to 3 and step 1 are merged; details are settled then against the sketch and the merged code.
