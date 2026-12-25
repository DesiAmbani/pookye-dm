//! Turns a PDF into an EPUB: mutool reads the pages, this module writes the book.
//!
//! mutool prints every page as simple XHTML with a tag for each size of text.
//! The pages are read 50 at a time; pictures go straight into the book, text is
//! kept until the end, because only the whole book shows which size is body text.

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::File;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use super::tools::command;

const PAGES_AT_ONCE: usize = 50;
/// The rank of plain text; headings go from 1, the biggest.
const BODY: u8 = 7;
/// Longer text in big letters is an opening paragraph, not a heading.
const LONGEST_HEADING: usize = 200;
/// Longer text is a paragraph, not a line above or below the page.
const LONGEST_RUNNING_LINE: usize = 100;

const BOLD: u8 = 1;
const ITALIC: u8 = 2;
const RAISED: u8 = 4;
const STYLES: [(u8, &str); 3] = [(BOLD, "b"), (ITALIC, "i"), (RAISED, "sup")];

const NO_TEXT: &str = "This PDF holds pictures of pages, not text. Convert it to JPG instead";
const LOCKED: &str = "This PDF is locked with a password";
const DAMAGED: &str = "This file is damaged or isn't really a PDF file";
const STOPPED: &str = "Stopped";

const STYLESHEET: &str = "body { line-height: 1.5 }
h1, h2, h3, h4, h5, h6 { line-height: 1.25 }
.picture { text-align: center }
img { max-width: 100%; height: auto }
";
const CONTAINER: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#;

/// Writes the book to `out`, a temporary name of the caller's. Nothing is left there on failure.
#[allow(dead_code)] // Task 4 of the converter plan calls it.
pub(crate) fn from_pdf(
    mutool: &Path,
    pdf: &Path,
    out: &Path,
    title: &str,
    stop: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    let result = write_book(mutool, pdf, out, title, stop, progress);
    if result.is_err() {
        let _ = std::fs::remove_file(out);
    }
    result
}

fn write_book(
    mutool: &Path,
    pdf: &Path,
    out: &Path,
    title: &str,
    stop: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<(), String> {
    // A full path never starts with `-`, so mutool cannot take it for an option.
    let pdf = std::path::absolute(pdf).map_err(|e| format!("couldn't open the file: {e}"))?;
    let pdf = pdf.as_os_str();
    let ask = |args: &[&OsStr]| {
        let mut answer = Vec::new();
        run(mutool, args, stop, |output| {
            output
                .read_to_end(&mut answer)
                .map(drop)
                .map_err(|e| e.to_string())
        })?;
        Ok::<_, String>(String::from_utf8_lossy(&answer).into_owned())
    };
    // Only the first page is looked at: the page count comes with it.
    let pages: usize = ask(&["info".as_ref(), pdf, "1".as_ref()])?
        .lines()
        .find_map(|line| line.strip_prefix("Pages:")?.trim().parse().ok())
        .ok_or(DAMAGED)?;
    let language = ask(&["show".as_ref(), pdf, "trailer/Root/Lang".as_ref()])
        .ok()
        .and_then(|answer| language_code(&answer))
        .unwrap_or_else(|| "en".to_string());

    let mut zip = Zip::create(out)?;
    zip.add("mimetype", b"application/epub+zip")?;
    zip.add("META-INF/container.xml", CONTAINER.as_bytes())?;
    zip.add("style.css", STYLESHEET.as_bytes())?;

    let mut reader = Reader::new(&mut zip);
    for first in (1..=pages).step_by(PAGES_AT_ONCE) {
        let range = format!("{first}-{}", pages.min(first + PAGES_AT_ONCE - 1));
        let args = [
            "draw",
            "-q",
            "-F",
            "xhtml",
            "-O",
            "preserve-images,dehyphenate",
            "-o",
            "-",
        ];
        let mut args = args.map(OsStr::new).to_vec();
        args.extend([pdf, range.as_ref()]);
        reader.page = first - 1;
        run(mutool, &args, stop, |output| {
            reader.read(output, &|page| {
                progress(page.min(pages) as f32 / pages as f32)
            })
        })?;
    }
    let mut blocks = reader.blocks;
    if !blocks
        .iter()
        .any(|block| matches!(block.kind, Kind::Text { .. }))
    {
        return Err(NO_TEXT.to_string());
    }
    find_headings(&mut blocks);
    drop_running_lines(&mut blocks, pages);
    let blocks = join_paragraphs(blocks);
    write_text(&mut zip, &blocks, title, &language)?;
    zip.finish()
}

/// Runs mutool, hands its output to `read`, and ends it when `stop` is set or `read` fails.
fn run(
    mutool: &Path,
    args: &[&OsStr],
    stop: &AtomicBool,
    read: impl FnOnce(&mut dyn BufRead) -> Result<(), String>,
) -> Result<(), String> {
    let failed = |e: std::io::Error| format!("couldn't run mutool: {e}");
    let mut child = command(mutool).args(args).spawn().map_err(failed)?;
    let (output, errors) = (child.stdout.take(), child.stderr.take());
    let watched = &mut child;
    let (result, complaint) = std::thread::scope(|scope| {
        let (finished, news) = mpsc::channel::<()>();
        scope.spawn(move || loop {
            match news.recv_timeout(Duration::from_millis(100)) {
                Err(RecvTimeoutError::Timeout) if !stop.load(Ordering::Relaxed) => {}
                Err(RecvTimeoutError::Disconnected) => return,
                _ => {
                    let _ = watched.kill();
                    return;
                }
            }
        });
        // Read alongside, so a long list of warnings never blocks mutool.
        let complaint = scope.spawn(move || {
            let mut text = Vec::new();
            let _ = errors.map(|mut errors| errors.read_to_end(&mut text));
            String::from_utf8_lossy(&text).into_owned()
        });
        let result = output.map_or(Ok(()), |output| read(&mut BufReader::new(output)));
        if result.is_err() {
            let _ = finished.send(());
        }
        let complaint = complaint.join().unwrap_or_default();
        drop(finished);
        (result, complaint)
    });
    let status = child.wait().map_err(failed)?;
    if stop.load(Ordering::Relaxed) {
        return Err(STOPPED.to_string());
    }
    result?;
    match status.success() {
        true => Ok(()),
        false if complaint.contains("authenticate password") => Err(LOCKED.to_string()),
        false => Err(DAMAGED.to_string()),
    }
}

/// `(en-GB)` as mutool shows it, or nothing for anything that is not a language code.
fn language_code(shown: &str) -> Option<String> {
    let code = shown.trim().strip_prefix('(')?.strip_suffix(')')?;
    let mut parts = code.split('-');
    let primary = parts.next()?;
    let valid = (2..=3).contains(&primary.len())
        && primary.chars().all(|c| c.is_ascii_alphabetic())
        && parts.all(|part| {
            (1..=8).contains(&part.len()) && part.chars().all(|c| c.is_ascii_alphanumeric())
        });
    valid.then(|| code.to_string())
}

/// A stretch of text in one style.
struct Run {
    style: u8,
    text: String,
}

enum Kind {
    Text { rank: u8, runs: Vec<Run> },
    Picture { file: String, width: Option<u32> },
}

struct Block {
    page: usize,
    /// Follows the block before it without a line break: mutool saw one paragraph
    /// and changed the tag for a line with bigger or smaller letters.
    glued: bool,
    kind: Kind,
}

fn plain(runs: &[Run]) -> String {
    runs.iter().map(|run| run.text.as_str()).collect()
}

fn push(runs: &mut Vec<Run>, style: u8, c: char) {
    let c = if c.is_ascii_whitespace() { ' ' } else { c };
    // XML forbids control characters and these two.
    if c.is_control() || matches!(c, '\u{FFFE}' | '\u{FFFF}') {
        return;
    }
    if c == ' ' && runs.last().map_or(true, |run| run.text.ends_with(' ')) {
        return;
    }
    match runs.last_mut() {
        Some(run) if run.style == style => run.text.push(c),
        _ => runs.push(Run {
            style,
            text: c.to_string(),
        }),
    }
}

/// Reads what `mutool draw -F xhtml` prints. Unknown tags are dropped, their text is kept.
struct Reader<'a> {
    zip: &'a mut Zip,
    /// The name of each stored picture, by the hash and length of its data.
    pictures: HashMap<(u64, usize), String>,
    blocks: Vec<Block>,
    page: usize,
    rank: u8,
    style: u8,
    runs: Vec<Run>,
    glued: bool,
    /// A paragraph just ended and nothing came after it yet.
    just_ended: bool,
    in_head: bool,
}

