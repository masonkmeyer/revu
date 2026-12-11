//! Text editing for the app's text boxes: a caret, a selection and the usual Mac keys.
//!
//! The text itself stays a plain `String` wherever it lives (a comment draft, a setting). A
//! [`Caret`] sits beside it and applies key presses: typing, arrows with ⌥ (word) and ⌘ (line),
//! shift to select, ⌘A/C/X/V, delete, undo. It is a pure function of the text and the key, so it
//! is tested without a window.

use gpui::{ClipboardItem, Keystroke};
use std::ops::Range;

/// Where cut, copy and paste go.
pub trait Clipboard {
    fn read(&mut self) -> Option<String>;
    fn write(&mut self, text: String);
}

impl Clipboard for gpui::App {
    fn read(&mut self) -> Option<String> {
        self.read_from_clipboard().and_then(|item| item.text())
    }

    fn write(&mut self, text: String) {
        self.write_to_clipboard(ClipboardItem::new_string(text));
    }
}

/// What undo goes back to: the text, and where the cursor and the other end of the selection were.
type Snapshot = (String, usize, usize);

const UNDO_DEPTH: usize = 200;

#[derive(Clone, Debug)]
pub struct Caret {
    /// Byte offsets into the text. `anchor` is where a selection started; equal means none.
    /// `usize::MAX` stands for "the end", so a fresh caret sits after whatever text is there.
    cursor: usize,
    anchor: usize,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    /// The last edit was typing, so the next typed character joins the same undo step.
    typing: bool,
    /// The column ↑ / ↓ aim for, kept across short lines.
    column: Option<usize>,
}

impl Default for Caret {
    fn default() -> Self {
        Self { cursor: usize::MAX, anchor: usize::MAX, undo: Vec::new(), redo: Vec::new(), typing: false, column: None }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Space,
    Word,
    Other,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Other
    }
}

/// Start of the line `at` is on.
fn line_start(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// End of the line `at` is on (before its newline).
fn line_end(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i)
}

fn prev_char(text: &str, at: usize) -> usize {
    text[..at].char_indices().next_back().map_or(0, |(i, _)| i)
}

fn next_char(text: &str, at: usize) -> usize {
    text[at..].chars().next().map_or(at, |c| at + c.len_utf8())
}

/// Back over spaces, then over one run of letters or of punctuation.
pub fn prev_word(text: &str, at: usize) -> usize {
    let mut i = at;
    while let Some((j, c)) = text[..i].char_indices().next_back() {
        if class(c) != Class::Space {
            break;
        }
        i = j;
    }
    let Some(kind) = text[..i].chars().next_back().map(class) else { return i };
    while let Some((j, c)) = text[..i].char_indices().next_back() {
        if class(c) != kind {
            break;
        }
        i = j;
    }
    i
}

/// Forward over spaces, then over one run of letters or of punctuation.
pub fn next_word(text: &str, at: usize) -> usize {
    let mut i = at;
    while let Some(c) = text[i..].chars().next() {
        if class(c) != Class::Space {
            break;
        }
        i += c.len_utf8();
    }
    let Some(kind) = text[i..].chars().next().map(class) else { return i };
    while let Some(c) = text[i..].chars().next() {
        if class(c) != kind {
            break;
        }
        i += c.len_utf8();
    }
    i
}

/// The word (or run of spaces or punctuation) around `at`, for a double click.
pub fn word_at(text: &str, at: usize) -> Range<usize> {
    let at = at.min(text.len());
    let kind = text[at..].chars().next().or_else(|| text[..at].chars().next_back()).map(class);
    let Some(kind) = kind else { return at..at };
    let mut start = at;
    while let Some((j, c)) = text[..start].char_indices().next_back() {
        if class(c) != kind {
            break;
        }
        start = j;
    }
    let mut end = at;
    while let Some(c) = text[end..].chars().next() {
        if class(c) != kind {
            break;
        }
        end += c.len_utf8();
    }
    start..end
}

impl Caret {
    fn clamp(&mut self, text: &str) {
        for at in [&mut self.cursor, &mut self.anchor] {
            *at = (*at).min(text.len());
            while !text.is_char_boundary(*at) {
                *at -= 1;
            }
        }
    }

    /// The selected bytes (empty when it's just a caret).
    pub fn selection(&self, text: &str) -> Range<usize> {
        let mut c = self.clone();
        c.clamp(text);
        c.cursor.min(c.anchor)..c.cursor.max(c.anchor)
    }

