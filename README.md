<div align="center">

<img src="assets/mark.png" alt="Pookye Download Manager" width="180" />

# Pookye Download Manager

**PDM · Pookye DM** — a fast, multi-segment download manager written in Rust.

Files are split into byte ranges and fetched over several connections at once,
with a queue, per-connection telemetry and a browser handoff.

<sub>Rust · egui · reqwest · alpha</sub>

</div>

---

> **Alpha:** APIs, storage format and UI may still change.

## Features

**Download engine**

- **Multi-segment transfers** — up to 32 parallel range requests per file, each
  written straight to its own offset in the destination file. A stream that runs out
  of work takes over part of the slowest remaining range, so both end together.
- **Per-network streams** — pick the adapters a download may use. Every selected
  network starts with its own share of the ranges, with its sockets bound to that
  adapter's address, and 4/8/16/32 streams each (Auto starts at eight). A faster
  network then takes over what a slower one hasn't fetched yet, so adding a slow
  network doesn't hold up a fast one. The sidebar and Networks page show what each
  network carried and its live speed.
- **Leave a network out** — clicking a network in the sidebar takes it out of
  future downloads, or puts it back; it says why that adapter's share would fail
  (a virtual switch, a tunnel, a loopback address), and the choice is remembered
  in `networks_off` in the settings file.
- **Pause and resume** — every stream keeps its own position, so resuming continues
  from the last byte rather than starting the file again. When a site can't continue
  from the middle, pausing keeps its connection open and reads only a trickle, about
  128 KB a second, so resuming carries on from the same byte. That lasts while the app
  is open and the site keeps the connection; otherwise the download starts over.
- **Carry on after a restart** — queued, running and paused downloads are written to
  `queue.json` beside the settings together with their byte map: the ranges each was
  split into and how much of each had landed. On the next launch every one is
  re-probed with a range request and picks up from the last confirmed byte, so a
  crash, a kill or a reboot costs seconds rather than the whole file.
- **Automatic retry** — a stream that fails puts its range back for the others, waits
  and tries again, and a range whose site stays silent for a few seconds goes to
  another stream. The download fails only when every stream has given up. A server
  without `Range` support falls back to a single stream instead of failing. If that
  stream breaks, the file starts over from zero, and if it keeps breaking the
  download fails with a reason. Bytes that don't belong where they were asked for are
  never written.
- **Link probing** — before a download starts, Pookye DM asks the server for the
  size, the suggested file name, media type and range support.
- **Live telemetry** — per-download speed, percentage, bytes and a smoothed ETA, a
  time-left card in the sidebar while anything runs, and a speed chart of the last
  90 seconds on the Speed page.
- **Whole-PC network speed** — the headline figures and that chart read the Windows
  adapter counters, showing every program's traffic with download and upload kept
  apart, so an upload burst never reads as download speed. A real adapter is
  preferred while it is moving bytes; when none is, the virtual adapters carry the
  figure instead, so a VPN-only machine still reports, and a link Windows lists once
  per NDIS filter layer is counted once.
- **Quick add** — *New download* opens a paste card where it was clicked: Enter or
  *Start download* queues the link, and a video opens its own window first.
- **Per-download summary** — a finished or stopped download keeps its average speed,
  peak speed, elapsed time, stream count and a chart of its own speed samples.
- **System-wide speed limit** — one shared bandwidth budget for every stream of every
  download, not a per-file cap.
- **Proxy** — an HTTP, HTTPS or SOCKS5 proxy can carry the next downloads and link
  checks; an address that isn't `scheme://host:port` is rejected before it is used.

**Managing downloads**

- **Queue with a concurrency limit** — only a set number of downloads run at once;
  the rest wait and start automatically as slots free up.
- **Weekly schedule** — downloads may be limited to a time window on chosen days,
  with an optional end date; starts outside it wait in the queue until the window opens.
- **Slow mode** — one switch holds every download to a gentler cap without changing
  the configured speed limit.
- **Categories** — Videos, Music, Documents, Programs, Archives, Other, derived from
  the file name, with instant search across names and URLs.
- **Batch actions** — pause all, resume all, clear finished, and multi-select rows to
  pause, resume or remove them together.
- **Per-download actions** — pause, resume, stop, retry, open file, show in folder,
  copy link, remove, and delete the partial file.
- **Notice while out of sight** — with the window closed to the tray, a download
  that finishes or fails raises a small card in the corner of the screen: flat
  surface, a champagne bar for a finished file and the amber used elsewhere for a
  failure. Clicking it brings the window back, and it closes itself after a few
  seconds.
