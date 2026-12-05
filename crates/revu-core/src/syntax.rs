//! Syntax highlighting, as data.
//!
//! We parse each *whole file* (tree-sitter) and return per-line token spans.
//! Highlighting diff lines one at a time would misread anything that crosses
//! a line: block comments, multi-line strings, template literals.
//!
//! This module only says *what kind* of token each byte range is. Turning a
//! `Token` into a color is the frontend's job, so the palette lives in the theme.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use tree_sitter_highlight::{Highlight, HighlightConfiguration, HighlightEvent, Highlighter};

/// Files above this are left plain: minified bundles and generated blobs
/// would cost more to parse than they're worth reading.
const MAX_BYTES: usize = 400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Token {
    Keyword,
    String,
    Escape,
    Comment,
    Function,
    Type,
    Number,
    Constant,
    Property,
    Operator,
    Punctuation,
    Attribute,
    Tag,
    /// `self`, `this`, `nil`, … — language-provided names.
    Builtin,
    Parameter,
}

/// A token within one line. Offsets are bytes from the start of that line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub token: Token,
}

/// Capture names we recognise, most specific first isn't required — the
/// highlighter picks the longest matching prefix (`function.method.call`
/// matches `function`). Anything unlisted (plain `variable`, …) stays unstyled.
const NAMES: &[(&str, Token)] = &[
    ("attribute", Token::Attribute),
    ("boolean", Token::Constant),
    ("comment", Token::Comment),
    ("constant.builtin", Token::Builtin),
    ("constant", Token::Constant),
    ("constructor", Token::Type),
    ("escape", Token::Escape),
    ("function.builtin", Token::Function),
    ("function", Token::Function),
    ("keyword", Token::Keyword),
    ("label", Token::Constant),
    ("module", Token::Type),
    ("number", Token::Number),
    ("operator", Token::Operator),
    ("property", Token::Property),
    ("punctuation", Token::Punctuation),
    ("string.escape", Token::Escape),
    ("string", Token::String),
    ("tag", Token::Tag),
    ("type.builtin", Token::Type),
    ("type", Token::Type),
    ("variable.builtin", Token::Builtin),
    ("variable.parameter", Token::Parameter),
];

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Lang {
    Rust,
    JavaScript,
    TypeScript,
    Tsx,
    Python,
    Go,
    Json,
    Toml,
    Bash,
    Css,
    Html,
    Yaml,
}

