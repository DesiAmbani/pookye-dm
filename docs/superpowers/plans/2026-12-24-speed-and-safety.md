# Speed and Safety Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make downloads as fast as the networks allow and never report a damaged file as complete, and close the crash, privacy and second-copy bugs.

**Architecture:** Workers stop owning one range for life. They claim ranges from the job's shared list, take over part of the slowest one when idle, and put a range back when a request fails. Every response is checked against the byte it was asked for before anything is written. The local API checks who is asking once, before any endpoint.

**Tech Stack:** Rust 2021, reqwest 0.12 (blocking), tiny_http, eframe/egui 0.31, hand-declared Win32 calls.

**Spec:** `docs/superpowers/specs/2026-12-24-speed-and-safety-design.md`

## Global Constraints

- No new dependency. Win32 calls are declared by hand, as in `src/tray.rs` and `src/winmsg.rs`.
- Rust edition 2021, `rust-version = "1.75"`: use no newer standard library or language features.
- `queue.json` keeps its format (`VERSION = 1`, inclusive `start`/`end`, `done`, `network`, `unbounded`). Files written by the current version still load.
- Every ranged request keeps sending a `Range` header (reqwest would otherwise ask for gzip).
- The release build uses `panic = "abort"`: any panic closes the app. No `unwrap`/`expect`/slicing on data from a site, a file or a request outside tests.
- Code style: follow the file you are in. Comments say why, in one line where possible. A shortcut with a known limit is marked `shortcut: <the limit>, <when to upgrade>`.
- Interface text is plain, sentence case, no exclamation marks.
- Smallest change that fully works. No options, settings or abstractions beyond this plan.
- Do not touch `docs/`, version numbers, or anything not listed in the task.
- Tests: `cargo test`. Windows check: `cargo check --target x86_64-pc-windows-gnu` must finish with 0 warnings (the baseline is 0). Both use `CARGO_TARGET_DIR=/tmp/claude-0/s/333192625702/scratchpad/target`.
- A test finishes in under 5 seconds unless the task gives another number. Tests bind port 0 on loopback, except where the task says otherwise, and clean up their files.
- Commit messages follow the history: one plain sentence in the imperative, ending with the two attribution lines given in the dispatch.
- README and CHANGELOG lines named in a task are part of that task. CHANGELOG entries go under a `## [Unreleased]` heading above the newest version.

## Review Focus

1. **A slow-mode or speed-limited download with many streams:** waiting for the limiter must not look like a stalled connection, or idle workers would split ranges forever. (Task 3)
2. **A site that answers with the wrong bytes** (a partial answer starting elsewhere, or a different total size): never written to the file. (Task 2)
3. **Stopping a download while it is paused on a held connection:** it ends within 1 second and leaves no thread writing. (Task 2)
4. **A site that allows two connections and refuses the other six with 429 or 503:** the download still completes. (Task 3)
5. **Opening the app again while the window is visible, minimised or in the tray:** it comes forward where it was, not moved to a corner. (Task 6)

---

### Task 1: Tests that run outside Windows, and links that cannot crash the app

**Files:**
- Modify: `Cargo.toml`, `src/tray.rs` (the `#[cfg(not(windows))] impl AppWindow`), `src/engine/download.rs` (`percent_decode`), `README.md`, `CHANGELOG.md`
- Create: `Cargo.lock` (generated, committed: this is an app)

**Interfaces:**
- Produces: `cargo test` builds and passes on Linux. `percent_decode(&str) -> String` never panics.

- [ ] **Step 1: Make the crate build on Linux.** Add `eframe` with feature `x11` under `[target.'cfg(target_os = "linux")'.dependencies]` (same version, `default-features = false`). Add `pub fn raise(&self) {}` to the non-Windows `AppWindow`.
- [ ] **Step 2: Run `cargo test`.** Expected: 16 existing tests pass.
- [ ] **Step 3: Write the failing test** in `src/engine/download.rs`:

