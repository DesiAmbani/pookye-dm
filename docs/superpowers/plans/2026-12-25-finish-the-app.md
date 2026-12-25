# Finish the App: YouTube window, converter screens, polish, installer

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Everything still missing from the agreed app, built in parallel: the YouTube window, the converter's screens, the polish, and the Windows installer with updates.

**Architecture:** Engine code stays free of interface code and is tested without a window. Each screen is one file. Work that touches the same files is given to one task or put in order.

**Tech Stack:** Rust 2021, eframe/egui 0.31, yt-dlp, ffmpeg, Deno, MuPDF, Inno Setup, GitHub Actions.

**Spec:** the approved sketches and choices, written down in this file, plus `docs/superpowers/specs/2026-12-24-converter-design.md`.

## Global Constraints

- No new dependency unless the task names it. Win32 calls are declared by hand, as in `src/tray.rs`.
- The release build uses `panic = "abort"`: no `unwrap`/`expect`/slicing on data from a site, a file or a program outside tests.
- Nothing slow on the interface thread: files, programs and the network run on their own threads and report back.
- External programs start without a console window, get paths as separate arguments, and never go through a shell.
- `settings.json` and `queue.json` written by earlier versions still load. New fields have defaults.
- Look: the app's black and gold (`src/ui/brand.rs`), Inter, sentence case, no exclamation marks, no trailing period on labels and buttons. One gold button per view. Nothing glows. Spacing in steps of 4. Text that hints or labels is dimmer than text that was typed.
- Every control shows a hover state and a hand cursor, works by keyboard where egui offers it, and has a tooltip when it is only an icon.
- Follow the style of the file you are in. Comments say why, in one line where possible. A shortcut with a known limit is marked `shortcut: <the limit>, <when to upgrade>`.
- Smallest change that fully works. No options beyond this plan.
- Tests: `cargo test`. Windows check: `cargo check --target x86_64-pc-windows-gnu` with 0 warnings. Add no Linux warnings.
- CHANGELOG entries go under `## [Unreleased]`. Do not touch `docs/` or version numbers.

## Review Focus

1. **Video links that are not a plain video:** a playlist with 500 entries, a private or removed video, a live stream, an age-restricted video, a video without separate sound. (Video engine, video window)
2. **Tools missing, half installed, or removed while the app runs:** the person is offered the install, never a raw error. (Video window, converter screens)
3. **A small window (880 × 540) and long names:** nothing overlaps, is cut off without a way to read it, or leaves the window. (All screens)
4. **Updating while downloads run:** nothing is lost, and the person decides when. (Installer)
5. **Installing over a running copy, and uninstalling:** settings, queue and downloads survive. (Installer)

---

### Task 1: Close the open safety points

**Files:** `src/ui/widgets/files.rs`, `src/ui/widgets/rows.rs` (strip id only), `src/ui/pages/networks.rs`, `src/api.rs`, `src/app.rs` (`on_exit` only), `extension/background.js`, `Cargo.toml` and `README.md` (Rust version), `CHANGELOG.md`

- [ ] **`open_file` and `show_in_folder` never go through a shell.** Today `open_file` runs `cmd /C start "" <path>`. File names keep `&`, so a site can name a file `a&calc.pdf` and opening it starts calc. On Windows call `ShellExecuteW` (shell32, declared by hand, verb `open`). `show_in_folder` starts `explorer` with `/select,<path>`: use `raw_arg` with the path in quotes, so commas and spaces work (a Windows path cannot hold a quote). Check every other place that starts a program with a name from a site.
- [ ] **A downloaded program asks first.** Opening a file with an extension Windows runs (`exe`, `msi`, `bat`, `cmd`, `com`, `scr`, `ps1`, `vbs`, `js`, `jse`, `wsf`, `hta`, `lnk`, `reg`, `jar`) is left to Windows, which shows its own warning only when the file carries the mark of the web. Write that mark when a download completes on NTFS: the stream `<file>:Zone.Identifier` with `[ZoneTransfer]\r\nZoneId=3\r\n`. Failing to write it is not an error (other file systems). Put it in one function in `src/engine/download.rs`'s caller side, `manager.rs` where a job becomes Completed; test the text, not the stream.
- [ ] **A closing app no longer answers `/show`:** a flag set in `on_exit` makes it answer 503, so a second copy waits and then starts. Test it.
- [ ] **The extension gives up after 5 seconds** on `/add` and `/confirm` (`AbortSignal.timeout`), so the browser keeps the download when the app does not answer.
- [ ] **The strip's animation id includes the length** (`("row-seg", job_id, start, length)`), so a piece that is split snaps instead of sliding backwards.
- [ ] **Networks page:** move the "still being fetched" rule into a small pure function and test it, unknown size included. The label reads "N pieces left" instead of "N connections".
- [ ] **State the true Rust minimum,** found with `cargo metadata --locked` for the Windows target, in `Cargo.toml` and README.

