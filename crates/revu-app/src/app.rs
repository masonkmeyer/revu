//! Application state and behaviour. Drawing lives in `view.rs`.

use crate::palette::{self, Cmd, Target};
use crate::{theme, view};
use gpui::{
    AnyElement, Context, FocusHandle, Hsla, KeyDownEvent, ListAlignment, ListOffset, ListState, ScrollHandle, Window, list,
    prelude::*, px,
};
use revu_core::comments::Store;
use revu_core::review::human;
use revu_core::git::split_lines;
use revu_core::settings::THEME_SYSTEM;
use revu_core::{
    AgentComment, CommitInfo, FileDiff, Grow, Kind, LayoutPref, LineSource, Location, Review, Settings, Side, SplitRow, Status,
    SyntaxSpan, syntax,
};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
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

impl From<LayoutPref> for Layout {
    fn from(l: LayoutPref) -> Self {
        match l {
            LayoutPref::Unified => Layout::Unified,
            LayoutPref::Split => Layout::Split,
        }
    }
}

impl From<Layout> for LayoutPref {
    fn from(l: Layout) -> Self {
        match l {
            Layout::Unified => LayoutPref::Unified,
            Layout::Split => LayoutPref::Split,
        }
    }
}

/// How the app starts: the saved settings, plus anything the command line pins for this run.
#[derive(Default)]
pub struct Launch {
    pub settings: Settings,
    /// Where changes to settings are saved. `None` keeps them in memory only (tests).
    pub settings_path: Option<PathBuf>,
    /// Shown in the status bar if the settings file couldn't be read.
    pub settings_warning: Option<String>,
    /// `--split` and friends: wins over the saved layout for this run (and isn't saved).
    pub layout: Option<Layout>,
    /// `--theme`: wins over the saved theme for this run (and isn't saved).
    pub theme: Option<theme::Preset>,
    pub tour: bool,
}

/// The open settings screen.
pub struct SettingsState {
    /// The ignore pattern being typed.
    pub draft: String,
    pub editing_prompt: bool,
    pub scroll: ScrollHandle,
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
    pub github: bool,
    pub github_available: bool,
    pub sending: bool,
}

