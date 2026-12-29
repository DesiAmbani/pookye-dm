//! Palette, typography, flat surfaces and the window backdrop.
//!
//! The interface is mostly charcoal: solid near-black surfaces, no gradients,
//! no frosted sheets and no drop shadows. Warm metal carries the remaining
//! weight — a deep bronze for buttons and selected fills, and one champagne
//! gold reserved for the primary action and the live figures. The brand mark is
//! embedded as a PNG so the binary stays self-contained.

use std::sync::Arc;

use eframe::egui::{
    self, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Frame, Margin,
    Stroke, Vec2,
};

/// The window background: flat charcoal.
pub const BG: Color32 = Color32::from_rgb(0x0A, 0x0A, 0x0B);
/// A flat card / panel surface: charcoal with a hint of warmth.
pub const SURFACE: Color32 = Color32::from_rgb(0x14, 0x14, 0x16);
/// The inside of a text field or a chart, one step below a card.
pub const WELL: Color32 = Color32::from_rgb(0x0E, 0x0D, 0x0F);
/// A raised control or a tile inside a card.
pub const SURFACE_RAISED: Color32 = Color32::from_rgb(0x1D, 0x1C, 0x1E);
/// The secondary colour: a deep bronze used for secondary buttons and selections.
pub const ROSE: Color32 = Color32::from_rgb(0x6B, 0x55, 0x33);
/// A very dark bronze, for selected rows and quiet fills.
pub const ROSE_DEEP: Color32 = Color32::from_rgb(0x2B, 0x23, 0x18);
/// The champagne gold: primary buttons, progress and live figures only.
pub const ACCENT: Color32 = Color32::from_rgb(0xD9, 0xB4, 0x73);
/// A lighter champagne for text that needs to pop on charcoal.
pub const ACCENT_BRIGHT: Color32 = Color32::from_rgb(0xF0, 0xD6, 0x9E);
/// Primary text: warm white rather than pure white.
pub const INK: Color32 = Color32::from_rgb(0xF6, 0xF2, 0xE8);
/// Secondary text.
pub const MUTED: Color32 = Color32::from_rgb(0xC4, 0xB9, 0xA4);
/// Tertiary text, labels and hints. The dimmest tone that still reads at 4.5 to 1
/// on every surface above.
pub const DIM: Color32 = Color32::from_rgb(0x95, 0x8B, 0x78);
/// Text on the gold.
pub const ON_ACCENT: Color32 = Color32::from_rgb(0x1A, 0x13, 0x06);
/// Text that says something went wrong.
pub const BAD: Color32 = Color32::from_rgb(0xE3, 0xA0, 0x8F);
/// A warm amber, kept for one job: a saved file that has gone missing.
pub const WARN: Color32 = Color32::from_rgb(0xE9, 0xA8, 0x4E);

/// One muted tone per network, the first of them the gold. Red is left out: it means failed.
const NETWORKS: [Color32; 6] = [
    ACCENT,
    Color32::from_rgb(0x8A, 0xA8, 0xC4),
    Color32::from_rgb(0x72, 0xB3, 0xA0),
    Color32::from_rgb(0xB5, 0x8B, 0xA6),
    Color32::from_rgb(0xA3, 0xB0, 0x6A),
    Color32::from_rgb(0xBC, 0x85, 0x60),
];

/// The colour of a network, the same on every screen. `index` is the adapter's place in
/// the list of adapters; `engine::adapters::place` finds it for a download's network.
pub fn network(index: usize) -> Color32 {
    NETWORKS[index % NETWORKS.len()]
}

/// The sidebar and status bar: one step off the background, edge to edge.
pub const PANEL: Color32 = Color32::from_rgb(0x10, 0x10, 0x11);

/// One set of window metrics, so every bar and page lines up.
pub const TITLE_H: f32 = 48.0;
pub const SIDEBAR_W: f32 = 220.0;
pub const STATUS_H: f32 = 32.0;
pub const PAGE_PAD: i8 = 24;

pub const R_CARD: u8 = 12;
pub const R_TILE: u8 = 8;
pub const R_PILL: u8 = 8;

/// The height of a button, a field and a navigation row.
pub const CONTROL_H: f32 = 32.0;
/// Text sizes: a page's title, a card's title, text, and labels and hints.
pub const TITLE: f32 = 24.0;
pub const HEAD: f32 = 14.0;
pub const BODY: f32 = 13.0;
pub const SMALL: f32 = 12.0;

/// The standard card surface.
pub fn glass() -> Color32 {
    SURFACE
}

/// A raised control surface, one step above a card.
pub fn glass_raised() -> Color32 {
    SURFACE_RAISED
}

