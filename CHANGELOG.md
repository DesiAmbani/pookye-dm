# Changelog

All notable changes to Pookye Download Manager are recorded here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the
project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

### Added

- **Past downloads are rows**: they stay under the list after a restart, with size, date
  and Open, Show in folder, Download again and Remove from list. A file that was moved or
  deleted says so. Cookies are never kept with them.
- **Pause on every site**: when a site can't continue from the middle, pausing keeps its
  connection open and reads only a trickle, about 128 KB a second, so resuming carries on from the same byte.
  This lasts while the app is open and the site keeps the connection.
- **One copy at a time**: opening the app again brings the running window to the front,
  also when it is minimised or closed to the tray.
- **An installer**: Pookye DM installs for one person, without administrator rights, with
  a Start menu entry and an uninstaller that keeps the settings unless told otherwise.
  There is a portable copy too.
- The program file carries the app's icon, name and version.
- **Torrents**: a pasted magnet link, or a `.torrent` file that is dropped, opened or
  downloaded, opens a window with the files in it to tick. The download then has the same
  queue, limits, pause and restart as any other. Pieces are shared with others only while
  it runs, at most 1 MB a second. It uses aria2, which the app installs. Torrents don't
  start while a proxy is on, because they can't go through it.
- A switch in the settings opens magnet links and torrent files from Windows and the
  browser in Pookye, and the extension's right-click entry works on magnet links.
- **Updates**: once a day the app asks GitHub for a newer version, and says so in the bar
  at the bottom. The About page downloads it, checks its fingerprint and installs it when
  you say so. A portable copy opens the download page. The check can be turned off.
- **Converting files, offline**: video, sound, pictures, PDFs, ebooks and text into other
  common formats, with **Convert** on a finished download or on a page of its own for any
  file. The original is never changed and no existing file is replaced.
- **A window for videos**: a video link, pasted or sent by the browser extension, opens a
  window with the picture, title and qualities of the page. It has audio only, a part
  between two times, subtitles, and a playlist to tick. Missing tools are offered for
  installing there.
- **More from a video page**: a video can be saved at a chosen height, as MP3 or M4A, as
  only a part of it, and with subtitles inside it or in a file beside it. Playlists are
  read too, up to 500 videos. The proxy setting and the speed limit count for videos too.
- **A colour per network**: the Networks page shows each network in its own colour, the
  same for every download.
- **Tools** in the settings lists yt-dlp, ffmpeg, Deno and MuPDF with their versions, and
  installs or updates each one.
- **Browse** in the settings chooses the download folder.
- The browser extension has a switch, **Send downloads to Pookye**. Off means the browser
  keeps its downloads; the right-click entry still works.

### Changed

- The app opens without a console window behind it.
- Streams share the work. One that runs out takes over part of the slowest remaining
  range, sized by the speed of both, so a slow network no longer holds up a fast one.
- A stream that fails gives its range back for the others to finish. The download fails
  only when every stream has given up, so a dead network, or a site that allows only a
  few connections, no longer ends it.
- A range whose site stays silent for a few seconds goes to another stream, and a
  silent connection to a site with resume support is dropped after 30 seconds, not 120.
- A video link sent by the browser extension brings the app forward and asks what to
  download, instead of queueing the site's default quality.
- The strip under a download draws each piece at its true place and length in the file.
  The Networks page counts and lists only the pieces still being fetched.
- The Downloads page has one gold button, every row's buttons are in the same column, and
  the large speed is Pookye's own, with the whole PC's beside it.
- The strip under a download draws each piece in the colour of the network that fetched
  it, with a legend when more than one took part. The sidebar's dots use the same colours.
- New download, the time left and slow mode stay in place while the sidebar scrolls.
- Hints in empty fields are dimmer than typed text, labels are easier to read, and figures
  have a fixed width so they line up.
- The settings are grouped, and those that did nothing are gone. Older settings files
  still load.