#[derive(Clone)]
pub enum Row {
    File(usize),
    Hunk(usize, usize),
    Line(usize, usize, usize),
    /// The unchanged lines after a file's last hunk, which can be revealed downward.
    Tail(usize),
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

/// What a file's header and gap bars need to know beyond its diff.
#[derive(Clone, Copy, Default)]
pub struct FileInfo {
    /// Lines in the file at head (0 when its text isn't available: nothing can be revealed).
    pub total: u32,
    /// The reviewer has revealed some of its context.
    pub expanded: bool,
    /// Matches an ignore pattern (so it's only on screen because ignored files are being shown).
    pub ignored: bool,
}

/// How many hidden lines one click on an expand arrow reveals.
pub const EXPAND_STEP: u32 = 20;

pub struct Shared {
    pub files: Vec<FileDiff>,
    pub info: Vec<FileInfo>,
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

pub struct PrInput {
    pub text: String,
    pub loading: bool,
}

pub struct ReviewApp {
    pub pr_input: Option<PrInput>,
    pub posting_comment: bool,
    pub review: Review,
    pub store: Store,
    pub mode: ViewMode,
    pub layout: Layout,
    /// What's on screen: `view_files` minus whatever the ignore patterns hide.
    pub files: Vec<FileDiff>,
    /// Every file the current view changed, hidden or not.
    view_files: Vec<FileDiff>,
    /// Paths in `view_files` that match an ignore pattern.
    ignored: HashSet<String>,
    pub settings: Settings,
    settings_path: Option<PathBuf>,
    pub settings_ui: Option<SettingsState>,
    pub tour: Option<revu_core::Tour>,
    pub tour_error: Option<String>,
    pub tour_open: bool,
    pub tour_page: usize,
    pub tour_stale: bool,
    pub tour_content: Vec<crate::tour::Markdown>,
    pub tour_scroll: ScrollHandle,
    /// `files` as git produced them, before any context was revealed.
    base_files: Vec<FileDiff>,
    /// Head-side lines of each file in view (keyed by path), so hidden context can be shown.
    text: HashMap<String, Rc<Vec<String>>>,
    /// Paths whose context the reviewer has revealed.
    expanded: HashSet<String>,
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
    pub fn new(review: Review, store: Store, launch: Launch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let Launch { settings, settings_path, settings_warning, layout, theme: theme_flag, tour: tour_open } = launch;
        // A flag pins the theme for this run, else the saved choice does, else follow macOS.
        // (An id we don't know, from a newer version's file, counts as "system".)
        // Must be set before any color is computed.
        let pinned = theme_flag.or_else(|| theme::Preset::from_id(&settings.theme));
        let follow_system = pinned.is_none();
        let system_mode = theme::Mode::from_appearance(window.appearance());
        theme::set_preset(pinned.unwrap_or(system_mode.preset()));
        let layout = layout.unwrap_or(settings.layout.into());
        let colors = review
            .provenance
            .commits
            .iter()
            .enumerate()
            .map(|(i, c)| (c.sha.clone(), theme::commit_color(i)))
            .collect();
        let focus = cx.focus_handle();
        window.focus(&focus);
        let view_files = review.files.clone();
        let head_label = if let Some(revu_core::SourceControl::GitHub(pr)) = &review.source {
            format!("{}/{} #{} · {}", pr.owner, pr.repo, pr.number, pr.title)
        } else if review.range.head_ref == "WORKTREE" {
            "Pending changes".into()
        } else if review.range.head_ref == "HEAD" {
            review.repo.current_branch().unwrap_or_else(|| review.range.head_sha[..7].to_string())
        } else {
            review.range.head_ref.clone()
        };
        let mut app = Self {
            pr_input: None,
            posting_comment: false,
            review,
            store,
            mode: ViewMode::Branch,
            layout,
            files: Vec::new(),
            view_files,
            ignored: HashSet::new(),
            settings,
            settings_path,
            settings_ui: None,
            tour: None,
            tour_error: None,
            tour_open,
            tour_page: 0,
            tour_stale: false,
            tour_content: Vec::new(),
            tour_scroll: ScrollHandle::new(),
            base_files: Vec::new(),
            text: HashMap::new(),
            expanded: HashSet::new(),
            origins: HashMap::new(),
            syntax: Rc::new(HashMap::new()),
            comments: Vec::new(),
            colors,
            commit_lines: Vec::new(),
            sel: None,
            composer: None,
            hover: None,
            shared: Rc::new(Shared {
                files: Vec::new(),
                info: Vec::new(),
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
            error: settings_warning,
            follow_system,
            system_mode,
            palette: None,
            flash: None,
            collapsed: HashSet::new(),
            head_label,
        };
        app.refresh_commit_lines();
        app.reload_comments();
        app.reload_tour();
        app.apply_filter();

        cx.observe_window_appearance(window, |this, window, cx| {
            this.system_mode = theme::Mode::from_appearance(window.appearance());
            if this.follow_system {
                this.apply_preset(this.system_mode.preset(), cx);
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

    /// Where settings are saved, with the home directory shortened to `~`.
    pub fn settings_path_label(&self) -> Option<String> {
        let path = self.settings_path.as_ref()?.display().to_string();
        let home = std::env::var("HOME").ok().filter(|h| !h.is_empty());
        Some(match home.and_then(|h| path.strip_prefix(&h).map(|rest| format!("~{rest}"))) {
            Some(short) => short,
            None => path,
        })
    }

    /// Whether the ignore patterns keep `path` off screen right now.
    pub fn hides(&self, path: &str) -> bool {
        !self.settings.show_ignored && self.settings.is_ignored(path)
    }

    /// Ignored files in this view: hidden, or (with "show ignored" on) drawn but tagged.
    pub fn ignored_count(&self) -> usize {
        self.ignored.len()
    }

    /// Open comments sitting on files the patterns are hiding. The header counts them
    /// separately so a hidden file can't quietly hold a conversation.
    pub fn hidden_open_comments(&self) -> usize {
        self.store.comments.iter().filter(|c| c.status == Status::Open && self.hides(&c.anchor.path)).count()
    }

    /// How many files of this view match `pattern` (for the settings list).
    pub fn matches_of(&self, pattern: &str) -> usize {
        let one = [pattern.to_string()];
        self.view_files.iter().filter(|f| revu_core::settings::is_ignored(&one, f.path())).count()
    }

    /// Recompute what's on screen from the view's full file list: drop what the ignore patterns
    /// hide, then reload everything that hangs off the list (blame, syntax, text, rows).
    fn apply_filter(&mut self) {
        let settings = &self.settings;
        self.ignored = self.view_files.iter().filter(|f| settings.is_ignored(f.path())).map(|f| f.path().to_string()).collect();
        let show = settings.show_ignored;
        self.files = self.view_files.iter().filter(|f| show || !self.ignored.contains(f.path())).cloned().collect();
        self.base_files = self.files.clone();
        self.expanded.clear();
        self.sel = None;
        self.composer = None;
        self.hover = None; // it described a line in the previous view
        self.load_origins();
        self.load_sources();
        self.rebuild(false);
        self.list.scroll_to(ListOffset::default());
    }

    /// Lines each branch commit contributed, not counting files that are hidden.
    fn refresh_commit_lines(&mut self) {
        let (settings, show) = (&self.settings, self.settings.show_ignored);
        let lines = self.review.lines_by_commit_in(|path| show || !settings.is_ignored(path)).unwrap_or_default();
        self.commit_lines = lines;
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

    /// Read both versions of every file in view. Each is parsed so diff lines can be
    /// colored from the context of their whole file; the head side is also kept as
    /// text, which is what "show more lines" reveals.
    fn load_sources(&mut self) {
        let (old_rev, new_rev) = match &self.mode {
            ViewMode::Branch => (self.review.range.merge_base.clone(), self.review.range.head_sha.clone()),
            ViewMode::Commit(sha) => (format!("{sha}^1"), sha.clone()),
        };
        let mut map = SyntaxMap::new();
        let mut text = HashMap::new();
        for f in self.files.iter().filter(|f| !f.binary) {
            for (side, rev, path) in [(Side::Old, &old_rev, &f.old_path), (Side::New, &new_rev, &f.new_path)] {
                let Some(path) = path else { continue };
                // The old side only matters for coloring, so skip reading what we can't color.
                if side == Side::Old && !syntax::supports(path) {
                    continue;
                }
                let Some(src) = self.review.text_at(rev, path) else { continue };
                if let Some(spans) = syntax::highlight(path, &src) {
                    map.insert((f.path().to_string(), side), spans);
                }
                if side == Side::New {
                    text.insert(f.path().to_string(), Rc::new(split_lines(&src)));
                }
            }
        }
        self.syntax = Rc::new(map);
        self.text = text;
    }

    fn reload_comments(&mut self) {
        self.comments = self.review.export_comments(&self.store, None, 0);
    }

    pub fn open_count(&self) -> usize {
        self.store.comments.iter().filter(|c| c.status == Status::Open && !self.hides(&c.anchor.path)).count()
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
        if self.reload_tour() { cx.notify(); }
        let Ok(fresh) = self.review.store() else { return };
        if fresh.comments != self.store.comments {
            self.store = fresh;
            self.reload_comments();
            self.rebuild(true);
            cx.notify();
        }
    }

    fn reload_tour(&mut self) -> bool {
        let old_error = self.tour_error.clone();
        let old_stale = self.tour_stale;
        match revu_core::Tour::load(&self.review.repo, &self.review.range) {
            Ok(tour) => {
                self.tour_error = None;
                self.tour_stale = tour.as_ref().is_some_and(|t| {
                    t.is_stale(&self.review.range) || self.review.repo
                        .resolve_range(Some(&self.review.range.base_ref), Some(&self.review.range.head_ref))
                        .map_or(true, |r| t.is_stale(&r))
                });
                if tour != self.tour {
                    self.tour_content = tour.as_ref().map_or_else(Vec::new, |t| {
                        std::iter::once(&t.body).chain(t.stops.iter().map(|s| &s.body)).map(|s| crate::tour::Markdown::parse(s)).collect()
                    });
                    self.tour = tour;
                    self.tour_page = 0;
                    self.tour_scroll.set_offset(gpui::point(px(0.), px(0.)));
                    return true;
                }
            }
            Err(e) => self.tour_error = Some(format!("Couldn't load tour: {e:#}")),
        }
        old_error != self.tour_error || old_stale != self.tour_stale
    }

    pub fn toggle_tour(&mut self, cx: &mut Context<Self>) {
        self.reload_tour();
        self.tour_open = !self.tour_open;
        cx.notify();
    }

    pub fn tour_goto(&mut self, page: usize, cx: &mut Context<Self>) {
        if self.composer.is_some() {
            self.error = Some("Send or cancel your comment before changing tour stops".into());
            return cx.notify();
        }
        let Some(tour) = &self.tour else { return };
        self.tour_page = page.min(tour.stops.len());
        self.tour_scroll.set_offset(gpui::point(px(0.), px(0.)));
        // Stale line numbers must never look like current anchors.
        if self.tour_stale || self.tour_error.is_some() || self.tour_page == 0 { return cx.notify(); }
        let stop = tour.stops[self.tour_page - 1].clone();
        self.set_mode(ViewMode::Branch, cx);
        let target = self.review.files.iter().find(|f| match stop.side {
            Side::Old => f.old_path.as_deref() == Some(stop.path.as_str()),
            Side::New => f.new_path.as_deref() == Some(stop.path.as_str()),
        }).map(|f| f.path().to_string());
        let Some(path) = target else { return cx.notify(); };
        if self.hides(&path) { self.set_show_ignored(true, cx); }
        self.goto_file(&path, cx);
        let Some(fi) = self.files.iter().position(|f| f.path() == path) else { return cx.notify(); };
        if let Some(text) = self.text.get(&path) {
            self.files[fi].reveal_all(text);
            self.expanded.insert(path.clone());
        }
        self.sel = Some(Sel { path, side: stop.side, anchor: stop.start_line, head: stop.end_line });
        self.rebuild(true);
        let row = self.shared.rows.iter().position(|row| {
            let line = match row {
                Row::Line(f, h, l) if *f == fi => Some(&self.files[*f].hunks[*h].lines[*l]),
                Row::Split(f, h, sr) if *f == fi => match stop.side { Side::Old => sr.left, Side::New => sr.right }.map(|l| &self.files[*f].hunks[*h].lines[l]),
                _ => None,
            };
            line.is_some_and(|l| match stop.side { Side::Old => l.old_lineno, Side::New => l.new_lineno } == Some(stop.start_line))
        });
        if let Some(row) = row { self.list.scroll_to(ListOffset { item_ix: row.saturating_sub(3), offset_in_item: px(0.) }); }
        cx.notify();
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
                    if (c.comment.anchor.path == f.path() || f.old_path.as_deref() == Some(c.comment.anchor.path.as_str())) && matches!(c.location, Location::Outdated) {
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
            if !f.hunks.is_empty() && f.hidden(f.hunks.len(), self.total_lines(f)) > 0 {
                rows.push(Row::Tail(fi));
            }
        }

        let info = self
            .files
            .iter()
            .map(|f| FileInfo {
                total: self.total_lines(f),
                expanded: self.expanded.contains(f.path()),
                ignored: self.ignored.contains(f.path()),
            })
            .collect();
        let top = self.list.logical_scroll_top();
        let spot = self.spot_at(top.item_ix);
        let n = rows.len();
        self.shared = Rc::new(Shared {
            files: self.files.clone(),
            info,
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
        let anchor_path = if side == Side::Old {
            self.review.files.iter().find(|f| f.path() == path).and_then(|f| f.old_path.as_deref()).unwrap_or(path)
        } else { path };
        for (ci, c) in self.comments.iter().enumerate() {
            let a = &c.comment.anchor;
            if a.path == anchor_path && a.side == side && c.location.lines().is_some_and(|(_, end)| end == no) {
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
    fn apply_preset(&mut self, preset: theme::Preset, cx: &mut Context<Self>) {
        theme::set_preset(preset);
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

    /// The Light | Dark switch (and `t`): an explicit choice, so stop following the OS. Picking the
    /// side you're already on keeps your preset (Dracula stays Dracula under "Dark").
    pub fn set_theme(&mut self, mode: theme::Mode, cx: &mut Context<Self>) {
        self.follow_system = false;
        if theme::mode() != mode {
            self.apply_preset(mode.preset(), cx);
        }
        self.save_theme_choice();
    }

    /// Pick a theme: `None` follows the OS appearance, `Some` pins a preset.
    pub fn choose_theme(&mut self, choice: Option<theme::Preset>, cx: &mut Context<Self>) {
        match choice {
            None => {
                self.follow_system = true;
                self.apply_preset(self.system_mode.preset(), cx);
            }
            Some(preset) => {
                self.follow_system = false;
                if theme::preset() != preset {
                    self.apply_preset(preset, cx);
                }
            }
        }
        self.save_theme_choice();
        cx.notify();
    }

    fn save_theme_choice(&mut self) {
        self.settings.theme = if self.follow_system { THEME_SYSTEM.into() } else { theme::preset().id().into() };
        self.persist();
    }

    /// Write settings to disk. A failure shows in the status bar; the change still applies this run.
    fn persist(&mut self) {
        if let Some(path) = &self.settings_path
            && let Err(e) = self.settings.save(path)
        {
            self.error = Some(format!("couldn't save settings: {e:#}"));
        }
    }

    pub fn set_layout(&mut self, layout: Layout, cx: &mut Context<Self>) {
        if self.layout == layout {
            return;
        }
        self.layout = layout;
        self.settings.layout = layout.into();
        self.persist();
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
        self.error = None;
        self.view_files = match &mode {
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
        self.apply_filter();
        cx.notify();
    }

    pub fn scroll_to_file(&mut self, fi: usize, cx: &mut Context<Self>) {
        if let Some(ix) = self.shared.rows.iter().position(|r| matches!(r, Row::File(i) if *i == fi)) {
            self.list.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.) });
            cx.notify();
        }
    }

    /// Lines `f` has at head, or 0 if we couldn't read it (then nothing is hidden).
    fn total_lines(&self, f: &FileDiff) -> u32 {
        self.text.get(f.path()).map_or(0, |t| t.len() as u32)
    }

    /// Reveal up to `n` lines of the gap above hunk `gap` of file `fi` (the gap after the last
    /// hunk when `gap == hunks.len()`), growing the hunk on the `dir` side of it.
    pub fn expand(&mut self, fi: usize, gap: usize, dir: Grow, n: u32, cx: &mut Context<Self>) {
        let Some(f) = self.files.get_mut(fi) else { return };
        let Some(text) = self.text.get(f.path()).cloned() else { return };
        f.reveal(gap, dir, n, &text);
        self.expanded.insert(f.path().to_string());
        self.rebuild(true);
        cx.notify();
    }

    /// The file header's click: show the whole file, or, if it's already all showing, go back
    /// to just the changes.
    pub fn toggle_full(&mut self, fi: usize, cx: &mut Context<Self>) {
        // Mid-comment, the lines under the composer must stay put.
        if self.composer.is_some() {
            return;
        }
        let Some(f) = self.files.get_mut(fi) else { return };
        let path = f.path().to_string();
        let Some(text) = self.text.get(&path).cloned() else { return };
        if f.hidden_total(text.len() as u32) > 0 {
            f.reveal_all(&text);
            self.expanded.insert(path);
        } else if self.expanded.remove(&path) {
            *f = self.base_files[fi].clone();
            // A selection whose line just folded away would be invisible but still armed
            // (its Comment bar hangs off the last selected line).
            let shown = |s: &Sel| {
                let end = s.range().1;
                f.hunks.iter().flat_map(|h| &h.lines).any(|l| Some(end) == if s.side == Side::Old { l.old_lineno } else { l.new_lineno })
            };
            if self.sel.as_ref().is_some_and(|s| s.path == path && !shown(s)) {
                self.sel = None;
            }
        } else {
            return;
        }
        self.rebuild(true);
        cx.notify();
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
        if self.posting_comment { return; }
        if let Some(sel) = self.sel.clone() {
            self.composer = Some(Composer { sel, text: String::new(), kind: Kind::Confusion, github: self.review.source.is_some(), github_available: self.review.source.is_some(), sending: false });
            self.error = None;
            self.rebuild(true);
            cx.notify();
        }
    }

    pub fn cancel_composer(&mut self, cx: &mut Context<Self>) {
        if self.composer.as_ref().is_some_and(|c| c.sending) { return; }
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

    pub fn open_pr_input(&mut self, cx: &mut Context<Self>) {
        if self.composer.is_some() || self.posting_comment {
            self.error = Some("Finish or cancel your comment before opening a PR".into());
        } else {
            self.pr_input = Some(PrInput { text: String::new(), loading: false });
            self.palette = None;
            self.settings_ui = None;
            self.error = None;
        }
        cx.notify();
    }

    pub fn start_pr(&mut self, tour: bool, cx: &mut Context<Self>) {
        if self.posting_comment { return; }
        let Some(input) = &mut self.pr_input else { return };
        if input.loading || input.text.trim().is_empty() { return; }
        input.loading = true;
        let text = input.text.trim().to_string();
        let repo = self.review.repo.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move {
                let review = Review::load_source(repo, None, None, Some(&text), 3)?;
                let store = review.store()?;
                anyhow::Ok((review, store))
            }).await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((review, store)) => {
                        if let Some(revu_core::SourceControl::GitHub(pr)) = &review.source {
                            this.head_label = format!("{}/{} #{} · {}", pr.owner, pr.repo, pr.number, pr.title);
                        }
                        this.colors = review.provenance.commits.iter().enumerate()
                            .map(|(i, c)| (c.sha.clone(), theme::commit_color(i))).collect();
                        this.view_files = review.files.clone();
                        this.review = review;
                        this.store = store;
                        this.mode = ViewMode::Branch;
                        this.tour_open = tour;
                        this.tour_page = 0;
                        this.tour = None;
                        this.tour_content.clear();
                        this.collapsed.clear();
                        this.flash = None;
                        this.error = None;
                        this.pr_input = None;
                        this.refresh_commit_lines();
                        this.reload_comments();
                        this.reload_tour();
                        this.apply_filter();
                    }
                    Err(e) => {
                        if let Some(input) = &mut this.pr_input { input.loading = false; }
                        this.error = Some(format!("{e:#}"));
                    }
                }
                cx.notify();
            }).ok();
        }).detach();
    }

    pub fn toggle_comment_destination(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = &mut self.composer {
            if c.github_available && !c.sending { c.github = !c.github; }
        }
        self.rebuild(true);
        cx.notify();
    }

    pub fn submit_composer(&mut self, cx: &mut Context<Self>) {
        if self.posting_comment { return; }
        let Some(c) = self.composer.clone() else { return };
        if c.sending || c.text.trim().is_empty() {
            return;
        }
        let (s, e) = c.sel.range();
        let path = if c.sel.side == Side::Old {
            self.review.files.iter().find(|f| f.path() == c.sel.path)
                .and_then(|f| f.old_path.as_deref()).unwrap_or(&c.sel.path).to_string()
        } else { c.sel.path.clone() };
        if c.github {
            let payload = match self.review.github_comment(&path, c.sel.side, s, e, c.text.trim()) {
                Ok(payload) => payload,
                Err(e) => { self.error = Some(format!("{e:#}")); cx.notify(); return; }
            };
            let Some(revu_core::SourceControl::GitHub(pr)) = self.review.source.clone() else { return };
            let repo = self.review.repo.clone();
            self.posting_comment = true;
            self.composer.as_mut().unwrap().sending = true;
            self.rebuild(true);
            cx.notify();
            cx.spawn(async move |this, cx| {
                let result = cx.background_executor().spawn(async move { pr.post_comment(&repo, &payload) }).await;
                this.update(cx, |this, cx| {
                    this.posting_comment = false;
                    match result {
                        Ok(url) => {
                            // The remote write succeeded: never leave a retryable composer that could duplicate it.
                            this.composer = None;
                            this.sel = None;
                            let author = human(&this.review.repo);
                            let saved = this.store.add(&this.review.repo, &this.review.range, &path, c.sel.side,
                                s, e, c.kind, c.text.trim().to_string(), author).map(|comment| comment.id.clone());
                            match saved {
                                Ok(_) => {
                                    this.store.comments.last_mut().unwrap().remote_url = Some(url.clone());
                                    this.error = this.store.save().err().map(|e| format!("Posted to {url}, but couldn't save locally: {e:#}"));
                                }
                                Err(e) => this.error = Some(format!("Posted to {url}, but couldn't save locally: {e:#}")),
                            }
                            this.reload_comments();
                        }
                        Err(e) => {
                            this.sel = Some(c.sel.clone());
                            this.composer = Some(c);
                            this.error = Some(format!("{e:#}"));
                        }
                    }
                    this.rebuild(true);
                    cx.notify();
                }).ok();
            }).detach();
            return;
        }
        let author = human(&self.review.repo);
        let res = self
            .store
            .add(&self.review.repo, &self.review.range, &path, c.sel.side, s, e, c.kind, c.text.trim().to_string(), author)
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
        if let Some(input) = &mut self.pr_input {
            if input.loading { return; }
            match k.key.as_str() {
                "escape" => self.pr_input = None,
                "enter" => { self.start_pr(m.shift, cx); return; }
                "backspace" => { if m.platform { input.text.clear(); } else { input.text.pop(); } }
                "v" if m.platform => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|i| i.text()) { input.text.push_str(&text); }
                }
                _ => if let Some(text) = &k.key_char { if !m.platform && !m.control { input.text.push_str(text); } },
            }
            cx.notify();
            return;
        }
        if m.platform && k.key == "k" {
            return self.toggle_palette(cx);
        }
        if m.platform && k.key == "," {
            return self.toggle_settings(cx);
        }
        if self.settings_ui.is_some() {
            return self.settings_key(ev, cx);
        }
        if self.palette.is_some() {
            return self.palette_key(ev, cx);
        }
        if let Some(c) = &mut self.composer {
            if c.sending { return; }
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

    // ── settings ────────────────────────────────────────────────────────────

    pub fn open_settings(&mut self, cx: &mut Context<Self>) {
        self.palette = None;
        if self.settings_ui.is_none() {
            self.settings_ui = Some(SettingsState { draft: String::new(), editing_prompt: false, scroll: ScrollHandle::new() });
        }
        cx.notify();
    }

    pub fn close_settings(&mut self, cx: &mut Context<Self>) {
        self.settings_ui = None;
        cx.notify();
    }

    pub fn toggle_settings(&mut self, cx: &mut Context<Self>) {
        if self.settings_ui.is_some() {
            self.close_settings(cx);
        } else {
            self.open_settings(cx);
        }
    }

    /// Patterns or the show-ignored switch changed: save, then redo what's on screen.
    fn ignore_changed(&mut self, cx: &mut Context<Self>) {
        self.persist();
        self.refresh_commit_lines();
        self.apply_filter();
        cx.notify();
    }

    pub fn set_show_ignored(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.settings.show_ignored != show {
            self.settings.show_ignored = show;
            self.ignore_changed(cx);
        }
    }

    /// Add the pattern being typed in the settings screen.
    pub fn submit_ignore_draft(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = &mut self.settings_ui else { return };
        let draft = std::mem::take(&mut ui.draft);
        if self.settings.add_ignore(&draft) {
            self.ignore_changed(cx);
        } else {
            cx.notify();
        }
    }

    pub fn remove_ignore(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.settings.ignore.len() {
            self.settings.ignore.remove(ix);
            self.ignore_changed(cx);
        }
    }

    pub fn reset_ignore(&mut self, cx: &mut Context<Self>) {
        self.settings.ignore = Settings::default().ignore;
        self.ignore_changed(cx);
    }

    pub fn reset_tour_prompt(&mut self, cx: &mut Context<Self>) {
        self.settings.tour_prompt = revu_core::tour::DEFAULT_PROMPT.into();
        self.persist();
        cx.notify();
    }

    fn settings_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        let Some(ui) = &mut self.settings_ui else { return };
        if ui.editing_prompt {
            match k.key.as_str() {
                "escape" => ui.editing_prompt = false,
                "enter" => self.settings.tour_prompt.push('\n'),
                "backspace" if m.platform => self.settings.tour_prompt.clear(),
                "backspace" => { self.settings.tour_prompt.pop(); }
                "v" if m.platform => {
                    if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) { self.settings.tour_prompt.push_str(&t); }
                }
                _ => match &k.key_char {
                    Some(s) if !m.platform && !m.control => self.settings.tour_prompt.push_str(s),
                    _ => return,
                },
            }
            self.persist();
            return cx.notify();
        }
        match k.key.as_str() {
            // First Esc abandons what you were typing; the next closes the screen.
            "escape" if ui.draft.is_empty() => return self.close_settings(cx),
            "escape" => ui.draft.clear(),
            "enter" => return self.submit_ignore_draft(cx),
            "backspace" if m.platform => ui.draft.clear(),
            "backspace" if m.alt => {
                let trimmed = ui.draft.trim_end().len();
                ui.draft.truncate(ui.draft[..trimmed].rfind(' ').map_or(0, |i| i + 1));
            }
            "backspace" => {
                ui.draft.pop();
            }
            "v" if m.platform => {
                if let Some(t) = cx.read_from_clipboard().and_then(|i| i.text()) {
                    ui.draft.push_str(&t.replace('\n', " "));
                }
            }
            _ => match &k.key_char {
                Some(s) if !m.platform && !m.control && s.chars().all(|c| !c.is_control()) => ui.draft.push_str(s),
                _ => return,
            },
        }
        cx.notify();
    }

    // ── ⌘K palette ──────────────────────────────────────────────────────────

    pub fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(cx);
        } else {
            let sections = palette::search(self, "");
            self.settings_ui = None;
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
                Cmd::ThemeSystem => self.choose_theme(None, cx),
                Cmd::Theme(preset) => self.choose_theme(Some(preset), cx),
                Cmd::OpenSettings => self.open_settings(cx),
                Cmd::ShowIgnored => self.set_show_ignored(true, cx),
                Cmd::HideIgnored => self.set_show_ignored(false, cx),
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

    fn open(tmp: &tempfile::TempDir, cx: &mut TestAppContext, theme: theme::Preset) -> gpui::WindowHandle<ReviewApp> {
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let mut store = review.store().unwrap();
        let author = Author::Human { name: "Mason".into() };
        store
            .add(&review.repo, &review.range, "src/users.rs", Side::New, 1, 1, Kind::Confusion, "why a Vec<u32>?".into(), author)
            .unwrap();
        store.save().unwrap();
        let launch = Launch { theme: Some(theme), ..Launch::default() };
        cx.add_window(|window, cx| ReviewApp::new(review, store, launch, window, cx))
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

    /// The theme is process-global, so tests that open a window take turns.
    fn one_window_at_a_time() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[gpui::test]
    fn pr_input_and_comment_destination(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Dark);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        window.update(cx, |app, _, cx| app.open_pr_input(cx)).unwrap();
        cx.simulate_input("https://github.com/o/r/pull/1");
        window.update(cx, |app, _, _| assert_eq!(app.pr_input.as_ref().unwrap().text, "https://github.com/o/r/pull/1")).unwrap();
        cx.simulate_keystrokes("escape");
        window.update(cx, |app, _, cx| {
            assert!(app.pr_input.is_none());
            app.review.source = Some(revu_core::SourceControl::GitHub(revu_core::PullRequest {
                owner: "o".into(), repo: "r".into(), number: 1, title: "PR".into(),
                base_sha: app.review.range.base_sha.clone(), head_sha: app.review.range.head_sha.clone(),
            }));
            app.sel = Some(Sel { path: "src/users.rs".into(), side: Side::New, anchor: 1, head: 1 });
            app.start_composer(cx);
            assert!(app.composer.as_ref().unwrap().github);
            app.toggle_comment_destination(cx);
            assert!(!app.composer.as_ref().unwrap().github);
        }).unwrap();
        cx.simulate_input("Keep this local");
        cx.simulate_keystrokes("cmd-enter");
        window.update(cx, |app, _, cx| {
            assert!(app.composer.is_none());
            assert!(app.store.comments.last().unwrap().remote_url.is_none());
            app.sel = Some(Sel { path: "missing.rs".into(), side: Side::New, anchor: 1, head: 1 });
            app.start_composer(cx);
            app.composer.as_mut().unwrap().text = "Keep this draft".into();
            app.submit_composer(cx);
            assert_eq!(app.composer.as_ref().unwrap().text, "Keep this draft");
            assert!(app.error.as_ref().unwrap().contains("not in the PR diff"));
            assert!(!app.posting_comment);
        }).unwrap();
    }

    #[gpui::test]
    fn tour_end_to_end(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Dark);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        window.update(cx, |app, _, cx| {
            app.toggle_tour(cx);
            assert!(app.tour_open);
            assert!(app.tour.is_none());
            let mut tour = revu_core::Tour {
                title: "Users API".into(), body: "## How it works".into(), head_sha: String::new(), merge_base: String::new(),
                stops: vec![revu_core::TourStop {
                    title: "Return users".into(), body: "The list is now typed.".into(),
                    path: "src/users.rs".into(), side: Side::New, start_line: 2, end_line: 3,
                }],
            };
            tour.save(&app.review).unwrap();
            app.refresh_from_disk(cx);
            assert_eq!(app.tour.as_ref().unwrap().title, "Users API");
            app.settings.add_ignore("src/");
            app.ignore_changed(cx);
            assert!(app.hides("src/users.rs"));
            app.set_mode(ViewMode::Commit(app.review.range.head_sha.clone()), cx);
            app.tour_goto(1, cx);
            assert_eq!(app.mode, ViewMode::Branch);
            assert!(!app.hides("src/users.rs"));
            assert_eq!(app.sel.as_ref().unwrap().range(), (2, 3));
            assert_eq!(app.sel.as_ref().unwrap().path, "src/users.rs");
            app.set_layout(Layout::Split, cx);
            app.tour_goto(1, cx);
            assert_eq!(app.sel.as_ref().unwrap().range(), (2, 3));
            // Reimported tours replace the panel's content live and return to the overview.
            tour.title = "Updated tour".into();
            tour.save(&app.review).unwrap();
            app.refresh_from_disk(cx);
            assert_eq!(app.tour_page, 0);
            assert_eq!(app.tour.as_ref().unwrap().title, "Updated tour");
            git(tmp.path(), &["commit", "--allow-empty", "-qm", "advance head"]);
            app.refresh_from_disk(cx);
            assert!(app.tour_stale);
            app.sel = None;
            app.tour_goto(1, cx);
            assert!(app.sel.is_none(), "stale tour must not select current code");
            app.open_settings(cx);
            app.settings_ui.as_mut().unwrap().editing_prompt = true;
        }).unwrap();
        cx.simulate_keystrokes("cmd-backspace");
        cx.simulate_input("Explain the architecture");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("Include a diagram");
        window.update(cx, |app, _, cx| {
            assert_eq!(app.settings.tour_prompt, "Explain the architecture\nInclude a diagram");
            app.reset_tour_prompt(cx);
            assert_eq!(app.settings.tour_prompt, revu_core::tour::DEFAULT_PROMPT);
        }).unwrap();
    }

    #[gpui::test]
    fn palette_end_to_end(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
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

    /// main: notes/long.txt (100 lines) and a small readme.
    /// feat: one commit edits line 10 and adds notes/added.txt, a second edits line 60
    ///       (so long.txt gets two hunks with a gap between).
    fn long_fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let body = |edit: &[usize]| {
            (1..=100).map(|i| if edit.contains(&i) { format!("line {i} edited\n") } else { format!("line {i}\n") }).collect::<String>()
        };
        git(d, &["init", "-q", "-b", "main"]);
        write(d, "notes/long.txt", &body(&[]));
        write(d, "readme.txt", "hi\n");
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "base"]);
        git(d, &["checkout", "-qb", "feat"]);
        write(d, "notes/long.txt", &body(&[10]));
        write(d, "notes/added.txt", "a\nb\nc\n");
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "edit near the top"]);
        write(d, "notes/long.txt", &body(&[10, 60]));
        git(d, &["commit", "-qam", "edit in the middle"]);
        tmp
    }