```rust
#[test]
fn odd_percent_signs_are_kept_as_they_are() {
    assert_eq!(name_from_url("http://h/100%aé.zip").as_deref(), Some("100%aé.zip"));
    assert_eq!(name_from_url("http://h/50%").as_deref(), Some("50%"));
    assert_eq!(name_from_url("http://h/a%+5b").as_deref(), Some("a%+5b"));
    assert_eq!(name_from_url("http://h/caf%C3%A9%20menu.pdf").as_deref(), Some("café menu.pdf"));
}
```

- [ ] **Step 4: Run it.** Expected: panic, "end byte index … is not a char boundary".
- [ ] **Step 5: Decode from bytes, not from a slice of the string.** Both characters after `%` must be ASCII hex digits, otherwise the `%` is kept.
- [ ] **Step 6: Run all tests and the Windows check.** Expected: 17 pass, 0 Windows warnings.
- [ ] **Step 7: README** ("Build from source"): one line saying it also builds on Linux for running the tests, and that Windows is the supported system. **CHANGELOG**, Fixed: the crash.
- [ ] **Step 8: Commit.**

---

### Task 2: Right bytes or none, and pause on sites that cannot resume

**Files:**
- Create: `src/engine/testsite.rs` (`#[cfg(test)]` only)
- Modify: `src/engine/mod.rs`, `src/engine/download.rs`, `README.md`, `CHANGELOG.md`

**Interfaces:**
- Consumes: `Progress`, `Segment`, `Limiter`, `supervisor(...)` as they are today.
- Produces, for Task 3:

```rust
// src/engine/testsite.rs
pub(crate) struct Ask { pub peer: Ipv4Addr, pub range: Option<(u64, Option<u64>)>, pub hit: usize }
pub(crate) enum Reply { Part, Whole, WholeCut(u64), PartFrom(u64), Refuse(u16) }
pub(crate) struct Site { pub url: String, pub hits: Arc<AtomicUsize>, pub sent: Arc<AtomicU64> }
/// `rate` is bytes per second for one peer address, shared by all its connections.
pub(crate) fn site(data: Vec<u8>, rate: fn(Ipv4Addr) -> f64,
    reply: impl Fn(&Ask) -> Reply + Send + Sync + 'static) -> Site;
/// `len` bytes with no repeating 64 KiB block, so a misplaced block is caught.
pub(crate) fn sample(len: usize) -> Vec<u8>;

// src/engine/download.rs
enum Answer { Here, FromZero, Wrong }
fn judge(status: u16, content_range: Option<&str>, pos: u64, total: u64, ranges: bool) -> Answer;
```

  `hit` counts requests from 0, the probe included. `WholeCut(n)` announces the full length and closes after `n` bytes. `PartFrom(n)` answers 206 but starts at byte `n`. The site serves one thread per connection and supports keep-alive.

**Rules for `judge`:**

| Answer from the site | Result |
| --- | --- |
| 206, `Content-Range` starts at `pos`, its total is `*`, unknown to us (`total == 0`) or equal to `total` | `Here` |
| 206 with a missing or unreadable `Content-Range` | `Here` only when `pos == 0` |
| 206 otherwise | `Wrong` |
| 200 and `pos == 0` | `Here` |
| 200, `pos > 0`, `ranges` is false | `FromZero` |
| 200, `pos > 0`, `ranges` is true | `Wrong` |
| anything else | `Wrong` |

- [ ] **Step 1: Write `testsite.rs`** and the failing tests in `download.rs`. Each compares the finished file with the source bytes.

  - `judge_accepts_only_the_byte_it_asked_for`: one assertion per table row.
  - `a_dropped_connection_starts_over_instead_of_corrupting`: `Whole` for the probe, `WholeCut(100_000)` for hit 1, then `Whole`; 200 000 bytes. The file is right, `bytes() == total()`, no error.
  - `a_site_that_always_drops_fails_with_a_reason`: always `WholeCut(50_000)`. Ends with an error in `outcome` in under 5 seconds.
  - `a_range_header_that_is_ignored_means_one_stream`: `Whole` for every request, with `Accept-Ranges: bytes` announced; 8 streams asked for, 4 MiB. The file is right.
  - `bytes_from_the_wrong_place_are_never_written`: `Part` for the probe, then `PartFrom(0)` for any range that does not start at 0. Ends with an error, not a finished file.
  - `pausing_holds_the_connection_and_resumes_on_it`: `Whole`, 24 MiB at 8 MB/s. Pause after 2 MiB have landed, wait 1 second, note `sent`, wait 2 seconds: `sent` has grown and `bytes() < total()`. Resume: the file is right and `hits == 2` (the probe and one download). May take 8 seconds.
  - `stopping_a_held_download_ends_at_once`: the same, but `cancel` while paused: `finished` is set within 1 second.