- The extension's popup and icons have the app's black and gold.
- `yt-dlp` and `ffmpeg` are looked for one by one, so they can be in different places: the
  app's own folder (`%LOCALAPPDATA%\PookyeDM\tools`), then `tools` beside the app, then
  `PATH`. Loose copies beside the app or in the folder it was started from are no longer
  used.
- The app installs `yt-dlp` and `ffmpeg` itself and checks each download's fingerprint
  before using it. The launcher no longer fetches them, and `scripts/fetch-tools.ps1`,
  which checked nothing, is gone.
- Videos are fetched eight pieces at a time, and your own yt-dlp settings file no longer
  changes what the app downloads.
- Building from source needs Rust 1.88 or newer, which the libraries already required.

### Fixed

- When a site never says how long a file is, one part of it is no longer taken for all of
  it, and an empty file no longer fails.
- A download that has finished no longer comes back as unfinished after the app is killed.
- Reasons for a failed download are in plain words, and long ones stay inside the row.
- The progress of a video counts its picture and sound as one, so it no longer stands
  still for the sound. Common reasons for a failure, such as a private video or one that
  needs signing in, are given in plain words.
- Two videos started in the same second no longer share a working folder, where one could
  delete the other's file. A video that was stopped while being finished no longer
  appears in the folder after all.
- Figures on the Networks page no longer lie on the bars, long names stay inside the
  window, and a finished download shows no speed.
- When a connection breaks on a site without resume support, the rest of the file is no
  longer written in the wrong place. The download starts over from zero, and fails with
  a reason if the connection keeps breaking. A site that gives no size and ends the
  connection early as if it were done still can't be told from one that finished.
- Every answer is checked against the byte it was asked for before anything is written.
  When the size is known, a whole file that doesn't announce that same size is refused
  too, so an error page can't end up inside a download.
- Stopping a download while it waits for the site no longer lets it change a newer file
  of the same name. The same goes for one restored after a restart.
- A site that says it supports ranges but ignores them is downloaded over one stream.
- A stream no longer reads past the end of its own range when a site sends more than it
  was asked for.
- A link with a stray `%` in its file name, such as `100%aé.zip`, no longer closes the
  app. A `%` that is not followed by two hex digits is kept as it is.
- Clicking the tray icon while the window is open no longer moves the window to the
  top left corner.
- Opening the app while the last copy is still closing starts it, instead of asking the
  closing one for its window.
- The browser keeps a download when the app doesn't answer the extension within 5 seconds.
- **Show in folder** selects files whose name or folder has a comma or a space in it.
- A piece that is split no longer slides backwards in the strip under a download or on
  the Networks page.

### Security

- Web pages can no longer read the download list or add downloads through the local API.
  Only browser extensions and programs on this PC are answered.
- A web page can no longer close the app by sending the local API a request that declares
  a huge body.
- Opening a download no longer goes through the command prompt, where a site could hide a
  command in the file's name.
- Finished downloads carry the mark Windows gives files from the internet, so it asks
  before running a downloaded program. Only NTFS drives keep the mark.
- File names no longer end in a dot or space, which Windows drops, and a name Windows
  keeps for a device, such as `NUL.txt`, gets a `_` in front.

## [0.1.0-alpha.2] — 2026-11-22

Visual release: a frameless liquid-glass interface and a brand mark traced from the
original artwork. Source-only, like the first alpha.

### Added

- **Frameless window** with a custom title bar, drag region, window controls and resize
  edges, so the app no longer looks like a default OS window.
- **Liquid-glass surfaces**: every panel, card, control and dialog is a translucent sheet
  with a hairline and soft shadow over one painted gradient backdrop. Rounded corners
  throughout, from pills to the 22 px window sheet.
- **Motion**: hover, selection, chip and progress states ease between values instead of
  snapping, page changes cross-fade, the dialog slides and dims the window behind it,
  and toasts fade out.
- **Bundled typography**: Inter 400/500/600 is embedded, giving real weight contrast in
  headings, buttons and labels.
