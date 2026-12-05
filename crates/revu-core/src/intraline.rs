//! Word-level highlights *within* a changed line.
//!
//! A line-level diff says "this line changed"; the reviewer still has to
//! hunt for what's different. We pair each removed line with its replacement
//! and mark just the tokens that differ.

use crate::diff::{DiffLine, Hunk, LineKind};
use similar::{Algorithm, DiffTag, capture_diff_slices};

/// Below this fraction of shared bytes the lines are "basically different"
/// and highlighting nearly everything would just be noise.
const MIN_SIMILARITY: f32 = 0.4;

#[derive(PartialEq, Clone, Copy)]
enum Class {
    Word,
    Space,
    Punct,
}

fn class(c: char) -> Class {
    if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else if c.is_whitespace() {
        Class::Space
    } else {
        Class::Punct
    }
}

/// Byte spans of tokens: runs of word chars, runs of spaces, and each
/// punctuation char on its own — so `foo(bar)` is `foo ( bar )`, not one blob.
fn tokenize(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut it = s.char_indices().peekable();
    while let Some((start, c)) = it.next() {
        let cl = class(c);
        let mut end = start + c.len_utf8();
        if cl != Class::Punct {
            while let Some(&(j, d)) = it.peek() {
                if class(d) != cl {
                    break;
                }
                end = j + d.len_utf8();
                it.next();
            }
        }
        out.push((start, end));
    }
    out
}

type Spans = Vec<(u32, u32)>;

/// Changed byte ranges in `old` and `new`, or `None` if too dissimilar.
pub fn diff_words(old: &str, new: &str) -> Option<(Spans, Spans)> {
    if old.trim().is_empty() || new.trim().is_empty() {
        return None;
    }
    let (ot, nt) = (tokenize(old), tokenize(new));
    let a: Vec<&str> = ot.iter().map(|&(s, e)| &old[s..e]).collect();
    let b: Vec<&str> = nt.iter().map(|&(s, e)| &new[s..e]).collect();

    let (mut old_hl, mut new_hl): (Spans, Spans) = (Vec::new(), Vec::new());
    let mut equal_bytes = 0usize;
    for op in capture_diff_slices(Algorithm::Myers, &a, &b) {
        let (tag, o, n) = op.as_tag_tuple();
        match tag {
            DiffTag::Equal => equal_bytes += ot[o.end - 1].1 - ot[o.start].0,
            _ => {
                push_span(&mut old_hl, &ot, o);
                push_span(&mut new_hl, &nt, n);
            }
        }
    }
    let total = old.len() + new.len();
    if total == 0 || (equal_bytes * 2) as f32 / (total as f32) < MIN_SIMILARITY {
        return None;
    }
    Some((old_hl, new_hl))
}

fn push_span(out: &mut Spans, toks: &[(usize, usize)], r: std::ops::Range<usize>) {
    if r.is_empty() {
        return;
    }
    let (s, e) = (toks[r.start].0 as u32, toks[r.end - 1].1 as u32);
    match out.last_mut() {
        Some(last) if last.1 == s => last.1 = e, // coalesce touching ranges
        _ => out.push((s, e)),
    }
}

/// Annotate every paired removed/added line in the hunk.
pub fn highlight_hunk(h: &mut Hunk) {
    let mut i = 0;
    while i < h.lines.len() {
        if h.lines[i].kind != LineKind::Removed {
            i += 1;
            continue;
        }
        let rem_start = i;
        while i < h.lines.len() && h.lines[i].kind == LineKind::Removed {
            i += 1;
        }
        let add_start = i;
        while i < h.lines.len() && h.lines[i].kind == LineKind::Added {
            i += 1;
        }
        let pairs = (add_start - rem_start).min(i - add_start);
        for k in 0..pairs {
            let (r, a) = (rem_start + k, add_start + k);
            if let Some((old_hl, new_hl)) = diff_words(&h.lines[r].text, &h.lines[a].text) {
                set(&mut h.lines[r], old_hl);
                set(&mut h.lines[a], new_hl);
            }
        }
    }
}

fn set(l: &mut DiffLine, hl: Spans) {
    l.highlights = hl;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(s: &str, spans: &Spans) -> String {
        let mut out = String::new();
        let mut at = 0;
        for &(a, b) in spans {
            out += &s[at..a as usize];
            out += &format!("[{}]", &s[a as usize..b as usize]);
            at = b as usize;
        }
        out + &s[at..]
    }

    fn words(old: &str, new: &str) -> Option<(String, String)> {
        diff_words(old, new).map(|(o, n)| (marked(old, &o), marked(new, &n)))
    }

    #[test]
    fn marks_only_the_changed_argument() {
        let (o, n) = words("let x = compute(a, b);", "let x = compute(a, c);").unwrap();
        assert_eq!(o, "let x = compute(a, [b]);");
        assert_eq!(n, "let x = compute(a, [c]);");
    }

    #[test]
    fn pure_insertion_marks_only_new_side() {
        let (o, n) = words("call(a)", "call(a, b)").unwrap();
        assert_eq!(o, "call(a)");
        assert_eq!(n, "call(a[, b])");
    }

    #[test]
    fn utf8_stays_on_char_boundaries() {
        let (o, n) = words("let s = \"héllo wörld\";", "let s = \"héllo wörld!\";").unwrap();
        assert_eq!(o, "let s = \"héllo wörld\";");
        assert_eq!(n, "let s = \"héllo wörld[!]\";");
    }

    #[test]
    fn mostly_different_lines_get_no_highlight() {
        assert!(words("fn alpha() {}", "struct Zebra;").is_none());
        assert!(words("   ", "x").is_none());
    }
}
