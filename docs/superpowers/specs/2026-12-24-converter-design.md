# Step 3: offline file converter

Status: approved in conversation (sketch, formats, any file, ebooks without Calibre).
The user asked to start at once.

## Why

Someone who downloads a file often needs it in another format. Today that means a website
that takes their file, or another program. Pookye should do it on the spot, offline.

## What the person sees

- **A Convert button** on every finished download whose format can be converted.
- **A Convert page** in the sidebar: drop any file, or browse for one. Below it, the
  conversions of this session with progress, Stop, Open and Show in folder.
- **A Convert panel**, as in the approved sketch: the formats this file can become,
  grouped, a quality choice where it matters, and one gold button that names the result
  ("Convert to MP3").
- The new file is saved next to the original. The original is never changed, and an
  existing file is never replaced: a second result becomes `name (1).mp3`.
- **The first time**, the panel says what is needed and how big it is, for example "Needs
  ffmpeg, 91 MB, once. After that it works offline.", and "Install and convert" does both.

## Formats

| From | To |
| --- | --- |
| Video (mp4, mkv, webm, mov, avi, m4v, flv, wmv, mpg, ts) | MP3, M4A, WAV, FLAC, OGG, OPUS; MP4, MKV, WEBM, MOV, AVI, GIF |
| Audio (mp3, m4a, wav, flac, ogg, opus, aac, wma) | MP3, M4A, WAV, FLAC, OGG, OPUS |
| Images (jpg, jpeg, png, webp, bmp, tiff, gif, avif) | JPG, PNG, WEBP, BMP, TIFF, GIF, AVIF, PDF |
| PDF | JPG, PNG, EPUB, TXT |
| EPUB, MOBI, FB2 | PDF, TXT |
| TXT | PDF |

A file's own format is not offered. JPG and JPEG are the same format, shown once as JPG.

## Rules worth knowing

- A PDF with one page becomes one picture. With more, the pictures go into a new folder
  named after the file, `Tide tables pages`, as `page 001.jpg` and so on.
- See-through parts of a picture become white in formats that cannot be see-through.
- GIF keeps the first 30 seconds of a video.
- MP4, MOV and MKV keep the original picture and sound untouched when they fit the new
  format. That takes seconds and loses nothing. Otherwise they are converted.
- **PDF to EPUB is for books that are mostly text.** Text, headings, bold, italics and
  pictures carry over, in reading order. Tables become plain lines. A scanned PDF has no
  text, so the app says so and suggests pictures instead.
- A locked PDF or a copy-protected ebook is refused with that reason.
- One conversion runs at a time, the rest wait. Stopping or failing leaves no half file.

## Engines

| Approach | Trade-off |
| --- | --- |
| **ffmpeg for media, MuPDF for documents, our own EPUB writer (chosen)** | 91 MB (shared with the video tools) and 31 MB. Best results in tests, and both run as separate programs, so a damaged file cannot crash the app |
| Edge and Poppler, with our own page reading | 15 MB, but headings and paragraphs came out worse, and it needs two programs |
| Calibre | Best PDF to EPUB, but 253 MB. The user ruled it out |

MuPDF is AGPL and ffmpeg is GPL. Pookye downloads them from their official or yt-dlp's
builds, runs them as separate programs and does not ship them. The About page says so.

## Installing the engines

Shared with step 2, where the same code installs yt-dlp and Deno:

- Kept in the app's own folder for this user, so no administrator rights are needed.
- Every download is checked against a known fingerprint before it is used, then started
  once to see that it runs. Anything else is deleted and reported.
- Copies already beside the app or on the PC's search path are used as they are.

## Left out

- Word, Excel and PowerPoint files, HEIC photos and ICO icons.
- Joining, splitting or editing PDFs. Reading text from scanned pages.
- Converting many files in one go: drop them one by one, they queue up.
