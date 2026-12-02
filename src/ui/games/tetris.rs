//! Tetris: seven falling pieces on a ten-wide well, cleared a line at a time.

use eframe::egui::{Color32, CornerRadius, Painter, Pos2, Rect, Stroke};

use super::{backdrop, cell_rect, next_rand, Keys, Phase};

pub(super) const COLS: i32 = 10;
pub(super) const ROWS: i32 = 20;

/// The seven pieces as cell offsets in a four-by-four box, so one rotation
/// rule turns every one of them.
const SHAPES: [[(i32, i32); 4]; 7] = [
    [(0, 1), (1, 1), (2, 1), (3, 1)], // I
    [(0, 0), (1, 0), (0, 1), (1, 1)], // O
    [(0, 0), (1, 0), (2, 0), (1, 1)], // T
    [(1, 0), (2, 0), (0, 1), (1, 1)], // S
    [(0, 0), (1, 0), (1, 1), (2, 1)], // Z
    [(0, 0), (0, 1), (1, 1), (2, 1)], // J
    [(2, 0), (0, 1), (1, 1), (2, 1)], // L
];

#[derive(Clone)]
pub(super) struct Tetris {
    cells: [[u8; COLS as usize]; ROWS as usize],
    piece: [(i32, i32); 4],
    kind: usize,
    next: usize,
    pos: (i32, i32),
    score: u32,
    best: u32,
    lines: u32,
    phase: Phase,
    fall: f32,
    repeat: f32,
    seed: u32,
}

impl Tetris {
    pub(super) fn new() -> Self {
        let mut game = Self {
            cells: [[0; COLS as usize]; ROWS as usize],
            piece: SHAPES[0],
            kind: 0,
            next: 0,
            pos: (3, 0),
            score: 0,
            best: 0,
            lines: 0,
            phase: Phase::Ready,
            fall: 0.0,
            repeat: 0.0,
            seed: 0x2545_F491,
        };
        game.reset();
        game
    }

    pub(super) fn reset(&mut self) {
        self.cells = [[0; COLS as usize]; ROWS as usize];
        self.score = 0;
        self.lines = 0;
        self.fall = 0.0;
        self.repeat = 0.0;
        self.phase = Phase::Ready;
        self.next = (next_rand(&mut self.seed) % 7) as usize;
        self.spawn();
    }

    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    pub(super) fn stats(&self) -> String {
        format!(
            "Score {}  ·  Best {}  ·  Lines {}",
            self.score, self.best, self.lines
        )
    }

    pub(super) fn update(&mut self, keys: Keys, dt: f32) {
        if keys.action {
            match self.phase {
                Phase::Ready | Phase::Paused => self.phase = Phase::Playing,
                Phase::Over | Phase::Won => self.reset(),
                Phase::Playing => self.hard_drop(),
            }
        }
        if keys.pause {
            match self.phase {
                Phase::Playing => self.phase = Phase::Paused,
                Phase::Paused => self.phase = Phase::Playing,
                _ => {}
            }
        }
        if self.phase != Phase::Playing {
            return;
        }

        if keys.left {
            self.shift(-1, 0);
            self.repeat = 0.0;
        }
        if keys.right {
            self.shift(1, 0);
            self.repeat = 0.0;
        }
        if keys.up {
            self.rotate();
        }
        // A held arrow walks the piece along, the way every Tetris does; a tap
        // already moved it above, so the repeat starts from zero.
        if keys.left_held || keys.right_held {
            self.repeat += dt;
            if self.repeat >= 0.10 {
                self.repeat = 0.0;
                self.shift(if keys.left_held { -1 } else { 1 }, 0);
            }
        } else {
            self.repeat = 0.0;
        }

        let pace = if keys.down_held {
            0.055
        } else {
            (0.66 - (self.lines as f32 / 10.0) * 0.05).max(0.14)
        };
        self.fall += dt;
        while self.fall >= pace && self.phase == Phase::Playing {
            self.fall -= pace;
            if !self.shift(0, 1) {
                self.lock();
            }
        }
    }

    fn collides(&self, cells: [(i32, i32); 4], (px, py): (i32, i32)) -> bool {
        cells.iter().any(|(cx, cy)| {
            let x = px + cx;
            let y = py + cy;
            x < 0
                || x >= COLS
                || y >= ROWS
                || (y >= 0 && self.cells[y as usize][x as usize] != 0)
        })
    }

    fn shift(&mut self, dx: i32, dy: i32) -> bool {
        let to = (self.pos.0 + dx, self.pos.1 + dy);
        if self.collides(self.piece, to) {
            return false;
        }
        self.pos = to;
        true
    }

