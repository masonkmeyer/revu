//! Which installed fonts can show code, and which can fill in the symbols they lack.

use crate::theme::MONO;
use gpui::{Font, FontFallbacks};

/// Coding fonts whose names don't give them away.
const KNOWN: &[&str] = &["Menlo", "Monaco", "Courier New", "Hack", "Iosevka", "Inconsolata"];

/// The families offered in settings. (Any installed one can be named in the settings file.)
pub fn choices(installed: &[String]) -> Vec<String> {
    installed
        .iter()
        .filter(|n| {
            // A symbols-only font has no letters, so it can fill gaps but not set code.
            !n.starts_with('.') && !n.starts_with("Symbols")
                && (KNOWN.contains(&n.as_str()) || n.contains("Mono") || n.contains("Code") || n.contains("Nerd Font"))
        })
        .cloned()
        .collect()
}

/// Installed Nerd Fonts to draw icon glyphs the chosen font doesn't have, best first:
/// symbols-only ones, then fixed-width ones.
pub fn symbol_fallbacks(installed: &[String]) -> Vec<String> {
    let mut found: Vec<String> = installed.iter().filter(|n| n.contains("Nerd Font")).cloned().collect();
    found.sort_by_key(|n| (!n.starts_with("Symbols"), !n.ends_with("Mono")));
    found.truncate(2);
    found
}

pub fn available(installed: &[String], family: &str) -> bool {
    installed.iter().any(|n| n == family)
}

/// The font for code: `family` if it's installed (GPUI's own stand-in for a missing one can be
/// proportional, which would break the columns), with Nerd Font symbols behind it.
pub fn code_font(installed: &[String], family: &str) -> Font {
    let mut font = gpui::font(if available(installed, family) { family.to_string() } else { MONO.to_string() });
    let symbols = symbol_fallbacks(installed);
    if !symbols.is_empty() {
        font.fallbacks = Some(FontFallbacks::from_fonts(symbols));
    }
    font
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn offers_code_fonts_and_leaves_out_text_and_symbol_fonts() {
        let installed = names(&[".SF Mono", "Fira Code", "Helvetica", "Menlo", "Symbols Nerd Font Mono"]);
        assert_eq!(choices(&installed), ["Fira Code", "Menlo"]);
    }

    #[test]
    fn nerd_fonts_back_up_whatever_is_chosen() {
        let installed = names(&["Hack Nerd Font", "Menlo", "Symbols Nerd Font Mono"]);
        let font = code_font(&installed, "Menlo");
        assert_eq!(font.family.as_ref(), "Menlo");
        assert_eq!(font.fallbacks.unwrap().fallback_list(), ["Symbols Nerd Font Mono", "Hack Nerd Font"]);
        assert!(code_font(&names(&["Menlo"]), "Menlo").fallbacks.is_none());
    }

    #[test]
    fn a_missing_font_falls_back_to_menlo() {
        assert_eq!(code_font(&names(&["Menlo"]), "Fira Code").family.as_ref(), MONO);
    }
}
