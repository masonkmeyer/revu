//! What the ⌘K palette can find, and how it ranks it.
//!
//! Everything searchable becomes a [`Hit`]; hits are grouped into sections and the
//! sections ordered by their best match, so typing a file name floats Files to the
//! top while typing "dark" floats Settings. Prefix a query to scope it:
//! `>` commands & settings, `/` files, `@` comments, `#` commits.

use crate::app::ReviewApp;
use crate::theme::Preset;
use revu_core::search::{Match, fuzzy, fuzzy_path};
use revu_core::{FileStatus, Kind, Origin, Status};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmd {
    OpenSettings,
    ThemeSystem,
    Theme(Preset),
    ShowIgnored,
    HideIgnored,
    LayoutUnified,
    LayoutSplit,
    FontLarger,
    FontSmaller,
    FontReset,
    ToggleExplorer,
    CollapseAll,
    ExpandAll,
    AllChanges,
    CommentOnSelection,
    Quit,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Target {
    Cmd(Cmd),
    File(String),
    Comment(String),
    Commit(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tag {
    Command,
    Setting,
    File(FileStatus),
    Comment(Kind),
    Commit { agent: bool },
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub target: Target,
    pub tag: Tag,
    pub title: String,
    pub detail: String,
    pub shortcut: &'static str,
    /// For settings: this option is the one currently in effect.
    pub active: bool,
    /// Char indices into `title` to emphasise.
    pub positions: Vec<usize>,
    pub score: i32,
}

#[derive(Clone, Debug)]
pub struct Section {
    pub title: &'static str,
    pub hits: Vec<Hit>,
}

struct CmdSpec {
    cmd: Cmd,
    setting: bool,
    title: &'static str,
    /// Extra words people might type ("dark mode", "side by side").
    keywords: &'static str,
    shortcut: &'static str,
}

const COMMANDS: &[CmdSpec] = &[
    CmdSpec { cmd: Cmd::OpenSettings, setting: false, title: "Open settings", keywords: "preferences options configure ignored files theme", shortcut: "\u{2318}," },
    CmdSpec { cmd: Cmd::ThemeSystem, setting: true, title: "Theme: Match system", keywords: "appearance auto automatic os", shortcut: "" },
    CmdSpec { cmd: Cmd::Theme(Preset::Light), setting: true, title: "Theme: Light", keywords: "appearance light mode bright day", shortcut: "" },
    CmdSpec { cmd: Cmd::Theme(Preset::Dark), setting: true, title: "Theme: Dark", keywords: "appearance dark mode night", shortcut: "" },
    CmdSpec { cmd: Cmd::ShowIgnored, setting: true, title: "Show ignored files", keywords: "lock lockfile hidden generated minified filter", shortcut: "" },
    CmdSpec { cmd: Cmd::HideIgnored, setting: true, title: "Hide ignored files", keywords: "lock lockfile hidden generated minified filter", shortcut: "" },
    CmdSpec { cmd: Cmd::LayoutUnified, setting: true, title: "Layout: Unified", keywords: "diff view inline single column", shortcut: "S" },
    CmdSpec { cmd: Cmd::LayoutSplit, setting: true, title: "Layout: Split", keywords: "diff view side by side two columns funnel", shortcut: "S" },
    CmdSpec { cmd: Cmd::Theme(Preset::Dracula), setting: true, title: "Theme: Dracula", keywords: "appearance dark purple", shortcut: "" },
    CmdSpec { cmd: Cmd::Theme(Preset::Nord), setting: true, title: "Theme: Nord", keywords: "appearance dark arctic blue", shortcut: "" },
    CmdSpec { cmd: Cmd::Theme(Preset::SolarizedDark), setting: true, title: "Theme: Solarized Dark", keywords: "appearance dark teal", shortcut: "" },
    CmdSpec { cmd: Cmd::Theme(Preset::SolarizedLight), setting: true, title: "Theme: Solarized Light", keywords: "appearance light cream warm", shortcut: "" },
    CmdSpec { cmd: Cmd::FontLarger, setting: true, title: "Font size: Increase", keywords: "bigger larger zoom in text code", shortcut: "\u{2318}+" },
    CmdSpec { cmd: Cmd::FontSmaller, setting: true, title: "Font size: Decrease", keywords: "smaller zoom out text code", shortcut: "\u{2318}\u{2212}" },
    CmdSpec { cmd: Cmd::FontReset, setting: true, title: "Font size: Reset", keywords: "default zoom text code", shortcut: "\u{2318}0" },
    CmdSpec { cmd: Cmd::ToggleExplorer, setting: false, title: "Toggle file explorer", keywords: "sidebar panel hide show collapse expand", shortcut: "\u{2318}/" },
    CmdSpec { cmd: Cmd::CollapseAll, setting: false, title: "Collapse all folders", keywords: "sidebar tree fold close", shortcut: "" },
    CmdSpec { cmd: Cmd::ExpandAll, setting: false, title: "Expand all folders", keywords: "sidebar tree unfold open", shortcut: "" },
    CmdSpec { cmd: Cmd::AllChanges, setting: false, title: "Show all changes", keywords: "branch back commit whole diff", shortcut: "" },
    CmdSpec { cmd: Cmd::CommentOnSelection, setting: false, title: "Comment on selected lines", keywords: "new add write review note", shortcut: "C" },
    CmdSpec { cmd: Cmd::Quit, setting: false, title: "Quit revu", keywords: "exit close", shortcut: "\u{2318}Q" },
];

#[derive(Clone, Copy, PartialEq)]
enum Scope {
    All,
    Commands,
    Files,
    Comments,
    Commits,
}

/// Split a leading scope character off the query.
fn scoped(query: &str) -> (Scope, &str) {
    let q = query.trim_start();
    match q.chars().next() {
        Some('>') => (Scope::Commands, &q[1..]),
        Some('/') => (Scope::Files, &q[1..]),
        Some('@') => (Scope::Comments, &q[1..]),
        Some('#') => (Scope::Commits, &q[1..]),
        _ => (Scope::All, q),
    }
}

/// Drop matches too weak to be what anyone meant: letters scattered across unrelated words
/// (`us` in "Layout: Split"), or found only through hidden keywords. Roughly 13 points per
/// typed character, which any run or word-start match clears easily.
fn strong_enough(q: &str, score: i32) -> bool {
    score >= 13 * q.chars().filter(|c| !c.is_whitespace()).count() as i32
}

/// First line of `s`, cut to `max` chars with an ellipsis.
fn one_line(s: &str, max: usize) -> String {
    let line = s.lines().next().unwrap_or("").trim();
    if line.chars().count() <= max {
        line.to_string()
    } else {
        line.chars().take(max - 1).collect::<String>() + "\u{2026}"
    }
}

pub fn search(app: &ReviewApp, query: &str) -> Vec<Section> {
    let (scope, q) = scoped(query);
    let q = q.trim();
    let empty = q.is_empty();
    // With nothing typed, show a taste of each group; once typing, show more.
    let cap = |n_empty: usize, n_typed: usize| if empty { n_empty } else { n_typed };
    let wants = |s: Scope| scope == Scope::All || scope == s;

    // Fixed order is the tie-break (and the whole order when nothing is typed): what you
    // flagged, then where it is, then what you can do, then history.
    let mut sections = Vec::new();
    if wants(Scope::Comments) {
        sections.push(Section { title: "COMMENTS", hits: comments(app, q, cap(3, 8)) });
    }
    if wants(Scope::Files) {
        sections.push(Section { title: "FILES", hits: files(app, q, cap(4, 8)) });
    }
    if wants(Scope::Commands) {
        let hits = commands(app, q).take(cap(4, 8)).collect();
        sections.push(Section { title: "COMMANDS & SETTINGS", hits });
    }
    if wants(Scope::Commits) {
        sections.push(Section { title: "COMMITS", hits: commits(app, q, cap(2, 5)) });
    }

    sections.retain(|s| !s.hits.is_empty());
    // Best match first (ties keep the fixed order above, since the sort is stable).
    // With no query there is nothing to rank by, so keep the fixed order.
    if !empty {
        sections.sort_by_key(|s| std::cmp::Reverse(s.hits.iter().map(|h| h.score).max().unwrap_or(0)));
    }
    sections
}

fn ranked(mut hits: Vec<Hit>, empty: bool) -> Vec<Hit> {
    if !empty {
        hits.sort_by_key(|h| std::cmp::Reverse(h.score));
    }
    hits
}

fn commands<'a>(app: &'a ReviewApp, q: &'a str) -> impl Iterator<Item = Hit> + 'a {
    let hits: Vec<Hit> = COMMANDS
        .iter()
        .filter(|c| match c.cmd {
            Cmd::AllChanges => app.mode != crate::app::ViewMode::Branch,
            Cmd::CommentOnSelection => app.sel.is_some(),
            // Only offer the switch that does something.
            Cmd::ShowIgnored => !app.settings.show_ignored && app.ignored_count() > 0,
            Cmd::HideIgnored => app.settings.show_ignored && app.ignored_count() > 0,
            _ => true,
        })
        .filter_map(|c| {
            let by_title = fuzzy(q, c.title);
            // Keyword hits count for less and can't highlight the title.
            let by_keywords = fuzzy(q, c.keywords).map(|m| Match { score: m.score - 12, positions: Vec::new() });
            let m = match (by_title, by_keywords) {
                (Some(a), Some(b)) => if a.score >= b.score { a } else { b },
                (a, b) => a.or(b)?,
            };
            if !strong_enough(q, m.score) {
                return None;
            }
            let active = match c.cmd {
                Cmd::ThemeSystem => app.follow_system,
                Cmd::Theme(p) => !app.follow_system && crate::theme::preset() == p,
                Cmd::LayoutUnified => app.layout == crate::app::Layout::Unified,
                Cmd::LayoutSplit => app.layout == crate::app::Layout::Split,
                _ => false,
            };
            Some(Hit {
                target: Target::Cmd(c.cmd),
                tag: if c.setting { Tag::Setting } else { Tag::Command },
                title: c.title.to_string(),
                detail: String::new(),
                shortcut: c.shortcut,
                active,
                positions: m.positions,
                score: m.score,
            })
        })
        .collect();
    ranked(hits, q.is_empty()).into_iter()
}

fn files(app: &ReviewApp, q: &str, cap: usize) -> Vec<Hit> {
    // Always the whole branch, not just the current view, so a file is findable from anywhere.
    let hits = app
        .review
        .files
        .iter()
        .filter(|f| !app.hides(f.path()))
        .filter_map(|f| {
            let m = fuzzy_path(q, f.path()).filter(|m| strong_enough(q, m.score))?;
            Some(Hit {
                target: Target::File(f.path().to_string()),
                tag: Tag::File(f.status),
                title: f.path().to_string(),
                detail: format!("+{} \u{2212}{}", f.additions(), f.deletions()),
                shortcut: "",
                active: false,
                positions: m.positions,
                score: m.score,
            })
        })
        .collect();
    ranked(hits, q.is_empty()).into_iter().take(cap).collect()
}

fn comments(app: &ReviewApp, q: &str, cap: usize) -> Vec<Hit> {
    let mut all: Vec<_> = app.store.comments.iter().filter(|c| !app.hides(&c.anchor.path)).collect();
    if q.is_empty() {
        // Open comments, newest first: the ones most likely wanted.
        all.retain(|c| c.status == Status::Open);
        all.sort_by_key(|c| std::cmp::Reverse(c.created_at));
    }
    let hits = all
        .into_iter()
        .filter_map(|c| {
            let title = one_line(&c.body, 90);
            let in_body = fuzzy(q, &title);
            // Also findable by file, by author, and by what anyone replied.
            let in_path = fuzzy_path(q, &c.anchor.path).map(|m| m.score - 14);
            let in_who = fuzzy(q, &c.author.label()).map(|m| m.score - 14);
            let in_replies = c.replies.iter().filter_map(|r| fuzzy(q, &r.body)).map(|m| m.score - 10).max();
            // So `@confusion` lists your confusion comments and `@resolved` the finished ones.
            let meta = format!("{:?} {}", c.kind, if c.status == Status::Resolved { "resolved" } else { "open" });
            let in_meta = fuzzy(q, &meta).map(|m| m.score - 8);
            let score =
                [in_body.as_ref().map(|m| m.score), in_path, in_who, in_replies, in_meta].into_iter().flatten().max()?;
            if !strong_enough(q, score) {
                return None;
            }
            let (a, b) = (c.anchor.start_line, c.anchor.end_line);
            let lines = if a == b { a.to_string() } else { format!("{a}\u{2013}{b}") };
            Some(Hit {
                target: Target::Comment(c.id.clone()),
                tag: Tag::Comment(c.kind),
                title,
                detail: format!(
                    "{}:{lines}  \u{b7}  {}{}",
                    c.anchor.path.rsplit('/').next().unwrap_or(&c.anchor.path),
                    c.author.label(),
                    if c.status == Status::Resolved { "  \u{b7}  resolved" } else { "" }
                ),
                shortcut: "",
                active: false,
                // Only highlight when the title itself matched.
                positions: in_body.map(|m| m.positions).unwrap_or_default(),
                score,
            })
        })
        .collect();
    ranked(hits, q.is_empty()).into_iter().take(cap).collect()
}

fn commits(app: &ReviewApp, q: &str, cap: usize) -> Vec<Hit> {
    let hits = app
        .review
        .provenance
        .commits
        .iter()
        .rev() // newest first
        .filter_map(|c| {
            let in_summary = fuzzy(q, &c.summary);
            let in_sha = fuzzy(q, &c.short).map(|m| m.score - 4);
            let in_author = fuzzy(q, &c.author).map(|m| m.score - 14);
            let score = [in_summary.as_ref().map(|m| m.score), in_sha, in_author].into_iter().flatten().max()?;
            if !strong_enough(q, score) {
                return None;
            }
            Some(Hit {
                target: Target::Commit(c.sha.clone()),
                tag: Tag::Commit { agent: matches!(c.origin, Origin::Agent { .. }) },
                title: c.summary.clone(),
                detail: format!("{}  \u{b7}  {}", c.short, c.origin.label()),
                shortcut: "",
                active: false,
                positions: in_summary.map(|m| m.positions).unwrap_or_default(),
                score,
            })
        })
        .collect();
    ranked(hits, q.is_empty()).into_iter().take(cap).collect()
}

/// Flat index → (section index, hit index).
pub fn locate(sections: &[Section], flat: usize) -> Option<(usize, usize)> {
    let mut left = flat;
    for (si, s) in sections.iter().enumerate() {
        if left < s.hits.len() {
            return Some((si, left));
        }
        left -= s.hits.len();
    }
    None
}

pub fn total(sections: &[Section]) -> usize {
    sections.iter().map(|s| s.hits.len()).sum()
}

/// Index of the flat hit among a scroll container's children, which also holds one header per section.
pub fn child_index(sections: &[Section], flat: usize) -> usize {
    let (si, _) = locate(sections, flat).unwrap_or((0, 0));
    flat + si + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(n: usize) -> Section {
        let hit = |i: usize| Hit {
            target: Target::File(format!("f{i}")),
            tag: Tag::Command,
            title: String::new(),
            detail: String::new(),
            shortcut: "",
            active: false,
            positions: vec![],
            score: 0,
        };
        Section { title: "S", hits: (0..n).map(hit).collect() }
    }

    #[test]
    fn scope_prefixes() {
        assert!(matches!(scoped("> dark"), (Scope::Commands, " dark")));
        assert!(matches!(scoped("/users"), (Scope::Files, "users")));
        assert!(matches!(scoped("@why"), (Scope::Comments, "why")));
        assert!(matches!(scoped("#fix"), (Scope::Commits, "fix")));
        assert!(matches!(scoped("plain"), (Scope::All, "plain")));
    }

    #[test]
    fn flat_selection_maps_across_sections() {
        let s = [section(2), section(3)];
        assert_eq!(total(&s), 5);
        assert_eq!(locate(&s, 1), Some((0, 1)));
        assert_eq!(locate(&s, 2), Some((1, 0)));
        assert_eq!(locate(&s, 5), None);
        // Children are [hdr0, a, b, hdr1, c, d, e]: flat 2 (first hit of section 1) is child 4.
        assert_eq!(child_index(&s, 0), 1);
        assert_eq!(child_index(&s, 2), 4);
    }

    #[test]
    fn long_titles_are_cut_to_one_line() {
        assert_eq!(one_line("short", 10), "short");
        assert_eq!(one_line("first\nsecond", 10), "first");
        assert_eq!(one_line("abcdefghij", 5), "abcd\u{2026}");
    }
}