    /// Turns the piece clockwise inside its box and pulls it back to the box's
    /// corner, so a rotated piece never drifts a column to the right.
    fn rotate(&mut self) {
        if self.kind == 1 {
            return;
        }
        let mut turned = [(0, 0); 4];
        for (index, cell) in self.piece.iter().enumerate() {
            let (x, y) = *cell;
            turned[index] = (3 - y, x);
        }
        let min_x = turned.iter().map(|(x, _)| *x).min().unwrap_or(0);
        let min_y = turned.iter().map(|(_, y)| *y).min().unwrap_or(0);
        for cell in &mut turned {
            cell.0 -= min_x;
            cell.1 -= min_y;
        }
        if !self.collides(turned, self.pos) {
            self.piece = turned;
        }
    }

    fn hard_drop(&mut self) {
        while self.shift(0, 1) {}
        self.lock();
    }

    fn lock(&mut self) {
        for (x, y) in self.piece {
            let (bx, by) = (self.pos.0 + x, self.pos.1 + y);
            if by >= 0 {
                self.cells[by as usize][bx as usize] = self.kind as u8 + 1;
            }
        }

        // Clear from the bottom up; a cleared row shifts everything above it
        // down, so the same index is checked again rather than stepped past.
        let mut cleared = 0u32;
        let mut row = ROWS - 1;
        while row >= 0 {
            if self.cells[row as usize].iter().all(|cell| *cell != 0) {
                for above in (0..row).rev() {
                    self.cells[(above + 1) as usize] = self.cells[above as usize];
                }
                self.cells[0] = [0; COLS as usize];
                cleared += 1;
            } else {
                row -= 1;
            }
        }
        if cleared > 0 {
            let level = 1 + self.lines / 10;
            self.score += [0, 100, 300, 500, 800][cleared as usize] * level;
            self.lines += cleared;
        }
        self.spawn();
    }

    fn spawn(&mut self) {
        self.kind = self.next;
        self.next = (next_rand(&mut self.seed) % 7) as usize;
        self.piece = SHAPES[self.kind];
        self.pos = (3, 0);
        if self.collides(self.piece, self.pos) {
            self.phase = Phase::Over;
            self.best = self.best.max(self.score);
        }
    }

    pub(super) fn draw(&self, painter: &Painter, board: Rect, cell: f32) {
        backdrop(painter, board);

        let rule = Stroke::new(1.0_f32, Color32::from_rgba_unmultiplied(246, 238, 222, 16));
        for col in 1..COLS {
            let x = board.left() + col as f32 * cell;
            painter.line_segment(
                [Pos2::new(x, board.top()), Pos2::new(x, board.bottom())],
                rule,
            );
        }
        for row in 1..ROWS {
            let y = board.top() + row as f32 * cell;
            painter.line_segment(
                [Pos2::new(board.left(), y), Pos2::new(board.right(), y)],
                rule,
            );
        }

        for (row, cells) in self.cells.iter().enumerate() {
            for (col, kind) in cells.iter().enumerate() {
                if *kind != 0 {
                    block(painter, board, cell, col as i32, row as i32, *kind as usize - 1);
                }
            }
        }
        for (x, y) in self.piece {
            let (bx, by) = (self.pos.0 + x, self.pos.1 + y);
            if by >= 0 {
                block(painter, board, cell, bx, by, self.kind);
            }
        }
    }
}

/// One settled or falling square, in the shade of its piece.
fn block(painter: &Painter, board: Rect, cell: f32, x: i32, y: i32, kind: usize) {
    let rect = cell_rect(board, cell, x, y).shrink(cell * 0.07);
    painter.rect_filled(
        rect,
        CornerRadius::same((cell * 0.2) as u8),
        shade(kind),
    );
}

/// The seven pieces in their arcade colours, inside the board only.
fn shade(kind: usize) -> Color32 {
    const SHADES: [Color32; 7] = [
        Color32::from_rgb(0x4E, 0xE3, 0xE8), // I, cyan
        Color32::from_rgb(0xF2, 0xC9, 0x4C), // O, yellow
        Color32::from_rgb(0xA6, 0x6B, 0xE0), // T, purple
        Color32::from_rgb(0x6F, 0xCF, 0x6F), // S, green
        Color32::from_rgb(0xE0, 0x60, 0x5A), // Z, red
        Color32::from_rgb(0x5B, 0x86, 0xE5), // J, blue
        Color32::from_rgb(0xF2, 0x99, 0x4A), // L, orange
    ];
    SHADES[kind.min(SHADES.len() - 1)]
}