---

### Task 2: Video engine

**Files:** `src/engine/video.rs`, `src/engine/mod.rs`, `src/engine/resume.rs`, `src/engine/manager.rs`, `CHANGELOG.md`

**Interfaces produced:**

```rust
pub struct VideoPage {
    pub title: String, pub channel: Option<String>, pub seconds: Option<u64>,
    pub uploaded: Option<String>,              // "3 Nov 2026"
    pub thumbnail: Option<Vec<u8>>,            // PNG, at most 640 wide
    pub qualities: Vec<VideoQuality>,          // best first
    pub audio_bytes: Option<u64>,
    pub subtitles: Vec<Subtitle>,              // the page's own first, then automatic ones
    pub playlist: Option<Playlist>,
}
pub struct VideoQuality { pub height: u32, pub note: &'static str, pub bytes: Option<u64> }  // note: "8K" "4K" "1440p HD"… "", Full HD for 1080, HD for 720
pub struct Subtitle { pub code: String, pub name: String, pub automatic: bool }
pub struct Playlist { pub title: String, pub entries: Vec<PlaylistEntry> }
pub struct PlaylistEntry { pub url: String, pub title: String, pub seconds: Option<u64> }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoChoice {
    pub height: Option<u32>,                   // None: the best there is
    pub audio: Option<AudioKind>,              // Some: sound only
    pub part: Option<(u32, u32)>,              // seconds, start and end
    pub subtitles: Option<SubtitleChoice>,
}
pub enum AudioKind { Mp3, M4a }                // derives as above
pub struct SubtitleChoice { pub code: String, pub automatic: bool, pub inside: bool }

/// Reads a page. Blocking; runs on a worker thread. `stop` ends it within a second.
pub fn read_page(url: &str, proxy: Option<&str>, stop: &AtomicBool) -> Result<VideoPage, String>;
/// Bytes this choice will take, when known: the share of the length for a part.
pub fn estimate(page: &VideoPage, choice: &VideoChoice) -> Option<u64>;
```

- `RequestContext` and the saved context gain `video: Option<VideoChoice>` (default none). An old saved `format` string still works for jobs from earlier versions. `Manager::add_bound` stays as it is; the choice travels in the context.
- **Reading:** `--dump-single-json --no-warnings --socket-timeout 10`. A link with a playlist (`list=` on YouTube, or a result of type playlist) is read with `--flat-playlist` first, at most 500 entries; the details come from the video in the link, or the first one. `--js-runtimes deno:<path>` whenever Deno is found, also when downloading. The proxy setting goes along as `--proxy`. The link itself goes last, after `--`.
- **Thumbnail:** the largest JPG up to 1280 wide from `thumbnails`, else `thumbnail`; at most 5 MB, https only; turned into PNG by ffmpeg. Any failure means no picture, never an error.
- **Downloading** builds its arguments in one pure function, tested on its own:
  - A height gives `bv*[height<=H][ext=mp4]+ba[ext=m4a]/bv*[height<=H]+ba/b[height<=H]`.
  - Always `--concurrent-fragments 8`, `--embed-metadata`, `--windows-filenames`.
  - Sound only: `-x --audio-format mp3|m4a --audio-quality 0 --embed-thumbnail --convert-thumbnails jpg`; the file ends in `.mp3` or `.m4a` and skips the mp4 step.
  - A part: `--download-sections "*S-E" --force-keyframes-at-cuts`. The name gets ` (2.10-9.45)`.
  - Subtitles: `--write-subs` or `--write-auto-subs`, `--sub-langs <code>`, `--convert-subs srt`, plus `--embed-subs` when inside. As a separate file it lands beside the video with the same name, `.<code>.srt`.
  - The final `ffmpeg -c copy` keeps every track: `-map 0`.