- **New brand assets**: `assets/logo.svg` is now traced from the original artwork, and
  `assets/mark.png` is embedded for the window mark and empty states.
- **Reference-style shell**: the sidebar now carries All/Active/Finished/Failed filters
  with live counts, Settings, Schedule, Speed, Networks and About, plus a live speed
  readout, queue progress and a slow-mode switch, mirroring the reference application's
  layout while keeping the maroon glass styling.
- **Weekly schedule**: downloads only start inside a chosen time window on the chosen
  days; anything else waits in the queue until the window opens. Local time is used.
- **Browser hand-off tokens**: `/add` now returns a token and holds browser hand-offs
  until `/confirm`, and cookies, referer and user-agent captured by the extension are
  replayed with the probe and every range request.

### Changed

- The interface uses a deep-maroon backdrop with two soft accent lights; sheets are kept
  very thin so stacked surfaces don't bleach the backdrop.
- Settings mirror the reference schema — slow mode, weekly schedule, proxy and
  system-wide toggles — and are still stored in `%APPDATA%\PookyeDM\settings.json`.
- The New download dialog is an in-window sheet instead of a separate decorated window.
- Version is now `0.1.0-alpha.2`.

## [0.1.0-alpha.1] — 2026-11-22

First alpha release. Source-only: build with `cargo build --release`.

### Added

- **Sidebar-driven interface** with Downloads, Speed, Networks, Schedule, Settings and
  About pages, built from the logo's maroon-and-crimson palette.
- **Download queue** with a configurable concurrency limit (1–10). New downloads wait
  as *Queued* and start automatically when a slot frees up.
- **System-wide speed limit** shared by every stream of every download, with
  Unlimited/1/5/10/50 MB/s presets and a KB/s slider.
- **New download dialog** with link preflight: size, suggested file name, media type
  and `Range` support, plus editable name, folder and stream count.
- **Category filters** (Videos, Music, Documents, Programs, Archives, Other) and
  instant search across file names and URLs.
- **Multi-select batch actions**: pause, resume and remove selected downloads, plus
  pause all, resume all and clear finished.
- **Per-download actions**: pause, resume, stop, try again, open file, show in folder,
  copy link, remove, and delete the partial file.
- **Networks page** showing what each connection carries: its byte range, bytes done
  and a per-stream completion bar.
- **Schedule page** listing waiting downloads with *Start now*.
- **Clipboard watch**: copied links are offered in the paste bar.
- **Settings persistence** for folder, segments per download, concurrency, speed limit,
  clipboard watch and the last 40 completed downloads.
- **Loopback API** (`/ping`, `/add`, `/jobs`) reporting queue and per-job telemetry, with
  CORS for the bundled Manifest V3 extension.

### Changed

- Renamed and rebranded the project as **Pookye Download Manager (PDM)** throughout the
  app, extension, settings folder (`%APPDATA%\PookyeDM`) and documentation.
- Reworked the engine into a manager that owns the queue, the rate limiter and job
  lifecycle instead of starting every download immediately.
- Split the UI into modules (`pages`, `dialog`, `widgets`, `actions`) so each part is
  independently readable.
- `/add` now answers `{ "ok": true, "queued": true }`; job ids come from `/jobs`.
- Version is now `0.1.0-alpha.1`.

### Fixed

- Settings from earlier builds load unchanged: new fields have defaults.
- Retrying a failed download resets its progress and reuses the chosen file name.
- A paused download that never started returns to the queue on resume instead of
  pretending to run.
- Per-stream bars and speed sampling no longer flicker when a job moves to *Queued*.

### Removed

- Historical references to the previous brand from the application and README; the
  repository now documents only Pookye DM and its QDM lineage.

### Known limitations

- Pause takes effect between 64 KiB reads.
- Partial progress is not persisted across app restarts.
- No video-site support (yt-dlp/HLS), tray icon, desktop notifications or auto-updater.
- No prebuilt binaries in this alpha.