impl Lang {
    fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit('/').next()?;
        if name == "Cargo.lock" {
            return Some(Lang::Toml);
        }
        Some(match name.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
            "rs" => Lang::Rust,
            "js" | "mjs" | "cjs" | "jsx" => Lang::JavaScript,
            "ts" | "mts" | "cts" => Lang::TypeScript,
            "tsx" => Lang::Tsx,
            "py" | "pyi" => Lang::Python,
            "go" => Lang::Go,
            "json" => Lang::Json,
            "toml" => Lang::Toml,
            "sh" | "bash" | "zsh" => Lang::Bash,
            "css" => Lang::Css,
            "html" | "htm" => Lang::Html,
            "yml" | "yaml" => Lang::Yaml,
            _ => return None,
        })
    }

    fn build(self) -> Option<HighlightConfiguration> {
        use tree_sitter_javascript as js;
        use tree_sitter_typescript as ts;
        // The TypeScript queries only describe what TS *adds*; they sit on top of JavaScript's.
        let (language, queries, locals): (_, String, String) = match self {
            Lang::Rust => (tree_sitter_rust::LANGUAGE.into(), tree_sitter_rust::HIGHLIGHTS_QUERY.into(), String::new()),
            Lang::JavaScript => (
                js::LANGUAGE.into(),
                format!("{}\n{}", js::HIGHLIGHT_QUERY, js::JSX_HIGHLIGHT_QUERY),
                js::LOCALS_QUERY.into(),
            ),
            Lang::TypeScript => (
                ts::LANGUAGE_TYPESCRIPT.into(),
                format!("{}\n{}", js::HIGHLIGHT_QUERY, ts::HIGHLIGHTS_QUERY),
                format!("{}\n{}", js::LOCALS_QUERY, ts::LOCALS_QUERY),
            ),
            Lang::Tsx => (
                ts::LANGUAGE_TSX.into(),
                format!("{}\n{}\n{}", js::HIGHLIGHT_QUERY, js::JSX_HIGHLIGHT_QUERY, ts::HIGHLIGHTS_QUERY),
                format!("{}\n{}", js::LOCALS_QUERY, ts::LOCALS_QUERY),
            ),
            Lang::Python => (tree_sitter_python::LANGUAGE.into(), tree_sitter_python::HIGHLIGHTS_QUERY.into(), String::new()),
            Lang::Go => (tree_sitter_go::LANGUAGE.into(), tree_sitter_go::HIGHLIGHTS_QUERY.into(), String::new()),
            Lang::Json => (tree_sitter_json::LANGUAGE.into(), tree_sitter_json::HIGHLIGHTS_QUERY.into(), String::new()),
            Lang::Toml => (tree_sitter_toml_ng::LANGUAGE.into(), tree_sitter_toml_ng::HIGHLIGHTS_QUERY.into(), String::new()),
            Lang::Bash => (tree_sitter_bash::LANGUAGE.into(), tree_sitter_bash::HIGHLIGHT_QUERY.into(), String::new()),
            Lang::Css => (tree_sitter_css::LANGUAGE.into(), tree_sitter_css::HIGHLIGHTS_QUERY.into(), String::new()),
            Lang::Html => (tree_sitter_html::LANGUAGE.into(), tree_sitter_html::HIGHLIGHTS_QUERY.into(), String::new()),
            Lang::Yaml => (tree_sitter_yaml::LANGUAGE.into(), tree_sitter_yaml::HIGHLIGHTS_QUERY.into(), String::new()),
        };
        // Injections (e.g. JS inside HTML) are skipped: they'd need a callback per language
        // and the diff already reads fine without them.
        let mut cfg = HighlightConfiguration::new(language, format!("{self:?}"), &queries, "", &locals).ok()?;
        let names: Vec<&str> = NAMES.iter().map(|(n, _)| *n).collect();
        cfg.configure(&names);
        Some(cfg)
    }
}

thread_local! {
    /// Building a configuration compiles the grammar's queries, which is slow
    /// relative to highlighting a file — so do it once per language.
    static CONFIGS: RefCell<HashMap<Lang, Option<Rc<HighlightConfiguration>>>> = RefCell::new(HashMap::new());
}

fn config(lang: Lang) -> Option<Rc<HighlightConfiguration>> {
    CONFIGS.with(|c| c.borrow_mut().entry(lang).or_insert_with(|| lang.build().map(Rc::new)).clone())
}

/// Whether we know how to highlight this path (by extension).
pub fn supports(path: &str) -> bool {
    Lang::from_path(path).is_some()
}

/// Highlight a whole file. `result[n]` holds the spans for line `n + 1`.
/// `None` when the language is unknown, the file is too large, or parsing failed —
/// callers then just draw plain text.
pub fn highlight(path: &str, text: &str) -> Option<Vec<Vec<Span>>> {
    if text.len() > MAX_BYTES {
        return None;
    }
    let cfg = config(Lang::from_path(path)?)?;
    let mut highlighter = Highlighter::new();
    let events = highlighter.highlight(&cfg, text.as_bytes(), None, None, |_| None).ok()?;

    let mut line_starts = vec![0usize];
    line_starts.extend(text.bytes().enumerate().filter(|&(_, b)| b == b'\n').map(|(i, _)| i + 1));
    let mut lines: Vec<Vec<Span>> = vec![Vec::new(); line_starts.len()];

    // Highlights nest (a string inside a template, an escape inside a string);
    // the innermost one wins.
    let mut stack: Vec<Token> = Vec::new();
    for event in events {
        match event.ok()? {
            HighlightEvent::HighlightStart(Highlight(i)) => stack.push(NAMES[i].1),
            HighlightEvent::HighlightEnd => {
                stack.pop();
            }
            HighlightEvent::Source { start, end } => {
                if let Some(&token) = stack.last() {
                    push_span(&mut lines, &line_starts, text.len(), start, end, token);
                }
            }
        }
    }
    Some(lines)
}