    /// (hunk count, hidden lines, lines drawn for the file) for `path`.
    fn shape(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext, path: &str) -> (usize, u32, usize) {
        window
            .update(cx, |app, _, _| {
                let fi = app.files.iter().position(|f| f.path() == path).unwrap();
                let f = &app.files[fi];
                let drawn = f.hunks.iter().map(|h| h.lines.len()).sum();
                (f.hunks.len(), f.hidden_total(app.shared.info[fi].total), drawn)
            })
            .unwrap()
    }

    #[gpui::test]
    fn reveal_context_end_to_end(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = long_fixture();
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let store = review.store().unwrap();
        let launch = Launch { theme: Some(theme::Preset::Light), ..Launch::default() };
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, launch, window, cx));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let path = "notes/long.txt";
        let fi = window.update(cx, |app, _, _| app.files.iter().position(|f| f.path() == path).unwrap()).unwrap();
        let has_tail = |window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext| {
            window.update(cx, |app, _, _| app.shared.rows.iter().any(|r| matches!(r, Row::Tail(i) if *i == fi))).unwrap()
        };

        // `shape` is (hunks, hidden lines, lines drawn). As git gave it: edits at 10 and 60,
        // each drawn as 6 context + 1 removed + 1 added. The hunks cover 7..=13 and 57..=63
        // of the new file, so 6 lines hide above, 43 between and 37 below.
        assert_eq!(shape(&window, cx, path), (2, 6 + 43 + 37, 16));
        assert!(has_tail(&window, cx), "37 unseen lines after the last hunk get a bar of their own");

