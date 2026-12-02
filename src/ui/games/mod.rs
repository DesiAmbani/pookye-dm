//! The arcade: Tetris, Snake and Pac-Man, drawn in the interface's palette.
//!
//! Each game is a small state machine on a cell grid: it reads the arrow keys
//! (or WASD) and paints through the row's painter, so the whole page stays flat
//! and the games share the same backdrop, overlay and score line. State lives in
//! egui's temporary memory, which keeps a game going while you look at the
//! download list and clears it when the window closes.

mod pac;
mod snake;
mod tetris;

use eframe::egui::{
    self, Color32, CornerRadius, Key, Painter, Rect, RichText, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use crate::brand;
use crate::widgets::{card, chip, page_heading, pill, Pill};

/// The backdrop every board paints on.
pub(super) const BOARD: Color32 = Color32::from_rgb(0x0C, 0x0B, 0x0D);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Pick {
    Tetris,
    Snake,
    Pac,
}

/// Where a game stands, shared so the page can label it once for all three.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Ready,
    Playing,
    Paused,
    Over,
    Won,
}

impl Phase {
    fn text(self) -> &'static str {
        match self {
            Phase::Ready => "Ready",
            Phase::Playing => "Playing",
            Phase::Paused => "Paused",
            Phase::Over => "Game over",
            Phase::Won => "Cleared",
        }
    }

    fn tone(self) -> Color32 {
        match self {
            Phase::Playing => brand::ACCENT_BRIGHT,
            Phase::Ready | Phase::Paused => brand::MUTED,
            Phase::Over => Color32::from_rgb(0xFF, 0x8F, 0x9E),
            Phase::Won => Color32::from_rgb(0x7A, 0xE0, 0xB0),
        }
    }
}

/// This frame's keystrokes, read once and shared by the three games.
#[derive(Clone, Copy, Default)]
pub(super) struct Keys {
    pub up: bool,
    pub down: bool,
    pub left: bool,
    pub right: bool,
    pub left_held: bool,
    pub right_held: bool,
    pub down_held: bool,
    pub action: bool,
    pub pause: bool,
}

impl Keys {
    fn read(ui: &Ui) -> Self {
        ui.input(|input| Self {
            up: input.key_pressed(Key::ArrowUp) || input.key_pressed(Key::W),
            down: input.key_pressed(Key::ArrowDown) || input.key_pressed(Key::S),
            left: input.key_pressed(Key::ArrowLeft) || input.key_pressed(Key::A),
            right: input.key_pressed(Key::ArrowRight) || input.key_pressed(Key::D),
            left_held: input.key_down(Key::ArrowLeft) || input.key_down(Key::A),
            right_held: input.key_down(Key::ArrowRight) || input.key_down(Key::D),
            down_held: input.key_down(Key::ArrowDown) || input.key_down(Key::S),
            action: input.key_pressed(Key::Space) || input.key_pressed(Key::Enter),
            pause: input.key_pressed(Key::P),
        })
    }
}

#[derive(Clone)]
struct Arcade {
    pick: Pick,
    tetris: tetris::Tetris,
    snake: snake::Snake,
    pac: pac::Pac,
}

impl Default for Arcade {
    fn default() -> Self {
        Self::new()
    }
}

impl Arcade {
    fn new() -> Self {
        Self {
            pick: Pick::Tetris,
            tetris: tetris::Tetris::new(),
            snake: snake::Snake::new(),
            pac: pac::Pac::new(),
        }
    }

    fn reset(&mut self) {
        match self.pick {
            Pick::Tetris => self.tetris.reset(),
            Pick::Snake => self.snake.reset(),
            Pick::Pac => self.pac.reset(),
        }
    }

    /// The grid the picked game draws, so one body of layout serves all three.
    fn dims(&self) -> (i32, i32) {
        match self.pick {
            Pick::Tetris => (tetris::COLS, tetris::ROWS),
            Pick::Snake => (snake::COLS, snake::ROWS),
            Pick::Pac => (pac::COLS, pac::ROWS),
        }
    }

    fn stats(&self) -> String {
        match self.pick {
            Pick::Tetris => self.tetris.stats(),
            Pick::Snake => self.snake.stats(),
            Pick::Pac => self.pac.stats(),
        }
    }

