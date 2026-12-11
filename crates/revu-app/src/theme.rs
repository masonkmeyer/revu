//! Colors and metrics. One place so the whole look can be tuned together.
//!
//! A theme is a [`Palette`]: a table of every color the UI uses. Drawing code never
//! names a color; it calls [`bg`], [`accent`] and friends, which read the active
//! palette, so switching themes is just swapping which palette is active and repainting.
//!
//! Adding a preset means adding one `Palette` to [`PALETTES`] and a variant to [`Preset`].

use gpui::{Hsla, hsla, rgb};
use std::sync::atomic::{AtomicU8, Ordering};

pub const MONO: &str = "Menlo";

/// Height of a diff line holding code of size `font` (20px at the default 12.5).
pub fn line_h(font: f32) -> f32 {
    (font * 1.6).round()
}

/// Whether a theme is a light-on-dark or dark-on-light one. Presets differ in color, but a
/// few things (shadows, wash opacities, commit hue lightness) only care about this.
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

    /// The plain preset for this mode.
    pub fn preset(self) -> Preset {
        match self {
            Mode::Dark => Preset::Dark,
            Mode::Light => Preset::Light,
        }
    }
}

/// A named theme. The discriminant indexes [`PALETTES`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preset {
    Dark,
    Light,
    Dracula,
    Nord,
    SolarizedDark,
    SolarizedLight,
}

impl Preset {
    pub const ALL: [Preset; 6] =
        [Preset::Dark, Preset::Light, Preset::Dracula, Preset::Nord, Preset::SolarizedDark, Preset::SolarizedLight];

    pub fn palette(self) -> &'static Palette {
        &PALETTES[self as usize]
    }

    /// Stable name used in the settings file and `--theme`.
    pub fn id(self) -> &'static str {
        self.palette().id
    }

    pub fn name(self) -> &'static str {
        self.palette().name
    }

    pub fn from_id(id: &str) -> Option<Preset> {
        Preset::ALL.into_iter().find(|p| p.id() == id)
    }
}

/// Every color of one theme, as `0xRRGGBB`. Plain data so presets can live in a `static`.
pub struct Palette {
    pub id: &'static str,
    pub name: &'static str,
    pub mode: Mode,
    // surfaces
    bg: u32,
    panel: u32,
    raised: u32,
    border: u32,
    hunk_bg: u32,
    // text
    text: u32,
    dim: u32,
    faint: u32,
    accent: u32,
    // diff
    add_bg: u32,
    add_hl: u32,
    add_fg: u32,
    rem_bg: u32,
    rem_hl: u32,
    rem_fg: u32,
    // who wrote it
    agent: u32,
    human: u32,
    moved: u32,
    // comment kinds and file statuses
    confusion: u32,
    question: u32,
    concern: u32,
    note: u32,
    modified: u32,
    renamed: u32,
    /// Indexed by [`syntax_slot`].
    syntax: [u32; 14],
}

impl Palette {
    /// A few colors that say what the theme looks like, for its picker card:
    /// background, panel, text, accent, added, removed.
    pub fn swatch(&self) -> [Hsla; 6] {
        [self.bg, self.panel, self.text, self.accent, self.add_fg, self.rem_fg].map(c)
    }
}