- **Progress on the taskbar button** — the queue's whole batch, not one file, so a
  glance at the taskbar says how far along everything is; the button goes amber
  while the queue is paused and clears when nothing is left to run.
- **History** — the last 40 completed downloads are kept in the settings file.
- **Clipboard watch** — copied links are picked up and offered in the paste bar.

**Integration**

- **Browser handoff** — a Manifest V3 extension forwards browser downloads and
  right-clicked links to the app over a loopback API. The app hands back a token,
  the extension confirms it, and the cookies, referer and user-agent the browser
  held for the request are replayed so signed-in and hotlink-protected files work.
- **Torrents** — magnet links and `.torrent` files, with the files to take chosen first.
  They share the queue, limits, pause and restart with everything else, over the networks
  you picked. Sharing with others stops when the download is finished.
- **Converting files, offline** — *Convert* on a finished download, or the Convert page for
  any file: video, sound and pictures into other formats, PDF into pictures, text or an
  EPUB, and ebooks and text into PDF. The original is never changed.
- **Updates** — the app asks GitHub once a day and says when there is a newer version;
  the About page downloads it, checks its fingerprint and installs it when told to.
- **Video window** — a link on YouTube, Vimeo and similar sites opens a window with the
  picture, title and qualities of the page, each with its size. From there: video or
  sound only, one part of it, subtitles, and the videos of a playlist to tick.
- **Arcade** — Tetris, Snake and Pac-Man on their own page, drawn in the app's chrome
  but with the original arcade colours inside the boards.
- **Flat dark interface** — a frameless window with its own title bar and squared-off
  window edges, painted flat charcoal. Panels and cards are solid near-black fills with
  a single hairline; buttons are flat rectangles with no gradients, gloss or shadows.
- **Brand-native** — charcoal and warm metal: a deep bronze for secondary controls and
  one champagne gold reserved for the primary action, progress and live figures. The
  mark ships as an embedded PNG (with the traced `assets/logo.svg` as its vector source).
  Text is set in Inter (400/500/600), bundled with the binary.

## Pages

| Page | What it holds |
| --- | --- |
| **Downloads** | Paste bar, search and category filters, download rows with per-stream bars, batch actions |
| **Convert** | A place to drop any file, and this session's conversions |
| **Speed** | System-wide limit, presets, the PC's network chart and each download's share |
| **Networks** | What each network fetched, in its own colour, then the pieces still being fetched |
| **Schedule** | Concurrency limit and the waiting queue, with *Start now* |
| **Settings** | Folder, streams per network, concurrency, slow mode, proxy, clipboard watch, history, tools |
| **Arcade** | Tetris, Snake and Pac-Man, played with the arrow keys or WASD |
| **About** | Version, updates, the browser extension's folder, licence and lineage |

## Install