- **Progress** through `--progress-template` with a fixed prefix and plain numbers (downloaded, total or estimate, speed), not by reading the human text. Picture and sound are fetched one after the other: the bar must not jump back. A part has no known progress: the job shows none rather than a wrong one.
- Read stderr while the program runs. Turn the common reasons into plain words: private or removed, sign-in or age check needed, not available in this country, live stream, and "yt-dlp is out of date" when the page cannot be read (suggest Update in Settings).
- A stopped or failed job leaves no scratch folder.
- [ ] Tests first. The JSON reading and the arguments are pure and tested with small samples. For an end-to-end test there is a real yt-dlp at `/tmp/claude-0/s/333192625702/scratchpad/tools/yt-dlp` (not on PATH; tests in the repository must pass without it): use it by hand against a local web server with a small mp4 and with subtitles, in all four modes, and report what happened. YouTube cannot be reached from here.

---

### Task 3: YouTube window

**Files:** create `src/ui/video.rs`; modify `src/ui/mod.rs`, `src/ui/dialog.rs` (remove the quality part), `src/ui/quick.rs`, `src/app.rs`, `README.md`, `CHANGELOG.md`

**Consumes:** Task 2's types and functions; `src/ui/install.rs` from Task 4; `tools::path`.

The approved sketch is `/tmp/claude-0/s/333192625702/scratchpad/mock/yt.png`, its source `m.html` beside it. Match it.