/// Add `start..end` (file byte offsets) to `lines`, cutting it at line breaks.
fn push_span(lines: &mut [Vec<Span>], line_starts: &[usize], text_len: usize, start: usize, end: usize, token: Token) {
    let mut s = start;
    while s < end {
        let li = line_starts.partition_point(|&x| x <= s) - 1;
        let line_start = line_starts[li];
        // Index of this line's '\n' (or end of text for the last line).
        let line_end = line_starts.get(li + 1).map_or(text_len, |n| n - 1);
        let e = end.min(line_end);
        if e > s {
            lines[li].push(Span { start: (s - line_start) as u32, end: (e - line_start) as u32, token });
        }
        s = if end > line_end { line_end + 1 } else { end };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(path: &str, src: &str) -> Vec<Vec<(String, Token)>> {
        let lines: Vec<&str> = src.split('\n').collect();
        highlight(path, src)
            .unwrap_or_else(|| panic!("no highlighting for {path}"))
            .iter()
            .zip(lines)
            .map(|(spans, line)| spans.iter().map(|s| (line[s.start as usize..s.end as usize].to_string(), s.token)).collect())
            .collect()
    }

    fn has(line: &[(String, Token)], text: &str, token: Token) -> bool {
        line.iter().any(|(t, k)| t == text && *k == token)
    }

    #[test]
    fn rust_tokens_and_multiline_comment() {
        let t = tokens("a.rs", "fn main() { /* one\ntwo */ let s = \"x\"; }");
        assert!(has(&t[0], "fn", Token::Keyword));
        // The comment crosses a newline: both lines must be covered, which
        // per-line highlighting could never get right.
        assert!(t[0].iter().any(|(_, k)| *k == Token::Comment));
        assert!(t[1].iter().any(|(_, k)| *k == Token::Comment));
        assert!(has(&t[1], "let", Token::Keyword));
        assert!(t[1].iter().any(|(txt, k)| *k == Token::String && txt.contains('x')));
    }

    #[test]
    fn every_language_produces_tokens() {
        let cases = [
            ("a.js", "const x = 1; // hi\n"),
            ("a.jsx", "const a = <div className=\"x\">hi</div>;\n"),
            ("a.ts", "const x: number = 1;\ninterface A { b: string }\n"),
            ("a.tsx", "const a = <div className=\"x\">{y as string}</div>;\n"),
            ("a.py", "def f():\n    return 'x'  # c\n"),
            ("a.go", "package main\nfunc main() {}\n"),
            ("a.json", "{\"a\": [1, true, null]}\n"),
            ("a.toml", "[a]\nb = \"c\"\n"),
            ("a.sh", "echo \"hi\" # c\n"),
            ("a.css", "a { color: red; }\n"),
            ("a.html", "<div class=\"a\">x</div>\n"),
            ("a.yaml", "a: b\n"),
        ];
        for (path, src) in cases {
            let got = highlight(path, src).unwrap_or_else(|| panic!("{path}: highlighter failed to build or parse"));
            assert!(got.iter().any(|l| !l.is_empty()), "{path}: parsed but produced no tokens");
        }
    }

    #[test]
    fn unknown_or_huge_files_are_plain() {
        assert!(highlight("notes.txt", "hello").is_none());
        assert!(!supports("Makefile"));
        assert!(highlight("big.rs", &"x".repeat(MAX_BYTES + 1)).is_none());
    }

    #[test]
    fn line_count_matches_file() {
        let src = "let a = 1;\nlet b = 2;\n";
        assert_eq!(highlight("a.rs", src).unwrap().len(), src.split('\n').count());
    }
}