    /// Where the caret is drawn.
    pub fn position(&self, text: &str) -> usize {
        let mut c = self.clone();
        c.clamp(text);
        c.cursor
    }

    fn collapse_to(&mut self, at: usize) {
        self.cursor = at;
        self.anchor = at;
    }

    fn snapshot(&self, text: &str) -> Snapshot {
        (text.to_string(), self.cursor, self.anchor)
    }

    /// Call before changing `text`. Typing in a row is one undo step; anything else is its own.
    fn record(&mut self, text: &str, typing: bool) {
        if !(typing && self.typing) {
            self.undo.push(self.snapshot(text));
            if self.undo.len() > UNDO_DEPTH {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
        self.typing = typing;
        self.column = None;
    }

    /// Replace `range` with `with`, leaving the caret after it.
    fn replace(&mut self, text: &mut String, range: Range<usize>, with: &str, typing: bool) {
        self.record(text, typing);
        text.replace_range(range.clone(), with);
        self.collapse_to(range.start + with.len());
    }

    fn swap_with(&mut self, text: &mut String, from_undo: bool) {
        let Some((t, cursor, anchor)) = (if from_undo { self.undo.pop() } else { self.redo.pop() }) else { return };
        let now = self.snapshot(text);
        if from_undo { self.redo.push(now) } else { self.undo.push(now) }
        *text = t;
        self.cursor = cursor;
        self.anchor = anchor;
        self.typing = false;
        self.column = None;
        self.clamp(text);
    }

    /// Where ↑ / ↓ lands from `at`: the same column one line over.
    fn vertical(&mut self, text: &str, at: usize, down: bool) -> usize {
        let start = line_start(text, at);
        let column = *self.column.get_or_insert_with(|| text[start..at].chars().count());
        let target = if down {
            let end = line_end(text, at);
            if end >= text.len() {
                return text.len();
            }
            end + 1
        } else {
            if start == 0 {
                return 0;
            }
            line_start(text, start - 1)
        };
        let end = line_end(text, target);
        text[target..end].char_indices().nth(column).map_or(end, |(i, _)| target + i)
    }

    /// Apply one key press to `text`. False when the key isn't an editing key (Escape, Tab, a
    /// shortcut that belongs to someone else), so the caller can do something else with it.
    /// `multiline` lets Enter add a line and ↑ / ↓ move between lines; a one-line box turns
    /// pasted newlines into spaces and sends ↑ / ↓ to the ends.
    pub fn apply(&mut self, text: &mut String, k: &Keystroke, multiline: bool, clip: &mut dyn Clipboard) -> bool {
        self.clamp(text);
        let m = k.modifiers;
        let sel = self.selection(text);
        let key = k.key.as_str();

        // Moving: the target for each key, then shift decides whether the selection follows.
        let at = self.cursor;
        let mut vertical = false;
        let target = match key {
            "left" if m.platform => Some(line_start(text, at)),
            "left" if m.alt => Some(prev_word(text, at)),
            "left" if !m.shift && !sel.is_empty() => Some(sel.start),
            "left" => Some(prev_char(text, at)),
            "right" if m.platform => Some(line_end(text, at)),
            "right" if m.alt => Some(next_word(text, at)),
            "right" if !m.shift && !sel.is_empty() => Some(sel.end),
            "right" => Some(next_char(text, at)),
            "up" | "down" if !multiline || m.platform => Some(if key == "up" { 0 } else { text.len() }),
            "up" | "down" => {
                vertical = true;
                Some(self.vertical(text, at, key == "down"))
            }
            "home" => Some(if multiline { line_start(text, at) } else { 0 }),
            "end" => Some(if multiline { line_end(text, at) } else { text.len() }),
            // Emacs-style keys every Mac text box understands.
            "a" if m.control && !m.platform => Some(line_start(text, at)),
            "e" if m.control && !m.platform => Some(line_end(text, at)),
            "b" if m.control && !m.platform => Some(prev_char(text, at)),
            "f" if m.control && !m.platform => Some(next_char(text, at)),
            "p" if m.control && !m.platform => {
                vertical = multiline;
                Some(if multiline { self.vertical(text, at, false) } else { 0 })
            }
            "n" if m.control && !m.platform => {
                vertical = multiline;
                Some(if multiline { self.vertical(text, at, true) } else { text.len() })
            }
            _ => None,
        };
        if let Some(to) = target {
            self.cursor = to;
            if !m.shift {
                self.anchor = to;
            }
            self.typing = false;
            if !vertical {
                self.column = None;
            }
            return true;
        }

        if m.platform && !m.control {
            match key {
                "a" => {
                    self.anchor = 0;
                    self.cursor = text.len();
                    self.typing = false;
                }
                "c" => {
                    if !sel.is_empty() {
                        clip.write(text[sel].to_string());
                    }
                }
                "x" => {
                    if !sel.is_empty() {
                        clip.write(text[sel.clone()].to_string());
                        self.replace(text, sel, "", false);
                    }
                }
                "v" => {
                    if let Some(pasted) = clip.read() {
                        let pasted = pasted.replace("\r\n", "\n").replace('\r', "\n");
                        let pasted = if multiline { pasted } else { pasted.replace('\n', " ") };
                        self.replace(text, sel, &pasted, false);
                    }
                }
                "z" if m.shift => self.swap_with(text, false),
                "z" => self.swap_with(text, true),
                "backspace" => {
                    let range = if sel.is_empty() { line_start(text, self.cursor).min(self.cursor)..self.cursor } else { sel };
                    // At the start of a line, take the line break so repeated ⌘⌫ keeps going.
                    let range = if range.is_empty() && range.start > 0 { prev_char(text, range.start)..range.start } else { range };
                    if !range.is_empty() {
                        self.replace(text, range, "", false);
                    }
                }
                "delete" => {
                    let range = if sel.is_empty() { self.cursor..line_end(text, self.cursor) } else { sel };
                    let range = if range.is_empty() && range.end < text.len() { range.start..next_char(text, range.end) } else { range };
                    if !range.is_empty() {
                        self.replace(text, range, "", false);
                    }
                }
                "y" => self.swap_with(text, false),
                _ => return false,
            }
            return true;
        }

        // Deleting.
        let delete = match key {
            "backspace" => Some((true, false)),
            "h" if m.control && !m.platform => Some((true, false)),
            "delete" => Some((false, false)),
            "d" if m.control && !m.platform => Some((false, false)),
            "k" if m.control && !m.platform => Some((false, true)),
            _ => None,
        };
        if let Some((back, to_line_end)) = delete {
            let range = if !sel.is_empty() {
                sel
            } else if to_line_end {
                // At the end of a line, ^K takes the line break.
                let end = line_end(text, self.cursor);
                self.cursor..if end == self.cursor { next_char(text, end) } else { end }
            } else if back {
                (if m.alt { prev_word(text, self.cursor) } else { prev_char(text, self.cursor) })..self.cursor
            } else {
                self.cursor..(if m.alt { next_word(text, self.cursor) } else { next_char(text, self.cursor) })
            };
            if !range.is_empty() {
                self.replace(text, range, "", false);
            }
            return true;
        }

        // Typing.
        if key == "enter" && multiline && !m.control && !m.platform {
            self.replace(text, sel, "\n", false);
            return true;
        }
        match &k.key_char {
            Some(s) if !m.platform && !m.control && !s.is_empty() && s.chars().all(|c| !c.is_control()) => {
                self.replace(text, sel, s, true);
                true
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    #[derive(Default)]
    struct Clip(Option<String>);

    impl Clipboard for Clip {
        fn read(&mut self) -> Option<String> {
            self.0.clone()
        }
        fn write(&mut self, text: String) {
            self.0 = Some(text);
        }
    }

    /// A text box under test: type keys by name ("cmd-shift-left"), or a plain string to type.
    struct Box {
        text: String,
        caret: Caret,
        clip: Clip,
        multiline: bool,
    }

    impl Box {
        fn new(text: &str, multiline: bool) -> Self {
            Self { text: text.into(), caret: Caret::default(), clip: Clip::default(), multiline }
        }

        fn key(&mut self, spec: &str) -> bool {
            let mut k = Keystroke::parse(spec).unwrap();
            k.key_char = (k.key.chars().count() == 1 && k.modifiers == Modifiers::default()).then(|| k.key.clone());
            self.caret.apply(&mut self.text, &k, self.multiline, &mut self.clip)
        }

        fn keys(&mut self, specs: &str) -> &mut Self {
            for spec in specs.split_whitespace() {
                assert!(self.key(spec), "{spec} was ignored");
            }
            self
        }

        fn type_text(&mut self, s: &str) -> &mut Self {
            for c in s.chars() {
                let k = Keystroke { modifiers: Modifiers::default(), key: c.to_string(), key_char: Some(c.to_string()) };
                self.caret.apply(&mut self.text, &k, self.multiline, &mut self.clip);
            }
            self
        }

        /// The text with `|` at the caret, or `[..]` around a selection.
        fn show(&self) -> String {
            let sel = self.caret.selection(&self.text);
            if sel.is_empty() {
                let at = self.caret.position(&self.text);
                format!("{}|{}", &self.text[..at], &self.text[at..])
            } else {
                format!("{}[{}]{}", &self.text[..sel.start], &self.text[sel.clone()], &self.text[sel.end..])
            }
        }
    }

    #[test]
    fn typing_inserts_at_the_caret_and_replaces_a_selection() {
        let mut b = Box::new("hello world", false);
        b.keys("left left left left left").type_text("big ");
        assert_eq!(b.show(), "hello big |world");
        b.keys("shift-right shift-right shift-right").type_text("X");
        assert_eq!(b.show(), "hello big X|ld");
    }

    #[test]
    fn arrows_move_by_character_word_and_line_and_shift_selects() {
        let mut b = Box::new("one two  three", false);
        assert_eq!(b.show(), "one two  three|");
        b.keys("alt-left");
        assert_eq!(b.show(), "one two  |three");
        b.keys("alt-left");
        assert_eq!(b.show(), "one |two  three");
        b.keys("alt-right alt-right");
        assert_eq!(b.show(), "one two  three|");
        b.keys("cmd-left");
        assert_eq!(b.show(), "|one two  three");
        b.keys("cmd-shift-right");
        assert_eq!(b.show(), "[one two  three]");
        // A plain arrow ends the selection at its edge.
        b.keys("left");
        assert_eq!(b.show(), "|one two  three");
        b.keys("alt-shift-right");
        assert_eq!(b.show(), "[one] two  three");
        b.keys("right");
        assert_eq!(b.show(), "one| two  three");
    }

    #[test]
    fn select_all_copy_cut_paste() {
        let mut b = Box::new("alpha beta", false);
        b.keys("cmd-a");
        assert_eq!(b.show(), "[alpha beta]");
        b.keys("cmd-c right");
        assert_eq!(b.clip.0.as_deref(), Some("alpha beta"));
        assert_eq!(b.show(), "alpha beta|");
        b.keys("alt-shift-left cmd-x");
        assert_eq!(b.text, "alpha ");
        assert_eq!(b.clip.0.as_deref(), Some("beta"));
        b.keys("cmd-v cmd-v");
        assert_eq!(b.show(), "alpha betabeta|");
        // Pasting over a selection replaces it; a one-line box flattens newlines.
        b.clip.0 = Some("a\nb".into());
        b.keys("cmd-a cmd-v");
        assert_eq!(b.show(), "a b|");
        // Copying nothing leaves the clipboard alone.
        b.keys("cmd-c");
        assert_eq!(b.clip.0.as_deref(), Some("a\nb"));
    }

    #[test]
    fn deleting_by_character_word_and_line() {
        let mut b = Box::new("one two three", false);
        b.keys("backspace");
        assert_eq!(b.show(), "one two thre|");
        b.keys("alt-backspace");
        assert_eq!(b.show(), "one two |");
        b.keys("alt-backspace");
        assert_eq!(b.show(), "one |");
        b.keys("left left left delete");
        assert_eq!(b.show(), "o|e ");
        b.keys("alt-delete");
        assert_eq!(b.show(), "o| ");
        let mut c = Box::new("keep this, drop that", false);
        c.keys("alt-left alt-left cmd-backspace");
        assert_eq!(c.show(), "|drop that");
        let mut d = Box::new("drop this, keep", false);
        d.keys("cmd-left alt-right cmd-delete");
        assert_eq!(d.show(), "drop|");
        // Emacs keys.
        let mut e = Box::new("abcdef", false);
        e.keys("ctrl-a ctrl-f ctrl-f ctrl-k");
        assert_eq!(e.show(), "ab|");
        e.keys("ctrl-h ctrl-e");
        assert_eq!(e.show(), "a|");
    }

    #[test]
    fn selection_is_deleted_whole() {
        let mut b = Box::new("select me please", false);
        b.keys("cmd-left alt-shift-right alt-shift-right backspace");
        assert_eq!(b.show(), "| please");
        b.keys("cmd-a delete");
        assert_eq!(b.show(), "|");
    }

    #[test]
    fn multiline_boxes_take_enter_and_move_between_lines() {
        let mut b = Box::new("first\nsecond line\nthird", true);
        b.keys("up");
        assert_eq!(b.show(), "first\nsecon|d line\nthird");
        b.keys("up");
        assert_eq!(b.show(), "first|\nsecond line\nthird");
        // The column is remembered across a shorter line.
        b.keys("cmd-right down down");
        assert_eq!(b.show(), "first\nsecond line\nthird|");
        b.keys("up");
        assert_eq!(b.show(), "first\nsecon|d line\nthird");
        b.keys("home");
        assert_eq!(b.show(), "first\n|second line\nthird");
        b.keys("end enter");
        b.type_text("new");
        assert_eq!(b.show(), "first\nsecond line\nnew|\nthird");
        b.keys("cmd-up");
        assert_eq!(b.show(), "|first\nsecond line\nnew\nthird");
        // ⌘⌫ takes the current line up to the caret, then the line break, and keeps going.
        b.keys("cmd-down cmd-backspace");
        assert_eq!(b.show(), "first\nsecond line\nnew\n|");
        b.keys("cmd-backspace");
        assert_eq!(b.show(), "first\nsecond line\nnew|");
    }

    #[test]
    fn one_line_boxes_ignore_enter_and_send_up_down_to_the_ends() {
        let mut b = Box::new("abc", false);
        assert!(!b.key("enter"));
        b.keys("up");
        assert_eq!(b.show(), "|abc");
        b.keys("down");
        assert_eq!(b.show(), "abc|");
    }

    #[test]
    fn undo_and_redo_group_typing() {
        let mut b = Box::new("", false);
        b.type_text("hello").keys("alt-backspace");
        b.type_text("world");
        assert_eq!(b.show(), "world|");
        b.keys("cmd-z");
        assert_eq!(b.show(), "|", "the word-delete and typing after it are separate steps, so this undoes the typing");
        b.keys("cmd-z");
        assert_eq!(b.show(), "hello|");
        b.keys("cmd-z");
        assert_eq!(b.show(), "|");
        b.keys("cmd-shift-z cmd-shift-z cmd-shift-z");
        assert_eq!(b.show(), "world|");
        b.keys("cmd-z cmd-z");
        b.type_text("x");
        assert_eq!(b.show(), "hellox|");
        b.keys("cmd-shift-z");
        assert_eq!(b.show(), "hellox|", "new typing clears what could be redone");
    }

    #[test]
    fn not_editing_keys_are_left_alone() {
        let mut b = Box::new("x", false);
        for key in ["escape", "tab", "cmd-k", "cmd-f", "cmd-enter", "f5"] {
            assert!(!b.key(key), "{key}");
        }
        assert_eq!(b.show(), "x|");
    }

    #[test]
    fn non_ascii_text_moves_by_whole_characters() {
        let mut b = Box::new("café ☕ ok", false);
        b.keys("left left left left");
        assert_eq!(b.show(), "café |☕ ok");
        b.keys("shift-left shift-left backspace");
        assert_eq!(b.show(), "caf|☕ ok", "the é and the space before the ☕ were the two characters selected");
        b.keys("cmd-a");
        b.type_text("é");
        assert_eq!(b.show(), "é|");
    }

    #[test]
    fn a_stale_caret_is_clamped_when_the_text_changes_under_it() {
        let mut b = Box::new("some long text", false);
        b.text = "é".into();
        b.keys("left");
        assert_eq!(b.show(), "|é");
        b.text = String::new();
        assert_eq!(b.show(), "|");
    }

    #[test]
    fn words_and_double_click_ranges() {
        let t = "foo.bar  baz";
        assert_eq!(&t[word_at(t, 1)], "foo");
        assert_eq!(&t[word_at(t, 3)], ".");
        assert_eq!(&t[word_at(t, 8)], "  ");
        assert_eq!(&t[word_at(t, t.len())], "baz");
        assert_eq!(word_at("", 0), 0..0);
        assert_eq!(prev_word(t, 7), 4);
        assert_eq!(next_word(t, 0), 3);
    }
}