static PALETTES: [Palette; 6] = [
    Palette {
        id: "dark",
        name: "Dark",
        mode: Mode::Dark,
        bg: 0x0e1016, panel: 0x13161e, raised: 0x1a1e29, border: 0x232838, hunk_bg: 0x151a2b,
        text: 0xcdd5e5, dim: 0x6c7590, faint: 0x434a60, accent: 0x7aa2f7,
        add_bg: 0x11251d, add_hl: 0x1d5a3a, add_fg: 0x6ee7a0,
        rem_bg: 0x2a1419, rem_hl: 0x6e2a35, rem_fg: 0xf28b9b,
        agent: 0xbb9af7, human: 0x7dcfff, moved: 0x565f7a,
        confusion: 0xf5b942, question: 0x7aa2f7, concern: 0xf7768e, note: 0x8b93ad,
        modified: 0xe0af68, renamed: 0x7dcfff,
        syntax: [0xbb9af7, 0x9ece6a, 0x89ddff, 0x6a7396, 0x7aa2f7, 0x2ac3de, 0xff9e64, 0x73daca, 0x89ddff, 0x8089a8, 0xe0af68, 0xf7768e, 0xe0737f, 0xdcb67a],
    },
    Palette {
        id: "light",
        name: "Light",
        mode: Mode::Light,
        bg: 0xffffff, panel: 0xf4f5f9, raised: 0xffffff, border: 0xdde0ea, hunk_bg: 0xeef1fa,
        text: 0x24293a, dim: 0x666f87, faint: 0xa1a8bb, accent: 0x2f62d6,
        add_bg: 0xe6f6ea, add_hl: 0xb2e3c0, add_fg: 0x1a7f3c,
        rem_bg: 0xfdebee, rem_hl: 0xf5b8c2, rem_fg: 0xc0283d,
        agent: 0x7b4bd1, human: 0x1573a8, moved: 0x9aa2b8,
        confusion: 0xa86700, question: 0x2f62d6, concern: 0xc0283d, note: 0x666f87,
        modified: 0xa86700, renamed: 0x1573a8,
        syntax: [0x8250df, 0x137333, 0x0b7285, 0x6e778f, 0x2f5fd0, 0x0b7a8f, 0xc2570c, 0x0f766e, 0x1c7ea5, 0x6b7389, 0x9a6700, 0xc0283d, 0xcf222e, 0x953800],
    },
    Palette {
        id: "dracula",
        name: "Dracula",
        mode: Mode::Dark,
        bg: 0x282a36, panel: 0x21222c, raised: 0x343746, border: 0x44475a, hunk_bg: 0x2c2a3a,
        text: 0xffffff, dim: 0x9097bd, faint: 0x5d6486, accent: 0xbd93f9,
        add_bg: 0x2e4740, add_hl: 0x36714d, add_fg: 0x50fa7b,
        rem_bg: 0x46303a, rem_hl: 0x713941, rem_fg: 0xff5555,
        agent: 0xff79c6, human: 0x8be9fd, moved: 0x6272a4,
        confusion: 0xffb86c, question: 0xbd93f9, concern: 0xff5555, note: 0x9097bd,
        modified: 0xffb86c, renamed: 0x8be9fd,
        syntax: [0xff79c6, 0xf1fa8c, 0x8be9fd, 0x6f7dab, 0x50fa7b, 0x8be9fd, 0xbd93f9, 0x80ffea, 0xff79c6, 0x9aa0c4, 0xffb86c, 0xff79c6, 0xff6e6e, 0xffb86c],
    },
    Palette {
        id: "nord",
        name: "Nord",
        mode: Mode::Dark,
        bg: 0x2e3440, panel: 0x292e39, raised: 0x3b4252, border: 0x434c5e, hunk_bg: 0x303844,
        text: 0xffffff, dim: 0x8591a8, faint: 0x4f5a70, accent: 0x88c0d0,
        add_bg: 0x3e474b, add_hl: 0x56635a, add_fg: 0xaac299,
        rem_bg: 0x423a46, rem_hl: 0x5f434e, rem_fg: 0xc9838c,
        agent: 0xb48ead, human: 0x88c0d0, moved: 0x616e88,
        confusion: 0xebcb8b, question: 0x81a1c1, concern: 0xc46e76, note: 0x8591a8,
        modified: 0xebcb8b, renamed: 0x88c0d0,
        syntax: [0x81a1c1, 0xa3be8c, 0xebcb8b, 0x778299, 0x88c0d0, 0x8fbcbb, 0xb48ead, 0xc0cad8, 0x81a1c1, 0x8d99ae, 0xd08770, 0xcd848b, 0xd08770, 0xe5c9a0],
    },
    Palette {
        id: "solarized-dark",
        name: "Solarized Dark",
        mode: Mode::Dark,
        bg: 0x002b36, panel: 0x073642, raised: 0x0c4452, border: 0x1b5766, hunk_bg: 0x093c4c,
        text: 0xdee3e3, dim: 0x7a8d92, faint: 0x55707a, accent: 0x2a8dd3,
        add_bg: 0x133a2e, add_hl: 0x2d5024, add_fg: 0x8c9e27,
        rem_bg: 0x1f2c35, rem_hl: 0x4b2d34, rem_fg: 0xd25957,
        agent: 0x6c71c4, human: 0x2aa198, moved: 0x586e75,
        confusion: 0xb58900, question: 0x268bd2, concern: 0xde3e3b, note: 0x7a8d92,
        modified: 0xb58900, renamed: 0x2aa198,
        syntax: [0x859900, 0x2aa198, 0xd84e91, 0x657b83, 0x268bd2, 0xb58900, 0xd84e91, 0x757ac8, 0x93a1a1, 0x72848a, 0xd16132, 0xe14f4c, 0xd84e91, 0xd16132],
    },
    Palette {
        id: "solarized-light",
        name: "Solarized Light",
        mode: Mode::Light,
        bg: 0xfdf6e3, panel: 0xeee8d5, raised: 0xfffbf0, border: 0xd9d2bc, hunk_bg: 0xe0e1d5,
        text: 0x2d3a3f, dim: 0x687b80, faint: 0xa3aea8, accent: 0x227dbd,
        add_bg: 0xedeac5, add_hl: 0xd9da9f, add_fg: 0x6b7e1b,
        rem_bg: 0xf9ddcc, rem_hl: 0xf3bbad, rem_fg: 0xaf3e3e,
        agent: 0x6c71c4, human: 0x2aa198, moved: 0x93a1a1,
        confusion: 0xa77e00, question: 0x268bd2, concern: 0xdc322f, note: 0x6f8388,
        modified: 0xb58900, renamed: 0x2aa198,
        syntax: [0x728400, 0x248a83, 0xd33682, 0x879494, 0x2380c1, 0x9c7600, 0xd33682, 0x6c71c4, 0x6b7e83, 0x737e7e, 0xcb4b16, 0xdc322f, 0xd33682, 0xcb4b16],
    },
];