impl<'a> Reader<'a> {
    fn new(zip: &'a mut Zip) -> Self {
        Self {
            zip,
            pictures: HashMap::new(),
            blocks: Vec::new(),
            page: 0,
            rank: BODY,
            style: 0,
            runs: Vec::new(),
            glued: false,
            just_ended: false,
            in_head: false,
        }
    }

    fn read(&mut self, input: &mut dyn BufRead, on_page: &dyn Fn(usize)) -> Result<(), String> {
        let failed = |e: std::io::Error| format!("couldn't read from mutool: {e}");
        let mut piece = Vec::new();
        loop {
            piece.clear();
            input.read_until(b'<', &mut piece).map_err(failed)?;
            let text = piece.strip_suffix(b"<");
            self.text(&String::from_utf8_lossy(text.unwrap_or(&piece)));
            if text.is_none() {
                self.end_block();
                return Ok(());
            }
            // One tag at a time: a picture sits inside its tag, so only one has to fit in memory.
            piece.clear();
            let mut quotes = 0;
            loop {
                let from = piece.len();
                let read = input.read_until(b'>', &mut piece).map_err(failed)?;
                quotes += piece[from..].iter().filter(|byte| **byte == b'"').count();
                if read == 0 || quotes % 2 == 0 {
                    break;
                }
            }
            let page = self.page;
            self.tag(&String::from_utf8_lossy(&piece))?;
            if self.page != page {
                on_page(self.page);
            }
        }
    }

    fn text(&mut self, raw: &str) {
        if self.in_head || raw.is_empty() {
            return;
        }
        self.just_ended = false;
        let mut rest = raw;
        while let Some(c) = rest.chars().next() {
            let entity = rest
                .strip_prefix('&')
                .and_then(|after| after.split_once(';'))
                .and_then(|(name, after)| Some((entity(name)?, after)));
            let (c, after) = entity.unwrap_or((c, &rest[c.len_utf8()..]));
            push(&mut self.runs, self.style, c);
            rest = after;
        }
    }

    fn tag(&mut self, tag: &str) -> Result<(), String> {
        let closing = tag.starts_with('/');
        let name = tag
            .trim_start_matches('/')
            .split([' ', '\t', '\r', '\n', '/', '>'])
            .next();
        let name = name.unwrap_or("").to_ascii_lowercase();
        if let Some((style, _)) = STYLES.iter().find(|(_, known)| *known == name) {
            self.style = if closing {
                self.style & !style
            } else {
                self.style | style
            };
            return Ok(());
        }
        match name.as_str() {
            "head" => self.in_head = !closing,
            "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.end_block();
                self.glued = !closing && self.just_ended;
                self.just_ended = closing;
                self.rank = match name.as_bytes() {
                    [b'h', digit] if !closing => digit - b'0',
                    _ => BODY,
                };
            }
            "div" | "li" | "tr" => {
                self.end_block();
                self.just_ended = false;
                if attribute(tag, "id").is_some_and(|id| id.starts_with("page")) {
                    self.page += 1;
                }
            }
            "br" | "td" | "th" => push(&mut self.runs, self.style, ' '),
            "img" => {
                self.end_block();
                self.just_ended = false;
                self.picture(tag)?;
            }
            _ => {}
        }
        Ok(())
    }

    fn end_block(&mut self) {
        let mut runs = std::mem::take(&mut self.runs);
        if let Some(last) = runs.last_mut() {
            last.text.truncate(last.text.trim_end_matches(' ').len());
        }
        runs.retain(|run| !run.text.is_empty());
        let glued = std::mem::take(&mut self.glued);
        if !runs.is_empty() {
            self.blocks.push(Block {
                page: self.page,
                glued,
                kind: Kind::Text {
                    rank: self.rank,
                    runs,
                },
            });
        }
    }

    fn picture(&mut self, tag: &str) -> Result<(), String> {
        let source = attribute(tag, "src").and_then(|source| source.strip_prefix("data:image/"));
        let Some((kind, data)) = source.and_then(|source| source.split_once(";base64,")) else {
            return Ok(());
        };
        let extension = match kind {
            "jpeg" | "jpg" => "jpg",
            "png" | "gif" => kind,
            // mutool turns every other kind into PNG.
            _ => return Ok(()),
        };
        let data = from_base64(data);
        if data.is_empty() {
            return Ok(());
        }
        let mut hasher = DefaultHasher::new();
        hasher.write(&data);
        let key = (hasher.finish(), data.len());
        let file = match self.pictures.get(&key) {
            Some(file) => file.clone(),
            None => {
                let file = format!("picture-{:04}.{extension}", self.pictures.len() + 1);
                self.zip.add(&file, &data)?;
                self.pictures.insert(key, file.clone());
                file
            }
        };
        let width = attribute(tag, "width")
            .and_then(|width| width.parse::<f32>().ok())
            .map(|width| width.round() as u32)
            .filter(|width| *width > 0);
        self.blocks.push(Block {
            page: self.page,
            glued: false,
            kind: Kind::Picture { file, width },
        });
        Ok(())
    }
}

fn attribute<'t>(tag: &'t str, name: &str) -> Option<&'t str> {
    let (_, after) = tag.split_once(&format!(" {name}=\""))?;
    after.split('"').next()
}

fn entity(name: &str) -> Option<char> {
    match name {
        "lt" => Some('<'),
        "gt" => Some('>'),
        "amp" => Some('&'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        _ => {
            let number = name.strip_prefix('#')?;
            let code = match number.strip_prefix(['x', 'X']) {
                Some(hex) => u32::from_str_radix(hex, 16),
                None => number.parse(),
            };
            char::from_u32(code.ok()?)
        }
    }
}

fn from_base64(text: &str) -> Vec<u8> {
    let mut data = Vec::with_capacity(text.len() / 4 * 3);
    let (mut bits, mut held) = (0u32, 0);
    for byte in text.bytes() {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => continue,
        };
        bits = bits << 6 | value as u32;
        held += 6;
        if held >= 8 {
            held -= 8;
            data.push((bits >> held) as u8);
        }
    }
    data
}

