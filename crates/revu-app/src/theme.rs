//! Colors and metrics. One place so the whole look can be tuned together.
//!
//! Every color is a function of the current [`Mode`], so switching themes is
//! just flipping the mode and repainting: drawing code never names a color.

use gpui::{Hsla, hsla, rgb};
use std::sync::atomic::{AtomicBool, Ordering};

pub const MONO: &str = "Menlo";
pub const LINE_H: f32 = 20.0;
pub const FONT_PX: f32 = 12.5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Dark,
    Light,
}

impl Mode {
    pub fn from_appearance(a: gpui::WindowAppearance) -> Self {
        match a {
            gpui::WindowAppearance::Light | gpui::WindowAppearance::VibrantLight => Mode::Light,
            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark => Mode::Dark,
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Mode::Dark => Mode::Light,
            Mode::Light => Mode::Dark,
        }
    }
}

static LIGHT: AtomicBool = AtomicBool::new(false);

pub fn mode() -> Mode {
    if LIGHT.load(Ordering::Relaxed) { Mode::Light } else { Mode::Dark }
}

pub fn set_mode(m: Mode) {
    LIGHT.store(m == Mode::Light, Ordering::Relaxed);
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

/// Pick by mode: `pick(dark, light)`.
fn pick(dark: u32, light: u32) -> Hsla {
    c(if mode() == Mode::Light { light } else { dark })
}

// ── surfaces ────────────────────────────────────────────────────────────────
pub fn bg() -> Hsla { pick(0x0e1016, 0xffffff) }
pub fn panel() -> Hsla { pick(0x13161e, 0xf4f5f9) }
pub fn raised() -> Hsla { pick(0x1a1e29, 0xffffff) }
pub fn border() -> Hsla { pick(0x232838, 0xdde0ea) }
pub fn hunk_bg() -> Hsla { pick(0x151a2b, 0xeef1fa) }

// ── text ────────────────────────────────────────────────────────────────────
pub fn text() -> Hsla { pick(0xcdd5e5, 0x24293a) }
pub fn dim() -> Hsla { pick(0x6c7590, 0x666f87) }
pub fn faint() -> Hsla { pick(0x434a60, 0xa1a8bb) }
pub fn accent() -> Hsla { pick(0x7aa2f7, 0x2f62d6) }

// ── diff ────────────────────────────────────────────────────────────────────
pub fn add_bg() -> Hsla { pick(0x11251d, 0xe6f6ea) }
pub fn add_hl() -> Hsla { pick(0x1d5a3a, 0xb2e3c0) }
pub fn add_fg() -> Hsla { pick(0x6ee7a0, 0x1a7f3c) }
pub fn rem_bg() -> Hsla { pick(0x2a1419, 0xfdebee) }
pub fn rem_hl() -> Hsla { pick(0x6e2a35, 0xf5b8c2) }
pub fn rem_fg() -> Hsla { pick(0xf28b9b, 0xc0283d) }

pub fn select_bg() -> Hsla {
    match mode() {
        Mode::Dark => hsla(0.60, 0.9, 0.62, 0.20),
        Mode::Light => hsla(0.60, 0.8, 0.50, 0.14),
    }
}

/// A faint wash over a surface when hovered: light-on-dark or dark-on-light.
pub fn hover_wash() -> Hsla {
    match mode() {
        Mode::Dark => hsla(0.0, 0.0, 1.0, 0.04),
        Mode::Light => hsla(0.0, 0.0, 0.0, 0.04),
    }
}

// ── who wrote it ────────────────────────────────────────────────────────────
pub fn agent() -> Hsla { pick(0xbb9af7, 0x7b4bd1) }
pub fn human() -> Hsla { pick(0x7dcfff, 0x1573a8) }
pub fn moved() -> Hsla { pick(0x565f7a, 0x9aa2b8) }

/// Distinct hue per branch commit. Golden-ratio spacing keeps neighbours
/// visually different however many commits there are. Lightness drops in the
/// light theme so the hue still reads as text on a white chip.
pub fn commit_color(index: usize) -> Hsla {
    const GOLDEN: f32 = 0.618_034;
    let h = (0.58 + index as f32 * GOLDEN) % 1.0;
    match mode() {
        Mode::Dark => hsla(h, 0.62, 0.62, 1.0),
        Mode::Light => hsla(h, 0.68, 0.42, 1.0),
    }
}

pub fn kind_color(kind: revu_core::Kind) -> Hsla {
    use revu_core::Kind::*;
    match kind {
        Confusion => pick(0xf5b942, 0xa86700),
        Question => pick(0x7aa2f7, 0x2f62d6),
        Concern => pick(0xf7768e, 0xc0283d),
        Note => pick(0x8b93ad, 0x666f87),
    }
}

pub fn file_status_color(s: revu_core::FileStatus) -> Hsla {
    use revu_core::FileStatus::*;
    match s {
        Added => add_fg(),
        Modified => pick(0xe0af68, 0xa86700),
        Deleted => rem_fg(),
        Renamed => pick(0x7dcfff, 0x1573a8),
    }
}

/// Syntax palette. In both modes it's tuned to stay legible on the green and
/// red diff backgrounds, and shares hues with the rest of the UI
/// (accent blue = functions).
pub fn syntax(token: revu_core::Token) -> Hsla {
    use revu_core::Token::*;
    match token {
        Keyword => pick(0xbb9af7, 0x8250df),
        String => pick(0x9ece6a, 0x137333),
        Escape => pick(0x89ddff, 0x0b7285),
        Comment => pick(0x6a7396, 0x6e778f),
        Function => pick(0x7aa2f7, 0x2f5fd0),
        Type => pick(0x2ac3de, 0x0b7a8f),
        Number | Constant => pick(0xff9e64, 0xc2570c),
        Property => pick(0x73daca, 0x0f766e),
        Operator => pick(0x89ddff, 0x1c7ea5),
        Punctuation => pick(0x8089a8, 0x6b7389),
        Attribute => pick(0xe0af68, 0x9a6700),
        Tag => pick(0xf7768e, 0xc0283d),
        Builtin => pick(0xe0737f, 0xcf222e),
        Parameter => pick(0xdcb67a, 0x953800),
    }
}

/// Ribbon fills are *opaque* mixes with the gutter color, not translucent washes:
/// each row paints its own slice and they overlap by half a pixel to hide
/// anti-aliasing seams, which only works if overlapping paint is identical.
pub fn ribbon_add() -> Hsla {
    panel().blend(add_fg().opacity(match mode() { Mode::Dark => 0.50, Mode::Light => 0.42 }))
}

pub fn ribbon_rem() -> Hsla {
    panel().blend(rem_fg().opacity(match mode() { Mode::Dark => 0.50, Mode::Light => 0.42 }))
}