    /// The key line: the controls while a game is running, and only the way
    /// out of whatever it is waiting on otherwise.
    fn hint(&self) -> &'static str {
        match self.phase() {
            Phase::Ready => "Space or Enter starts · Arrow keys or WASD move",
            Phase::Paused => "Space or Enter carries on · P toggles pause",
            Phase::Over | Phase::Won => "Space or Enter starts a new game",
            Phase::Playing => match self.pick {
                Pick::Tetris => {
                    "← → move · ↑ rotate · ↓ soft drop · Space hard drop · P pause"
                }
                Pick::Snake => "Arrow keys or WASD turn · P pauses",
                Pick::Pac => "Arrow keys or WASD move · P pauses",
            },
        }
    }

    fn phase(&self) -> Phase {
        match self.pick {
            Pick::Tetris => self.tetris.phase(),
            Pick::Snake => self.snake.phase(),
            Pick::Pac => self.pac.phase(),
        }
    }

    fn advance(&mut self, ui: &mut Ui, rect: Rect, cell: f32, keys: Keys, dt: f32) {
        match self.pick {
            Pick::Tetris => {
                self.tetris.update(keys, dt);
                self.tetris.draw(ui.painter(), rect, cell);
            }
            Pick::Snake => {
                self.snake.update(keys, dt);
                self.snake.draw(ui.painter(), rect, cell);
            }
            Pick::Pac => {
                self.pac.update(keys, dt);
                self.pac.draw(ui.painter(), rect, cell);
            }
        }
    }
}

pub(crate) fn draw(ui: &mut Ui) {
    let id = egui::Id::new("pdm-arcade");
    let mut arcade = ui
        .ctx()
        .data_mut(|data| data.remove_temp::<Arcade>(id))
        .unwrap_or_else(Arcade::new);
    let keys = Keys::read(ui);
    // A frame that took a stall must not run the games forward by a second.
    let dt = ui.input(|input| input.stable_dt).min(0.1);

    page_heading(
        ui,
        "Arcade",
        "Three small games: classic colours, the manager's chrome.",
    );
    ui.add_space(12.0);

    card(ui, |ui| {
        ui.horizontal(|ui| {
            for (pick, label) in [
                (Pick::Tetris, "Tetris"),
                (Pick::Snake, "Snake"),
                (Pick::Pac, "Pac-Man"),
            ] {
                if chip(ui, label, arcade.pick == pick) {
                    arcade.pick = pick;
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if pill(ui, "New game", Pill::Quiet) {
                    arcade.reset();
                }
            });
        });

        ui.add_space(9.0);
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(arcade.stats())
                    .font(brand::medium(12.0))
                    .color(brand::INK),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(arcade.phase().text())
                        .font(brand::medium(11.0))
                        .color(arcade.phase().tone()),
                );
            });
        });
        ui.label(RichText::new(arcade.hint()).size(10.4).color(brand::DIM));
        ui.add_space(10.0);

        // One cell size from the grid and the room left, so all three games
        // share the card and none of them needs its own layout.
        let (cols, rows) = arcade.dims();
        let room = ui.available_size();
        let cell = ((room.x - 2.0) / cols as f32)
            .min((room.y - 4.0) / rows as f32)
            .clamp(6.0, 30.0);
        let board = Vec2::new(cols as f32 * cell, rows as f32 * cell);
        ui.horizontal(|ui| {
            ui.add_space(((ui.available_width() - board.x) * 0.5).max(0.0));
            let (rect, _) = ui.allocate_exact_size(board, Sense::hover());
            arcade.advance(ui, rect, cell, keys, dt);
        });
    });

    if arcade.phase() == Phase::Playing {
        ui.ctx().request_repaint();
    }
    ui.ctx().data_mut(|data| data.insert_temp(id, arcade));
}

/// The rectangle of one grid cell on a board.
pub(super) fn cell_rect(board: Rect, cell: f32, x: i32, y: i32) -> Rect {
    Rect::from_min_size(
        board.min + Vec2::new(x as f32 * cell, y as f32 * cell),
        Vec2::splat(cell),
    )
}

/// The flat well a board sits in.
pub(super) fn backdrop(painter: &Painter, rect: Rect) {
    painter.rect_filled(rect, CornerRadius::same(brand::R_CARD), BOARD);
    painter.rect_stroke(
        rect,
        CornerRadius::same(brand::R_CARD),
        Stroke::new(1.0_f32, brand::hairline()),
        StrokeKind::Inside,
    );
}

/// A tiny deterministic generator, so no crate is needed for food and pieces.
pub(super) fn next_rand(seed: &mut u32) -> u32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    *seed >> 8
}
