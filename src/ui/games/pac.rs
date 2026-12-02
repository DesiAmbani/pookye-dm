//! Pac-Man: a fixed maze, three ghosts and a handful of power pellets.

use eframe::egui::{self, Color32, CornerRadius, Painter, Rect, Stroke, Vec2};

use super::{backdrop, cell_rect, Keys, Phase, BOARD};

pub(super) const COLS: i32 = 19;
pub(super) const ROWS: i32 = 15;

/// `#` wall, `.` pellet, `o` power pellet, anything else open floor.
const MAZE: [&str; ROWS as usize] = [
    "###################",
    "#........#........#",
    "#.##.###.#.###.##.#",
    "#o##.###.#.###.##o#",
    "#.................#",
    "#.##.#.#####.#.##.#",
    "#....#...#...#....#",
    "####.###.#.###.####",
    "#......#...#......#",
    "####.#.......#.####",
    "#......#####......#",
    "#.####.#...#.####.#",
    "#.#....#...#....#.#",
    "#o................#",
    "###################",
];

const PAC_START: (i32, i32) = (9, 11);
const GHOST_HOMES: [(i32, i32); 3] = [(9, 9), (8, 9), (10, 9)];

/// The arcade's own colours, kept inside the board: a blue maze, a yellow
/// Pac-Man and the four ghosts everybody recognises.
const WALL_BLUE: Color32 = Color32::from_rgb(0x1E, 0x33, 0x7A);
const PAC_YELLOW: Color32 = Color32::from_rgb(0xFF, 0xD1, 0x4D);
const GHOSTS: [Color32; 3] = [
    Color32::from_rgb(0xE8, 0x4B, 0x4B),
    Color32::from_rgb(0xF2, 0x8F, 0xC0),
    Color32::from_rgb(0x4F, 0xC9, 0xD8),
];
const FRIGHTENED: Color32 = Color32::from_rgb(0x4A, 0x5B, 0xD8);
const PELLET_COLOUR: Color32 = Color32::from_rgb(0xE8, 0xDC, 0xC0);

/// Wall, floor, pellet and power pellet.
const WALL: u8 = 0;
const FLOOR: u8 = 1;
const PELLET: u8 = 2;
const POWER: u8 = 3;

#[derive(Clone)]
struct Ghost {
    pos: (i32, i32),
    dir: (i32, i32),
    home: (i32, i32),
}

#[derive(Clone)]
pub(super) struct Pac {
    tiles: [[u8; COLS as usize]; ROWS as usize],
    pac: (i32, i32),
    dir: (i32, i32),
    want: (i32, i32),
    ghosts: Vec<Ghost>,
    score: u32,
    best: u32,
    lives: u8,
    frightened: f32,
    anim: f32,
    phase: Phase,
    clock: f32,
    ghost_clock: f32,
}

impl Pac {
    pub(super) fn new() -> Self {
        let mut game = Self {
            tiles: [[FLOOR; COLS as usize]; ROWS as usize],
            pac: PAC_START,
            dir: (0, 0),
            want: (0, 0),
            ghosts: Vec::new(),
            score: 0,
            best: 0,
            lives: 3,
            frightened: 0.0,
            anim: 0.0,
            phase: Phase::Ready,
            clock: 0.0,
            ghost_clock: 0.0,
        };
        game.reset();
        game
    }

    pub(super) fn reset(&mut self) {
        for (row, line) in MAZE.iter().enumerate() {
            for (col, spot) in line.chars().enumerate() {
                self.tiles[row][col] = match spot {
                    '#' => WALL,
                    '.' => PELLET,
                    'o' => POWER,
                    _ => FLOOR,
                };
            }
        }
        // Nobody should start standing on a pellet or inside a wall.
        let starts = GHOST_HOMES.iter().chain(std::iter::once(&PAC_START));
        for (x, y) in starts {
            self.tiles[*y as usize][*x as usize] = FLOOR;
        }
        self.ghosts = GHOST_HOMES
            .iter()
            .enumerate()
            .map(|(index, home)| Ghost {
                pos: *home,
                dir: [(0, -1), (0, 1), (-1, 0)][index],
                home: *home,
            })
            .collect();
        self.pac = PAC_START;
        self.dir = (0, 0);
        self.want = (0, 0);
        self.score = 0;
        self.lives = 3;
        self.frightened = 0.0;
        self.anim = 0.0;
        self.clock = 0.0;
        self.ghost_clock = 0.0;
        self.phase = Phase::Ready;
    }

    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    pub(super) fn stats(&self) -> String {
        format!(
            "Score {}  ·  Best {}  ·  Lives {}  ·  {} left",
            self.score,
            self.best,
            self.lives,
            self.pellets()
        )
    }