static ACTIVE: AtomicU8 = AtomicU8::new(Preset::Dark as u8);

pub fn preset() -> Preset {
    Preset::ALL[ACTIVE.load(Ordering::Relaxed) as usize]
}

pub fn set_preset(p: Preset) {
    ACTIVE.store(p as u8, Ordering::Relaxed);
}

fn pal() -> &'static Palette {
    preset().palette()
}

pub fn mode() -> Mode {
    pal().mode
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

// ── surfaces ────────────────────────────────────────────────────────────────
pub fn bg() -> Hsla { c(pal().bg) }
pub fn panel() -> Hsla { c(pal().panel) }
pub fn raised() -> Hsla { c(pal().raised) }
pub fn border() -> Hsla { c(pal().border) }
pub fn hunk_bg() -> Hsla { c(pal().hunk_bg) }

// ── text ────────────────────────────────────────────────────────────────────
pub fn text() -> Hsla { c(pal().text) }
pub fn dim() -> Hsla { c(pal().dim) }
pub fn faint() -> Hsla { c(pal().faint) }
pub fn accent() -> Hsla { c(pal().accent) }

// ── diff ────────────────────────────────────────────────────────────────────
pub fn add_bg() -> Hsla { c(pal().add_bg) }
pub fn add_hl() -> Hsla { c(pal().add_hl) }
pub fn add_fg() -> Hsla { c(pal().add_fg) }
pub fn rem_bg() -> Hsla { c(pal().rem_bg) }
pub fn rem_hl() -> Hsla { c(pal().rem_hl) }
pub fn rem_fg() -> Hsla { c(pal().rem_fg) }

pub fn select_bg() -> Hsla {
    match mode() {
        Mode::Dark => hsla(0.60, 0.9, 0.62, 0.20),
        Mode::Light => hsla(0.60, 0.8, 0.50, 0.14),
    }
}

pub fn search_bg() -> Hsla {
    match mode() {
        Mode::Dark => c(0x8a6918),
        Mode::Light => c(0xffd966),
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
pub fn agent() -> Hsla { c(pal().agent) }
pub fn human() -> Hsla { c(pal().human) }
pub fn moved() -> Hsla { c(pal().moved) }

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
        Confusion => c(pal().confusion),
        Question => c(pal().question),
        Concern => c(pal().concern),
        Note => c(pal().note),
    }
}

pub fn file_status_color(s: revu_core::FileStatus) -> Hsla {
    use revu_core::FileStatus::*;
    match s {
        Added => add_fg(),
        Modified => c(pal().modified),
        Deleted => rem_fg(),
        Renamed => c(pal().renamed),
    }
}

/// Which entry of [`Palette::syntax`] a token uses.
fn syntax_slot(token: revu_core::Token) -> usize {
    use revu_core::Token::*;
    match token {
        Keyword => 0,
        String => 1,
        Escape => 2,
        Comment => 3,
        Function => 4,
        Type => 5,
        Number | Constant => 6,
        Property => 7,
        Operator => 8,
        Punctuation => 9,
        Attribute => 10,
        Tag => 11,
        Builtin => 12,
        Parameter => 13,
    }
}

/// Syntax colors. Every preset keeps them legible on its own green and red diff backgrounds.
pub fn syntax(token: revu_core::Token) -> Hsla {
    c(pal().syntax[syntax_slot(token)])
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

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance and contrast ratio.
    fn lum(hex: u32) -> f32 {
        let ch = |shift: u32| {
            let v = ((hex >> shift) & 255) as f32 / 255.0;
            if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
    }

    fn contrast(a: u32, b: u32) -> f32 {
        let (x, y) = (lum(a), lum(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn presets_are_listed_in_palette_order_with_unique_ids() {
        for (i, p) in Preset::ALL.into_iter().enumerate() {
            assert_eq!(p as usize, i);
            assert_eq!(Preset::from_id(p.id()), Some(p), "{} round-trips", p.name());
        }
        let mut ids: Vec<_> = Preset::ALL.iter().map(|p| p.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), Preset::ALL.len(), "ids are unique");
        assert_eq!(PALETTES.len(), Preset::ALL.len());
        assert_eq!(Preset::from_id("nope"), None);
        // The settings file and `--theme` rely on these exact ids staying put.
        assert_eq!(Preset::Dark.id(), "dark");
        assert_eq!(Preset::Light.id(), "light");
        assert_eq!(Mode::Dark.preset(), Preset::Dark);
        assert_eq!(Mode::Light.preset().palette().mode, Mode::Light);
    }

    /// Text must be readable on the surface it's drawn on, in every theme.
    #[test]
    fn every_preset_is_legible() {
        let mut failures = Vec::new();
        for p in Preset::ALL {
            let q = p.palette();
            let mut check = |what: &str, fg: u32, bg: u32, min: f32| {
                let r = contrast(fg, bg);
                if r < min {
                    failures.push(format!("{}: {what} is {r:.2}:1 (needs {min})", q.name));
                }
            };
            check("text on bg", q.text, q.bg, 7.0);
            check("text on panel", q.text, q.panel, 6.0);
            check("dim on bg", q.dim, q.bg, 3.4);
            check("accent on bg", q.accent, q.bg, 3.4);
            check("accent on panel", q.accent, q.panel, 3.0);
            check("added text on added", q.add_fg, q.add_bg, 3.4);
            check("removed text on removed", q.rem_fg, q.rem_bg, 3.4);
            check("text on added highlight", q.text, q.add_hl, 4.5);
            check("text on removed highlight", q.text, q.rem_hl, 4.5);
            for (slot, &color) in q.syntax.iter().enumerate() {
                // Comments are meant to recede; everything else must read on plain and on diff rows.
                let min = if slot == 3 { 2.2 } else { 3.0 };
                check(&format!("syntax slot {slot} on bg"), color, q.bg, min);
                check(&format!("syntax slot {slot} on added"), color, q.add_bg, min);
                check(&format!("syntax slot {slot} on removed"), color, q.rem_bg, min);
            }
        }
        assert!(failures.is_empty(), "illegible colors:\n  {}", failures.join("\n  "));
    }

    #[test]
    fn dark_and_light_keep_their_original_values() {
        // Guards the refactor from per-call `pick(dark, light)` to palettes: these are the colors
        // the app shipped with, and nothing about adding presets should move them.
        let (d, l) = (Preset::Dark.palette(), Preset::Light.palette());
        assert_eq!((d.bg, d.accent, d.add_bg, d.rem_fg), (0x0e1016, 0x7aa2f7, 0x11251d, 0xf28b9b));
        assert_eq!((l.bg, l.accent, l.add_bg, l.rem_fg), (0xffffff, 0x2f62d6, 0xe6f6ea, 0xc0283d));
        assert_eq!((d.syntax[0], d.syntax[13], l.syntax[0], l.syntax[13]), (0xbb9af7, 0xdcb67a, 0x8250df, 0x953800));
    }
}