/// The 1 px rule drawn around flat surfaces.
pub fn hairline() -> Color32 {
    Color32::from_rgb(0x2D, 0x2A, 0x24)
}

/// The standard card surface: flat fill, hairline, no shadow.
pub fn card_frame() -> Frame {
    Frame::new()
        .fill(glass())
        .stroke(Stroke::new(1.0_f32, hairline()))
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(Margin::same(16))
}

/// A card used inside another card.
pub fn tile_frame() -> Frame {
    Frame::new()
        .fill(glass_raised())
        .stroke(Stroke::new(1.0_f32, hairline()))
        .corner_radius(CornerRadius::same(R_TILE))
        .inner_margin(Margin::same(12))
}

/// The frame around something typed into. `CONTROL_H` tall with 22 px inside.
pub fn field_frame() -> Frame {
    Frame::new()
        .fill(WELL)
        .stroke(Stroke::new(1.0_f32, hairline()))
        .corner_radius(CornerRadius::same(R_PILL))
        .inner_margin(Margin::symmetric(12, 4))
}

/// The dialog surface: a flat sheet above the window.
pub fn window_frame() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0_f32, hairline()))
        .corner_radius(CornerRadius::same(R_CARD))
        .inner_margin(Margin::same(20))
}

pub fn semi(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("semibold".into()))
}

pub fn medium(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("medium".into()))
}

fn install_fonts(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    let faces = [
        (
            "inter",
            include_bytes!("../../assets/fonts/Inter_400Regular.ttf").as_slice(),
        ),
        (
            "inter-medium",
            include_bytes!("../../assets/fonts/Inter_500Medium.ttf").as_slice(),
        ),
        (
            "inter-semibold",
            include_bytes!("../../assets/fonts/Inter_600SemiBold.ttf").as_slice(),
        ),
    ];
    for (name, bytes) in faces {
        fonts
            .font_data
            .insert(name.to_owned(), Arc::new(FontData::from_static(bytes)));
    }
    for family in [FontFamily::Proportional, FontFamily::Monospace] {
        if let Some(list) = fonts.families.get_mut(&family) {
            list.insert(0, "inter".to_owned());
        }
    }
    fonts.families.insert(
        FontFamily::Name("medium".into()),
        vec!["inter-medium".to_owned(), "inter".to_owned()],
    );
    fonts.families.insert(
        FontFamily::Name("semibold".into()),
        vec!["inter-semibold".to_owned(), "inter".to_owned()],
    );
    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &egui::Context) {
    install_fonts(ctx);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = Color32::TRANSPARENT;
    visuals.window_fill = SURFACE;
    visuals.extreme_bg_color = WELL;
    visuals.faint_bg_color = SURFACE;
    visuals.slider_trailing_fill = true;
    visuals.hyperlink_color = ACCENT_BRIGHT;
    visuals.selection.bg_fill = ROSE;
    visuals.selection.stroke = Stroke::new(1.0_f32, INK);
    visuals.window_stroke = Stroke::new(1.0_f32, hairline());
    visuals.window_corner_radius = CornerRadius::same(R_CARD);
    visuals.menu_corner_radius = CornerRadius::same(R_TILE);

    let widgets = &mut visuals.widgets;
    // Set state by state: `override_text_color` would paint the hints in empty fields too.
    for state in [
        &mut widgets.noninteractive,
        &mut widgets.inactive,
        &mut widgets.hovered,
        &mut widgets.active,
        &mut widgets.open,
    ] {
        state.fg_stroke = Stroke::new(1.0_f32, INK);
    }
    widgets.noninteractive.bg_fill = Color32::TRANSPARENT;
    // egui makes a hint by moving INK halfway to this colour, which lands on DIM.
    widgets.noninteractive.weak_bg_fill = Color32::from_rgb(0x34, 0x24, 0x08);
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, hairline());
    widgets.noninteractive.corner_radius = CornerRadius::same(R_PILL);
    widgets.inactive.bg_fill = glass_raised();
    widgets.inactive.weak_bg_fill = glass_raised();
    widgets.inactive.bg_stroke = Stroke::new(1.0_f32, hairline());
    widgets.inactive.corner_radius = CornerRadius::same(R_PILL);
    widgets.hovered.bg_fill = Color32::from_rgb(0x2A, 0x25, 0x1B);
    widgets.hovered.weak_bg_fill = Color32::from_rgb(0x2A, 0x25, 0x1B);
    widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ROSE);
    widgets.hovered.corner_radius = CornerRadius::same(R_PILL);
    widgets.active.bg_fill = ROSE;
    widgets.active.weak_bg_fill = ROSE;
    widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT);
    widgets.active.corner_radius = CornerRadius::same(R_PILL);
    widgets.open.bg_fill = glass_raised();
    widgets.open.weak_bg_fill = glass_raised();
    widgets.open.corner_radius = CornerRadius::same(R_PILL);
    ctx.set_visuals(visuals);

    let mut style = (*ctx.style()).clone();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    style.spacing.button_padding = Vec2::new(12.0, 8.0);
    style.spacing.menu_margin = Margin::same(8);
    style.spacing.scroll = egui::style::ScrollStyle::floating();
    style.spacing.scroll.bar_width = 6.0;
    style.spacing.scroll.bar_inner_margin = 4.0;
    // Faint while resting, so a page that goes on says so without a bright bar.
    style.spacing.scroll.dormant_handle_opacity = 0.12;
    style.spacing.scroll.active_handle_opacity = 0.24;
    style.spacing.scroll.interact_handle_opacity = 0.48;
    style.text_styles = [
        (egui::TextStyle::Heading, semi(TITLE)),
        (egui::TextStyle::Body, FontId::new(BODY, FontFamily::Proportional)),
        (egui::TextStyle::Button, medium(BODY)),
        (egui::TextStyle::Small, FontId::new(SMALL, FontFamily::Proportional)),
        (egui::TextStyle::Monospace, FontId::new(SMALL, FontFamily::Monospace)),
    ]
    .into();
    ctx.set_style(style);
}