        // ↑ on the second hunk: 20 lines appear above it.
        window.update(cx, |app, _, cx| app.expand(fi, 1, Grow::Up, EXPAND_STEP, cx)).unwrap();
        assert_eq!(shape(&window, cx, path), (2, 6 + 23 + 37, 36));
        // ↓ on the first hunk's side of the same gap.
        window.update(cx, |app, _, cx| app.expand(fi, 1, Grow::Down, EXPAND_STEP, cx)).unwrap();
        assert_eq!(shape(&window, cx, path), (2, 6 + 3 + 37, 56));
        // Revealing the last 3 closes the gap and the two hunks become one.
        window.update(cx, |app, _, cx| app.expand(fi, 1, Grow::Up, u32::MAX, cx)).unwrap();
        assert_eq!(shape(&window, cx, path), (1, 6 + 37, 59));
        // Expanding the tail removes its bar.
        window.update(cx, |app, _, cx| app.expand(fi, 1, Grow::Down, u32::MAX, cx)).unwrap();
        assert!(!has_tail(&window, cx));

        // The header toggle finishes the job, then goes back to just the changes.
        // (The whole file is 100 lines on the new side, plus the 2 removed ones.)
        window.update(cx, |app, _, cx| app.toggle_full(fi, cx)).unwrap();
        assert_eq!(shape(&window, cx, path), (1, 0, 102));
        window.update(cx, |app, _, cx| app.toggle_full(fi, cx)).unwrap();
        assert_eq!(shape(&window, cx, path), (2, 6 + 43 + 37, 16), "back to exactly what git showed");
        assert!(has_tail(&window, cx));
        window.update(cx, |app, _, cx| app.toggle_full(fi, cx)).unwrap();
        assert_eq!(shape(&window, cx, path), (1, 0, 102), "one click from the changes-only view shows everything");

