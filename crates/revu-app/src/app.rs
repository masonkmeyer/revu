//! Application state and behaviour. Drawing lives in `view.rs`.

use crate::{theme, view};
use gpui::{AnyElement, Context, FocusHandle, Hsla, KeyDownEvent, ListAlignment, ListOffset, ListState, Window, list, prelude::*, px};
use revu_core::comments::Store;
use revu_core::review::human;
use revu_core::{
    AgentComment, CommitInfo, FileDiff, Kind, LineSource, Location, Review, Side, SplitRow, Status, SyntaxSpan,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, PartialEq)]
pub enum ViewMode {
    /// Everything the branch changed.
    Branch,
    /// One commit in isolation (sha).
    Commit(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Layout {
    Unified,
    /// Old on the left, new on the right.
    Split,
}

/// A line range the reviewer has clicked on.
#[derive(Clone, PartialEq)]
pub struct Sel {
    pub path: String,
    pub side: Side,
    pub anchor: u32,
    pub head: u32,
}

impl Sel {
    pub fn range(&self) -> (u32, u32) {
        (self.anchor.min(self.head), self.anchor.max(self.head))
    }
}

#[derive(Clone)]
pub struct Composer {
    pub sel: Sel,
    pub text: String,
    pub kind: Kind,
}

#[derive(Clone)]
pub enum Row {
    File(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
    /// Side-by-side: (file, hunk, the two cells and the ribbon slice joining them).
    Split(usize, usize, SplitRow),
    Thread(usize),
    SelectBar,
    Composer,
    Empty,
}

/// Everything rows need to draw, rebuilt only when the data changes
/// (not on every click or hover).
/// Token spans per (file path, side); a missing entry means "draw plain".
pub type SyntaxMap = HashMap<(String, Side), Vec<Vec<SyntaxSpan>>>;

pub struct Shared {
    pub files: Vec<FileDiff>,
    pub syntax: Rc<SyntaxMap>,
    pub rows: Vec<Row>,
    pub origins: HashMap<String, Vec<LineSource>>,
    pub comments: Vec<AgentComment>,
    pub colors: HashMap<String, Hsla>,
    pub commits: HashMap<String, CommitInfo>,
    pub mode: ViewMode,
}

/// Identity of a diff position, stable across layout changes (row indices aren't).
#[derive(Clone, Copy)]
enum Spot {
    File(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
}

pub struct ReviewApp {
    pub review: Review,
    pub store: Store,
    pub mode: ViewMode,
    pub layout: Layout,
    pub files: Vec<FileDiff>,
    origins: HashMap<String, Vec<LineSource>>,
    syntax: Rc<SyntaxMap>,
    comments: Vec<AgentComment>,
    pub colors: HashMap<String, Hsla>,
    pub commit_lines: Vec<(CommitInfo, usize)>,
    pub sel: Option<Sel>,
    pub composer: Option<Composer>,
    pub hover: Option<String>,
    pub shared: Rc<Shared>,
    pub list: ListState,
    pub focus: FocusHandle,
    pub error: Option<String>,
    /// Sidebar directories the user has folded. Empty = everything expanded (the default).
    pub collapsed: HashSet<String>,
    /// True until the user picks a theme; then the OS appearance stops overriding them.
    follow_system: bool,
    /// What to call the head in the header: the branch name, not the literal `HEAD`.
    pub head_label: String,
}

impl ReviewApp {
    pub fn new(
        review: Review,
        store: Store,
        layout: Layout,
        theme_override: Option<theme::Mode>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Pinned by flag, else follow macOS. Must be set before any color is computed.
        let follow_system = theme_override.is_none();
        theme::set_mode(theme_override.unwrap_or_else(|| theme::Mode::from_appearance(window.appearance())));
        let colors = review
            .provenance
            .commits
            .iter()
            .enumerate()
            .map(|(i, c)| (c.sha.clone(), theme::commit_color(i)))
            .collect();
        let commit_lines = review.lines_by_commit().unwrap_or_default();
        let focus = cx.focus_handle();
        window.focus(&focus);
        let files = review.files.clone();
        let head_label = if review.range.head_ref == "HEAD" {
            review.repo.current_branch().unwrap_or_else(|| review.range.head_sha[..7].to_string())
        } else {
            review.range.head_ref.clone()
        };
        let mut app = Self {
            review,
            store,
            mode: ViewMode::Branch,
            layout,
            files,
            origins: HashMap::new(),
            syntax: Rc::new(HashMap::new()),
            comments: Vec::new(),
            colors,
            commit_lines,
            sel: None,
            composer: None,
            hover: None,
            shared: Rc::new(Shared {
                files: Vec::new(),
                syntax: Rc::new(HashMap::new()),
                rows: Vec::new(),
                origins: HashMap::new(),
                comments: Vec::new(),
                colors: HashMap::new(),
                commits: HashMap::new(),
                mode: ViewMode::Branch,
            }),
            list: ListState::new(0, ListAlignment::Top, px(600.)),
            focus,
            error: None,
            follow_system,
            collapsed: HashSet::new(),
            head_label,
        };
        app.load_origins();
        app.load_syntax();
        app.reload_comments();
        app.rebuild(false);

        cx.observe_window_appearance(window, |this, window, cx| {
            if this.follow_system {
                this.apply_theme(theme::Mode::from_appearance(window.appearance()), cx);
            }
        })
        .detach();

        // The agent may reply from a terminal while the window is open; poll the
        // comment file so its answers appear without a restart.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                if this.update(cx, |t, cx| t.refresh_from_disk(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        app
    }

    fn load_origins(&mut self) {
        self.origins.clear();
        if self.mode != ViewMode::Branch {
            return;
        }
        for f in self.files.iter().filter(|f| f.new_path.is_some() && !f.binary) {
            if let Ok(o) = self.review.origins(f.path()) {
                self.origins.insert(f.path().to_string(), o);
            }
        }
    }

    /// Parse both versions of every file in view, so each diff line can be
    /// colored from the context of its whole file (not just the line itself).
    fn load_syntax(&mut self) {
        let (old_rev, new_rev) = match &self.mode {
            ViewMode::Branch => (self.review.range.merge_base.clone(), self.review.range.head_sha.clone()),
            ViewMode::Commit(sha) => (format!("{sha}^1"), sha.clone()),
        };
        let mut map = SyntaxMap::new();
        for f in self.files.iter().filter(|f| !f.binary) {
            for (side, rev, path) in [(Side::Old, &old_rev, &f.old_path), (Side::New, &new_rev, &f.new_path)] {
                if let Some(path) = path
                    && let Some(spans) = self.review.syntax_at(rev, path)
                {
                    map.insert((f.path().to_string(), side), spans);
                }
            }
        }
        self.syntax = Rc::new(map);
    }

    fn reload_comments(&mut self) {
        self.comments = self.review.export_comments(&self.store, None, 0);
    }

    pub fn open_count(&self) -> usize {
        self.store.comments.iter().filter(|c| c.status == Status::Open).count()
    }

    /// Open comments on any file at or beneath `dir`.
    pub fn comments_under(&self, dir: &str) -> usize {
        let prefix = format!("{dir}/");
        self.store.comments.iter().filter(|c| c.status == Status::Open && c.anchor.path.starts_with(&prefix)).count()
    }

    pub fn toggle_dir(&mut self, dir: &str, cx: &mut Context<Self>) {
        if !self.collapsed.remove(dir) {
            self.collapsed.insert(dir.to_string());
        }
        cx.notify();
    }

    /// Fold every directory, or (if `collapse` is false) open them all.
    pub fn set_all_collapsed(&mut self, collapse: bool, cx: &mut Context<Self>) {
        self.collapsed = if collapse {
            let paths: Vec<&str> = self.files.iter().map(|f| f.path()).collect();
            revu_core::tree::all_dirs(&paths)
        } else {
            HashSet::new()
        };
        cx.notify();
    }

    pub fn comments_in(&self, path: &str) -> usize {
        self.store.comments.iter().filter(|c| c.anchor.path == path && c.status == Status::Open).count()
    }

    fn refresh_from_disk(&mut self, cx: &mut Context<Self>) {
        let Ok(fresh) = self.review.store() else { return };
        if fresh.comments != self.store.comments {
            self.store = fresh;
            self.reload_comments();
            self.rebuild(true);
            cx.notify();
        }
    }

    /// Recompute the flat row list. `keep_scroll` preserves the viewport
    /// (`ListState::reset` would otherwise jump back to the top).
    pub fn rebuild(&mut self, keep_scroll: bool) {
        self.rebuild_inner(keep_scroll, false);
    }

    fn rebuild_inner(&mut self, keep_scroll: bool, layout_changed: bool) {
        let branch = self.mode == ViewMode::Branch;
        let mut rows = Vec::new();
        for (fi, f) in self.files.iter().enumerate() {
            rows.push(Row::File(fi));
            if branch {
                // Comments whose code has since changed have no line to hang on.
                for (ci, c) in self.comments.iter().enumerate() {
                    if c.comment.anchor.path == f.path() && matches!(c.location, Location::Outdated) {
                        rows.push(Row::Thread(ci));
                    }
                }
            }
            if f.binary {
                rows.push(Row::Empty);
            }
            for (hi, h) in f.hunks.iter().enumerate() {
                rows.push(Row::Hunk(fi, hi));
                match self.layout {
                    Layout::Unified => {
                        for (li, l) in h.lines.iter().enumerate() {
                            rows.push(Row::Line(fi, hi, li));
                            if branch {
                                self.push_anchored(&mut rows, f.path(), Side::Old, l.old_lineno);
                                self.push_anchored(&mut rows, f.path(), Side::New, l.new_lineno);
                            }
                        }
                    }
                    Layout::Split => {
                        for sr in h.split_rows() {
                            rows.push(Row::Split(fi, hi, sr));
                            if branch {
                                // Old-side threads hang off the left cell, new-side off the right.
                                self.push_anchored(&mut rows, f.path(), Side::Old, sr.left.and_then(|i| h.lines[i].old_lineno));
                                self.push_anchored(&mut rows, f.path(), Side::New, sr.right.and_then(|i| h.lines[i].new_lineno));
                            }
                        }
                    }
                }
            }
        }

        let top = self.list.logical_scroll_top();
        let spot = self.spot_at(top.item_ix);
        let n = rows.len();
        self.shared = Rc::new(Shared {
            files: self.files.clone(),
            syntax: self.syntax.clone(),
            rows,
            origins: self.origins.clone(),
            comments: self.comments.clone(),
            colors: self.colors.clone(),
            commits: self.review.provenance.commits.iter().map(|c| (c.sha.clone(), c.clone())).collect(),
            mode: self.mode.clone(),
        });
        self.list.reset(n);
        if keep_scroll {
            let ix = if layout_changed { spot.and_then(|s| self.row_of(s)).unwrap_or(0) } else { top.item_ix };
            let offset = if layout_changed { px(0.) } else { top.offset_in_item };
            self.list.scroll_to(ListOffset { item_ix: ix.min(n.saturating_sub(1)), offset_in_item: offset });
        }
    }

    /// Threads, then the selection bar / composer, that belong under line `no` of `side`.
    fn push_anchored(&self, rows: &mut Vec<Row>, path: &str, side: Side, no: Option<u32>) {
        let Some(no) = no else { return };
        for (ci, c) in self.comments.iter().enumerate() {
            let a = &c.comment.anchor;
            if a.path == path && a.side == side && c.location.lines().is_some_and(|(_, end)| end == no) {
                rows.push(Row::Thread(ci));
            }
        }
        if let Some(sel) = &self.sel
            && sel.path == path
            && sel.side == side
            && sel.range().1 == no
        {
            rows.push(if self.composer.is_some() { Row::Composer } else { Row::SelectBar });
        }
    }

    /// The diff position at (or nearest above) row `ix` in the *current* rows.
    fn spot_at(&self, ix: usize) -> Option<Spot> {
        let rows = &self.shared.rows;
        rows.get(..=ix.min(rows.len().checked_sub(1)?))?.iter().rev().find_map(|r| match *r {
            Row::File(f) => Some(Spot::File(f)),
            Row::Hunk(f, h) => Some(Spot::Hunk(f, h)),
            Row::Line(f, h, l) => Some(Spot::Line(f, h, l)),
            Row::Split(f, h, sr) => Some(Spot::Line(f, h, sr.left.or(sr.right)?)),
            _ => None,
        })
    }

    /// Where `spot` lives in the *new* rows.
    fn row_of(&self, spot: Spot) -> Option<usize> {
        self.shared.rows.iter().position(|r| match (spot, r) {
            (Spot::File(a), Row::File(b)) => a == *b,
            (Spot::Hunk(a, b), Row::Hunk(c, d)) => (a, b) == (*c, *d),
            (Spot::Line(a, b, c), Row::Line(d, e, f)) => (a, b, c) == (*d, *e, *f),
            (Spot::Line(a, b, c), Row::Split(d, e, sr)) => (a, b) == (*d, *e) && (sr.left == Some(c) || sr.right == Some(c)),
            _ => false,
        })
    }

    /// Switch palettes and repaint. Commit colors are cached per commit, so rebuild them too.
    fn apply_theme(&mut self, mode: theme::Mode, cx: &mut Context<Self>) {
        theme::set_mode(mode);
        self.colors = self
            .review
            .provenance
            .commits
            .iter()
            .enumerate()
            .map(|(i, c)| (c.sha.clone(), theme::commit_color(i)))
            .collect();
        self.rebuild(true);
        cx.notify();
    }

    /// The user's explicit choice: stop following the OS from here on.
    pub fn set_theme(&mut self, mode: theme::Mode, cx: &mut Context<Self>) {
        self.follow_system = false;
        if theme::mode() != mode {
            self.apply_theme(mode, cx);
        }
    }

    pub fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        if self.layout == layout {
            return;
        }
        self.layout = layout;
        self.hover = None;
        // Row indices differ between layouts, so rebuild finds the same diff
        // position in the new rows rather than reusing the old scroll offset.
        self.rebuild_inner(true, true);
        cx.notify();
    }

    pub fn set_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        if self.mode == mode {
            return;
        }
        self.sel = None;
        self.composer = None;
        self.error = None;
        self.hover = None; // it described a line in the previous view
        self.files = match &mode {
            ViewMode::Branch => self.review.files.clone(),
            ViewMode::Commit(sha) => match self.review.commit_diff(sha, 3) {
                Ok((_, f)) => f,
                Err(e) => {
                    self.error = Some(format!("{e:#}"));
                    return;
                }
            },
        };
        self.mode = mode;
        self.load_origins();
        self.load_syntax();
        self.rebuild(false);
        self.list.scroll_to(ListOffset::default());
        cx.notify();
    }

    pub fn scroll_to_file(&mut self, fi: usize, cx: &mut Context<Self>) {
        if let Some(ix) = self.shared.rows.iter().position(|r| matches!(r, Row::File(i) if *i == fi)) {
            self.list.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.) });
            cx.notify();
        }
    }

    pub fn click_line(&mut self, path: String, side: Side, no: u32, extend: bool, cx: &mut Context<Self>) {
        if self.mode != ViewMode::Branch || self.composer.is_some() {
            return;
        }
        self.sel = match self.sel.take() {
            Some(mut s) if extend && s.path == path && s.side == side => {
                s.head = no;
                Some(s)
            }
            Some(s) if s.path == path && s.side == side && s.anchor == no && s.head == no => None, // click again to deselect
            _ => Some(Sel { path, side, anchor: no, head: no }),
        };
        self.rebuild(true);
        cx.notify();
    }

    pub fn start_composer(&mut self, cx: &mut Context<Self>) {
        if let Some(sel) = self.sel.clone() {
            self.composer = Some(Composer { sel, text: String::new(), kind: Kind::Confusion });
            self.error = None;
            self.rebuild(true);
            cx.notify();
        }
    }

    pub fn cancel_composer(&mut self, cx: &mut Context<Self>) {
        // Short-circuits: the first Esc closes the composer (keeping the line
        // selection); the next one clears the selection.
        if self.composer.take().is_some() || self.sel.take().is_some() {
            self.rebuild(true);
        }
        cx.notify();
    }

    pub fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if let Some(c) = &mut self.composer {
            c.kind = kind;
            cx.notify();
        }
    }

    pub fn submit_composer(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.composer.clone() else { return };
        if c.text.trim().is_empty() {
            return;
        }
        let (s, e) = c.sel.range();
        let author = human(&self.review.repo);
        let res = self
            .store
            .add(&self.review.repo, &self.review.range, &c.sel.path, c.sel.side, s, e, c.kind, c.text.trim().to_string(), author)
            .map(|_| ())
            .and_then(|()| self.store.save());
        match res {
            Ok(()) => {
                self.composer = None;
                self.sel = None;
                self.error = None;
                self.reload_comments();
                self.rebuild(true);
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    pub fn toggle_resolved(&mut self, id: &str, cx: &mut Context<Self>) {
        let Ok(c) = self.store.get(id) else { return };
        let next = if c.status == Status::Open { Status::Resolved } else { Status::Open };
        if self.store.set_status(id, next).and_then(|()| self.store.save()).is_ok() {
            self.reload_comments();
            self.rebuild(true);
            cx.notify();
        }
    }

    pub fn on_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        if let Some(c) = &mut self.composer {
            match k.key.as_str() {
                "escape" => return self.cancel_composer(cx),
                "enter" if m.platform || m.control => return self.submit_composer(cx),
                "enter" => c.text.push('\n'),
                "backspace" => {
                    if m.platform {
                        c.text.clear();
                    } else {
                        c.text.pop();
                    }
                }
                "tab" => {
                    c.kind = match c.kind {
                        Kind::Confusion => Kind::Question,
                        Kind::Question => Kind::Concern,
                        Kind::Concern => Kind::Note,
                        Kind::Note => Kind::Confusion,
                    }
                }
                "v" if m.platform => {
                    if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                        c.text.push_str(&t);
                    }
                }
                _ => match &k.key_char {
                    Some(s) if !m.platform && !m.control => c.text.push_str(s),
                    _ => return,
                },
            }
            cx.notify();
            return;
        }
        match k.key.as_str() {
            "c" if !m.platform && !m.control => self.start_composer(cx),
            "t" if !m.platform && !m.control => self.set_theme(theme::mode().toggled(), cx),
            "s" if !m.platform && !m.control => {
                let next = if self.layout == Layout::Split { Layout::Unified } else { Layout::Split };
                self.set_layout(next, cx);
            }
            "escape" => self.cancel_composer(cx),
            _ => {}
        }
    }

    pub fn set_hover(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        if self.hover != text {
            self.hover = text;
            cx.notify();
        }
    }

    pub fn commit_label(&self, sha: &str) -> Option<String> {
        self.review.provenance.get(sha).map(|c| format!("{} {}", c.short, c.summary))
    }

    /// Build the scrolling diff list.
    pub fn diff_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let shared = self.shared.clone();
        let sel = self.sel.clone();
        let composer = self.composer.clone();
        let app = cx.weak_entity();
        list(self.list.clone(), move |ix, _window, _cx| {
            view::render_row(ix, &shared, sel.as_ref(), composer.as_ref(), &app)
        })
        .size_full()
        .into_any_element()
    }
}
