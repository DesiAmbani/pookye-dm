//! Snake: eat, grow, and keep off the walls and your own tail.

use eframe::egui::{Color32, CornerRadius, Painter, Rect};

use super::{backdrop, cell_rect, next_rand, Keys, Phase};
use crate::brand;

pub(super) const COLS: i32 = 24;
pub(super) const ROWS: i32 = 16;

/// The snake of the original phones: bright green with a paler head, and a red
/// bite to chase, kept inside the board.
const SNAKE_HEAD: Color32 = Color32::from_rgb(0xA8, 0xE0, 0x63);
const SNAKE_BODY: Color32 = Color32::from_rgb(0x5E, 0xB4, 0x4C);
const SNAKE_TAIL: Color32 = Color32::from_rgb(0x2E, 0x7D, 0x4F);
const FOOD: Color32 = Color32::from_rgb(0xE0, 0x60, 0x5A);

#[derive(Clone)]
pub(super) struct Snake {
    body: Vec<(i32, i32)>,
    dir: (i32, i32),
    want: (i32, i32),
    food: (i32, i32),
    score: u32,
    best: u32,
    phase: Phase,
    clock: f32,
    seed: u32,
}

impl Snake {
    pub(super) fn new() -> Self {
        let mut game = Self {
            body: Vec::new(),
            dir: (1, 0),
            want: (1, 0),
            food: (0, 0),
            score: 0,
            best: 0,
            phase: Phase::Ready,
            clock: 0.0,
            seed: 0x9E37_79B9,
        };
        game.reset();
        game
    }

    pub(super) fn reset(&mut self) {
        let (x, y) = (COLS / 2, ROWS / 2);
        self.body = vec![(x, y), (x - 1, y), (x - 2, y)];
        self.dir = (1, 0);
        self.want = (1, 0);
        self.score = 0;
        self.clock = 0.0;
        self.phase = Phase::Ready;
        self.place_food();
    }

    pub(super) fn phase(&self) -> Phase {
        self.phase
    }

    pub(super) fn stats(&self) -> String {
        format!(
            "Score {}  ·  Best {}  ·  {} long",
            self.score,
            self.best,
            self.body.len()
        )
    }

    pub(super) fn update(&mut self, keys: Keys, dt: f32) {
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

        // A turn into the body is refused now and remembered, so a quick double
        // tap cannot fold the snake back into itself.
        if keys.up && self.dir != (0, 1) {
            self.want = (0, -1);
        }
        if keys.down && self.dir != (0, -1) {
            self.want = (0, 1);
        }
        if keys.left && self.dir != (1, 0) {
            self.want = (-1, 0);
        }
        if keys.right && self.dir != (-1, 0) {
            self.want = (1, 0);
        }

        if self.phase != Phase::Playing {
            return;
        }
        let pace = (0.16 - self.score as f32 * 0.002).max(0.075);
        self.clock += dt;
        while self.clock >= pace && self.phase == Phase::Playing {
            self.clock -= pace;
            self.step();
        }
    }

    fn step(&mut self) {
        self.dir = self.want;
        let head = (self.body[0].0 + self.dir.0, self.body[0].1 + self.dir.1);
        let wall = head.0 < 0 || head.0 >= COLS || head.1 < 0 || head.1 >= ROWS;
        // The tail moves out of the way this step, so landing on it is legal.
        let tail = self.body.last().copied();
        let bite = self.body.contains(&head) && Some(head) != tail;
        if wall || bite {
            self.phase = Phase::Over;
            self.best = self.best.max(self.score);
            return;
        }

        self.body.insert(0, head);
        if head == self.food {
            self.score += 1;
            self.place_food();
            if self.body.len() as i32 == COLS * ROWS {
                self.phase = Phase::Won;
                self.best = self.best.max(self.score);
            }
        } else {
            self.body.pop();
        }
    }

    fn place_food(&mut self) {
        for _ in 0..400 {
            let x = (next_rand(&mut self.seed) % COLS as u32) as i32;
            let y = (next_rand(&mut self.seed) % ROWS as u32) as i32;
            if !self.body.contains(&(x, y)) {
                self.food = (x, y);
                return;
            }
        }
    }

    pub(super) fn draw(&self, painter: &Painter, board: Rect, cell: f32) {
        backdrop(painter, board);

        let food = cell_rect(board, cell, self.food.0, self.food.1).shrink(cell * 0.29);
        painter.circle_filled(food.center(), (cell * 0.26).max(2.0), FOOD);

        let length = self.body.len().max(1) as f32;
        for (index, (x, y)) in self.body.iter().enumerate() {
            let slug = cell_rect(board, cell, *x, *y).shrink(cell * 0.09);
            let colour = if index == 0 {
                SNAKE_HEAD
            } else {
                brand::mix(
                    SNAKE_BODY,
                    SNAKE_TAIL,
                    (index as f32 / length).min(1.0),
                )
            };
            painter.rect_filled(
                slug,
                CornerRadius::same((cell * 0.28) as u8),
                colour,
            );
        }
    }
}