    pub(super) fn update(&mut self, keys: Keys, dt: f32) {
        self.anim += dt;
        if keys.action {
            match self.phase {
                Phase::Ready | Phase::Paused => self.phase = Phase::Playing,
                Phase::Over | Phase::Won => self.reset(),
                Phase::Playing => {}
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

        self.frightened = (self.frightened - dt).max(0.0);
        if keys.up {
            self.want = (0, -1);
        }
        if keys.down {
            self.want = (0, 1);
        }
        if keys.left {
            self.want = (-1, 0);
        }
        if keys.right {
            self.want = (1, 0);
        }

        self.clock += dt;
        while self.clock >= 0.15 && self.phase == Phase::Playing {
            self.clock -= 0.15;
            self.step_pac();
        }
        let pace = if self.frightened > 0.0 { 0.26 } else { 0.20 };
        self.ghost_clock += dt;
        while self.ghost_clock >= pace && self.phase == Phase::Playing {
            self.ghost_clock -= pace;
            self.step_ghosts();
        }
    }

    /// Whether Pac-Man may move one tile from `from` in `dir`.
    fn open(&self, (x, y): (i32, i32), (dx, dy): (i32, i32)) -> bool {
        let (nx, ny) = (x + dx, y + dy);
        if nx < 0 || ny < 0 || nx >= COLS || ny >= ROWS {
            return false;
        }
        self.tiles[ny as usize][nx as usize] != WALL
    }

    fn step_pac(&mut self) {
        // The wanted turn is kept, not dropped: pressing into a wall waits for
        // the corridor to open rather than needing a second press.
        if self.want != (0, 0) && self.open(self.pac, self.want) {
            self.dir = self.want;
        }
        if self.dir != (0, 0) && self.open(self.pac, self.dir) {
            self.pac = (self.pac.0 + self.dir.0, self.pac.1 + self.dir.1);
            self.eat();
        }
        self.hit_check();
    }

    fn eat(&mut self) {
        let (x, y) = self.pac;
        match self.tiles[y as usize][x as usize] {
            PELLET => {
                self.tiles[y as usize][x as usize] = FLOOR;
                self.score += 10;
            }
            POWER => {
                self.tiles[y as usize][x as usize] = FLOOR;
                self.score += 50;
                self.frightened = 7.0;
            }
            _ => {}
        }
        if self.pellets() == 0 {
            self.phase = Phase::Won;
            self.best = self.best.max(self.score);
        }
    }

    fn pellets(&self) -> usize {
        self.tiles
            .iter()
            .flatten()
            .filter(|tile| **tile == PELLET || **tile == POWER)
            .count()
    }

    /// One ghost and Pac-Man on one tile is a catch: a life, or 200 points
    /// while a power pellet is still in force.
    fn hit_check(&mut self) {
        let Some(index) = self
            .ghosts
            .iter()
            .position(|ghost| ghost.pos == self.pac)
        else {
            return;
        };
        if self.frightened > 0.0 {
            self.score += 200;
            let home = self.ghosts[index].home;
            self.ghosts[index].pos = home;
            self.ghosts[index].dir = (0, 0);
            return;
        }
        if self.lives > 1 {
            self.lives -= 1;
            self.respawn();
            // Play waits on Space, so the catch is never instantly repeated.
            self.phase = Phase::Paused;
        } else {
            self.lives = 0;
            self.phase = Phase::Over;
            self.best = self.best.max(self.score);
        }
    }

    fn respawn(&mut self) {
        self.pac = PAC_START;
        self.dir = (0, 0);
        self.want = (0, 0);
        self.frightened = 0.0;
        self.clock = 0.0;
        self.ghost_clock = 0.0;
        for (index, ghost) in self.ghosts.iter_mut().enumerate() {
            ghost.pos = ghost.home;
            ghost.dir = [(0, -1), (0, 1), (-1, 0)][index];
        }
    }

    /// Each ghost takes the turn that closes on Pac-Man, or the one that opens
    /// the gap while frightened; it never doubles back unless boxed in.
    fn step_ghosts(&mut self) {
        let scared = self.frightened > 0.0;
        for index in 0..self.ghosts.len() {
            let pos = self.ghosts[index].pos;
            let back = self.ghosts[index].dir;
            let mut best: Option<((i32, i32), i32)> = None;
            for dir in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                if !self.open(pos, dir) {
                    continue;
                }
                if dir == (-back.0, -back.1) && back != (0, 0) {
                    continue;
                }
                let (nx, ny) = (pos.0 + dir.0, pos.1 + dir.1);
                let distance = (nx - self.pac.0).abs() + (ny - self.pac.1).abs();
                let distance = if scared { -distance } else { distance };
                if best.map_or(true, |(_, current)| distance < current) {
                    best = Some((dir, distance));
                }
            }
            let dir = best
                .map(|(dir, _)| dir)
                .unwrap_or((-back.0, -back.1));
            self.ghosts[index].dir = dir;
            self.ghosts[index].pos = (pos.0 + dir.0, pos.1 + dir.1);
        }
        self.hit_check();
    }

    pub(super) fn draw(&self, painter: &Painter, board: Rect, cell: f32) {
        backdrop(painter, board);

        for (row, line) in self.tiles.iter().enumerate() {
            for (col, tile) in line.iter().enumerate() {
                let rect = cell_rect(board, cell, col as i32, row as i32);
                match *tile {
                    WALL => {
                        painter.rect_filled(
                            rect.shrink(cell * 0.05),
                            CornerRadius::same((cell * 0.16) as u8),
                            WALL_BLUE,
                        );
                    }
                    PELLET => {
                        painter.circle_filled(
                            rect.center(),
                            (cell * 0.10).max(1.3),
                            PELLET_COLOUR,
                        );
                    }
                    POWER => {
                        painter.circle_filled(
                            rect.center(),
                            (cell * 0.23).max(2.2),
                            PAC_YELLOW,
                        );
                    }
                    _ => {}
                }
            }
        }

        for (index, ghost) in self.ghosts.iter().enumerate() {
            let rect = cell_rect(board, cell, ghost.pos.0, ghost.pos.1).shrink(cell * 0.16);
            let colour = if self.frightened > 0.0 {
                FRIGHTENED
            } else {
                GHOSTS[index % GHOSTS.len()]
            };
            painter.rect_filled(rect, CornerRadius::same((cell * 0.3) as u8), colour);
            let eye = (cell * 0.075).max(1.0);
            let apart = cell * 0.15;
            painter.circle_filled(rect.center() + Vec2::new(-apart, -cell * 0.1), eye, BOARD);
            painter.circle_filled(rect.center() + Vec2::new(apart, -cell * 0.1), eye, BOARD);
        }

        self.draw_pac(painter, board, cell);
    }

    fn draw_pac(&self, painter: &Painter, board: Rect, cell: f32) {
        let rect = cell_rect(board, cell, self.pac.0, self.pac.1).shrink(cell * 0.12);
        let centre = rect.center();
        let radius = rect.width() * 0.5;
        if self.dir == (0, 0) {
            painter.circle_filled(centre, radius, PAC_YELLOW);
            return;
        }
        let dir = Vec2::new(self.dir.0 as f32, self.dir.1 as f32);
        let perp = Vec2::new(-dir.y, dir.x);
        // A mouth that opens and closes, so a still frame reads as Pac-Man.
        let mouth = (0.18 + 0.24 * (self.anim * 9.0).sin().abs()).clamp(0.12, 0.6);
        let upper = centre + (dir * mouth.cos() + perp * mouth.sin()) * radius * 0.72;
        let lower = centre + (dir * mouth.cos() - perp * mouth.sin()) * radius * 0.72;
        painter.circle_filled(centre, radius, PAC_YELLOW);
        painter.add(egui::Shape::convex_polygon(
            vec![centre, upper, centre + dir * radius, lower],
            BOARD,
            Stroke::NONE,
        ));
    }
}
