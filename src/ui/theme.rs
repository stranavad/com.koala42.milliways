//! Colors of the interface. Values are those of the design system; a color written into a screen
//! is a mistake.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{BoxShadow, Hsla, Rgba, px, rgb, rgba};

/// Set from the settings when the app starts and when the user changes it.
static ACCENT: AtomicU32 = AtomicU32::new(ACCENTS[0].1);

pub const ACCENTS: [(&str, u32); 6] = [
    ("Koala mint", 0x00e2ac),
    ("Blue", 0x7fb0ff),
    ("Violet", 0xb7a1ff),
    ("Amber", 0xf2b84b),
    ("Coral", 0xff8f7a),
    ("White", 0xe6e8ec),
];

/// Call `cx.refresh_windows()` afterwards.
pub fn set_accent(color: u32) {
    ACCENT.store(color, Ordering::Relaxed);
}
pub fn accent() -> Rgba {
    rgb(ACCENT.load(Ordering::Relaxed))
}
/// The main button under the pointer.
pub fn accent_hover() -> Rgba {
    mix(accent(), rgb(0xffffff), 0.86)
}
/// Selected rows and drop targets: 14 % of the accent over `panel`.
pub fn accent_soft() -> Rgba {
    mix(accent(), panel(), 0.14)
}
pub fn on_accent() -> Rgba {
    rgb(0x0d1512)
}
/// Around and behind everything, the darkest.
pub fn window() -> Rgba {
    rgb(0x101014)
}
/// Controls and rows under the pointer in the sidebar.
pub fn control_dim() -> Rgba {
    rgb(0x1b1b22)
}
/// Pages; the same as the terminal's background.
pub fn panel() -> Rgba {
    rgb(0x17171d)
}
/// Cards, dialogs and menus.
pub fn raised() -> Rgba {
    rgb(0x1f1f27)
}
pub fn selected() -> Rgba {
    rgb(0x26262f)
}
/// Buttons, and lines between rows.
pub fn control() -> Rgba {
    rgb(0x2a2a34)
}
pub fn control_hover() -> Rgba {
    rgb(0x34343f)
}
pub fn field_border() -> Rgba {
    rgb(0x3a3a46)
}
pub fn idle() -> Rgba {
    rgb(0x6b6e7c)
}
pub fn text() -> Rgba {
    rgb(0xecedf1)
}
pub fn text_soft() -> Rgba {
    rgb(0xb9bcc8)
}
pub fn text_quiet() -> Rgba {
    rgb(0x9a9daa)
}
pub fn success() -> Rgba {
    rgb(0x4fc38a)
}
pub fn attention() -> Rgba {
    rgb(0xe8b45c)
}
pub fn danger() -> Rgba {
    rgb(0xff8d96)
}
pub fn folder() -> Rgba {
    rgb(0x7fb0ff)
}
/// Selected text in fields.
pub fn text_selection() -> Rgba {
    mix(accent(), window(), 0.35)
}
/// Selected text in terminals, readable below all colors of programs.
pub fn terminal_selection() -> Rgba {
    rgb(0x3d4d6b)
}
/// Covers what a dialog waits above.
pub fn scrim() -> Rgba {
    rgba(0x08080b9e)
}
pub fn tile_text() -> Rgba {
    rgb(0xffffff)
}

fn mix(top: Rgba, below: Rgba, share: f32) -> Rgba {
    let mix = |a: f32, b: f32| a * share + b * (1. - share);
    Rgba { r: mix(top.r, below.r), g: mix(top.g, below.g), b: mix(top.b, below.b), a: 1. }
}

/// Background of a server's tile. The same name always gets the same one, so that servers can be
/// told apart at a glance, in the list as well as in dialogs.
pub fn tile(name: &str) -> Rgba {
    const TILES: [u32; 8] =
        [0x3b7f3f, 0x8f6a20, 0x3566c9, 0x5560c8, 0xb33d6b, 0x8a4fc4, 0x0f7a6e, 0xa84e25];
    // FNV-1a; the standard hasher may change between versions.
    let hash = name
        .bytes()
        .fold(0x811c_9dc5_u32, |hash, byte| (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    rgb(TILES[(hash >> 13) as usize % TILES.len()])
}

fn shadow(y: f32, blur: f32, spread: f32, color: Hsla) -> BoxShadow {
    BoxShadow::new(px(0.), px(y), color).blur_radius(px(blur)).spread_radius(px(spread))
}

fn floating(y: f32, blur: f32) -> Vec<BoxShadow> {
    vec![
        shadow(y, blur, 0., gpui::black().opacity(0.45)),
        shadow(0., 0., 1., field_border().into()),
    ]
}

pub fn popover_shadow() -> Vec<BoxShadow> {
    floating(12., 32.)
}

pub fn dialog_shadow() -> Vec<BoxShadow> {
    floating(16., 40.)
}

/// Marks what has the keyboard focus: 2 px of accent, 1 px away.
pub fn focus_ring(around: Rgba) -> Vec<BoxShadow> {
    vec![shadow(0., 0., 3., accent().into()), shadow(0., 0., 1., around.into())]
}

/// The same inside the element, for rows in lists that would cut off what is around them.
pub fn focus_ring_inside() -> Vec<BoxShadow> {
    vec![shadow(0., 0., 2., accent().into()).inset()]
}