        // Revealed lines are real lines: you can comment on one. Folding the file
        // away from under that selection drops it instead of leaving it armed.
        window
            .update(cx, |app, _, cx| {
                app.click_line(path.into(), Side::New, 40, false, cx);
                assert!(app.sel.is_some() && app.shared.rows.iter().any(|r| matches!(r, Row::SelectBar)));
                app.click_line(path.into(), Side::New, 60, false, cx);
                app.toggle_full(fi, cx);
                assert!(app.sel.is_some(), "line 60 is still on screen after folding, so keep the selection");
                app.toggle_full(fi, cx);
                app.click_line(path.into(), Side::New, 40, false, cx);
                app.toggle_full(fi, cx);
                assert!(app.sel.is_none(), "line 40 folded away");
            })
            .unwrap();

        // With a comment being written, the lines under it must not move.
        window
            .update(cx, |app, _, cx| {
                app.toggle_full(fi, cx);
                app.click_line(path.into(), Side::New, 40, false, cx);
                app.start_composer(cx);
                app.toggle_full(fi, cx);
                assert!(app.composer.is_some(), "composer survives");
                assert_eq!(app.files[fi].hunks.len(), 1, "and the file stays unfolded under it");
                app.cancel_composer(cx);
                app.cancel_composer(cx);
            })
            .unwrap();

