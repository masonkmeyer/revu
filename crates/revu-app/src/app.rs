//! Application state and behaviour. Drawing lives in `view.rs`.

use crate::palette::{self, Cmd, Target};
use crate::{theme, view};
use gpui::{
    AnyElement, Context, FocusHandle, Hsla, KeyDownEvent, ListAlignment, ListOffset, ListState, ScrollHandle, Window, list,
    prelude::*, px,
};
use revu_core::comments::Store;
use revu_core::review::human;
use revu_core::{
    AgentComment, CommitInfo, FileDiff, Kind, LineSource, Location, Review, Side, SplitRow, Status, SyntaxSpan,
};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

#[derive(Clone, PartialEq, Debug)]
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
    /// A comment to draw attention to after jumping to it.
    pub flash: Option<String>,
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

/// The open ⌘K palette.
pub struct PaletteState {
    pub query: String,
    /// Index into the flattened hits across all sections.
    pub selected: usize,
    pub sections: Vec<palette::Section>,
    pub scroll: ScrollHandle,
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
    pub follow_system: bool,
    /// What macOS currently asks for, so "match system" works without a window handle.
    system_mode: theme::Mode,
    pub palette: Option<PaletteState>,
    flash: Option<String>,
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
        let system_mode = theme::Mode::from_appearance(window.appearance());
        theme::set_mode(theme_override.unwrap_or(system_mode));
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
                flash: None,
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
            system_mode,
            palette: None,
            flash: None,
            collapsed: HashSet::new(),
            head_label,
        };
        app.load_origins();
        app.load_syntax();
        app.reload_comments();
        app.rebuild(false);

        cx.observe_window_appearance(window, |this, window, cx| {
            this.system_mode = theme::Mode::from_appearance(window.appearance());
            if this.follow_system {
                this.apply_theme(this.system_mode, cx);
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
            flash: self.flash.clone(),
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
        if m.platform && k.key == "k" {
            return self.toggle_palette(cx);
        }
        if self.palette.is_some() {
            return self.palette_key(ev, cx);
        }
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

    // ── ⌘K palette ──────────────────────────────────────────────────────────

    pub fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(cx);
        } else {
            let sections = palette::search(self, "");
            self.palette = Some(PaletteState { query: String::new(), selected: 0, sections, scroll: ScrollHandle::new() });
            cx.notify();
        }
    }

    pub fn close_palette(&mut self, cx: &mut Context<Self>) {
        self.palette = None;
        cx.notify();
    }

    fn refresh_palette(&mut self) {
        let Some(query) = self.palette.as_ref().map(|p| p.query.clone()) else { return };
        let sections = palette::search(self, &query);
        if let Some(p) = &mut self.palette {
            p.sections = sections;
            p.selected = 0;
            p.scroll.scroll_to_top_of_item(0);
        }
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(p) = &mut self.palette else { return };
        let total = palette::total(&p.sections) as isize;
        if total == 0 {
            return;
        }
        p.selected = (p.selected as isize + delta).rem_euclid(total) as usize;
        p.scroll.scroll_to_item(palette::child_index(&p.sections, p.selected));
        cx.notify();
    }

    /// Hovering a result selects it (no scroll: it's already under the pointer).
    pub fn palette_select(&mut self, flat: usize, cx: &mut Context<Self>) {
        if let Some(p) = &mut self.palette
            && p.selected != flat
        {
            p.selected = flat;
            cx.notify();
        }
    }

    pub fn palette_run(&mut self, flat: usize, cx: &mut Context<Self>) {
        let target = self.palette.as_ref().and_then(|p| {
            let (si, hi) = palette::locate(&p.sections, flat)?;
            Some(p.sections[si].hits[hi].target.clone())
        });
        if let Some(t) = target {
            self.palette = None;
            self.run_target(t, cx);
            cx.notify();
        }
    }

    fn palette_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        let selected = self.palette.as_ref().map_or(0, |p| p.selected);
        match k.key.as_str() {
            "escape" => return self.close_palette(cx),
            "enter" => return self.palette_run(selected, cx),
            "down" => return self.move_selection(1, cx),
            "up" => return self.move_selection(-1, cx),
            "n" | "j" if m.control => return self.move_selection(1, cx),
            "p" | "k" if m.control => return self.move_selection(-1, cx),
            _ => {}
        }
        let Some(p) = &mut self.palette else { return };
        match k.key.as_str() {
            "backspace" if m.platform => p.query.clear(),
            "backspace" if m.alt => {
                // Delete the last word (and any spaces before it).
                let trimmed = p.query.trim_end().len();
                p.query.truncate(p.query[..trimmed].rfind(' ').map_or(0, |i| i + 1));
            }
            "backspace" => {
                p.query.pop();
            }
            "v" if m.platform => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    p.query.push_str(&t.replace('\n', " "));
                }
            }
            _ => match &k.key_char {
                Some(s) if !m.platform && !m.control && s.chars().all(|c| !c.is_control()) => p.query.push_str(s),
                _ => return,
            },
        }
        self.refresh_palette();
        cx.notify();
    }

    fn run_target(&mut self, target: Target, cx: &mut Context<Self>) {
        match target {
            Target::File(path) => self.goto_file(&path, cx),
            Target::Comment(id) => self.goto_comment(&id, cx),
            Target::Commit(sha) => self.set_mode(ViewMode::Commit(sha), cx),
            Target::Cmd(c) => match c {
                Cmd::ThemeSystem => {
                    self.follow_system = true;
                    self.apply_theme(self.system_mode, cx);
                }
                Cmd::ThemeLight => self.set_theme(theme::Mode::Light, cx),
                Cmd::ThemeDark => self.set_theme(theme::Mode::Dark, cx),
                Cmd::LayoutUnified => self.set_layout(Layout::Unified, cx),
                Cmd::LayoutSplit => self.set_layout(Layout::Split, cx),
                Cmd::CollapseAll => self.set_all_collapsed(true, cx),
                Cmd::ExpandAll => self.set_all_collapsed(false, cx),
                Cmd::AllChanges => self.set_mode(ViewMode::Branch, cx),
                Cmd::CommentOnSelection => self.start_composer(cx),
                Cmd::Quit => cx.quit(),
            },
        }
    }

    /// Jump to a file's diff from anywhere (even from inside a single-commit view).
    pub fn goto_file(&mut self, path: &str, cx: &mut Context<Self>) {
        self.set_mode(ViewMode::Branch, cx);
        // Make sure the sidebar isn't hiding it behind a folded folder.
        let mut dir = path;
        while let Some((parent, _)) = dir.rsplit_once('/') {
            self.collapsed.remove(parent);
            dir = parent;
        }
        if let Some(fi) = self.files.iter().position(|f| f.path() == path) {
            self.scroll_to_file(fi, cx);
        }
    }

    /// Jump to a comment's thread and flash it so you can tell where you landed.
    pub fn goto_comment(&mut self, id: &str, cx: &mut Context<Self>) {
        self.set_mode(ViewMode::Branch, cx); // threads only exist in the branch view
        self.error = None;
        let target = self.comments.iter().position(|c| c.comment.id == id);
        self.flash = Some(id.to_string());
        self.rebuild(true);
        let row = target.and_then(|ci| self.shared.rows.iter().position(|r| matches!(r, Row::Thread(i) if *i == ci)));
        let Some(row) = row else {
            self.flash = None;
            self.error = Some(format!("comment {id} isn't attached to anything in this diff"));
            return cx.notify();
        };
        // Land a few rows early so the code being discussed shows above its thread.
        self.list.scroll_to(ListOffset { item_ix: row.saturating_sub(5), offset_in_item: px(0.) });
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(2200)).await;
            this.update(cx, |t, cx| {
                if t.flash.as_deref() == Some(id.as_str()) {
                    t.flash = None;
                    t.rebuild(true);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use revu_core::{Author, Repo};
    use std::path::Path;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .env("GIT_AUTHOR_NAME", "Mason")
            .env("GIT_AUTHOR_EMAIL", "m@example.com")
            .env("GIT_COMMITTER_NAME", "Mason")
            .env("GIT_COMMITTER_EMAIL", "m@example.com")
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn write(dir: &Path, name: &str, text: &str) {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// main: docs/guide.md, src/health.rs, src/users.rs
    /// feat: edits users.rs (+ a comment on it), edits docs/guide.md, adds src/auth.rs
    fn fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        write(d, "docs/guide.md", "guide\n");
        write(d, "src/health.rs", "fn ok() {}\n");
        write(d, "src/users.rs", "fn list() {}\n");
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "base"]);
        git(d, &["checkout", "-qb", "feat"]);
        write(d, "src/users.rs", "fn list() -> Vec<u32> {\n    vec![]\n}\n");
        write(d, "src/auth.rs", "fn login() {}\n");
        write(d, "docs/guide.md", "guide v2\n");
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "Users API"]);
        tmp
    }

    fn open(tmp: &tempfile::TempDir, cx: &mut TestAppContext, theme: theme::Mode) -> gpui::WindowHandle<ReviewApp> {
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let mut store = review.store().unwrap();
        let author = Author::Human { name: "Mason".into() };
        store
            .add(&review.repo, &review.range, "src/users.rs", Side::New, 1, 1, Kind::Confusion, "why a Vec<u32>?".into(), author)
            .unwrap();
        store.save().unwrap();
        cx.add_window(|window, cx| ReviewApp::new(review, store, Layout::Unified, Some(theme), window, cx))
    }

    fn state(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext) -> (bool, String, Vec<String>) {
        window
            .update(cx, |app, _, _| match &app.palette {
                Some(p) => (
                    true,
                    p.query.clone(),
                    p.sections.iter().flat_map(|s| s.hits.iter().map(|h| h.title.clone())).collect(),
                ),
                None => (false, String::new(), Vec::new()),
            })
            .unwrap()
    }

    /// One test, because the theme is process-global: parallel tests would race on it.
    #[gpui::test]
    fn palette_end_to_end(cx: &mut TestAppContext) {
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Mode::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        // Short enough that the diff must scroll: a list whose rows all fit clamps back to the top.
        cx.simulate_resize(gpui::size(px(900.), px(330.)));
        cx.run_until_parked();

        // ⌘K opens it, with a taste of everything and nothing typed yet.
        cx.simulate_keystrokes("cmd-k");
        let (open, query, titles) = state(&window, cx);
        assert!(open, "cmd-k should open the palette");
        assert_eq!(query, "");
        assert!(titles.iter().any(|t| t == "Theme: Dark"), "{titles:?}");
        assert!(titles.iter().any(|t| t.contains("why a Vec")), "open comments are offered: {titles:?}");

        // Typing narrows it; the matching setting ranks first.
        cx.simulate_input("dark");
        let (_, query, titles) = state(&window, cx);
        assert_eq!(query, "dark");
        assert_eq!(titles.first().map(String::as_str), Some("Theme: Dark"), "{titles:?}");

        // Enter runs it: closes the palette and flips the theme.
        assert_eq!(theme::mode(), theme::Mode::Light);
        cx.simulate_keystrokes("enter");
        assert!(!state(&window, cx).0, "enter closes the palette");
        assert_eq!(theme::mode(), theme::Mode::Dark);

        // Escape closes without doing anything; backspace edits the query.
        cx.simulate_keystrokes("cmd-k");
        cx.simulate_input("usrs");
        cx.simulate_keystrokes("backspace");
        assert_eq!(state(&window, cx).1, "usr");
        cx.simulate_keystrokes("escape");
        assert!(!state(&window, cx).0);

        // A file: fuzzy "usr" finds src/users.rs and Enter scrolls its diff into view.
        cx.simulate_keystrokes("cmd-k");
        cx.simulate_input("/usr");
        let (_, _, titles) = state(&window, cx);
        assert_eq!(titles, ["src/users.rs"], "`/` scopes to files");
        cx.simulate_keystrokes("enter");
        window
            .update(cx, |app, _, _| {
                let users = app.files.iter().position(|f| f.path() == "src/users.rs").unwrap();
                let row = app.shared.rows.iter().position(|r| matches!(r, Row::File(i) if *i == users)).unwrap();
                assert!(row > 0, "users.rs isn't the first file, so this really scrolls");
                let top = app.list.logical_scroll_top().item_ix;
                // At the file's row, or earlier if the list clamped to its end.
                assert!(top > 0 && top <= row, "scrolled to row {top}, file starts at row {row}");
            })
            .unwrap();

        // A comment: found by its text, and jumping to it flashes its card.
        cx.simulate_keystrokes("cmd-k");
        cx.simulate_input("@confus");
        let (_, _, titles) = state(&window, cx);
        assert_eq!(titles.len(), 1, "{titles:?}");
        cx.simulate_keystrokes("enter");
        window.update(cx, |app, _, _| assert_eq!(app.flash.as_deref(), Some("c1"))).unwrap();

        // From inside a single-commit view, jumping to a file returns to the whole branch.
        window
            .update(cx, |app, _, cx| {
                let sha = app.review.provenance.commits[0].sha.clone();
                app.set_mode(ViewMode::Commit(sha), cx);
                assert_ne!(app.mode, ViewMode::Branch);
            })
            .unwrap();
        cx.simulate_keystrokes("cmd-k");
        cx.simulate_input("/guide");
        cx.simulate_keystrokes("enter");
        window.update(cx, |app, _, _| assert_eq!(app.mode, ViewMode::Branch)).unwrap();

        // Arrow keys wrap around the results; ⌘K toggles it shut again.
        cx.simulate_keystrokes("cmd-k");
        cx.simulate_keystrokes("up");
        let total = window.update(cx, |app, _, _| app.palette.as_ref().map(|p| (p.selected, palette::total(&p.sections)))).unwrap();
        let (sel, n) = total.unwrap();
        assert_eq!(sel, n - 1, "up from the first result wraps to the last");
        cx.simulate_keystrokes("cmd-k");
        assert!(!state(&window, cx).0);
    }
}