- Any video link, from the paste bar, the quick card, the New download sheet, the clipboard hint or the browser extension, opens this window. A video link sent by the extension opens it too and brings the app forward, instead of queueing the site's default.
- States: tools missing (Task 4's install prompt for yt-dlp, ffmpeg and Deno, then straight on), reading (the link, a quiet progress line, Cancel), a reason with Try again, and the window itself.
- Thumbnail with the length on it, title (two lines at most, full text on hover), channel, length and date. Video or Audio only; Audio only swaps the quality list for MP3 and M4A.
- The quality list as in the sketch: height, note, size on the right; the chosen row filled. Arrow keys move it.
- "Only download a part": two time fields (`mm:ss` or `h:mm:ss`) and a track with two handles that stay in step. A wrong time is marked, and the button is off until it is right.
- "Subtitles": language and "Inside the video" or "Separate file". Hidden when the page has none or for audio only.
- Playlist beside it when there is one: tick boxes, "3 of 5 selected", Select all or none. One quality for every ticked video: a video without that height takes the next one below. Part and subtitles are off when more than one is ticked, with a line saying why.
- Folder with Browse (Task 4's folder picker), Cancel, and the one gold button with the size: "Download 412 MB", "Download 3 videos", or "Download" when the size is unknown.
- Fits 880 × 540: the content scrolls, the bottom row stays.
- [ ] Pure parts (time fields, button text, playlist selection) get tests first. Then run the app under Xvfb with a made-up page in every state and look at screenshots at 1160 × 700 and 880 × 540.

---

### Task 4: Converter screens, install prompt and file pickers

**Files:** create `src/ui/install.rs`, `src/ui/convert.rs`, `src/ui/pages/convert.rs`, `src/picker.rs`; modify `src/ui/mod.rs`, `src/ui/pages/mod.rs`, `src/ui/shell/sidebar.rs` (one entry), `src/ui/widgets/rows.rs` (the button), `src/ui/widgets/icons.rs`, `src/actions.rs`, `src/app.rs`, `src/main.rs`, `src/engine/convert.rs` (connect EPUB), `README.md`, `CHANGELOG.md`

**Consumes:** `tools.rs`, `convert.rs`, `epub.rs` (interfaces in `docs/superpowers/plans/2026-12-24-converter.md`).

**Produces, first and in a commit of its own, because Task 3 needs it:**

```rust
// src/ui/install.rs
/// The tools from this list that are missing.
pub(crate) fn missing(tools: &[Tool]) -> Vec<Tool>;
/// Draws "Needs ffmpeg, 91 MB, once. After that it works offline", the button, then progress
/// and Stop, then a reason with Try again. True once everything is installed.
pub(crate) fn prompt(app: &mut App, ui: &mut egui::Ui, tools: &[Tool], button: &str) -> bool;
// src/picker.rs: native Windows dialogs on their own thread; None elsewhere
pub fn pick_file(owner: isize, start: &Path) -> Receiver<Option<PathBuf>>;
pub fn pick_folder(owner: isize, start: &Path) -> Receiver<Option<PathBuf>>;
```

The approved sketch is `/tmp/claude-0/s/333192625702/scratchpad/mock/cv.png`, its source `m.html` beside it. Match it.

- Finished rows whose format can be converted show a quiet "Convert" button that is always visible, and "Convert" in the row menu.
- The panel opens over the page: file name, size and kind; formats in groups; quality where the format has one; one gold button, "Convert to MP3", or the install prompt with "Install and convert".
- The Convert page: a drop area ("Drop any file here, or browse", "Works offline. Your original file is never changed"), then this session's conversions with progress, Stop, Open, Show in folder and the reason for a failure. A file that cannot be converted gets a plain sentence with the kinds that can.
- Dropping a file anywhere in the window opens the panel for it. While a file is held over the window, the whole window says so.
- A finished conversion shows a notice, and the card above the tray when the window is hidden.
- Closing the app stops conversions and leaves no half files.
- `pick_file` uses `GetOpenFileNameW`, `pick_folder` the `IFileOpenDialog` COM object with `FOS_PICKFOLDERS`, both declared by hand; COM is started and ended on that thread.
- The paste bar's "Change" and the Settings folder get Browse through `pick_folder`; if Settings is being changed by another task, leave that one to it.
- [ ] Pure parts get tests first. Then run the app under Xvfb with real conversions (ffmpeg and mutool are on PATH) and look at screenshots of every state at 1160 × 700 and 880 × 540.

---

### Task 5: Installer, updates and builds on real Windows

**Files:** create `installer/pookye.iss`, `.github/workflows/build.yml`, `build.rs`, `src/update.rs`; modify `Cargo.toml`, `src/main.rs`, `src/app.rs` (a few lines), `src/store.rs` (one setting), `src/ui/pages/about.rs`, `README.md`, `CHANGELOG.md`, `.gitignore`

- **No console window:** `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`.
- **The program carries its icon, name and version** (`assets/pookye.ico`) through one build dependency, `winresource`, on Windows targets only. Building on Linux, also for Windows with mingw, still works.
- **Builds:** on every push to `main` and `claude/**`, and on pull requests, `windows-latest` runs the tests, builds the release, builds the installer and uploads two files: `PookyeDM-setup-<version>.exe` and `PookyeDM-portable-<version>.zip`. A tag `v*` also creates a **draft** release with both files and a `SHA256SUMS`; a person publishes it. Least permissions: `contents: read`, and `write` only in the release job. Actions from other owners than `actions/` are pinned to a commit. A tag that does not match the version in `Cargo.toml` fails.
- **Installer (Inno Setup):** for this user, no administrator rights, `{localappdata}\Programs\Pookye DM`; Start menu entry, optional desktop icon, optional start with Windows (minimised to the tray only if that already exists as an option, otherwise plain); `AppMutex=PookyeDownloadManager`, so a running copy is asked to close; the browser extension folder is installed too, with its path shown on the About page; starts the app at the end. Uninstall removes the program, the downloaded tools in `%LOCALAPPDATA%\PookyeDM\tools`, and asks before removing settings and history. Downloads are never touched. A fixed `AppId`.
- **Updates:** once a day, and from a button on the About page, ask `https://api.github.com/repos/DesiAmbani/pookye-dm/releases/latest` (no token, only the app's user agent). A newer version shows a quiet line, "Version 0.2.0 is ready", with "Update now". That downloads the setup file with a visible progress, checks it against the release's `SHA256SUMS`, and, after the person confirms when downloads are running, starts it with `/SILENT` and closes the app the normal way, so the queue is saved. A portable copy (no uninstaller beside it) opens the release page instead. One setting, "Check for updates", on by default. No answer, a rate limit or no release: silent for the daily check, a plain sentence for the button.
- Version compare handles `0.1.0-alpha.2` < `0.1.0-alpha.10` < `0.1.0` < `0.2.0`. A release marked as a prerelease is not offered to a stable version.
- README: installing, the "Windows protected your PC" note (the installer is not signed), updating, uninstalling, the portable copy.
- [ ] Tests first for the version compare, reading the release answer, and the checksum. The workflow and installer can only be proven by a run on GitHub: get them as right as reading allows; the controller pushes and sends back what fails.

---

### Task 6: Polish, part one: everything the other tasks do not touch

**Files:** `src/ui/brand.rs`, `src/ui/widgets/{surfaces,controls,bars,navigation}.rs`, `src/ui/pages/{speed,networks,schedule,settings}.rs`, `src/ui/shell/{titlebar,status_bar,toast}.rs`, `src/ui/quick.rs` only for look, `src/store.rs`, `extension/*`, `CHANGELOG.md`, `README.md`

The method is the unslop skill at `/home/user/heydamir/unslop/skills/unslop/SKILL.md` with its `references/signs.md` and `tokens.md` (CC BY 4.0; credit Damir Sokolovsky in the README's acknowledgements). This is its "light slop, polish mode": keep the brand, fix what the audit finds. The direction is approved:

- **Product:** a download manager that joins every connection a PC has. **Character:** exact, warm, unhurried. **World:** brass instruments on a dark workbench. **Moment:** the live speed, and the strip that shows which network fetched which piece. **Signature:** one colour per network, the same everywhere.

- **One colour per network,** from a palette of six muted tones that sit with the gold (the first is the gold), given by the order of the adapters: `brand::network(index)`. Used by the Networks page, the sidebar dots, and through `bars::segment`'s new colour argument (the strip in `rows.rs` is changed in part two).
- Small capitals with wide tracking become sentence case in the secondary text colour. Hint text in empty fields is clearly dimmer than typed text, everywhere (set it once in the theme).
- Contrast: hint and label text reaches 4.5 to 1 on its surface.
- Networks page: figures no longer sit on the bars, cards stay inside the page, columns line up, a finished job shows no speed.
- Settings: grouped cards with one padding; the folder has Browse when `src/picker.rs` exists; a "Tools" card lists yt-dlp, ffmpeg, Deno and MuPDF with version, size, Install or Update, and progress (through `tools.rs`; versions are read on a worker thread). Settings that do nothing are removed from the screen and from the code (`theme`, `system_mode`, `proxy_auto`, `usb_tether`, `guide_done`, `category`), and old files with them still load.
- Rows that are the same thing have the same height; numbers line up on the right with fixed-width figures where the font allows.
- The extension's popup and icons take the app's black and gold. It gets one switch, "Send downloads to Pookye", on by default and kept in `chrome.storage.local`; off means the browser keeps its downloads, while the right-click entry still works. The manifest gets the icons made from `assets/mark.png`. Its permissions do not grow.
- [ ] Start with an audit list (file, sign, fix) in the report. Take screenshots of every page before and after, at 1160 × 700 and 880 × 540.

---

### Task 7: Polish, part two, after everything else is merged

**Files:** `src/ui/widgets/rows.rs`, `src/ui/pages/downloads.rs`, `src/ui/shell/sidebar.rs`, `src/ui/dialog.rs`, `src/ui/quick.rs`, and whatever the audit still finds in the new screens. Details are settled then: one gold button per view, row buttons in one column, the strip in network colours, past downloads as real rows with Open, Show in folder, Convert and Download again.