Get `PookyeDM-setup-<version>.exe` from the
[releases](https://github.com/DesiAmbani/pookye-dm/releases) and open it. It installs
for you alone, into `%LOCALAPPDATA%\Programs\Pookye DM`, and needs no administrator
rights. The browser extension is in the `extension` folder there.

**"Windows protected your PC"** can appear because the installer is not signed. Choose
**More info**, then **Run anyway**. To be sure of the file first, compare the answer of
`certutil -hashfile <file> SHA256` with `SHA256SUMS` in the same release.

- **Portable copy:** unpack `PookyeDM-portable-<version>.zip` anywhere and open
  `pookye-dm.exe`. It keeps its settings in the same place as an installed copy.
- **Installing over an older version** keeps settings, history and unfinished downloads.
  A running copy has to be closed first; the installer asks.
- **Uninstall** from Windows *Settings → Apps*. That removes the program and the tools it
  downloaded, and asks before it removes settings and history. Your downloads stay.

Releases with these files start after `0.1.0-alpha.2`. Until then, every
[build](https://github.com/DesiAmbani/pookye-dm/actions/workflows/build.yml) offers them
to anyone signed in to GitHub.

## Build from source

Requirements: Rust 1.88 or newer (`rustup`) and a C toolchain for the
`windows-gnu` or `windows-msvc` target.

```bash
git clone https://github.com/DesiAmbani/pookye-dm.git
cd pookye-dm
cargo build --release
./target/release/pookye-dm
```

It also builds on Linux, for running the tests with `cargo test`; Windows is the
supported system.

### Opening it on Windows

Double-click **`Run Pookye DM.cmd`** in the project folder. The first run builds
the release binary (a minute or two); after that the launcher opens
`target\release\pookye-dm.exe` straight away. No terminal needed.

The binary is self-contained: the logo is embedded as `assets/mark.png`, the Inter
faces as `assets/fonts/*.ttf`, and the window needs no decorations or external theme.

## Using it

1. Paste a link into the bar on **Downloads** and press **Start download** (or Enter),
   or use **+ New download** to check the link first and set the name, folder, the
   networks it may use and the streams per network.
2. The download joins the queue; up to *Downloads at once* run in parallel.
3. Watch the block bar and the per-stream tracks; open **Networks** to see what each
   network and each connection carries.
4. Pause, resume, retry or reveal the file from the row.

One copy runs at a time: opening Pookye DM again brings the running window to the
front, also when it is closed to the tray.

**Shortcuts:** `Ctrl+N` opens the New download dialog, `Esc` clears the selection
or closes the dialog, `Enter` in the paste bar starts the download.

## Settings

Stored in `%APPDATA%\PookyeDM\settings.json`.

| Option | Default | Description |
| --- | --- | --- |
| Download folder | your Downloads folder | Where files are written |
| Streams per network | 8 | Parallel connections on each selected network (1 = safe, no splitting) |
| Networks left out | none | Adapters the sidebar switched off for new downloads; while empty, the default route carries them |
| Downloads at once | 3 | Concurrent downloads (1–10) |
| Speed limit | 0 (unlimited) | System-wide cap in KB/s |
| Schedule | off | Weekly window, optional end date, days picked individually |
| Proxy | off | SOCKS5 or HTTP proxy for the next downloads |
| Clipboard watch | on | Offer copied links in the paste bar |

## Browser extension

`extension/` is an unpacked Manifest V3 extension:

1. Open `chrome://extensions` and enable **Developer mode**.
2. Choose **Load unpacked** and select the `extension` folder.
3. Start Pookye DM. Browser downloads are handed over, and right-clicking a link
   offers *Download with Pookye DM*.

The popup has one switch, *Send downloads to Pookye*. Off means the browser keeps its
downloads; the right-click entry still works.

The extension talks to the app on `127.0.0.1:19330`, falling back to `19331`/`19332`
if that port is taken.

## Local API

Loopback only, JSON, for browser extensions and programs on this PC. A request that
comes from a web page, or that names a host other than `127.0.0.1` or `localhost`, is
refused with `403`:

| Method | Path | Body | Answer |
| --- | --- | --- | --- |
| `GET` | `/ping` | — | `{ "app": "pookye", "api": 1, "version": "0.1.0-alpha.2", "name": "Pookye Download Manager" }` |
| `POST` | `/add` | `{ "url": "...", "fileName": "optional.bin" }` | `{ "ok": true, "queued": true }` |
| `GET` | `/jobs` | — | `{ "app": "pookye", "api": 1, "averageSpeedBps": 0, "active": 0, "queued": 0, "jobs": [ ... ] }` |
| `POST` | `/show` | — | `{ "ok": true }`, and the window comes to the front |

Each job carries `id`, `url`, `fileName`, `category`, `status`, `totalBytes`,
`bytesDownloaded`, `speedBps`, `perNetwork`, `networks`, `connections`, `folder`
and `error`. `connections` is `perNetwork` times the number of networks, and each
entry of `networks` names the adapter carrying it (for example
`Ethernet · 192.168.1.74`, or `Default route` when none was chosen).

The browser extension sends `POST /add` with a JSON body carrying `url` and an
optional `fileName`; any other client can do the same. Read endpoints are easy to
try from a shell:

```bash
curl -s http://127.0.0.1:19330/ping
curl -s http://127.0.0.1:19330/jobs
```

## Brand palette

Sampled from the logo and weighted 60 / 30 / 10 across the UI:

| Role | Colour |
| --- | --- |
| Window background (60%) | `#0A0A0B` |
| Card / panel surface | `#141416` |
| Raised control / tile | `#1D1C1E` |
| Input well | `#0E0D0F` |
| Deep bronze, secondary buttons and selections (30%) | `#6B5533` |
| Selected row / quiet fill | `#2B2318` |
| Champagne gold, primary action and live figures (10%) | `#D9B473` |
| Hairline | `#2D2A24` |
| Primary text | `#F6F2E8` |
| Secondary text | `#C4B9A4` |
| Labels, hints | `#958B78` |
| Networks, in the order of the adapters | `#D9B473` `#8AA8C4` `#72B3A0` `#B58BA6` `#A3B06A` `#BC8560` |

## Project layout

Every screen, widget and piece of state lives in its own small module, so a change
or a fix touches one file instead of a thousand-line one:

```
src/main.rs                 entry point: declares the modules and opens the window
src/app.rs                  App state: settings, manager, selection, shortcuts, frame loop
src/netstat.rs              whole-PC throughput from the Windows interface counters

src/ui/brand.rs             palette, flat surfaces, fonts, backdrop, logo texture
src/ui/dialog.rs            New download sheet and link probing
src/ui/quick.rs             the New download paste card
src/ui/pages/mod.rs         page dispatch
src/ui/pages/downloads.rs   paste bar, filters, batch actions, rows
src/ui/pages/speed.rs       system-wide limit and per-download share
src/ui/pages/networks.rs    per-network contribution and per-connection ranges
src/ui/pages/schedule.rs    weekly window and the waiting queue
src/ui/pages/settings.rs    folder, segments, concurrency, slow mode
src/ui/pages/about.rs       version, licence, lineage

src/ui/widgets/surfaces.rs  cards, tiles, headings, metrics, rules
src/ui/widgets/controls.rs  buttons, chips, round check
src/ui/widgets/bars.rs      progress bars and per-stream tracks
src/ui/widgets/icons.rs     line icons
src/ui/widgets/navigation.rs  sidebar rows and the toggle switch
src/ui/widgets/rows.rs      the download row
src/ui/widgets/files.rs     host names, reveal in folder, open a file

src/ui/shell/titlebar.rs    custom title bar, drag region, window controls
src/ui/shell/sidebar.rs     new download, filters, pages, slow-mode switch
src/ui/shell/status_bar.rs  speed, totals, folder, bridge port
src/ui/shell/toast.rs       transient notices
src/ui/shell/resize.rs      resize edges for the frameless window

src/engine/adapters.rs      the machine's adapters, for per-network binding
src/engine/mod.rs           shared types, formatting, rate limiter
src/engine/download.rs      probe, range workers, supervisor
src/engine/share.rs         which range a stream takes next, and how ranges are split
src/engine/resume.rs        the unfinished queue on disk: byte maps and offsets
src/notify.rs               the card shown above the tray when a job ends
src/taskbar.rs              the batch's progress on the taskbar button
src/winmsg.rs               the one Win32 message-pump declaration both share
src/engine/manager.rs       jobs, queue and the manager
src/api.rs                  loopback JSON API (ping / add / confirm / jobs / show)
src/single.rs               one copy at a time: a second one brings the first forward
src/store.rs                settings and history persistence
src/actions.rs              row and batch actions applied after drawing
build.rs                    icon, name and version in the Windows program file

assets/logo.svg             vector brand mark, traced from the original artwork
assets/mark.png             embedded mark, used by the app and the README
assets/fonts/               Inter 400/500/600 with its fixed-width figures as the default, embedded into the binary
extension/                  Manifest V3 browser handoff extension
installer/pookye.iss        the installer (Inno Setup)
.github/workflows/build.yml tests, installer and portable copy on real Windows
Run Pookye DM.cmd           double-click launcher for Windows
```

Rust compiles the whole crate as one unit, so a syntax error still fails the
build — but each module has one job and a small surface, so a broken page, widget
or shell piece is a one-file fix rather than a hunt through a monolith.

## Lineage

The download-manager model here — parallel byte ranges, a queue with a concurrency
limit, browser interception and per-connection telemetry — follows
[QDM · PBhadoo/QDM](https://github.com/PBhadoo/QDM), which is MIT licensed. Pookye DM
is an independent Rust implementation: the engine, UI, local API and extension were
written from scratch for this project, with the logo's palette as the visual identity.

## Acknowledgements

The interface was polished with [unslop](https://heydamir.design/unslop) by Damir
Sokolovsky ([@heydamir](https://x.com/heydamir)), licensed under
[CC BY 4.0](https://creativecommons.org/licenses/by/4.0/).

## Videos

Paste a YouTube, Vimeo, Dailymotion, TikTok, X/Twitter, Reddit, Twitch, TED, Bilibili
or archive.org page like any other link, or send it from the browser extension. The
video window reads the page with `yt-dlp` and shows what there is:

- **Video** in one of the page's qualities, or **Audio only** as MP3 or M4A. The arrow
  keys move the choice, Enter starts the download.
- **Only download a part**: two times, `mm:ss` or `h:mm:ss`, or the two handles below.
- **Subtitles**, inside the video or as a separate file, when the page has any.
- **Playlist**: a link to a list ticks every video, a link to one video of a list ticks
  only that one. One quality counts for all of them; a video that doesn't have it gets
  the next one below. A part and subtitles are for a single video.

The result is a fast-start `.mp4`, finished with `ffmpeg`. Each tool is looked for in the app's own folder,
`%LOCALAPPDATA%\PookyeDM\tools`, then in `tools` beside the executable, then on `PATH`.
The two don't have to be in the same place.

The app installs them itself into its own folder: `yt-dlp` from its GitHub releases and
`ffmpeg` from yt-dlp's builds. Each download is checked against its published SHA-256
fingerprint and started once before it is used. Copies you already have in the places
above are used as they are.

## Torrents

[aria2](https://aria2.github.io) does the work, as a separate program with one process per
torrent. The app installs it on first use, checked against a fixed SHA-256 fingerprint.

- While a torrent runs, pieces are shared with others, at most 1 MB a second, or a quarter
  of the speed limit when one is set.
- Everything arrives in a hidden work folder, `.pookye-torrent-…`, in the download folder,
  and gets its name when it is complete. No existing file is replaced.
- A torrent whose file names Windows doesn't allow, or that point outside its folder, is
  refused. So are torrents of the newer kind only (version 2).
- Torrents don't start while a proxy is on: they can't go through it, and going around it
  would show your address.
- With networks chosen, a torrent uses only those, and stops when they are gone. The names
  of its trackers are still looked up by Windows, over whichever network it prefers.
- Windows may ask once whether aria2 may use the network. Without that it still downloads,
  but fewer people can reach you.

## Limitations (alpha)

- Pausing is honoured between 64 KiB reads, so it is not instantaneous mid-chunk.
- On a site without resume support a paused download still takes about 128 KB
  a second to keep its connection, and a small file can finish that way. If the
  app closes or the site ends the connection, the download starts over from zero.
- Interrupted downloads resume after a restart from the bytes already on disk. A
  resumed job starts again from zero when the server no longer offers ranges, when
  the file's size has changed, or when the partial file has gone from its folder;
  a download of unknown size cannot be resumed at all. Videos have no byte map, so one
  that was running starts over. The queue is written every
  two seconds, so a hard kill can lose up to that much progress. `queue.json` is
  stored in plain text in the same folder as the settings, including the cookies a
  browser handoff passed along for a signed-in download.
- Downloads bind to the networks the picker offers, so a tether or second NIC can
  carry its own streams while its route exists. There is no TUN adapter and no
  System-wide mode: traffic from other apps stays on the default route, and an
  adapter with no route to the server adds nothing: the others fetch its share.
- The whole-PC figures are read every half second, so a burst shorter than that can
  average away. They sum the adapters that still have a route; a virtual adapter is
  used only while no hardware adapter is moving traffic, which keeps a VPN tunnel's
  traffic from being counted a second time on the adapter carrying it.
- The automatic proxy mode that tests free proxies against a direct connection is not
  implemented; the proxy is used whenever it is switched on and valid.
- Video pages need `yt-dlp` and `ffmpeg` (see [Videos](#videos)). Without them the video
  window offers to install them.
  Each video downloads over one network (no parallel streams), as in the original.
  Pausing a video stops it; resuming fetches that page again from the start.
- Close to the tray keeps only the notification-area icon: the window is moved
  off-screen rather than destroyed, so downloads and the browser bridge keep running.
  Left-click the icon to bring the window back; right-click for *Open Pookye DM* and
  *Quit Pookye DM*. With the setting off, closing quits as before.
- The notification card only appears while the window is closed to the tray; with the
  window open, a finished download is announced by the in-app notice. The card and
  the taskbar progress are Windows-only, and the taskbar bar is drawn by Windows, so
  it takes the system accent colour rather than the brand gold.
- The window draws its own chrome: the native caption and resize frame are removed
  from the window handle, because Windows otherwise lays the drawn surface out inside
  that frame and shifts it. All four sides and corners are resized by the app itself
  (minimum 880×540), while the rest of the title bar still drags the window, and
  the maximize button fills the monitor's work area.
- No licence/account UI and no System-wide mode: the interface and the engine cover the
  manager itself, not the commercial shell around it.
- The extension is unpacked only; it is not published to the Chrome Web Store.

## License

MIT — see [LICENSE](LICENSE). See [CHANGELOG.md](CHANGELOG.md) for release history.