/// The size with the most text in the whole book is body text. Bigger text is a
/// heading when it is short enough and says something; all the rest is body text.
fn find_headings(blocks: &mut [Block]) {
    let mut amounts = [0; BODY as usize + 1];
    for block in blocks.iter() {
        if let Kind::Text { rank, runs } = &block.kind {
            amounts[*rank as usize] += plain(runs).chars().count();
        }
    }
    let body = (1..=BODY)
        .max_by_key(|rank| amounts[*rank as usize])
        .unwrap_or(BODY);
    for block in blocks {
        if let Kind::Text { rank, runs } = &mut block.kind {
            let text = plain(runs);
            let mut letters = text.chars().filter(|c| c.is_alphanumeric());
            // A paragraph can open with one big letter; only a roman numeral is a title.
            let drop_cap = matches!((letters.next(), letters.next()), (Some(c), None)
                if c.is_alphabetic() && !matches!(c, 'I' | 'V' | 'X'));
            if *rank >= body
                || drop_cap
                || text.chars().count() > LONGEST_HEADING
                || !text.contains(char::is_alphanumeric)
            {
                *rank = BODY;
            }
        }
    }
}

/// The number on a line that holds nothing else, alone or as `- 12 -`.
fn page_number(line: &str) -> Option<i64> {
    let dash = ['-', '\u{2010}', '–', '—'];
    let line = line.trim();
    let inner = line
        .strip_prefix(dash)
        .and_then(|rest| rest.strip_suffix(dash));
    let digits = inner.unwrap_or(line).trim();
    if !(1..=5).contains(&digits.chars().count()) {
        return None;
    }
    digits.chars().try_fold(0, |number, c| {
        let digit = match c {
            '০'..='৯' => c as i64 - '০' as i64,
            _ => c.to_digit(10)? as i64,
        };
        Some(number * 10 + digit)
    })
}

/// Drops page numbers and running titles: at most one of each from either end of
/// a page. Losing a real line is worse than keeping a header, so in doubt it stays.
fn drop_running_lines(blocks: &mut Vec<Block>, pages: usize) {
    /// The outermost line left at one end of a page.
    struct Line {
        page: usize,
        block: usize,
        rank: u8,
        text: String,
        /// How far a lone number is from the page it stands on.
        distance: Option<i64>,
    }
    let texts: Vec<(usize, usize)> = blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| matches!(block.kind, Kind::Text { .. }))
        .map(|(index, block)| (block.page, index))
        .collect();
    let mut tops = BTreeMap::new();
    for (page, index) in &texts {
        tops.entry(*page).or_insert(*index);
    }
    let mut dropped = HashSet::new();
    for top in [true, false] {
        // Whether the first pass dropped a number, for each page where it dropped something.
        let mut first_pass: Option<HashMap<usize, bool>> = None;
        for _ in 0..2 {
            let mut ends = BTreeMap::new();
            for (page, index) in texts.iter().filter(|(_, index)| !dropped.contains(index)) {
                if top {
                    ends.entry(*page).or_insert(*index);
                } else {
                    ends.insert(*page, *index);
                }
            }
            let mut lines = Vec::new();
            for (page, block) in ends {
                let Some(Kind::Text { rank, runs }) = blocks.get(block).map(|block| &block.kind)
                else {
                    continue;
                };
                let text = plain(runs);
                // A big number at the top of a page can be a chapter's.
                let chapter = *rank < BODY && tops.get(&page) == Some(&block);
                let distance = page_number(&text)
                    .filter(|_| !chapter)
                    .map(|number| number - page as i64);
                // After a number only a title may go, and the other way round.
                let allowed = first_pass
                    .as_ref()
                    .map_or(true, |went| went.get(&page) == Some(&distance.is_none()));
                if allowed && text.chars().count() <= LONGEST_RUNNING_LINE {
                    lines.push(Line {
                        page,
                        block,
                        rank: *rank,
                        text,
                        distance,
                    });
                }
            }
            let (mut titles, mut distances, mut numbers) = (HashMap::new(), HashMap::new(), 0);
            for line in &lines {
                if let Some(distance) = line.distance {
                    *distances.entry(distance).or_insert(0) += 1;
                    numbers += 1;
                } else {
                    *titles.entry((line.rank, &line.text)).or_insert(0) += 1;
                }
            }
            let went = lines
                .iter()
                .filter(|line| match line.distance {
                    Some(distance) => {
                        let count = distances[&distance];
                        // Years, one to a page, follow the pages too: 1901, 1902.
                        count >= 3
                            && count * 2 > numbers
                            && (distance == 0 || (pages >= 6 && distance.abs() < 1000))
                    }
                    None => pages >= 6 && titles[&(line.rank, &line.text)] * 2 > pages,
                })
                .map(|line| {
                    dropped.insert(line.block);
                    (line.page, line.distance.is_some())
                })
                .collect();
            first_pass = Some(went);
        }
    }
    if dropped.len() == texts.len() {
        return;
    }
    let mut index = 0;
    blocks.retain(|_| {
        index += 1;
        !dropped.contains(&(index - 1))
    });
}

/// Puts paragraphs back together that a page break or a change of tag took apart.
fn join_paragraphs(blocks: Vec<Block>) -> Vec<Block> {
    let mut joined: Vec<Block> = Vec::new();
    for Block { page, glued, kind } in blocks {
        let Kind::Text { rank, runs } = kind else {
            joined.push(Block { page, glued, kind });
            continue;
        };
        // A picture at the foot of the page does not end the paragraph above it.
        let before = joined
            .iter_mut()
            .rev()
            .find(|block| matches!(block.kind, Kind::Text { .. }));
        if let Some(Block {
            page: last_page,
            kind:
                Kind::Text {
                    rank: last_rank,
                    runs: text,
                },
            ..
        }) = before
        {
            let body = (*last_rank == BODY, rank == BODY);
            let same_paragraph = if glued && *last_page == page {
                // One line of a paragraph in bigger letters is not a heading, unlike a title right above it.
                body == (true, true) || (body != (false, false) && carries_on(text, &runs, false))
            } else {
                body == (true, true) && *last_page != page && carries_on(text, &runs, true)
            };
            if same_paragraph {
                append(text, runs);
                *last_rank = BODY;
                *last_page = page;
                continue;
            }
        }
        joined.push(Block {
            page,
            glued,
            kind: Kind::Text { rank, runs },
        });
    }
    joined
}

/// Whether `after` is the rest of the sentence in `before`. Scripts without capital
/// letters, such as Bengali, only have the missing full stop to go by.
fn carries_on(before: &[Run], after: &[Run], without_capitals_too: bool) -> bool {
    let before = plain(before);
    let end = before.trim_end_matches(['"', '\'', '”', '’', '»', ')', ']', ' ']);
    let closed = end.ends_with([
        '.', '!', '?', ':', ';', '…', '।', '॥', '。', '！', '？', '۔', '؟', '」',
    ]);
    let first = after.first().and_then(|run| run.text.chars().next());
    !closed
        && first.is_some_and(|c| {
            c.is_lowercase() || (without_capitals_too && c.is_alphabetic() && !c.is_uppercase())
        })
}

