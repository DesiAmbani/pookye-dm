# Step 1: speed and safety

Status: approved, with pausing added for sites that cannot resume

## Why

Pookye DM should be simple, efficient and as fast as the connection allows. Today it
can be slower with two networks than with one, and it can damage a file and still call
it finished. This step fixes both before anything new is built on top.

It is the first of six agreed steps: speed and safety, video tools and YouTube window,
converter, polish, installer and updates, torrents.

## What changes for the person using it

1. **Faster downloads.** A connection that runs out of work takes over part of the
   slowest remaining piece. A slow network can no longer hold up a fast one.
2. **A failing connection no longer fails the download.** If a network drops out, or a
   site only allows a few connections, the others finish its share. The download fails
   only when every connection has given up.
3. **Pause works on every site.** When a site cannot continue from the middle, pausing
   keeps its connection open and reads only a trickle, so resuming carries on from the
   same byte. This lasts while the app is open and the site keeps the connection.
4. **No damaged files.** If that connection is lost, the download starts over from zero.
   If it keeps breaking, the download fails with a reason. It never reports a damaged
   file as complete.
5. **No crash on odd links.** A `%` next to an accented letter is kept as it is.
6. **Websites are locked out.** Web pages can no longer read the download list or add
   downloads. The browser extension and scripts on the PC work as before.
7. **One copy at a time.** Opening the app again brings the running window to the front,
   also when it is hidden in the tray.

## Measured today

Simulated 24 MB file, 4 connections per network, one network at 8 MB/s and one at
0.8 MB/s: 3.2 s on the fast network alone, 15.7 s on both together.

## Done when

- The same simulation takes no more than 1 second longer on both networks than on the
  fast one alone, and the file matches the original byte for byte.
- A download finishes correctly when one of two networks refuses every request.
- A site without resume support that drops the connection once gives a correct file. One
  that always drops gives a failed download with a reason, not an endless loop.
- A download from a site without resume support, paused and resumed, finishes with the
  right bytes over one single connection, and the paused connection stays alive.
- A download interrupted after pieces were taken over continues after a restart, and a
  `queue.json` written by the current version still loads.
- Requests from a web page's origin, or for a host name other than this PC, are refused.
  Requests from a browser extension and from a script with no origin are accepted.
- All existing tests pass, and the app compiles for Windows without new warnings.

These become automatic tests, except the second-copy check, which needs a real Windows PC.

## Approaches considered for speed

| Approach | Trade-off |
| --- | --- |
| **Take over part of what is left (chosen)** | Small change to the current engine, few extra requests, and the saved queue keeps its format |
| Many small pieces in a shared list, as Plexo does | Same result, but many more requests per file and a larger rewrite |
| Give each network a share matching its speed at the start | Simple, but wrong as soon as a network speeds up or slows down |

The first was proposed in the conversation, and the order of work was approved with it.

## How it is built

- **Engine** (`src/engine/download.rs`, `src/engine/mod.rs`): a worker finishes its
  range, then takes an abandoned range, then splits the running range that would take
  longest, so both halves should end together. A range too small to be worth a new
  request is left alone. After a failed request the worker puts its range back and
  waits before trying again.
- **Wrong answers:** a request for the middle of a file must get a partial answer that
  starts at the right byte. A full answer is only accepted from byte zero.
- **Pausing without resume support:** the worker keeps its open response and reads one
  small block every few seconds until it is resumed or cancelled. Sites with resume
  support still drop the connection, as today.
- **Stalls:** a silent connection is dropped after 30 seconds instead of 120.
- **Display** (`rows.rs`, `networks.rs`): the strip under a download draws each piece at
  its true place in the file, so extra pieces do not squash it. The Networks page lists
  only pieces still being fetched.
- **Local API** (`src/api.rs`): the check happens once, before any endpoint. A new
  `POST /show` lets a second copy ask the first to come forward.
- **Second copy** (`src/main.rs`): a named Windows mutex, declared by hand like the other
  Windows calls in the project. No new dependency.
- **Linux build:** one missing stub and a display backend for Linux only, so the tests
  can run outside Windows. The Windows app is unaffected.
- README and changelog are updated to match.

## Left out

- Fetching the same slow piece twice and keeping the first to finish. The gain is under
  a second at the end of a file.
- Noticing that a file changed on the server but kept the same size.
- Telling Pookye's own extension apart from other installed extensions.
- Encrypting the cookies stored in `queue.json`.