- [ ] **Step 2: Run them.** Expected: the drop, ignored-range, wrong-place and pause tests fail.
- [ ] **Step 3: Implement.**
  - `probe_with`: a 200 answer to the one-byte range request means `ranges: false`, whatever `Accept-Ranges` says.
  - `worker`: `judge` every successful response before opening the file. `FromZero` uses the response in hand: set `done` to 0, subtract those bytes from `progress.bytes`, write from byte 0. It counts as a failure, and progress does not reset the count when `ranges` is false, so a site that always drops ends after `MAX_RETRIES`.
  - `Wrong` with a success status reports: `The site stopped sending the right part of the file. Try again.`
  - Pausing: when `progress.ranges` is false, stay in the read loop with the response open, and read one `CHUNK` every `HOLD_EVERY` until resumed or cancelled. When it is true, drop the connection as today.
  - Constants in `mod.rs`: `HOLD_EVERY` = 3 s, and `RETRY_STEP` = 400 ms replacing the repeated literal. Under `cfg(test)` they are 200 ms and 20 ms. Comment on `HOLD_EVERY`: sites commonly hang up after 60 silent seconds, and a full receive buffer only reopens after several blocks.
- [ ] **Step 4: Run all tests and the Windows check.** Expected: all pass, 0 warnings.
- [ ] **Step 5: README:** in Features ("Pause and resume", "Automatic retry") and Limitations, say how pausing works on a site without resume support, that it lasts while the app is open and the site keeps the connection, and that it otherwise starts over. **CHANGELOG:** Added and Fixed lines.
- [ ] **Step 6: Commit.**

---

### Task 3: Share the work between connections

**Files:**
- Create: `src/engine/share.rs`
- Modify: `src/engine/mod.rs`, `src/engine/download.rs`, `src/engine/manager.rs` (`restore_job`, `network_bytes`), `README.md`, `CHANGELOG.md`

**Interfaces:**
- Consumes: everything Task 2 produces.
- Produces:

```rust
// src/engine/mod.rs
pub struct Segment {
    pub start: u64,
    /// Bytes in the range. It shrinks when another worker takes over the rest.
    pub length: AtomicU64,          // u64::MAX for an unbounded range
    pub done: AtomicU64,
    pub unbounded: bool,
    pub network: AtomicUsize,
    /// Held while bytes are written and while the range is split, so the two never overlap.
    pub(crate) edge: Mutex<()>,
    pub(crate) busy: AtomicBool,
    /// Bytes per second lately; 0 while unknown.
    pub(crate) rate: AtomicU64,
    /// When the worker began waiting for the site, in ms since the job began; 0 when it is not waiting.
    pub(crate) waiting: AtomicU64,
}
impl Segment {
    pub(crate) fn from_plan(plan: &SegmentPlan) -> Self;
    pub fn length(&self) -> u64;
    pub(crate) fn left(&self) -> u64;   // length - done, saturating
}

// src/engine/share.rs
pub(crate) enum Claim { Work(Arc<Segment>), Wait, Done }
pub(crate) struct Asker { pub network: usize, pub rate: u64, pub may_split: bool }
pub(crate) fn claim(segments: &mut Vec<Arc<Segment>>, asker: &Asker, now_ms: u64) -> Claim;
```

  `Progress::plans()` and `SegmentPlan` keep their inclusive `start`/`end`, and `plans()` leaves out ranges of length 0. `Progress::snapshot_segments()` keeps its tuple type and returns ranges in file order.