fn append(text: &mut Vec<Run>, more: Vec<Run>) {
    let lower = more
        .first()
        .is_some_and(|run| run.text.starts_with(char::is_lowercase));
    if let Some(last) = text.last_mut() {
        let word = last.text.strip_suffix(['-', '\u{2010}', '\u{AD}']);
        match word.filter(|word| lower && word.ends_with(char::is_alphabetic)) {
            Some(word) => last.text.truncate(word.len()),
            None => last.text.push(' '),
        }
    }
    for run in more {
        match text.last_mut() {
            Some(last) if last.style == run.style => last.text.push_str(&run.text),
            _ => text.push(run),
        }
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn markup(runs: &[Run]) -> String {
    let mut html = String::new();
    for run in runs {
        let tags = STYLES.iter().filter(|(style, _)| run.style & style != 0);
        html.extend(tags.clone().map(|(_, tag)| format!("<{tag}>")));
        html.push_str(&escape(&run.text));
        html.extend(tags.rev().map(|(_, tag)| format!("</{tag}>")));
    }
    html
}

/// One line of the table of contents.
struct Entry {
    level: usize,
    link: String,
    label: String,
}

/// Writes the chapters, the table of contents and the package file.
fn write_text(zip: &mut Zip, blocks: &[Block], title: &str, language: &str) -> Result<(), String> {
    let ranks: BTreeSet<u8> = blocks
        .iter()
        .filter_map(|block| match block.kind {
            Kind::Text { rank, .. } if rank < BODY => Some(rank),
            _ => None,
        })
        .collect();
    let file_name = |number: usize| format!("chapter-{number:03}.xhtml");
    let mut chapters: Vec<String> = Vec::new();
    let mut contents: Vec<Entry> = Vec::new();
    let mut headings = 0;
    let mut part = 0;
    let mut title_page = None;
    for block in blocks {
        let level = match block.kind {
            Kind::Text { rank, .. } => ranks
                .iter()
                .position(|known| *known == rank)
                .map(|at| at + 1),
            Kind::Picture { .. } => None,
        };
        let block_part = block.page.saturating_sub(1) / PAGES_AT_ONCE;
        let starts_chapter = if ranks.is_empty() {
            block_part != part
        } else {
            // "Chapter 1" and its name below it are one title.
            level == Some(1) && title_page != Some(block.page)
        };
        title_page = level.filter(|level| *level == 1).map(|_| block.page);
        if chapters.is_empty() || starts_chapter {
            chapters.push(String::new());
            part = block_part;
            if ranks.is_empty() {
                contents.push(Entry {
                    level: 1,
                    link: file_name(chapters.len()),
                    label: format!("Page {}", part * PAGES_AT_ONCE + 1),
                });
            }
        }
        let html = match (&block.kind, level) {
            (Kind::Picture { file, width }, _) => {
                let width = width
                    .map(|width| format!(" width=\"{width}\""))
                    .unwrap_or_default();
                format!("<p class=\"picture\"><img src=\"{file}\"{width} alt=\"\"/></p>\n")
            }
            (Kind::Text { runs, .. }, None) => format!("<p>{}</p>\n", markup(runs)),
            (Kind::Text { runs, .. }, Some(level)) => {
                headings += 1;
                contents.push(Entry {
                    level,
                    link: format!("{}#h{headings}", file_name(chapters.len())),
                    label: plain(runs),
                });
                format!("<h{level} id=\"h{headings}\">{}</h{level}>\n", markup(runs))
            }
        };
        if let Some(chapter) = chapters.last_mut() {
            chapter.push_str(&html);
        }
    }

    let title = escape(title);
    let page = |body: &str| {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html>\n\
             <html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" \
             lang=\"{language}\" xml:lang=\"{language}\">\n<head><meta charset=\"UTF-8\"/><title>{title}</title>\
             <link rel=\"stylesheet\" type=\"text/css\" href=\"style.css\"/></head>\n<body>\n{body}</body>\n</html>\n"
        )
    };
    let mut spine = String::new();
    for (index, chapter) in chapters.iter().enumerate() {
        let name = file_name(index + 1);
        zip.add(&name, page(chapter).as_bytes())?;
        spine.push_str(&format!("<itemref idref=\"{name}\"/>\n"));
    }
    let nav = format!(
        "<nav epub:type=\"toc\"><h1>Contents</h1>{}</nav>\n",
        contents_list(&contents)
    );
    zip.add("nav.xhtml", page(&nav).as_bytes())?;

    let mut manifest = String::new();
    for name in zip.entries.iter().map(|entry| entry.name.as_str()) {
        let kind = match name.rsplit_once('.') {
            Some((_, "xhtml")) => "application/xhtml+xml",
            Some((_, "css")) => "text/css",
            Some((_, "jpg")) => "image/jpeg",
            Some((_, "png")) => "image/png",
            Some((_, "gif")) => "image/gif",
            _ => continue,
        };
        let role = if name == "nav.xhtml" {
            " properties=\"nav\""
        } else {
            ""
        };
        manifest.push_str(&format!(
            "<item id=\"{name}\" href=\"{name}\" media-type=\"{kind}\"{role}/>\n"
        ));
    }
    let random = || RandomState::new().build_hasher().finish();
    let (year, month, day) = crate::store::local_date();
    let package = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <package xmlns=\"http://www.idpf.org/2007/opf\" version=\"3.0\" unique-identifier=\"id\">\n\
         <metadata xmlns:dc=\"http://purl.org/dc/elements/1.1/\">\n\
         <dc:identifier id=\"id\">pookye-{:016x}{:016x}</dc:identifier>\n\
         <dc:title>{title}</dc:title>\n<dc:language>{language}</dc:language>\n\
         <meta property=\"dcterms:modified\">{year:04}-{month:02}-{day:02}T00:00:00Z</meta>\n</metadata>\n\
         <manifest>\n{manifest}</manifest>\n<spine>\n{spine}</spine>\n</package>\n",
        random(),
        random(),
    );
    zip.add("content.opf", package.as_bytes())
}

/// Nested lists, one inside the other for each deeper heading.
fn contents_list(contents: &[Entry]) -> String {
    let mut html = String::new();
    let mut open: Vec<usize> = Vec::new();
    for Entry { level, link, label } in contents {
        while open.len() > 1 && open[open.len() - 2] >= *level {
            html.push_str("</li></ol>");
            open.pop();
        }
        match open.last_mut() {
            Some(last) if *last >= *level => {
                html.push_str("</li>");
                *last = *level;
            }
            _ => {
                html.push_str("<ol>");
                open.push(*level);
            }
        }
        html.push_str(&format!("<li><a href=\"{link}\">{}</a>", escape(label)));
    }
    html.push_str(&"</li></ol>".repeat(open.len()));
    html
}

struct ZipEntry {
    name: String,
    /// What both of the zip's headers say about the file, from "version needed" to "extra length".
    facts: Vec<u8>,
    at: u32,
}

/// shortcut: text is stored as it is, add deflate when books get too big.
struct Zip {
    file: BufWriter<File>,
    length: u32,
    entries: Vec<ZipEntry>,
}

impl Zip {
    fn create(path: &Path) -> Result<Self, String> {
        let file = File::create(path).map_err(not_saved)?;
        Ok(Self {
            file: BufWriter::new(file),
            length: 0,
            entries: Vec::new(),
        })
    }

    fn write(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.length = u32::try_from(bytes.len())
            .ok()
            .and_then(|length| self.length.checked_add(length))
            .ok_or("This book is too big for an EPUB")?;
        self.file.write_all(bytes).map_err(not_saved)
    }