        // A file that is all new has nothing hidden, so its header has no toggle: clicking does nothing.
        window
            .update(cx, |app, _, cx| {
                let added = app.files.iter().position(|f| f.path() == "notes/added.txt").expect("the added file is in the diff");
                let before = app.files[added].clone();
                assert_eq!(before.hidden_total(app.shared.info[added].total), 0);
                app.toggle_full(added, cx);
                assert_eq!(app.files[added], before);
                assert!(!app.expanded.contains("notes/added.txt"), "a no-op click shouldn't mark it expanded");
            })
            .unwrap();

        // In a single-commit view the same works against that commit's version of the file.
        // Commit 2 only touched line 60, so its hunk is 57..=63 of a 100-line file.
        window
            .update(cx, |app, _, cx| {
                let second = app.review.provenance.commits[1].sha.clone();
                app.set_mode(ViewMode::Commit(second), cx);
                assert!(app.expanded.is_empty(), "revealed context belongs to the view it was revealed in");
            })
            .unwrap();
        assert_eq!(shape(&window, cx, path), (1, 56 + 37, 8));
        // Indices belong to the view: here long.txt is the commit's only file, not the second of two.
        let fi = window.update(cx, |app, _, _| app.files.iter().position(|f| f.path() == path).unwrap()).unwrap();
        window.update(cx, |app, _, cx| app.toggle_full(fi, cx)).unwrap();
        assert_eq!(shape(&window, cx, path), (1, 0, 101));
        window
            .update(cx, |app, _, _| {
                // The commit's own text: line 10 carries the first commit's edit, line 60 this commit's.
                let text = |n: u32| {
                    let l = app.files[fi].hunks[0].lines.iter().find(|l| l.new_lineno == Some(n)).unwrap();
                    (l.kind, l.text.clone())
                };
                assert_eq!(text(10), (revu_core::LineKind::Context, "line 10 edited".into()));
                assert_eq!(text(60), (revu_core::LineKind::Added, "line 60 edited".into()));
            })
            .unwrap();
    }

    /// main: Cargo.toml, Cargo.lock, src/lib.rs.
    /// feat: one commit edits all three (the lockfile by a lot), a second edits only src/lib.rs.
    fn lock_fixture() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let lock = |n: usize| (0..n).map(|i| format!("pkg-{i} = 1.{i}\n")).collect::<String>();
        git(d, &["init", "-q", "-b", "main"]);
        write(d, "Cargo.toml", "[package]\nname = \"a\"\n");
        write(d, "Cargo.lock", &lock(5));
        write(d, "src/lib.rs", "fn one() {}\n");
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "base"]);
        git(d, &["checkout", "-qb", "feat"]);
        write(d, "Cargo.toml", "[package]\nname = \"a\"\nversion = \"1\"\n");
        write(d, "Cargo.lock", &lock(25));
        write(d, "src/lib.rs", "fn one() {}\nfn two() {}\n");
        git(d, &["commit", "-qam", "add dependencies"]);
        write(d, "src/lib.rs", "fn one() {}\nfn two() {}\nfn three() {}\n");
        git(d, &["commit", "-qam", "more code"]);
        tmp
    }

    fn paths(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext) -> Vec<String> {
        window.update(cx, |app, _, _| app.files.iter().map(|f| f.path().to_string()).collect()).unwrap()
    }

    #[gpui::test]
    fn settings_end_to_end(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = lock_fixture();
        let cfg = tempfile::tempdir().unwrap();
        let settings_path = cfg.path().join("revu/settings.json");
        // A saved dark-purple theme, as an earlier run would have left it.
        Settings { theme: "dracula".into(), ..Settings::default() }.save(&settings_path).unwrap();
        let (settings, warning) = Settings::load(&settings_path);
        assert!(warning.is_none());

        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let mut store = review.store().unwrap();
        // A comment on the lockfile, which the default patterns hide.
        let author = Author::Human { name: "Mason".into() };
        store.add(&review.repo, &review.range, "Cargo.lock", Side::New, 3, 3, Kind::Question, "why this version?".into(), author).unwrap();
        store.save().unwrap();
        let launch = Launch { settings, settings_path: Some(settings_path.clone()), ..Launch::default() };
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, launch, window, cx));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(900.), px(600.)));
        cx.run_until_parked();
        let saved = || Settings::load(&settings_path).0;

        // The saved theme is what the app starts in, and starting doesn't rewrite the file.
        assert_eq!(theme::preset(), theme::Preset::Dracula);
        assert_eq!(saved().theme, "dracula");

        // Lockfiles are hidden everywhere: diff, header counts, commit chips, search.
        assert_eq!(paths(&window, cx), ["Cargo.toml", "src/lib.rs"]);
        let (ignored, open, hidden_comments, lines, found) = window
            .update(cx, |app, _, _| {
                let hits = palette::search(app, "/lock");
                (
                    app.ignored_count(),
                    app.open_count(),
                    app.hidden_open_comments(),
                    app.commit_lines.iter().map(|(_, n)| *n).collect::<Vec<_>>(),
                    hits.iter().flat_map(|s| &s.hits).map(|h| h.title.clone()).collect::<Vec<_>>(),
                )
            })
            .unwrap();
        assert_eq!((ignored, open, hidden_comments), (1, 0, 1), "a hidden file's comment isn't counted as visible, but is flagged");
        assert_eq!(lines, [1 + 1, 1], "commit 1 added a toml line and a lib line (not the lockfile's 20); commit 2 added a lib line");
        assert!(found.is_empty(), "search doesn't offer hidden files: {found:?}");

        // Show ignored: the file appears, tagged, with its lines counted, and the choice is saved.
        window.update(cx, |app, _, cx| app.set_show_ignored(true, cx)).unwrap();
        assert_eq!(paths(&window, cx), ["Cargo.lock", "Cargo.toml", "src/lib.rs"]);
        window
            .update(cx, |app, _, _| {
                assert!(app.shared.info[0].ignored && !app.shared.info[1].ignored);
                assert_eq!((app.open_count(), app.hidden_open_comments()), (1, 0));
                assert_eq!(app.commit_lines.iter().map(|(_, n)| *n).collect::<Vec<_>>(), [20 + 1 + 1, 1]);
                assert!(palette::search(app, "/lock").iter().flat_map(|s| &s.hits).any(|h| h.title == "Cargo.lock"));
            })
            .unwrap();
        assert!(saved().show_ignored);

        // In a single-commit view the same rules apply.
        window.update(cx, |app, _, cx| app.set_show_ignored(false, cx)).unwrap();
        window
            .update(cx, |app, _, cx| {
                let first = app.review.provenance.commits[0].sha.clone();
                app.set_mode(ViewMode::Commit(first), cx);
            })
            .unwrap();
        assert_eq!(paths(&window, cx), ["Cargo.toml", "src/lib.rs"]);
        window.update(cx, |app, _, cx| app.set_mode(ViewMode::Branch, cx)).unwrap();

        // The settings screen: ⌘, opens it, typing fills the pattern box, Enter adds it.
        cx.simulate_keystrokes("cmd-,");
        assert!(window.update(cx, |app, _, _| app.settings_ui.is_some()).unwrap(), "cmd-, opens settings");
        cx.simulate_input("*.toml");
        cx.simulate_keystrokes("enter");
        assert_eq!(paths(&window, cx), ["src/lib.rs"], "the new pattern takes effect at once");
        assert_eq!(saved().ignore.last().map(String::as_str), Some("*.toml"));
        window
            .update(cx, |app, _, _| {
                assert_eq!(app.matches_of("*.toml"), 1);
                assert_eq!(app.matches_of("*.lock"), 1);
                assert_eq!(app.matches_of("*.nothing"), 0);
                assert_eq!(app.settings_ui.as_ref().unwrap().draft, "", "the box empties once added");
            })
            .unwrap();

        // Duplicates and blanks are ignored; Esc first clears a half-typed pattern, then closes.
        cx.simulate_input("*.toml");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("   ");
        cx.simulate_keystrokes("enter");
        assert_eq!(saved().ignore.iter().filter(|p| *p == "*.toml").count(), 1);
        cx.simulate_input("half");
        cx.simulate_keystrokes("escape");
        assert!(window.update(cx, |app, _, _| app.settings_ui.as_ref().is_some_and(|u| u.draft.is_empty())).unwrap());
        cx.simulate_keystrokes("escape");
        assert!(window.update(cx, |app, _, _| app.settings_ui.is_none()).unwrap());

        // Removing a pattern brings its files back; reset restores the defaults.
        window
            .update(cx, |app, _, cx| {
                let ix = app.settings.ignore.iter().position(|p| p == "*.toml").unwrap();
                app.remove_ignore(ix, cx);
            })
            .unwrap();
        assert_eq!(paths(&window, cx), ["Cargo.toml", "src/lib.rs"]);
        window.update(cx, |app, _, cx| {
            app.settings.add_ignore("src/");
            app.reset_ignore(cx);
        })
        .unwrap();
        assert_eq!(saved().ignore, Settings::default().ignore);

        // Theme choices save; "match system" saves too; layout is remembered.
        window.update(cx, |app, _, cx| app.choose_theme(Some(theme::Preset::Nord), cx)).unwrap();
        assert_eq!((theme::preset(), saved().theme.as_str()), (theme::Preset::Nord, "nord"));
        window.update(cx, |app, _, cx| app.set_theme(theme::Mode::Dark, cx)).unwrap();
        assert_eq!(theme::preset(), theme::Preset::Nord, "choosing the side you're already on keeps your preset");
        window.update(cx, |app, _, cx| app.set_theme(theme::Mode::Light, cx)).unwrap();
        assert_eq!((theme::preset(), saved().theme.as_str()), (theme::Preset::Light, "light"));
        window.update(cx, |app, _, cx| app.choose_theme(None, cx)).unwrap();
        assert_eq!(saved().theme, "system");
        window.update(cx, |app, _, cx| app.set_layout(Layout::Split, cx)).unwrap();
        assert_eq!(saved().layout, revu_core::LayoutPref::Split);

        // A palette command picks a preset too.
        cx.simulate_keystrokes("cmd-k");
        cx.simulate_input("solarized light");
        cx.simulate_keystrokes("enter");
        assert_eq!((theme::preset(), saved().theme.as_str()), (theme::Preset::SolarizedLight, "solarized-light"));
    }

    /// Flags win for one run without being written down, and a bad settings file doesn't stop the app.
    #[gpui::test]
    fn flags_override_settings_without_saving_them(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = lock_fixture();
        let cfg = tempfile::tempdir().unwrap();
        let settings_path = cfg.path().join("settings.json");
        std::fs::write(&settings_path, r#"{ "theme": "nord", "layout": "split" }"#).unwrap();
        let (settings, warning) = Settings::load(&settings_path);
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let store = review.store().unwrap();
        let launch = Launch {
            settings,
            settings_path: Some(settings_path.clone()),
            settings_warning: warning,
            layout: Some(Layout::Unified),
            theme: Some(theme::Preset::Light),
            tour: false,
        };
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, launch, window, cx));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        window.update(cx, |app, _, _| assert_eq!(app.layout, Layout::Unified)).unwrap();
        assert_eq!(theme::preset(), theme::Preset::Light);
        assert_eq!(std::fs::read_to_string(&settings_path).unwrap(), r#"{ "theme": "nord", "layout": "split" }"#, "untouched");

        // An unknown theme id from a newer version quietly means "match system".
        let (bad, none) = (Settings { theme: "from-the-future".into(), ..Settings::default() }, None::<String>);
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let store = review.store().unwrap();
        let launch = Launch { settings: bad, settings_warning: none, ..Launch::default() };
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, launch, window, cx));
        window.update(cx, |app, _, _| assert!(app.follow_system)).unwrap();
    }
}