**Rules for `claim`,** in order. `busy` is set on whatever is returned as `Work`.

1. Every range has `left() == 0`: `Done`.
2. A range that is not busy and has bytes left: prefer one of the asker's network. If it belongs to another network, `may_split` is true and `done > 0`, end it where it stands and return a new range for the rest under the asker's network. Otherwise return it as it is, moved to the asker's network.
3. `may_split` false, or the asker's last request failed: `Wait`. (The worker passes `may_split: progress.ranges && failures == 0`; rule 2 uses `progress.ranges` alone, so pass what each rule needs. Adding a field to `Asker` is fine.)
4. Of the busy, bounded ranges with bytes left, take the one with the longest time left (`left / rate`, unknown rate counts as the asker's own, stalled counts as longest).
   - Stalled means `waiting != 0` and `now_ms - waiting > 3000`: take everything after `done`.
   - Otherwise skip it when `left < 128 KiB` or when it would end by itself within 0.5 s. Keep `left * rate / (rate + asker.rate)` with the current worker, so both parts end together. An unknown rate on either side means half.
   - Take its `edge` with `try_lock`. If it is held, `Wait`: the interface reads this list and must not sit behind a disk write.
   - A range left with length 0 is removed from the list.
5. Nothing worth taking: `Wait`.

**Rules for the workers:**

- Workers per job: `max(networks, min(streams per network × networks, left / MIN_SEGMENT))`, and 1 per network when `ranges` is false. Worker `i` uses network `i % networks`.
- Loop: stop on cancel or on a fatal error, wait while paused, then `claim`. `Wait` sleeps 100 ms.
- Before each write, lock `edge` and cut the block to what the range still holds; update `done` before unlocking. If nothing is left, drop the response and claim again.
- Set `waiting` just before sending a request or reading, and clear it right after, so time spent in the limiter, on disk or paused never counts as a stall.
- Update `rate` about every 500 ms from bytes landed, limiter time included. The worker carries its last rate into the next claim.
- A failed request clears `busy`, waits `RETRY_STEP × failures`, then claims again. Bytes landing reset the count (except as Task 2 says when `ranges` is false). Past `MAX_RETRIES` the worker leaves and remembers its last message.
- Not being able to open, seek or write the file is fatal for the whole job.
- The supervisor ends when every range is complete, when all workers have left (error: the last remembered message), on a fatal error, or on cancel. It does not wait for a worker still stuck in a request.
- A stuck request is dropped after 30 s when `ranges` is true. It stays 120 s when false, since such sites may be preparing the file.
- An old `queue.json` or one with taken-over pieces resumes with the worker count above, not one worker per saved range.

- [ ] **Step 1: Write the failing tests for `claim`** in `share.rs`, with hand-made segments:
  - `everything_done_ends_the_worker`
  - `a_free_range_goes_to_its_own_network_first`
  - `a_free_range_of_another_network_is_split_where_it_stands`: start 0, length 1000, done 400 on network 0, asker on 1. The list holds (0, 400, done 400, net 0) and (400, 600, done 0, net 1).
  - `the_range_with_the_longest_wait_is_shared_by_speed`: left 1 100 000, rate 100 000, asker rate 1 000 000. The worker keeps 100 000, the new range holds 1 000 000 and starts right after it.
  - `a_range_about_to_end_is_left_alone`: left 400 000 at 1 000 000 per second gives `Wait`.
  - `a_stalled_range_is_taken_whole`: `waiting` 5 seconds ago, `done == 0`. The old range is gone from the list, the new one covers all of it.
  - `a_failed_worker_only_takes_free_ranges`
  - `shared_ranges_always_tile_the_file`: 10 000 claims with a small fixed-seed generator written in the test, random `done`, rates and askers. After each one, the ranges sorted by start cover the file with no gap and no overlap.
- [ ] **Step 2: Write the failing engine tests** in `download.rs`, using `testsite`. Peers are 127.0.0.1 and 127.0.0.2:
  - `a_slow_network_never_holds_up_a_fast_one`: 24 MiB, 4 streams per network, 8 MB/s and 0.8 MB/s. Combined time is at most the fast one alone plus 1 second, and both files are right. May take 12 seconds.
  - `a_dead_network_does_not_fail_the_download`: every request from 127.0.0.2 gets `Refuse(503)`.
  - `a_site_that_allows_two_connections_still_finishes`: `Refuse(429)` when two downloads are already being served, 8 streams asked for.
  - `all_connections_refused_gives_a_reason`: `Refuse(403)` after the probe. The error names HTTP 403.
  - `a_speed_limit_does_not_shred_the_file`: 3 MiB, 16 streams, limiter at 1 MB/s. The file is right, it takes at least 2.5 seconds, and there are at most 32 ranges at the end.
  - `pausing_a_shared_download_keeps_every_byte`: two networks, paused halfway for 500 ms, resumed. The file is right.
  - `a_shared_download_continues_after_a_restart`: cancel halfway, build a `ResumePlan` from `progress.plans()`, run again with it. The file is right, and the second run fetched less than the whole file.
- [ ] **Step 3: Run them.** Expected: `share.rs` does not compile yet; the slow-network, dead-network and two-connection tests fail.
- [ ] **Step 4: Implement `Segment`, `share.rs`, the worker and the supervisor.** `restore_job` and the supervisor build ranges with `Segment::from_plan`.
- [ ] **Step 5: Add to the existing test in `resume.rs`,** or beside it: a literal `queue.json` text in today's format, with two ranges on two networks, loads into the same plans.
- [ ] **Step 6: Run all tests three times, and the Windows check.** Expected: all pass each time, 0 warnings.
- [ ] **Step 7: README** (Features "Multi-segment transfers", "Per-network streams", "Automatic retry", and the Limitations line about an adapter with no route) and **CHANGELOG** describe the new behaviour.
- [ ] **Step 8: Commit.**

---

### Task 4: Show shared pieces where they are in the file

**Files:**
- Modify: `src/ui/widgets/rows.rs` (`segment_strip` and its two callers), `src/ui/pages/networks.rs`, `CHANGELOG.md`

**Interfaces:**
- Consumes: `Progress::snapshot_segments() -> Vec<(length, done, start, network)>`, in file order, which may now hold many more ranges than there are streams.

- [ ] **Step 1: Write the failing test** for a pure function in `rows.rs`, `fn strip_widths(lengths: &[u64], available: f32, gap: f32) -> (Vec<f32>, f32)`, returning each track's width and the gap used:
  - Lengths 100, 300 in 404 px with gap 4 give widths 100 and 300 and gap 4.
  - 200 equal lengths in 400 px: widths plus gaps total at most 400.5, every width is above 0, and the gap is below 4.
- [ ] **Step 2: Implement it** and use it in `segment_strip`. The gap shrinks so gaps never use more than a fifth of the width. `bars::segment` has a 3 px minimum; lower it to 1 px so many pieces still fit.
- [ ] **Step 3: Networks page:** the count and the "Connection N" list cover only ranges with bytes left while the job is unfinished. Totals per network still use all ranges. When none are left, the list and its heading are not drawn.
- [ ] **Step 4: Run all tests and the Windows check, then run the app** under `Xvfb` with two downloads from a local server and look at a screenshot of the Downloads and Networks pages.
- [ ] **Step 5: CHANGELOG line, commit.**

---

### Task 5: Keep websites out of the local API

**Files:**
- Modify: `src/api.rs`, `README.md` ("Local API"), `CHANGELOG.md`

**Interfaces:**
- Produces: `fn allowed(origin: Option<&str>, host: Option<&str>) -> bool`, checked once for every request, `OPTIONS` included, before the endpoint match.

- [ ] **Step 1: Write the failing tests:**

```rust
#[test]
fn only_extensions_and_local_scripts_may_ask() {
    let here = Some("127.0.0.1:19330");
    assert!(allowed(None, here));
    assert!(allowed(None, Some("localhost:19330")));
    assert!(allowed(None, None));
    assert!(allowed(Some("chrome-extension://abcdefghijklmnop"), here));
    assert!(allowed(Some("moz-extension://1b2c"), here));
    assert!(!allowed(Some("https://example.com"), here));
    assert!(!allowed(Some("http://127.0.0.1:19330"), here));
    assert!(!allowed(Some("null"), here));
    assert!(!allowed(None, Some("rebind.example.com:19330")));
    assert!(!allowed(None, Some("127.0.0.1.example.com")));
}
```

  And `a_web_page_can_neither_read_nor_add`, which starts the real server with `spawn` and speaks raw HTTP over `TcpStream`:
  - `GET /jobs` from `https://example.com` gives 403, no `Access-Control-Allow-Origin`, and no `jobs` in the body.
  - `POST /add` as `text/plain` from `https://example.com` gives 403, and `bridge.drain()` is empty.
  - The same `POST` from `chrome-extension://abc` gives 200 and echoes that origin in `Access-Control-Allow-Origin`.
  - `POST /add` with no origin gives 200 and no such header.
  - A request carrying both an extension origin and a second `Origin` from a site gives 403.

- [ ] **Step 2: Run them.** Expected: FAIL.
- [ ] **Step 3: Implement.** The refusal is `403 { "ok": false, "reason": "Only Pookye's browser extension and programs on this PC can use this." }`. `respond` sends `Access-Control-Allow-Origin` only to an extension origin, echoed with `Vary: Origin`, never `*`. The `OPTIONS` answer gets the same allow-headers and allow-methods as other answers.
- [ ] **Step 4: Run all tests and the Windows check.**
- [ ] **Step 5: Update** the module comment in `api.rs`, the README section (it says CORS is open today) and **CHANGELOG** (Security). **Commit.**

---

### Task 6: One copy at a time

**Files:**
- Create: `src/single.rs`
- Modify: `src/main.rs`, `src/api.rs`, `src/app.rs` (`handle_tray`), `src/tray.rs` (`AppWindow`), `README.md`, `CHANGELOG.md`

**Interfaces:**
- Consumes: `allowed` guards every endpoint; `crate::tray::request_show()`; `api::PORTS`.
- Produces: `single::claim() -> bool` and `single::ask_to_show() -> bool`; `POST /show` answers `{ "ok": true }` and calls `request_show()`; `AppWindow::come_forward(&self)`.

- [ ] **Step 1: Write the failing test** `another_copy_can_ask_the_window_forward`: start the server with `spawn`, call `single::ask_to_show()`, expect `true` and `tray::poll() == Some(TrayEvent::Show)`. `POST /show` from `https://example.com` gives 403 and leaves `poll()` empty. These two and Task 5's server test share the fixed ports: keep them from disturbing each other (one shared server for the tests, or a lock).
- [ ] **Step 2: Implement `single.rs`.**
  - Windows `claim`: `CreateMutexW` with the name `Local\PookyeDownloadManager`. It returns false when the last error is 183 (already exists), and closes that handle. The handle that wins is kept until the process ends. If Windows gives no handle at all, return true: a second copy is better than none.
  - Elsewhere `claim` returns true, like the other stubs.
  - `ask_to_show`: `POST /show` to each of `api::PORTS` over a plain `TcpStream`, with 300 ms timeouts, true on the first answer that is a 200 from Pookye. On Windows, call `AllowSetForegroundWindow(u32::MAX)` first, so the running copy may take the foreground.
- [ ] **Step 3: `main`:** before anything is loaded, loop for up to 3 seconds, 200 ms apart. If `claim()` succeeds, start normally. If not and `ask_to_show()` succeeds, exit. The loop covers a first copy that is still closing. After 3 seconds, exit.
- [ ] **Step 4: `handle_tray`:** on `Show`, call `restore(parked_at.take())` only when the window was hidden. Otherwise call `come_forward`, which un-minimises (`IsIconic`, then `ShowWindow` with `SW_RESTORE` = 9) and raises, without moving the window. Today `restore(None)` would move a visible window to (120, 120).
- [ ] **Step 5: Run all tests and the Windows check.**
- [ ] **Step 6: README** ("Local API" table and a line under "Using it") and **CHANGELOG**. **Commit.**