    fn add(&mut self, name: &str, data: &[u8]) -> Result<(), String> {
        let size = data.len() as u32; // `write` refuses anything longer.
        let mut facts = Vec::new();
        facts.extend([10, 0, 0, 0, 0, 0]); // version 1.0, no flags, stored
        facts.extend([0, 0, 0x21, 0]); // 1 January 1980: the zip's own dates say nothing here
        facts.extend(crc32(data).to_le_bytes());
        facts.extend(size.to_le_bytes());
        facts.extend(size.to_le_bytes());
        facts.extend((name.len() as u16).to_le_bytes());
        facts.extend([0, 0]);
        let at = self.length;
        self.write(b"PK\x03\x04")?;
        self.write(&facts)?;
        self.write(name.as_bytes())?;
        self.write(data)?;
        self.entries.push(ZipEntry {
            name: name.to_string(),
            facts,
            at,
        });
        Ok(())
    }

    fn finish(mut self) -> Result<(), String> {
        let start = self.length;
        let entries = std::mem::take(&mut self.entries);
        let count = u16::try_from(entries.len())
            .map_err(|_| "This book has too many pictures for an EPUB")?;
        for entry in &entries {
            self.write(b"PK\x01\x02\x0A\x00")?;
            self.write(&entry.facts)?;
            self.write(&[0; 10])?; // no comment, first disk, no attributes
            self.write(&entry.at.to_le_bytes())?;
            self.write(entry.name.as_bytes())?;
        }
        let length = self.length - start;
        self.write(b"PK\x05\x06\0\0\0\0")?;
        self.write(&count.to_le_bytes())?;
        self.write(&count.to_le_bytes())?;
        self.write(&length.to_le_bytes())?;
        self.write(&start.to_le_bytes())?;
        self.write(&[0, 0])?;
        self.file.flush().map_err(not_saved)
    }
}

fn not_saved(e: std::io::Error) -> String {
    format!("couldn't save the book: {e}")
}

const CRC_TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut index = 0;
    while index < 256 {
        let mut crc = index as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 1 == 1 {
                crc >> 1 ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
            bit += 1;
        }
        table[index] = crc;
        index += 1;
    }
    table
};

fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(!0, |crc, byte| {
        crc >> 8 ^ CRC_TABLE[(crc as u8 ^ byte) as usize]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::Ordering;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// A folder of its own for one test, gone when the test ends.
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("pookye-epub-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn mutool() -> Option<PathBuf> {
        let names = ["mutool", "mutool.exe"];
        let found = std::env::split_paths(&std::env::var_os("PATH")?)
            .flat_map(|dir| names.map(|name| dir.join(name)))
            .find(|path| path.is_file());
        if found.is_none() {
            println!("mutool is not on PATH, so this test checked nothing");
        }
        found
    }

    fn run_tool(mutool: &Path, folder: &Path, args: &[&str]) -> Vec<u8> {
        let output = Command::new(mutool)
            .current_dir(folder)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    /// Makes `book.pdf` from HTML in 12-point text with 24-point titles; `class="n"` starts a page.
    fn make_pdf(mutool: &Path, folder: &Path, body: &str) -> PathBuf {
        let html = format!(
            "<html><head><style>body{{font-size:12pt}} h1{{font-size:24pt}} h2{{font-size:16pt}} \
             .n{{page-break-before:always}}</style></head><body>{body}</body></html>"
        );
        std::fs::write(folder.join("book.html"), html).unwrap();
        run_tool(mutool, folder, &["convert", "-o", "book.pdf", "book.html"]);
        folder.join("book.pdf")
    }

    fn convert(mutool: &Path, pdf: &Path) -> Result<PathBuf, String> {
        let out = pdf.with_extension("epub");
        from_pdf(
            mutool,
            pdf,
            &out,
            "A <test> & more",
            &AtomicBool::new(false),
            &|_| {},
        )?;
        Ok(out)
    }

    fn number(bytes: &[u8]) -> usize {
        bytes
            .iter()
            .rev()
            .fold(0, |all, byte| all << 8 | *byte as usize)
    }

    /// Every file in the book, in order, read by the zip format's own rules.
    fn unzip(book: &Path) -> Vec<(String, Vec<u8>)> {
        let zip = std::fs::read(book).unwrap();
        let end = zip.len() - 22;
        assert_eq!(zip[end..end + 4], *b"PK\x05\x06");
        let count = number(&zip[end + 10..end + 12]);
        let mut at = number(&zip[end + 16..end + 20]);
        assert_eq!(at + number(&zip[end + 12..end + 16]), end);
        let mut files = Vec::new();
        for _ in 0..count {
            let entry = &zip[at..];
            assert_eq!(entry[..4], *b"PK\x01\x02");
            let (size, name_length) = (number(&entry[24..28]), number(&entry[28..30]));
            let name = &entry[46..46 + name_length];
            let local = &zip[number(&entry[42..46])..];
            assert_eq!(local[..4], *b"PK\x03\x04");
            assert_eq!(local[4..30], entry[6..32], "both headers say the same");
            assert_eq!(number(&local[8..10]), 0, "stored, not compressed");
            assert_eq!(local[30..30 + name_length], *name);
            let data = &local[30 + name_length..30 + name_length + size];
            assert_eq!(number(&entry[16..20]) as u32, slow_crc(data));
            files.push((String::from_utf8(name.to_vec()).unwrap(), data.to_vec()));
            at += 46 + name_length;
        }
        assert_eq!(at, end);
        files
    }

    /// The checksum straight from its definition, to check the quick one against.
    fn slow_crc(data: &[u8]) -> u32 {
        !data.iter().fold(!0u32, |crc, byte| {
            (0..8).fold(crc ^ *byte as u32, |crc, _| {
                if crc & 1 == 1 {
                    crc >> 1 ^ 0xEDB8_8320
                } else {
                    crc >> 1
                }
            })
        })
    }

    fn file(files: &[(String, Vec<u8>)], name: &str) -> String {
        let (_, data) = files.iter().find(|(known, _)| known == name).unwrap();
        String::from_utf8(data.clone()).unwrap()
    }

    /// The chapters' own text, one after another.
    fn chapters(files: &[(String, Vec<u8>)]) -> String {
        files
            .iter()
            .filter(|(name, _)| name.starts_with("chapter"))
            .map(|(_, data)| {
                let page = String::from_utf8(data.clone()).unwrap();
                let body = page.split_once("<body>").unwrap().1;
                body.split_once("</body>").unwrap().0.to_string()
            })
            .collect()
    }

    /// Makes a PDF from HTML and gives back the text of its EPUB.
    fn book(name: &str, body: &str) -> Option<String> {
        let mutool = mutool()?;
        let folder = Folder::new(name);
        let pdf = make_pdf(&mutool, &folder.0, body);
        Some(chapters(&unzip(&convert(&mutool, &pdf).unwrap())))
    }

    #[test]
    fn body_text_is_not_a_heading() {
        let Some(text) = book(
            "body",
            "<h1>Tides</h1><p>The sea comes in <b>twice</b> a day, and <i>goes</i> out again.</p>\
             <h2>Neaps</h2><p>Half moons bring small tides.</p>",
        ) else {
            return;
        };
        assert!(
            text.contains("<p>The sea comes in <b>twice</b> a day, and <i>goes</i> out again.</p>"),
            "{text}"
        );
        assert!(text.contains("<h1 id=\"h1\"><b>Tides</b></h1>"), "{text}");
        assert!(text.contains("<h2 id=\"h2\"><b>Neaps</b></h2>"), "{text}");
        assert!(!text.contains("<h3"), "{text}");
    }

    #[test]
    fn a_raised_number_does_not_split_a_paragraph() {
        let words = "The harbour lights went out one after another. ".repeat(4);
        let Some(text) = book(
            "raised",
            &format!("<p>{words}</p><p>{words}Then rain<sup>7</sup> fell. {words}</p>"),
        ) else {
            return;
        };
        assert_eq!(text.matches("<p>").count(), 2, "{text}");
        assert!(
            text.contains("Then rain<sup>7</sup> fell. The harbour"),
            "{text}"
        );
    }

    #[test]
    fn a_page_break_does_not_split_a_sentence() {
        let Some(text) = book(
            "joined",
            "<p>The boat came in with the</p><p class=\"n\">morning tide.</p><p>It was empty.</p>\
             <p class=\"n\">everyone knew it.</p><p>They went</p><p class=\"n\">Home was near.</p>\
             <p>We saw the har-</p><p class=\"n\">bour lights.</p>\
             <p>অমর নগর</p><p class=\"n\">কমল শহর।</p>",
        ) else {
            return;
        };
        for line in [
            "<p>The boat came in with the morning tide.</p>",
            "<p>It was empty.</p>",
            "<p>everyone knew it.</p>",
            "<p>They went</p>",
            "<p>Home was near.</p>",
            "<p>We saw the harbour lights.</p>",
            "<p>অমর নগর কমল শহর।</p>",
        ] {
            assert!(text.contains(line), "{line} in {text}");
        }
    }

    #[test]
    fn page_numbers_and_running_titles_are_dropped() {
        let pages: String = (1..=8)
            .map(|page| {
                format!(
                    "<p class=\"n\">A History of Tides</p><p>Fact {page}: {} ships sailed.</p>\
                     <p>That makes</p><p>{}</p><p>{}</p>",
                    page * 7,
                    1900 + page * page,
                    page + 4,
                )
            })
            .collect();
        let Some(text) = book("running", &pages) else {
            return;
        };
        assert!(!text.contains("A History of Tides"), "{text}");
        for page in 1..=8 {
            assert!(
                text.contains(&format!("<p>Fact {page}: {} ships sailed.</p>", page * 7)),
                "{text}"
            );
            assert!(!text.contains(&format!("<p>{}</p>", page + 4)), "{text}");
            assert!(
                text.contains(&format!("<p>{}</p>", 1900 + page * page)),
                "{text}"
            );
        }
    }

    /// One page for each item, holding these paragraphs.
    fn pages(all: &[Vec<String>]) -> String {
        // The first page has no class: a break before it would leave an empty page.
        all.iter()
            .enumerate()
            .map(|(index, lines)| {
                let class = if index == 0 { "" } else { " class=\"n\"" };
                format!("<p{class}>{}</p>", lines.join("</p><p>"))
            })
            .collect()
    }

    fn has(text: &str, line: &str) -> bool {
        text.contains(&format!("<p>{line}</p>"))
    }

    #[test]
    fn numbers_that_do_not_follow_the_pages_stay() {
        // 7 and 8 end pages 3 and 4, so two pages share a distance by chance.
        let numbers = [31, 5, 7, 8, 52, 19, 44, 3, 27, 60];
        let all: Vec<_> = (0..10)
            .map(|page| vec![format!("Fact {}.", page * page), numbers[page].to_string()])
            .collect();
        let Some(text) = book("answers", &pages(&all)) else {
            return;
        };
        for number in numbers {
            assert!(has(&text, &number.to_string()), "{number} in {text}");
        }

        // Years follow the pages too, but no page is number 1901.
        let all: Vec<_> = (1..=8)
            .map(|page| vec![(1900 + page).to_string(), format!("Fact {}.", page * page)])
            .collect();
        let Some(text) = book("years", &pages(&all)) else {
            return;
        };
        assert!(
            (1901..=1908).all(|year| has(&text, &year.to_string())),
            "{text}"
        );

        // In a short book only the page's own number goes.
        for (name, away, stays) in [("own", 0, false), ("away", 4, true)] {
            let all: Vec<_> = (1..=4)
                .map(|page| vec![format!("Fact {}.", page * page), (page + away).to_string()])
                .collect();
            let Some(text) = book(name, &pages(&all)) else {
                return;
            };
            assert_eq!(has(&text, &(2 + away).to_string()), stays, "{text}");
        }
    }

    #[test]
    fn one_title_and_one_number_go_from_each_end() {
        let all: Vec<_> = (1..=8)
            .map(|page| {
                let fact = format!("Fact {}.", page * page);
                [
                    "Ward round",
                    "Allergic to penicillin",
                    &fact,
                    "Signed",
                    "Tides",
                    &page.to_string(),
                ]
                .map(str::to_string)
                .to_vec()
            })
            .collect();
        let Some(text) = book("ends", &pages(&all)) else {
            return;
        };
        for (line, times) in [
            ("Ward round", 0),
            ("Allergic to penicillin", 8),
            ("Signed", 8),
            ("Tides", 0),
            ("8", 0),
        ] {
            assert_eq!(
                text.matches(&format!("<p>{line}</p>")).count(),
                times,
                "{line} in {text}"
            );
        }
    }

    #[test]
    fn a_line_repeats_only_when_it_is_on_most_pages() {
        let all: Vec<_> = (1..=10)
            .map(|page| {
                let fact = format!("Fact {}.", page * page);
                match page % 3 {
                    0 => vec![
                        "Row your boat".to_string(),
                        fact,
                        "Row your boat".to_string(),
                    ],
                    _ => vec![fact],
                }
            })
            .collect();
        let Some(text) = book("refrain", &pages(&all)) else {
            return;
        };
        assert_eq!(text.matches("<p>Row your boat</p>").count(), 6, "{text}");
        // Four lines, but only on two of six pages.
        let Some(text) = book("refrain6", &pages(&all[4..])) else {
            return;
        };
        assert_eq!(text.matches("<p>Row your boat</p>").count(), 4, "{text}");
    }

    #[test]
    fn amounts_are_not_page_numbers() {
        for number in ["1", " 12 ", "- 3 -", "—4—", "১২"] {
            assert!(page_number(number).is_some(), "{number}");
        }
        for text in [
            "$1", "2%", "-3", "4-", "(4)", "5.", "6 °", "£7", "1.5", "a1", "", "-", "1234567",
        ] {
            assert_eq!(page_number(text), None, "{text}");
        }
    }

    #[test]
    fn numbered_days_stay() {
        let all: Vec<_> = (1..=8)
            .map(|page| vec![format!("Day {page}"), format!("Fact {}.", page * page)])
            .collect();
        let Some(text) = book("days", &pages(&all)) else {
            return;
        };
        assert_eq!(text.matches("<p>Day ").count(), 8, "{text}");
    }

    #[test]
    fn a_book_of_only_running_lines_keeps_them() {
        let all: Vec<_> = (1..=8).map(|page| vec![page.to_string()]).collect();
        let Some(text) = book("cards", &pages(&all)) else {
            return;
        };
        assert_eq!(text.matches("<p>").count(), 8, "{text}");
    }

    #[test]
    fn a_drop_cap_is_not_a_heading() {
        let words = "arbour lights went out one after another. ".repeat(4);
        let Some(text) = book(
            "cap",
            &format!("<h1>H</h1><p>{words}</p><h1>V</h1><p>{words}</p>"),
        ) else {
            return;
        };
        assert_eq!(text.matches("<h1").count(), 1, "{text}");
    }

    #[test]
    fn sentences_end_in_every_script() {
        let run = |text: &str| {
            vec![Run {
                style: 0,
                text: text.to_string(),
            }]
        };
        for end in ["۔", "؟", "。」", "」"] {
            assert!(
                !carries_on(&run(&format!("text{end}")), &run("text"), true),
                "{end}"
            );
        }
        let mut text = run("har\u{2010}");
        append(&mut text, run("bour"));
        assert_eq!(plain(&text), "harbour");
    }

    #[test]
    fn numbered_chapters_are_not_running_titles() {
        let pages: String = (1..=8)
            .map(|page| {
                format!(
                    "<h1 class=\"n\">Chapter {page}</h1><p>Fact number {} is short.</p>",
                    page * page
                )
            })
            .collect();
        let Some(text) = book("chapters", &pages) else {
            return;
        };
        assert_eq!(text.matches("<h1").count(), 8, "{text}");

        let pages: String = (1..=4)
            .map(|page| {
                format!(
                    "<h1 class=\"n\">{page}</h1><p>Fact number {} is short.</p>",
                    page * page
                )
            })
            .collect();
        let Some(text) = book("numerals", &pages) else {
            return;
        };
        assert_eq!(text.matches("<h1").count(), 4, "{text}");
    }

    #[test]
    fn a_short_book_keeps_its_repeated_lines() {
        let pages = "<p class=\"n\">Refrain</p><p>A verse follows here.</p>".repeat(4);
        let Some(text) = book("short", &pages) else {
            return;
        };
        assert_eq!(text.matches("Refrain").count(), 4, "{text}");
    }

    #[test]
    fn chapters_are_listed() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("listed");
        let words = "Some words that make up the body of this book. ".repeat(3);
        let pdf = make_pdf(
            &mutool,
            &folder.0,
            &format!(
                "<p>{words}</p><h1 class=\"n\">Salt &amp; sand</h1><p>{words}</p><h2>Shells</h2><p>{words}</p>\
                 <h1 class=\"n\">Wind</h1><p>{words}</p>"
            ),
        );
        let files = unzip(&convert(&mutool, &pdf).unwrap());
        assert_eq!(
            files
                .iter()
                .filter(|(name, _)| name.starts_with("chapter"))
                .count(),
            3
        );
        assert!(file(&files, "chapter-002.xhtml").contains("Shells"));
        assert!(!file(&files, "chapter-002.xhtml").contains("Wind"));
        assert!(
            file(&files, "nav.xhtml").contains(
                "<ol><li><a href=\"chapter-002.xhtml#h1\">Salt &amp; sand</a>\
                 <ol><li><a href=\"chapter-002.xhtml#h2\">Shells</a></li></ol></li>\
                 <li><a href=\"chapter-003.xhtml#h3\">Wind</a></li></ol>"
            ),
            "{}",
            file(&files, "nav.xhtml")
        );
    }

    #[test]
    fn a_book_without_headings_is_listed_by_page() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("unlisted");
        let pages: String = (0..60)
            .map(|page| format!("<p class=\"n\">Fact {}.</p>", page * page))
            .collect();
        let pdf = make_pdf(&mutool, &folder.0, &pages);
        let files = unzip(&convert(&mutool, &pdf).unwrap());
        let nav = file(&files, "nav.xhtml");
        assert!(
            nav.contains(
                "<ol><li><a href=\"chapter-001.xhtml\">Page 1</a></li>\
                 <li><a href=\"chapter-002.xhtml\">Page 51</a></li></ol>"
            ),
            "{nav}"
        );
        // An empty first page: page 51 holds the fact of 49, and 50 pages are in the first file.
        assert!(file(&files, "chapter-002.xhtml").contains("<p>Fact 2401.</p>"));
        assert!(!file(&files, "chapter-001.xhtml").contains("Fact 2401."));
    }

    #[test]
    fn the_book_opens() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("opens");
        let shade = |name: &str, level: u8| {
            let mut picture = b"P5 24 16 255\n".to_vec();
            picture.extend([level; 24 * 16]);
            std::fs::write(folder.0.join(format!("{name}.pgm")), picture).unwrap();
            run_tool(
                &mutool,
                &folder.0,
                &[
                    "convert",
                    "-o",
                    &format!("{name}%d.png"),
                    &format!("{name}.pgm"),
                ],
            );
        };
        shade("dark", 40);
        shade("light", 200);
        let paragraphs: Vec<String> = (1..=30)
            .map(|n| {
                format!(
                    "Paragraph {n} begins here, and it ends with number {}.",
                    n * n
                )
            })
            .collect();
        let body: String = paragraphs
            .chunks(10)
            .enumerate()
            .map(|(part, some)| {
                format!(
                    "<h1 class=\"n\">Part {}</h1><p><img src=\"{}1.png\"/></p><p>{}</p>",
                    part + 1,
                    ["dark", "light", "dark"][part],
                    some.join("</p><p>")
                )
            })
            .collect();
        let pdf = make_pdf(&mutool, &folder.0, &body);
        let book = convert(&mutool, &pdf).unwrap();

        let files = unzip(&book);
        assert_eq!(
            files[0],
            ("mimetype".to_string(), b"application/epub+zip".to_vec())
        );
        let pictures: Vec<_> = files
            .iter()
            .filter(|(name, _)| name.starts_with("picture"))
            .collect();
        assert_eq!(pictures.len(), 2, "each picture is stored once");
        assert!(pictures.iter().all(
            |(_, data)| data.starts_with(b"\x89PNG") && data.ends_with(b"IEND\xAE\x42\x60\x82")
        ));
        assert_eq!(chapters(&files).matches("<img ").count(), 3);
        let package = file(&files, "content.opf");
        assert!(
            package.contains("<dc:title>A &lt;test&gt; &amp; more</dc:title>"),
            "{package}"
        );
        assert!(
            package.contains("<dc:language>en</dc:language>"),
            "{package}"
        );
        for (name, _) in files
            .iter()
            .filter(|(name, _)| !name.contains("mimetype") && !name.contains('/'))
        {
            assert!(
                name == "content.opf" || package.contains(&format!("href=\"{name}\"")),
                "{name} is not listed"
            );
        }

        let text = run_tool(
            &mutool,
            &folder.0,
            &["draw", "-q", "-F", "txt", "-o", "-", "book.epub"],
        );
        let text = String::from_utf8(text)
            .unwrap()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut from = 0;
        for paragraph in &paragraphs {
            assert_eq!(text.matches(paragraph.as_str()).count(), 1, "{paragraph}");
            let at = text.find(paragraph.as_str()).unwrap();
            assert!(at >= from, "{paragraph} is out of order");
            from = at;
        }
    }

    #[test]
    fn odd_text_survives() {
        let Some(text) = book(
            "odd",
            "<p>5 &lt; 6 &amp;&amp; 7 &gt; 6, by R&amp;D.</p><p>Naïve café — “quotes” ‘too’.</p>\
             <p>অমর নগর কমল শহর।</p>",
        ) else {
            return;
        };
        assert!(
            text.contains("<p>5 &lt; 6 &amp;&amp; 7 &gt; 6, by R&amp;D.</p>"),
            "{text}"
        );
        assert!(
            text.contains("<p>Naïve café — “quotes” ‘too’.</p>"),
            "{text}"
        );
        assert!(text.contains("<p>অমর নগর কমল শহর।</p>"), "{text}");
    }

    /// What another mutool version may print: more tags, more attributes, other spacing.
    #[test]
    fn unknown_output_keeps_its_text() {
        let folder = Folder::new("reader");
        let mut zip = Zip::create(&folder.0.join("book")).unwrap();
        let mut reader = Reader::new(&mut zip);
        let printed = "<html><head><style>p{margin:0}</style></head><body><div class=\"a>b\" id=\"page1\">\
            <section><p dir=\"ltr\">ক্ষুদ্র &#x9ac;&#2494;&#x982;লা র\u{200D}্য\u{1}&#x0;&amp;lt; &bogus; &</p></section>\n\
            <table><tr><td>Leith</td><td><tt>5.6</tt> m</td></tr></table>\
            <p><img src=\"data:image/png;base64,iVBO\nRw0K\" alt=\"x\"/><img src=\"data:image/png;base64,iVBORw0K\"/></p>\
            </div><div id=\"page2\"><h4>Cut <b>off";
        let pages = Mutex::new(Vec::new());
        reader
            .read(&mut printed.as_bytes(), &|page| {
                pages.lock().unwrap().push(page)
            })
            .unwrap();
        let blocks: Vec<_> = reader
            .blocks
            .iter()
            .map(|block| match &block.kind {
                Kind::Text { rank, runs } => format!("{} {rank} {}", block.page, markup(runs)),
                Kind::Picture { file, .. } => format!("{} {file}", block.page),
            })
            .collect();
        assert_eq!(
            blocks,
            [
                "1 7 ক্ষুদ্র বাংলা র\u{200D}্য&amp;lt; &amp;bogus; &amp;",
                "1 7 Leith 5.6 m",
                "1 picture-0001.png",
                "1 picture-0001.png",
                "2 4 Cut <b>off</b>",
            ]
        );
        assert_eq!(pages.into_inner().unwrap(), [1, 2]);
    }

    #[test]
    fn an_odd_file_name_converts() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("name");
        let plain = make_pdf(&mutool, &folder.0, "<p>Here it is.</p>");
        let odd = folder.0.join("-i 50% & café's বই %03d.pdf");
        std::fs::rename(plain, &odd).unwrap();
        assert!(chapters(&unzip(&convert(&mutool, &odd).unwrap())).contains("<p>Here it is.</p>"));
    }

    #[test]
    fn a_language_is_only_taken_when_it_is_one() {
        assert_eq!(language_code("(bn-BD)\n").as_deref(), Some("bn-BD"));
        for shown in ["null", "()", "(\"/><x)", "(english text)", "<FEFF>"] {
            assert_eq!(language_code(shown), None, "{shown}");
        }
    }

    #[test]
    fn a_scan_is_refused() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("scan");
        let mut picture = b"P5 24 16 255\n".to_vec();
        picture.extend([90; 24 * 16]);
        std::fs::write(folder.0.join("page.pgm"), picture).unwrap();
        run_tool(
            &mutool,
            &folder.0,
            &["convert", "-o", "scan.pdf", "page.pgm"],
        );
        assert_eq!(
            convert(&mutool, &folder.0.join("scan.pdf")).unwrap_err(),
            "This PDF holds pictures of pages, not text. Convert it to JPG instead"
        );
        assert!(!folder.0.join("scan.epub").exists());
    }

    #[test]
    fn a_locked_pdf_is_refused() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("locked");
        make_pdf(&mutool, &folder.0, "<p>Secret.</p>");
        run_tool(
            &mutool,
            &folder.0,
            &[
                "clean",
                "-E",
                "aes-256",
                "-U",
                "a",
                "-O",
                "b",
                "book.pdf",
                "locked.pdf",
            ],
        );
        assert_eq!(
            convert(&mutool, &folder.0.join("locked.pdf")).unwrap_err(),
            "This PDF is locked with a password"
        );
        assert!(!folder.0.join("locked.epub").exists());
    }

    #[test]
    fn a_file_that_is_not_a_pdf_is_refused() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("fake");
        for (name, content) in [
            ("empty.pdf", ""),
            ("page.pdf", "<html><body><p>Not found</p></body></html>"),
        ] {
            std::fs::write(folder.0.join(name), content).unwrap();
            assert_eq!(
                convert(&mutool, &folder.0.join(name)).unwrap_err(),
                "This file is damaged or isn't really a PDF file"
            );
        }
        assert_eq!(std::fs::read_dir(&folder.0).unwrap().count(), 2);
    }

    #[test]
    fn stopping_works() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("stop");
        let pages: String = (0..300)
            .map(|page| format!("<p class=\"n\">Fact {}.</p>", page * page))
            .collect();
        let pdf = make_pdf(&mutool, &folder.0, &pages);
        let out = folder.0.join("stop.epub");
        let stop = AtomicBool::new(false);
        let last = Mutex::new(0.0);
        let result = from_pdf(&mutool, &pdf, &out, "Stop", &stop, &|done| {
            *last.lock().unwrap() = done;
            stop.store(true, Ordering::Relaxed);
        });
        assert_eq!(result.unwrap_err(), STOPPED);
        let last = *last.lock().unwrap();
        assert!(last > 0.0 && last < 0.2, "it went on after Stop");
        assert!(!out.exists());
    }

    #[cfg(unix)]
    #[test]
    fn stopping_ends_a_program_that_hangs() {
        use std::os::unix::fs::PermissionsExt;
        let folder = Folder::new("hang");
        let slow = folder.0.join("slow");
        std::fs::write(&slow, "#!/bin/sh\nexec sleep 20\n").unwrap();
        std::fs::set_permissions(&slow, std::fs::Permissions::from_mode(0o755)).unwrap();
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(200));
                stop.store(true, Ordering::Relaxed);
            });
            let out = folder.0.join("out.epub");
            assert_eq!(
                from_pdf(&slow, Path::new("a.pdf"), &out, "Slow", &stop, &|_| {}).unwrap_err(),
                STOPPED
            );
            assert!(!out.exists());
        });
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn a_long_book_stays_quick() {
        let Some(mutool) = mutool() else { return };
        let folder = Folder::new("long");
        let words =
            "The harbour lights went out one after another, all along the quay. ".repeat(20);
        let pages: String = (0..600)
            .map(|page| format!("<p class=\"n\">Fact {}. {words}</p>", page * page))
            .collect();
        let pdf = make_pdf(&mutool, &folder.0, &pages);
        let steps = Mutex::new(Vec::new());
        let out = folder.0.join("long.epub");
        let started = Instant::now();
        from_pdf(
            &mutool,
            &pdf,
            &out,
            "Long",
            &AtomicBool::new(false),
            &|done| {
                steps.lock().unwrap().push(done);
            },
        )
        .unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        let steps = steps.into_inner().unwrap();
        assert!(steps.len() > 500 && steps.windows(2).all(|pair| pair[0] <= pair[1]));
        assert_eq!(steps.last(), Some(&1.0));
        assert_eq!(chapters(&unzip(&out)).matches("Fact ").count(), 600);
    }
}