/// Paints the window backdrop: one flat black fill.
pub fn paint_background(ctx: &egui::Context) {
    let painter = ctx.layer_painter(egui::LayerId::background());
    painter.rect_filled(ctx.screen_rect(), CornerRadius::ZERO, BG);
}

pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_unmultiplied(
        lerp(a.r(), b.r()),
        lerp(a.g(), b.g()),
        lerp(a.b(), b.b()),
        lerp(a.a(), b.a()),
    )
}

/// The mark as the window and taskbar icon.
pub fn window_icon() -> Option<egui::IconData> {
    let image = image::load_from_memory(include_bytes!("../../assets/mark.png"))
        .ok()?
        .to_rgba8();
    Some(egui::IconData {
        rgba: image.as_raw().clone(),
        width: image.width(),
        height: image.height(),
    })
}

/// Rasterises the traced brand mark from the embedded PNG.
pub fn load_logo(ctx: &egui::Context) -> Option<egui::TextureHandle> {
    let bytes = include_bytes!("../../assets/mark.png");
    let image = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    let pixels = image
        .pixels()
        .map(|p| Color32::from_rgba_unmultiplied(p[0], p[1], p[2], p[3]))
        .collect();
    Some(ctx.load_texture(
        "pookye-mark",
        egui::ColorImage { size, pixels },
        egui::TextureOptions::LINEAR,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn luminance(colour: Color32) -> f32 {
        let linear = |part: u8| {
            let part = part as f32 / 255.0;
            if part <= 0.04045 {
                part / 12.92
            } else {
                ((part + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * linear(colour.r()) + 0.7152 * linear(colour.g()) + 0.0722 * linear(colour.b())
    }

    fn contrast(a: Color32, b: Color32) -> f32 {
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_reads_on_every_surface() {
        let mut texts = vec![INK, MUTED, DIM, ACCENT, ACCENT_BRIGHT, BAD, WARN];
        texts.extend(NETWORKS);
        for surface in [BG, PANEL, WELL, SURFACE, SURFACE_RAISED, ROSE_DEEP] {
            for text in &texts {
                let ratio = contrast(*text, surface);
                assert!(ratio >= 4.5, "{text:?} on {surface:?} is {ratio:.2}");
            }
        }
        for (text, surface) in [(ON_ACCENT, ACCENT), (ON_ACCENT, ACCENT_BRIGHT), (INK, ROSE)] {
            assert!(contrast(text, surface) >= 4.5);
        }
    }

    #[test]
    fn a_hint_is_dimmer_than_typed_text() {
        let ctx = egui::Context::default();
        apply_theme(&ctx);
        let visuals = ctx.style().visuals.clone();
        let (typed, hint) = (visuals.text_color(), visuals.weak_text_color());
        assert_eq!(typed, INK);
        for (hint, dim) in hint.to_array().into_iter().zip(DIM.to_array()) {
            assert!(hint.abs_diff(dim) <= 2, "{hint} is not {dim}");
        }
    }

    #[test]
    fn six_networks_have_six_colours() {
        assert_eq!(network(0), ACCENT);
        let mut seen: Vec<_> = (0..6).map(network).collect();
        seen.dedup();
        assert_eq!(seen.len(), 6);
        // A seventh starts over rather than failing.
        assert_eq!(network(6), network(0));
    }
}
