//! Application state and behaviour. Drawing lives in `view.rs`.

use crate::edit::Caret;
use crate::{focus, fonts, funnel};
use crate::notes::{self, NoteId, Notes};
use crate::palette::{self, Cmd, Target};
use crate::{theme, view};
use gpui::{
    AnyElement, App, Context, FocusHandle, Hsla, KeyDownEvent, Keystroke, ListAlignment, ListOffset, ListState, Pixels, ScrollHandle, Window, list,
    prelude::*, px,
};
use revu_core::comments::Store;
use revu_core::review::human;
use revu_core::git::split_lines;
use revu_core::WorkTreeWatcher;
use revu_core::settings::{DEFAULT_FONT_SIZE, MAX_EXPLORER_WIDTH, MAX_FONT_SIZE, MIN_EXPLORER_WIDTH, MIN_FONT_SIZE, THEME_SYSTEM};
use revu_core::{
    Range as GitRange, Repo, AgentComment, CommitInfo, FileDiff, Grow, Kind, LayoutPref, LineSource, Location, Review, Settings, Side, SplitRow, Status,
    SyntaxSpan, syntax,
};
use std::cell::Cell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::ops::Range;
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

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

/// Base ref for "review the last commit", the same as `revu --base HEAD~1`.
pub const LAST_COMMIT: &str = "HEAD~1";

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
    /// Keep a view of pending changes current by watching the working tree.
    pub watch: bool,
}

/// How long the working tree must stay quiet before the diff is refreshed. A save, a formatter
/// pass or a `git checkout` is a burst of events, and one refresh should answer all of them.
const QUIET: Duration = Duration::from_millis(250);
/// ...but a tree that never goes quiet (a log file that isn't ignored) still refreshes this often.
const LONGEST_WAIT: Duration = Duration::from_secs(2);
/// Prefix of the status-bar message when a refresh fails, so the next success can clear it.
const REFRESH_FAILED: &str = "Couldn't refresh the diff";

/// The open settings screen.
pub struct SettingsState {
    /// The ignore pattern being typed.
    pub draft: String,
    pub draft_caret: Caret,
    /// Which of `settings.tours` the prompt box edits.
    pub tour: usize,
    /// The name of a tour being added.
    pub tour_draft: String,
    pub tour_caret: Caret,
    /// The caret in the prompt of the tour being edited.
    pub prompt_caret: Caret,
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

/// The keyboard cursor: one line on one side of the diff. ↑ / ↓ move it, and ⌘↵ comments on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub path: String,
    pub side: Side,
    pub no: u32,
}

#[derive(Clone)]
pub struct Composer {
    /// The comment text area. Typing lands in the composer whenever this or the page itself has focus.
    pub focus: FocusHandle,
    pub sel: Sel,
    pub text: String,
    pub caret: Caret,
    pub kind: Kind,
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
    /// A cell of the tour, written above the code it explains.
    Note(NoteId),
}

/// Everything rows need to draw, rebuilt only when the data changes
/// (not on every click or hover).
/// Token spans per (file path, side); a missing entry means "draw plain".
pub type SyntaxMap = HashMap<(String, Side), Rc<Vec<Vec<SyntaxSpan>>>>;

/// What a file's header and gap bars need to know beyond its diff.
#[derive(Clone, Copy, Default)]
pub struct FileInfo {
    /// Lines in the file at head (0 when its text isn't available: nothing can be revealed).
    pub total: u32,
    /// The reviewer has revealed some of its context.
    pub expanded: bool,
    /// Matches an ignore pattern (so it's only on screen because ignored files are being shown).
    pub ignored: bool,
    /// Marked as reviewed: only its header is drawn.
    pub reviewed: bool,
}

/// Rows left above a change jumped to with Shift-⌘↓, so you see what leads into it.
const CHANGE_LEAD: usize = 3;
/// The least the diff keeps when the explorer is dragged wide.
const MIN_DIFF_WIDTH: f32 = 360.;

/// How much of a file the diff is showing right now, for shading its row in the file tree.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Visibility {
    Hidden,
    /// Some of it is on screen, cut off at the top or bottom.
    Partial,
    /// All of it is on screen.
    Full,
}

/// Keyboard scrolling of the diff.
enum Scroll {
    /// A page; `true` goes back up.
    Page(bool),
    Top,
    Bottom,
}

/// How many hidden lines one click on an expand arrow reveals.
pub const EXPAND_STEP: u32 = 20;

pub struct Shared {
    /// One `Rc` per file, so a rebuild reuses the files that didn't change instead of copying
    /// every line of a big diff again.
    pub files: Vec<Rc<FileDiff>>,
    /// The row each file's header is on, with the file's index, in order.
    pub file_starts: Vec<(usize, usize)>,
    /// Lines added and removed across every file. Counting them walks the whole diff, so it's
    /// done once per rebuild and not once per frame.
    pub totals: (usize, usize),
    pub info: Vec<FileInfo>,
    pub syntax: Rc<SyntaxMap>,
    /// A comment to draw attention to after jumping to it.
    pub flash: Option<String>,
    pub rows: Vec<Row>,
    pub origins: HashMap<String, Rc<Vec<LineSource>>>,
    pub comments: Vec<AgentComment>,
    pub colors: HashMap<String, Hsla>,
    pub commits: HashMap<String, CommitInfo>,
    pub mode: ViewMode,
    pub search: HashMap<(usize, usize, usize), Vec<Range<usize>>>,
    pub font: gpui::Font,
    pub font_size: f32,
    /// The tour being read in the diff, if it's open.
    pub notes: Option<Rc<Notes>>,
    /// The row of each cell, in order, so the one being read can be found without a scan.
    pub note_rows: Vec<(usize, NoteId)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffHit {
    pub file: usize,
    pub hunk: usize,
    pub line: usize,
    pub range: Range<usize>,
}

/// More matches than this aren't kept. A query like `e` hits nearly every line, and a diff of
/// hundreds of thousands of lines would otherwise hold (and draw) a row for each of them. The
/// panel says "N+ matches" so it's clear the query needs narrowing.
pub const MAX_HITS: usize = 5000;
/// Matches drawn in the panel at once; the rest are a page away.
pub const HIT_PAGE: usize = 200;

pub struct DiffSearch {
    /// What `hits` was last computed for, so a rebuild that changes neither doesn't search again.
    computed: Option<(String, bool)>,
    pub query: String,
    pub caret: Caret,
    pub regex: bool,
    pub hits: Vec<DiffHit>,
    pub error: Option<String>,
    pub selected: usize,
    pub visited: bool,
    pub scroll: ScrollHandle,
}

fn find_diff_hits(files: &[FileDiff], query: &str, regex_mode: bool) -> Result<Vec<DiffHit>, String> {
    if query.is_empty() { return Ok(Vec::new()); }
    let pattern = if regex_mode { query.to_string() } else { regex::escape(query) };
    let re = regex::RegexBuilder::new(&pattern).case_insensitive(!regex_mode).build().map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    for (file, f) in files.iter().enumerate() {
        for (hunk, h) in f.hunks.iter().enumerate() {
            for (line, l) in h.lines.iter().enumerate() {
                for m in re.find_iter(&l.text).filter(|m| !m.is_empty()) {
                    hits.push(DiffHit { file, hunk, line, range: m.range() });
                    if hits.len() >= MAX_HITS {
                        return Ok(hits);
                    }
                }
            }
        }
    }
    Ok(hits)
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
    pub caret: Caret,
    /// Index into the flattened hits across all sections.
    pub selected: usize,
    pub sections: Vec<palette::Section>,
    pub scroll: ScrollHandle,
}

pub struct ReviewApp {
    pub compare_open: bool,
    pub review: Review,
    pub store: Store,
    /// Files the reviewer has marked as reviewed. They fold down to their header.
    pub reviewed: revu_core::Reviewed,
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
    /// Font families on this machine, read once at startup.
    pub installed_fonts: Vec<String>,
    pub settings_ui: Option<SettingsState>,
    pub tour: Option<Rc<revu_core::Tour>>,
    /// Which configured tour the panel shows.
    pub tour_name: String,
    /// Configured tours with one saved for this review, so the switcher can mark them.
    pub tours_saved: HashSet<String>,
    pub tour_error: Option<String>,
    /// The Tour tab is selected: the tour's cells are part of the diff.
    pub tour_open: bool,
    pub tour_stale: bool,
    pub tour_content: Rc<Vec<crate::tour::Markdown>>,
    /// Scrolls the tour's outline in the left panel.
    pub tour_scroll: ScrollHandle,
    /// The tour text selected by dragging across it, and the text it was drawn from.
    pub tour_sel: Option<crate::tour::Selection>,
    pub tour_runs: crate::tour::Runs,
    tour_dragging: bool,
    /// `files` as git produced them, before any context was revealed.
    base_files: Vec<FileDiff>,
    /// Head-side lines of each file in view (keyed by path), so hidden context can be shown.
    text: HashMap<String, Rc<Vec<String>>>,
    /// Paths whose context the reviewer has revealed.
    expanded: HashSet<String>,
    origins: HashMap<String, Rc<Vec<LineSource>>>,
    syntax: Rc<SyntaxMap>,
    /// Files whose blame, syntax and text have all arrived. Only these can be carried over to
    /// a refreshed review, because a file still loading has nothing to carry.
    /// Files whose colors and text are in memory right now (only those near the viewport).
    read_done: HashSet<String>,
    /// Files being read right now, so a scroll doesn't ask for them twice.
    reading: HashSet<String>,
    blamed: HashSet<String>,
    /// Lines each file has at head. Kept for every file even when its text isn't.
    totals: HashMap<String, u32>,
    load_ctx: Option<LoadCtx>,
    /// Where the background threads of the current load send what they find.
    load_tx: Option<async_channel::Sender<Loaded>>,
    /// Files still waiting to be blamed; the ones nearest the viewport are moved to the front.
    blame_queue: Option<Arc<Mutex<VecDeque<LoadJob>>>>,
    /// The file at the top of the diff when the window of read files was last chosen.
    window_top: Option<usize>,
    /// Bumped whenever the files to load change, so the threads of an earlier load stop and
    /// anything they still send is ignored.
    load_gen: Arc<AtomicU64>,
    /// How many files the background load has finished, and how many it was asked to do.
    pub loading: Option<(usize, usize)>,
    /// The commit chips' line counts need every file's blame and weren't computed for this view.
    commit_lines_stale: bool,
    comments: Vec<AgentComment>,
    pub colors: HashMap<String, Hsla>,
    pub commit_lines: Vec<(CommitInfo, usize)>,
    pub sel: Option<Sel>,
    pub cursor: Option<Cursor>,
    pub composer: Option<Composer>,
    pub hover: Option<String>,
    pub shared: Rc<Shared>,
    pub list: ListState,
    pub focus: FocusHandle,
    pub error: Option<String>,
    /// Sidebar directories the user has folded. Empty = everything expanded (the default).
    pub collapsed: HashSet<String>,
    /// The left panel (file explorer, or the tour while that tab is open) is showing. ⌘/ toggles it.
    pub explorer_open: bool,
    /// The explorer's edge is being dragged.
    pub resizing_explorer: bool,
    /// The explorer lists files flat (full paths, no directories) instead of as a tree.
    pub flat_files: bool,
    /// True until the user picks a theme; then the OS appearance stops overriding them.
    pub follow_system: bool,
    /// What macOS currently asks for, so "match system" works without a window handle.
    system_mode: theme::Mode,
    pub palette: Option<PaletteState>,
    pub diff_search: Option<DiffSearch>,
    flash: Option<String>,
    /// What to call the head in the header: the branch name, not the literal `HEAD`.
    pub head_label: String,
    /// The nearest parent branch, if any. Finding it takes a handful of `git` processes, so it's
    /// worked out when a review loads, never while rendering: render runs on every frame, and
    /// asking git there spawned hundreds of processes a second while scrolling.
    pub parent_base: Option<String>,
    /// Where typing goes in each dialog. Each is a real focus target, so Tab can reach it and
    /// the app can tell a text area from a button by what has focus.
    pub palette_field: FocusHandle,
    pub diff_search_field: FocusHandle,
    pub prompt_field: FocusHandle,
    pub tour_name_field: FocusHandle,
    pub draft_field: FocusHandle,
    /// Focus to take at the next frame. Opening a dialog asks for this; the window isn't at hand there.
    pending_focus: Option<FocusHandle>,
    /// Focus last moved by keyboard, so the focus ring shows (a mouse click hides it).
    keyboard_nav: bool,
    /// Scroll the focused control into view at the next frame (set by Tab).
    reveal_next: bool,
    /// Tab ran off the end of the drawn part of the diff list and is waiting for the next page.
    list_claim: Option<Rc<focus::Claim>>,
    pub sidebar_scroll: ScrollHandle,
    pub strip_scroll: ScrollHandle,
    /// How far each half of the diff is scrolled sideways: `[left, right]` in a split layout,
    /// `[all, _]` in a unified one. Lines are clipped, not wrapped, so this is how you reach the rest.
    pub hscroll: [Pixels; 2],
    /// Width of the diff list as last drawn (a canvas inside it reports this each frame).
    pub diff_width: Rc<Cell<Pixels>>,
    /// Frames drawn while the diff's top row wasn't laid out yet (after a jump), so the file
    /// tree's shading is redrawn once the list has measured it.
    pub shade_retries: Cell<u8>,
    /// Columns in the longest line of the diff, tabs expanded.
    max_cols: usize,
    /// Keeps the working-tree watcher alive; dropping it stops the events.
    watcher: Option<WorkTreeWatcher>,
    /// A refreshed review that arrived while a comment was being written. Swapping the diff
    /// under the composer would anchor the comment to lines the reviewer never saw, so it waits.
    pending_review: Option<Review>,
}

/// Everything the periodic poll reads from disk, and what it needs to know to read it.
struct DiskPoll {
    repo: Repo,
    range: GitRange,
    tour_names: Vec<String>,
    tour_name: String,
}

struct DiskFound {
    store: anyhow::Result<Store>,
    tour: TourDisk,
}

impl DiskPoll {
    fn read(self) -> DiskFound {
        DiskFound {
            store: Store::open(&self.repo, &self.range),
            tour: read_tour_disk(&self.repo, &self.range, &self.tour_names, &self.tour_name),
        }
    }
}

/// The saved tours and the one on screen, as the files hold them.
struct TourDisk {
    name: String,
    /// Configured tours with one saved for this review.
    saved: HashSet<String>,
    /// The tour, and whether it was written for a different revision than the one on screen.
    loaded: Result<(Option<revu_core::Tour>, bool), String>,
}

fn read_tour_disk(repo: &Repo, range: &GitRange, names: &[String], name: &str) -> TourDisk {
    let saved = names
        .iter()
        .filter(|n| revu_core::Tour::path(repo, range, n).is_ok_and(|p| p.exists()))
        .cloned()
        .collect();
    let loaded = revu_core::Tour::load(repo, range, name)
        .map(|tour| {
            let stale = tour.as_ref().is_some_and(|t| {
                t.is_stale(range)
                    || repo
                        .resolve_range(Some(&range.base_ref), Some(&range.head_ref))
                        .map_or(true, |r| t.is_stale(&r))
            });
            (tour, stale)
        })
        .map_err(|e| format!("Couldn't load tour: {e:#}"));
    TourDisk { name: name.to_string(), saved, loaded }
}

/// How long the first finished file waits for the others before the view is redrawn.
const LOAD_BATCH: Duration = Duration::from_millis(120);

/// One file for the background load to read.
struct LoadJob {
    path: String,
    old_path: Option<String>,
    new_path: Option<String>,
}

/// What every job of a load shares.
#[derive(Clone)]
struct LoadCtx {
    repo: Repo,
    range: GitRange,
    old_rev: String,
    new_rev: String,
}

/// What the background threads send back. Only the cheap part is done for every file up front;
/// syntax and text are read for the files near the viewport, and blame (the slow part) works
/// outward from it.
enum Loaded {
    /// How many lines the file has at head. That decides whether it has a "more lines" bar, so
    /// every file needs it, but nothing else.
    Total { path: String, total: u32 },
    /// Token colors for each version, and the head-side text.
    Read { path: String, total: Option<u32>, syntax: Vec<(Side, Vec<Vec<SyntaxSpan>>)>, text: Option<Vec<String>> },
    Blame { path: String, origins: Option<Vec<LineSource>> },
}

/// Head-side text of a file.
fn head_text(ctx: &LoadCtx, job: &LoadJob) -> Option<String> {
    ctx.repo.git(["show", &format!("{}:{}", ctx.new_rev, job.new_path.as_ref()?)]).ok()
}

fn count_file(ctx: &LoadCtx, job: &LoadJob) -> Loaded {
    let total = head_text(ctx, job).map_or(0, |t| split_lines(&t).len() as u32);
    Loaded::Total { path: job.path.clone(), total }
}

/// Each version is parsed whole so diff lines can be colored from the context of their file; the
/// head side is also kept as text, which is what "show more lines" reveals.
fn read_file(ctx: &LoadCtx, job: &LoadJob) -> Loaded {
    let (mut spans, mut text, mut total) = (Vec::new(), None, None);
    for (side, rev, path) in [(Side::Old, &ctx.old_rev, &job.old_path), (Side::New, &ctx.new_rev, &job.new_path)] {
        let Some(path) = path else { continue };
        // The old side only matters for coloring, so skip reading what we can't color.
        if side == Side::Old && !syntax::supports(path) {
            continue;
        }
        let Ok(src) = ctx.repo.git(["show", &format!("{rev}:{path}")]) else { continue };
        if let Some(found) = syntax::highlight(path, &src) {
            spans.push((side, found));
        }
        if side == Side::New {
            let lines = split_lines(&src);
            total = Some(lines.len() as u32);
            text = Some(lines);
        }
    }
    Loaded::Read { path: job.path.clone(), total, syntax: spans, text }
}

fn blame_file(ctx: &LoadCtx, job: &LoadJob) -> Loaded {
    let origins = job.new_path.is_some().then(|| revu_core::review::origins_in(&ctx.repo, &ctx.range, &job.path).ok()).flatten();
    Loaded::Blame { path: job.path.clone(), origins }
}

/// Files kept read (colored, with their text) on each side of the one at the top of the diff.
const READ_AHEAD: usize = 10;
/// How long the viewport must rest on a file before the files around it are fetched.
const WINDOW_POLL: Duration = Duration::from_millis(150);

impl ReviewApp {
    pub fn new(review: Review, store: Store, launch: Launch, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let Launch { settings, settings_path, settings_warning, layout, theme: theme_flag, tour: tour_open, watch } = launch;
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
        let installed_fonts = cx.text_system().all_font_names();
        let settings_warning = settings_warning.or_else(|| {
            (settings.font_family != theme::MONO && !fonts::available(&installed_fonts, &settings.font_family))
                .then(|| format!("font {:?} isn't installed; using {}", settings.font_family, theme::MONO))
        });
        let focus = cx.focus_handle();
        window.focus(&focus);
        let palette_field = cx.focus_handle();
        let diff_search_field = cx.focus_handle().tab_stop(true);
        let prompt_field = cx.focus_handle().tab_stop(true);
        let tour_name_field = cx.focus_handle().tab_stop(true);
        let draft_field = cx.focus_handle().tab_stop(true);
        // Closing a dialog (or anything else that removes the focused control) leaves nothing
        // focused, and a window with no focus delivers no keys to us. Take it back.
        cx.on_focus_lost(window, |this, window, cx| {
            window.focus(&this.focus);
            cx.notify();
        })
        .detach();
        let view_files = review.files.clone();
        let head_label = if review.range.head_ref == "WORKTREE" {
            "Pending changes".into()
        } else if review.range.head_ref == "HEAD" {
            review.repo.current_branch().unwrap_or_else(|| review.range.head_sha[..7].to_string())
        } else {
            review.range.head_ref.clone()
        };
        let parent_base = review.repo.parent_base().ok().flatten();
        let compare_open = review.files.is_empty();
        let (reviewed, reviewed_error) = match revu_core::Reviewed::open(&review.repo, &review.range) {
            Ok(r) => (r, None),
            Err(e) => (revu_core::Reviewed::default(), Some(format!("couldn't read reviewed files: {e:#}"))),
        };
        let mut app = Self {
            compare_open,
            review,
            store,
            reviewed,
            mode: ViewMode::Branch,
            layout,
            files: Vec::new(),
            view_files,
            ignored: HashSet::new(),
            settings,
            settings_path,
            installed_fonts,
            settings_ui: None,
            tour: None,
            tour_name: revu_core::tour::DEFAULT_TOUR.into(),
            tours_saved: HashSet::new(),
            tour_error: None,
            tour_open,
            tour_stale: false,
            tour_content: Rc::new(Vec::new()),
            tour_sel: None,
            tour_runs: crate::tour::Runs::default(),
            tour_dragging: false,
            tour_scroll: ScrollHandle::new(),
            base_files: Vec::new(),
            text: HashMap::new(),
            expanded: HashSet::new(),
            origins: HashMap::new(),
            syntax: Rc::new(HashMap::new()),
            read_done: HashSet::new(),
            reading: HashSet::new(),
            blamed: HashSet::new(),
            totals: HashMap::new(),
            load_ctx: None,
            load_tx: None,
            blame_queue: None,
            window_top: None,
            load_gen: Arc::new(AtomicU64::new(0)),
            loading: None,
            commit_lines_stale: false,
            comments: Vec::new(),
            colors,
            commit_lines: Vec::new(),
            sel: None,
            cursor: None,
            composer: None,
            hover: None,
            shared: Rc::new(Shared {
                files: Vec::new(),
                file_starts: Vec::new(),
                totals: (0, 0),
                info: Vec::new(),
                syntax: Rc::new(HashMap::new()),
                flash: None,
                rows: Vec::new(),
                origins: HashMap::new(),
                comments: Vec::new(),
                colors: HashMap::new(),
                commits: HashMap::new(),
                mode: ViewMode::Branch,
                search: HashMap::new(),
                font: gpui::font(theme::MONO),
                font_size: DEFAULT_FONT_SIZE,
                notes: None,
                note_rows: Vec::new(),
            }),
            list: ListState::new(0, ListAlignment::Top, px(600.)),
            focus,
            error: settings_warning,
            follow_system,
            system_mode,
            palette: None,
            diff_search: None,
            flash: None,
            collapsed: HashSet::new(),
            flat_files: false,
            explorer_open: true,
            resizing_explorer: false,
            head_label,
            parent_base,
            watcher: None,
            pending_review: None,
            palette_field,
            diff_search_field,
            prompt_field,
            tour_name_field,
            draft_field,
            pending_focus: None,
            keyboard_nav: false,
            reveal_next: false,
            list_claim: None,
            sidebar_scroll: ScrollHandle::new(),
            strip_scroll: ScrollHandle::new(),
            hscroll: [px(0.); 2],
            diff_width: Rc::new(Cell::new(px(0.))),
            shade_retries: Cell::new(0),
            max_cols: 0,
        };
        if let Some(e) = reviewed_error {
            app.error = Some(e);
        }
        app.reload_comments();
        app.reload_tour();
        // Open on a tour that exists: the overview if there is one, else the first that is.
        if app.tour.is_none()
            && let Some(name) = app.settings.tours.iter().map(|t| &t.name).find(|n| app.tours_saved.contains(*n)).cloned()
        {
            app.tour_name = name;
            app.reload_tour();
        }
        app.apply_filter(cx);

        cx.observe_window_appearance(window, |this, window, cx| {
            this.system_mode = theme::Mode::from_appearance(window.appearance());
            if this.follow_system {
                this.apply_preset(this.system_mode.preset(), cx);
            }
        })
        .detach();

        // The agent may reply from a terminal while the window is open; poll the
        // comment file so its answers appear without a restart.
        // Reading them means running `git` a handful of times, which on a big repository is a
        // visible hitch if the UI thread does it, so a background thread does and the view only
        // applies the answer.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(2)).await;
                let Ok(job) = this.update(cx, |t, _| t.disk_poll()) else { break };
                let found = cx.background_executor().spawn(async move { job.read() }).await;
                if this.update(cx, |t, cx| t.refresh_from_disk(found, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        if watch {
            app.watch_worktree(cx);
        }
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
    fn apply_filter(&mut self, cx: &mut Context<Self>) {
        let was_at = self.cursor.take();
        self.filter_view();
        self.expanded.clear();
        self.sel = None;
        self.composer = None;
        self.hover = None; // it described a line in the previous view
        self.start_loading(&HashSet::new(), cx);
        self.rebuild(false);
        self.list.scroll_to(ListOffset::default());
        self.restore_cursor(was_at);
    }

    /// After the files on screen change (another comparison, one commit, new ignore patterns),
    /// put the cursor back on the code it was on and scroll there, instead of starting over at
    /// the top. The same file at the nearest line stands in when the exact line isn't in the new
    /// view; a file that isn't there at all leaves the view at the top.
    fn restore_cursor(&mut self, was: Option<Cursor>) {
        let Some(was) = was else { return };
        let best = self
            .cursor_stops()
            .into_iter()
            .flat_map(|(row, old, new)| [old, new].into_iter().flatten().map(move |c| (row, c)))
            .filter(|(_, c)| c.path == was.path)
            .min_by_key(|(_, c)| (c.side != was.side, c.no.abs_diff(was.no)));
        if let Some((row, cursor)) = best {
            self.cursor = Some(cursor);
            self.list.scroll_to(ListOffset { item_ix: row.saturating_sub(CHANGE_LEAD), offset_in_item: px(0.) });
        }
    }

    /// Move the cursor to the first line at or below `row` (and above `until`), staying on the
    /// side it's on when that row has it. Jumps that scroll somewhere call this so the cursor
    /// lands where the view did; without it ↑ / ↓ would have to find their way back.
    fn cursor_to_row(&mut self, row: usize, until: usize) {
        let side = self.cursor.as_ref().map_or(Side::New, |c| c.side);
        let stop = self.cursor_stops().into_iter().find(|(r, ..)| *r >= row);
        if let Some((r, old, new)) = stop
            && r < until
        {
            self.cursor = if side == Side::Old { old.clone().or(new.clone()) } else { new.or(old) };
        }
    }

    /// `files` (and the untouched `base_files` copy) from `view_files`, minus what the ignore
    /// patterns hide.
    fn filter_view(&mut self) {
        let settings = &self.settings;
        self.ignored = self.view_files.iter().filter(|f| settings.is_ignored(f.path())).map(|f| f.path().to_string()).collect();
        let show = settings.show_ignored;
        self.files = self.view_files.iter().filter(|f| show || !self.ignored.contains(f.path())).cloned().collect();
        self.base_files = self.files.clone();
    }

    /// Lines each branch commit contributed, not counting files that are hidden. It reads the
    /// blame the background load already did, so it waits for every file's.
    fn refresh_commit_lines(&mut self) {
        // Pending changes have no commits to tally, and blaming every file to find that out is slow.
        if self.review.provenance.commits.is_empty() {
            self.commit_lines.clear();
            self.commit_lines_stale = false;
            return;
        }
        // Another view keeps no blame. Come back to the branch and it's worked out then.
        if self.mode != ViewMode::Branch {
            self.commit_lines_stale = true;
            return;
        }
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for f in self.files.iter().filter(|f| !f.binary && f.new_path.is_some()) {
            let Some(origins) = self.origins.get(f.path()) else { continue };
            for l in f.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == revu_core::LineKind::Added) {
                if let Some(LineSource::Branch { sha }) = l.new_lineno.and_then(|n| origins.get(n as usize - 1)) {
                    *counts.entry(sha.as_str()).or_default() += 1;
                }
            }
        }
        self.commit_lines = self
            .review
            .provenance
            .commits
            .iter()
            .map(|c| (c.clone(), counts.get(c.sha.as_str()).copied().unwrap_or(0)))
            .collect();
        self.commit_lines_stale = false;
    }

    /// Blame, color and read every file in view, except those in `reuse` whose earlier answer
    /// still holds. Blame in particular can take seconds a file on a big diff, so this never
    /// waits for it: the files go to a few background threads, in the order they're shown, and
    /// each answer is folded in as it arrives (see [`Self::apply_loaded`]). Until then a file
    /// draws without its provenance bar and colors, and can't reveal more context.
    fn start_loading(&mut self, reuse: &HashSet<String>, cx: &mut Context<Self>) {
        let (old_rev, new_rev) = match &self.mode {
            ViewMode::Branch => (self.review.range.merge_base.clone(), self.review.range.head_sha.clone()),
            ViewMode::Commit(sha) => (format!("{sha}^1"), sha.clone()),
        };
        let blame = self.mode == ViewMode::Branch;
        let generation = self.load_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let mut origins = HashMap::new();
        let mut syntax = SyntaxMap::new();
        let mut text = HashMap::new();
        let mut totals = HashMap::new();
        let (mut read_done, mut blamed) = (HashSet::new(), HashSet::new());
        let (mut counts, mut blames) = (Vec::new(), VecDeque::new());
        for f in self.files.iter().filter(|f| !f.binary) {
            let path = f.path();
            let job = || LoadJob { path: path.to_string(), old_path: f.old_path.clone(), new_path: f.new_path.clone() };
            let keep = reuse.contains(path);
            if keep && let Some(&t) = self.totals.get(path) {
                totals.insert(path.to_string(), t);
            } else {
                counts.push(job());
            }
            if keep && self.read_done.contains(path) {
                for side in [Side::Old, Side::New] {
                    let key = (path.to_string(), side);
                    if let Some(spans) = self.syntax.get(&key) {
                        syntax.insert(key, spans.clone());
                    }
                }
                if let Some(lines) = self.text.get(path) {
                    text.insert(path.to_string(), lines.clone());
                }
                read_done.insert(path.to_string());
            }
            if !blame || f.new_path.is_none() {
                continue;
            }
            if keep && self.blamed.contains(path) {
                if let Some(o) = self.origins.get(path) {
                    origins.insert(path.to_string(), o.clone());
                }
                blamed.insert(path.to_string());
            } else {
                blames.push_back(job());
            }
        }
        (self.origins, self.syntax, self.text, self.totals) = (origins, Rc::new(syntax), text, totals);
        (self.read_done, self.blamed) = (read_done, blamed);
        (self.reading, self.window_top, self.load_tx, self.blame_queue) = (HashSet::new(), None, None, None);
        self.loading = None;
        let total = counts.len() + blames.len();
        let ctx = LoadCtx { repo: self.review.repo.clone(), range: self.review.range.clone(), old_rev, new_rev };
        // Tests drive the view on a simulated clock that knows nothing about OS threads, so they
        // read everything at once.
        if cfg!(test) {
            let mut batch: Vec<Loaded> = Vec::new();
            for f in self.files.iter().filter(|f| !f.binary && !self.read_done.contains(f.path())) {
                batch.push(read_file(&ctx, &LoadJob { path: f.path().to_string(), old_path: f.old_path.clone(), new_path: f.new_path.clone() }));
            }
            batch.extend(blames.iter().map(|j| blame_file(&ctx, j)));
            let total = batch.len();
            self.loading = Some((0, total));
            if total == 0 {
                self.finish_loading();
            } else {
                self.apply_loaded(batch, generation, total, cx);
            }
            return;
        }
        self.load_ctx = Some(ctx.clone());
        if total == 0 {
            self.finish_loading();
        } else {
            self.loading = Some((0, total));
        }
        let (tx, rx) = async_channel::unbounded();
        self.load_tx = Some(tx.clone());
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        // Counting lines is quick and wants to finish first, so it gets most of the machine.
        // Blame is the slow part (`-C` compares every line with the other changed files), and a
        // few threads of it are enough: more would only starve the window of CPU.
        let counts = Arc::new(counts);
        let next = Arc::new(AtomicUsize::new(0));
        for _ in 0..cores.saturating_sub(1).clamp(2, 8).min(counts.len()) {
            let (counts, next, tx, ctx, current) = (counts.clone(), next.clone(), tx.clone(), ctx.clone(), self.load_gen.clone());
            std::thread::spawn(move || {
                // A newer load took over: the rest of this one is wasted work.
                while current.load(Ordering::SeqCst) == generation {
                    let Some(job) = counts.get(next.fetch_add(1, Ordering::SeqCst)) else { break };
                    if tx.send_blocking(count_file(&ctx, job)).is_err() {
                        break;
                    }
                }
            });
        }
        let queue = Arc::new(Mutex::new(blames));
        for _ in 0..(cores / 3).clamp(1, 3).min(total.saturating_sub(counts.len())) {
            let (queue, tx, ctx, current) = (queue.clone(), tx.clone(), ctx.clone(), self.load_gen.clone());
            std::thread::spawn(move || {
                while current.load(Ordering::SeqCst) == generation {
                    let Some(job) = queue.lock().ok().and_then(|mut q| q.pop_front()) else { break };
                    if tx.send_blocking(blame_file(&ctx, &job)).is_err() {
                        break;
                    }
                }
            });
        }
        self.blame_queue = Some(queue);
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                // Several files usually land together; one rebuild answers them all.
                cx.background_executor().timer(LOAD_BATCH).await;
                let mut batch = vec![first];
                while let Ok(more) = rx.try_recv() {
                    batch.push(more);
                }
                if this.update(cx, |this, cx| this.apply_loaded(batch, generation, total, cx)).is_err() {
                    break;
                }
            }
        })
        .detach();
        // The files around the viewport follow it as it moves.
        cx.spawn(async move |this, cx| {
            loop {
                if this.update(cx, |this, cx| this.follow_viewport(generation, cx)).ok() != Some(true) {
                    break;
                }
                cx.background_executor().timer(WINDOW_POLL).await;
            }
        })
        .detach();
    }

    /// Keep colors and text for the files near the top of the diff and drop them for the rest,
    /// and blame the files nearest the viewport first. A diff can run to hundreds of thousands of
    /// lines, and only a screenful is ever drawn, so holding every file's parse tree and text
    /// costs gigabytes for nothing. `false` once a newer load has replaced this one.
    fn follow_viewport(&mut self, generation: u64, cx: &mut Context<Self>) -> bool {
        if generation != self.load_gen.load(Ordering::SeqCst) {
            return false;
        }
        let top = self.file_at_top().unwrap_or(0);
        if self.window_top == Some(top) {
            return true;
        }
        self.window_top = Some(top);
        let n = self.files.len();
        let want = top.saturating_sub(READ_AHEAD)..(top + READ_AHEAD + 1).min(n);
        let keep = top.saturating_sub(2 * READ_AHEAD)..(top + 2 * READ_AHEAD + 1).min(n);
        let mut dropped = false;
        let syntax = Rc::make_mut(&mut self.syntax);
        for (i, f) in self.files.iter().enumerate() {
            if !keep.contains(&i) && (self.read_done.remove(f.path()) | self.text.remove(f.path()).is_some()) {
                syntax.remove(&(f.path().to_string(), Side::Old));
                syntax.remove(&(f.path().to_string(), Side::New));
                dropped = true;
            }
        }
        if let (Some(ctx), Some(tx)) = (self.load_ctx.clone(), self.load_tx.clone()) {
            let jobs: Vec<LoadJob> = self.files[want.clone()]
                .iter()
                .filter(|f| !f.binary && !self.read_done.contains(f.path()) && !self.reading.contains(f.path()))
                .map(|f| LoadJob { path: f.path().to_string(), old_path: f.old_path.clone(), new_path: f.new_path.clone() })
                .collect();
            self.reading.extend(jobs.iter().map(|j| j.path.clone()));
            if !jobs.is_empty() {
                let (jobs, next, current) = (Arc::new(jobs), Arc::new(AtomicUsize::new(0)), self.load_gen.clone());
                for _ in 0..jobs.len().min(4) {
                    let (jobs, next, tx, ctx, current) = (jobs.clone(), next.clone(), tx.clone(), ctx.clone(), current.clone());
                    std::thread::spawn(move || {
                        while current.load(Ordering::SeqCst) == generation {
                            let Some(job) = jobs.get(next.fetch_add(1, Ordering::SeqCst)) else { break };
                            if tx.send_blocking(read_file(&ctx, job)).is_err() {
                                break;
                            }
                        }
                    });
                }
            }
        }
        if let Some(queue) = &self.blame_queue
            && let Ok(mut queue) = queue.lock()
        {
            let at: HashMap<&str, usize> = self.files.iter().enumerate().map(|(i, f)| (f.path(), i)).collect();
            queue.make_contiguous().sort_by_key(|j| at.get(j.path.as_str()).map_or(usize::MAX, |&i| i.abs_diff(top)));
        }
        if dropped {
            self.rebuild(true);
            cx.notify();
        }
        true
    }

    /// Fold what the background load found into the view and redraw. The rows are rebuilt
    /// because a file's length decides whether it has a "more lines" bar at the end.
    fn apply_loaded(&mut self, batch: Vec<Loaded>, generation: u64, total: usize, cx: &mut Context<Self>) {
        if generation != self.load_gen.load(Ordering::SeqCst) {
            return;
        }
        // Reads for the files being scrolled through aren't part of the progress count.
        let counted = batch.iter().filter(|l| !matches!(l, Loaded::Read { .. }) || cfg!(test)).count();
        let done = self.loading.map_or(0, |(done, _)| done) + counted;
        let syntax = Rc::make_mut(&mut self.syntax);
        for part in batch {
            match part {
                Loaded::Total { path, total } => {
                    self.totals.insert(path, total);
                }
                Loaded::Read { path, total, syntax: found, text } => {
                    self.reading.remove(&path);
                    // Scrolled far away while it was being read: don't hold what nobody sees.
                    if let Some(total) = total {
                        self.totals.insert(path.clone(), total);
                    }
                    for (side, spans) in found {
                        syntax.insert((path.clone(), side), Rc::new(spans));
                    }
                    if let Some(t) = text {
                        self.text.insert(path.clone(), Rc::new(t));
                    }
                    self.read_done.insert(path);
                }
                Loaded::Blame { path, origins } => {
                    if let Some(o) = origins {
                        self.origins.insert(path.clone(), Rc::new(o));
                    }
                    self.blamed.insert(path);
                }
            }
        }
        // A file that finished after the viewport moved on is dropped at the next check.
        self.window_top = None;
        if self.loading.is_some() {
            if done >= total { self.finish_loading() } else { self.loading = Some((done, total)) }
        }
        self.rebuild(true);
        cx.notify();
    }

    fn finish_loading(&mut self) {
        self.loading = None;
        self.refresh_commit_lines();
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

    /// Show or hide the left panel, handing the keyboard back to the diff if it was inside it.
    pub fn toggle_explorer(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        self.explorer_open = !self.explorer_open;
        if let Some(window) = window.filter(|_| !self.explorer_open) {
            window.focus(&self.focus);
        }
        cx.notify();
    }

    /// How wide the explorer draws in a window `window_w` px wide: the saved width, but never
    /// under the minimum, and never so wide the diff is left under [`MIN_DIFF_WIDTH`].
    pub fn explorer_width(&self, window_w: f32) -> f32 {
        let room = (window_w - MIN_DIFF_WIDTH).max(MIN_EXPLORER_WIDTH);
        self.settings.explorer_width.min(room).max(MIN_EXPLORER_WIDTH)
    }

    pub fn begin_resize_explorer(&mut self, cx: &mut Context<Self>) {
        self.resizing_explorer = true;
        cx.notify();
    }

    /// The pointer is at `x` (window pixels; the explorer starts at the window's left edge).
    pub fn drag_explorer_to(&mut self, x: f32, window_w: f32, cx: &mut Context<Self>) {
        let room = (window_w - MIN_DIFF_WIDTH).max(MIN_EXPLORER_WIDTH);
        let width = x.clamp(MIN_EXPLORER_WIDTH, MAX_EXPLORER_WIDTH.min(room));
        if self.settings.explorer_width != width {
            self.settings.explorer_width = width;
            cx.notify();
        }
    }

    /// The button came up (or was released out of our sight): keep the width for next time.
    pub fn end_resize_explorer(&mut self, cx: &mut Context<Self>) {
        if self.resizing_explorer {
            self.resizing_explorer = false;
            self.persist();
            cx.notify();
        }
    }

    /// Switch the explorer between the directory tree and a flat list of files.
    pub fn set_flat_files(&mut self, flat: bool, cx: &mut Context<Self>) {
        if self.flat_files != flat {
            self.flat_files = flat;
            cx.notify();
        }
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

    /// Keep a view of pending changes current: when files in the working tree change, rebuild the
    /// diff in the background and swap it in. Any other kind of review doesn't move, so there's
    /// nothing to watch.
    fn watch_worktree(&mut self, cx: &mut Context<Self>) {
        if self.review.range.head_ref != "WORKTREE" {
            return;
        }
        let (tx, rx) = async_channel::unbounded();
        let repo = self.review.repo.clone();
        match WorkTreeWatcher::start(&repo, move |paths| {
            let _ = tx.try_send(paths);
        }) {
            Ok(watcher) => self.watcher = Some(watcher),
            Err(e) => {
                self.error = Some(format!("The diff won't update by itself: {e:#}"));
                return;
            }
        }
        cx.spawn(async move |this, cx| {
            while let Ok(first) = rx.recv().await {
                let mut changed: BTreeSet<PathBuf> = first.into_iter().collect();
                let started = Instant::now();
                loop {
                    cx.background_executor().timer(QUIET).await;
                    let mut more = false;
                    while let Ok(paths) = rx.try_recv() {
                        changed.extend(paths);
                        more = true;
                    }
                    if !more || started.elapsed() >= LONGEST_WAIT {
                        break;
                    }
                }
                // What's on screen now is what the new diff is compared against. `None` means a
                // A non-working-tree view ends the watching.
                let Ok(Some(range)) = this.update(cx, |t, _| {
                    t.watcher.is_some().then(|| t.review.range.clone())
                }) else {
                    break;
                };
                let changed: Vec<PathBuf> = changed.into_iter().collect();
                let repo = repo.clone();
                let result = cx.background_executor().spawn(async move {
                    // Builds write into ignored directories all day; none of that is a change.
                    if !repo.any_unignored(&changed) {
                        return anyhow::Ok(None);
                    }
                    Review::refreshed(&repo, &range, 3)
                }).await;
                let applied = this.update(cx, |this, cx| {
                    match result {
                        Ok(Some(fresh)) => this.offer_review(fresh, cx),
                        Ok(None) => {}
                        Err(e) => {
                            this.error = Some(format!("{REFRESH_FAILED}: {e:#}"));
                            cx.notify();
                        }
                    }
                });
                if applied.is_err() {
                    break;
                }
            }
        })
        .detach();
    }

    /// A newer review of the same pending changes. It replaces whatever was waiting, so the one
    /// that eventually lands is always the latest.
    fn offer_review(&mut self, fresh: Review, cx: &mut Context<Self>) {
        self.pending_review = Some(fresh);
        self.apply_pending(cx);
    }

    /// Swap in the waiting review, unless the reviewer is mid-comment (the 2-second poll retries).
    fn apply_pending(&mut self, cx: &mut Context<Self>) {
        if self.composer.is_some() || self.mode != ViewMode::Branch {
            return;
        }
        let Some(fresh) = self.pending_review.take() else { return };
        self.apply_refreshed(fresh, cx);
        if self.error.as_deref().is_some_and(|e| e.starts_with(REFRESH_FAILED)) {
            self.error = None;
        }
        cx.notify();
    }

    /// Make `fresh` the review on screen *without* starting the view over. Opening a branch is
    /// allowed to reset everything; an update that arrives while someone is reading must not
    /// scroll them to the top, fold the context they revealed, or redo work for files that
    /// didn't change.
    fn apply_refreshed(&mut self, fresh: Review, cx: &mut Context<Self>) {
        // Same base and same file diff means the same text on both sides, so what we know about
        // that file (blame, colors, lines for "show more") is still right. If the base itself
        // moved, nothing is trusted.
        let same_base = fresh.range.merge_base == self.review.range.merge_base;
        let before: HashMap<&str, &FileDiff> = self.view_files.iter().map(|f| (f.path(), f)).collect();
        let unchanged: HashSet<String> = if same_base {
            fresh.files.iter().filter(|f| before.get(f.path()).is_some_and(|old| *old == *f)).map(|f| f.path().to_string()).collect()
        } else {
            HashSet::new()
        };
        // Context the reviewer revealed survives on files whose diff is unchanged.
        let mut revealed: HashMap<String, FileDiff> = std::mem::take(&mut self.files)
            .into_iter()
            .filter(|f| self.expanded.contains(f.path()) && unchanged.contains(f.path()))
            .map(|f| (f.path().to_string(), f))
            .collect();
        self.expanded = revealed.keys().cloned().collect();

        self.colors = fresh.provenance.commits.iter().enumerate().map(|(i, c)| (c.sha.clone(), theme::commit_color(i))).collect();
        self.view_files = fresh.files.clone();
        self.review = fresh;
        self.parent_base = self.review.repo.parent_base().ok().flatten();
        if self.review.files.is_empty() {
            self.compare_open = true;
        }
        if let Ok(store) = self.review.store() {
            self.store = store;
        }
        // Another review (a different branch or base) has its own marks.
        if let Ok(reviewed) = revu_core::Reviewed::open(&self.review.repo, &self.review.range) {
            self.reviewed = reviewed;
        }
        self.filter_view();
        for f in &mut self.files {
            if let Some(grown) = revealed.remove(f.path()) {
                *f = grown;
            }
        }
        // A selection survives only if its file didn't change under it; line numbers elsewhere
        // may have shifted.
        if self.sel.as_ref().is_some_and(|s| !unchanged.contains(&s.path)) {
            self.sel = None;
        }
        self.hover = None;
        self.start_loading(&unchanged, cx);
        self.reload_comments();
        self.reload_tour();
        self.rebuild(true);
    }

    /// What the 2-second poll needs, taken on the UI thread so the reading can happen elsewhere.
    fn disk_poll(&mut self) -> DiskPoll {
        DiskPoll {
            repo: self.review.repo.clone(),
            range: self.review.range.clone(),
            tour_names: self.settings.tours.iter().map(|t| t.name.clone()).collect(),
            tour_name: self.tour_name.clone(),
        }
    }

    fn refresh_from_disk(&mut self, found: DiskFound, cx: &mut Context<Self>) {
        self.apply_pending(cx);
        if self.apply_tour_disk(found.tour) {
            if self.tour_open {
                self.rebuild(true);
            }
            cx.notify();
        }
        let Ok(fresh) = found.store else { return };
        if fresh.comments != self.store.comments {
            self.store = fresh;
            self.reload_comments();
            self.rebuild(true);
            cx.notify();
        }
    }

    fn reload_tour(&mut self) -> bool {
        if self.settings.tour(&self.tour_name).is_none() {
            self.tour_name = revu_core::tour::DEFAULT_TOUR.into();
        }
        let names: Vec<String> = self.settings.tours.iter().map(|t| t.name.clone()).collect();
        let disk = read_tour_disk(&self.review.repo, &self.review.range, &names, &self.tour_name);
        self.apply_tour_disk(disk)
    }

    /// Put what the tour files say on screen. `true` if anything the panel shows changed.
    fn apply_tour_disk(&mut self, disk: TourDisk) -> bool {
        let old_error = self.tour_error.clone();
        let old_stale = self.tour_stale;
        let old_saved = std::mem::replace(&mut self.tours_saved, disk.saved);
        let saved_changed = old_saved != self.tours_saved;
        // A tour deleted in settings can't stay on screen.
        if self.settings.tour(&self.tour_name).is_none() {
            self.tour_name = revu_core::tour::DEFAULT_TOUR.into();
        }
        // The reviewer picked another tour while this was being read; the next poll has its text.
        if disk.name != self.tour_name {
            return saved_changed;
        }
        match disk.loaded {
            Ok((tour, stale)) => {
                self.tour_error = None;
                self.tour_stale = stale;
                let tour = tour.map(Rc::new);
                if tour != self.tour {
                    self.tour_content = Rc::new(tour.as_ref().map_or_else(Vec::new, |t| {
                        std::iter::once(&t.body).chain(t.stops.iter().map(|s| &s.body)).map(|s| crate::tour::Markdown::parse(s)).collect()
                    }));
                    self.tour = tour;
                    self.tour_sel = None;
                    self.tour_scroll.set_offset(gpui::point(px(0.), px(0.)));
                    return true;
                }
            }
            Err(e) => self.tour_error = Some(e),
        }
        saved_changed || old_error != self.tour_error || old_stale != self.tour_stale
    }

    /// Read another configured tour into the diff.
    pub fn select_tour(&mut self, name: &str, cx: &mut Context<Self>) {
        if self.tour_name == name || self.settings.tour(name).is_none() {
            return;
        }
        self.tour_name = name.into();
        // Forget the old tour so the new one is read afresh even if their content matches.
        self.tour = None;
        self.reload_tour();
        if self.tour_open {
            self.rebuild(true);
        }
        cx.notify();
    }

    /// Switch between the plain diff and the diff with the tour's cells in it. Rows appearing
    /// above the viewport don't move the code you are looking at.
    pub fn toggle_tour(&mut self, cx: &mut Context<Self>) {
        self.reload_tour();
        self.tour_open = !self.tour_open;
        self.rebuild(true);
        cx.notify();
    }

    /// The cell being read: the last one at or above the top of the diff.
    pub fn current_note(&self) -> Option<NoteId> {
        let top = self.list.logical_scroll_top().item_ix;
        let rows = &self.shared.note_rows;
        rows[..rows.partition_point(|(ix, _)| *ix <= top)].last().map(|(_, note)| *note)
    }

    /// A press on the window: it starts selecting tour text if it's on some (a second press
    /// takes the word, a third the paragraph), and anywhere else drops the selection.
    pub fn tour_mouse_down(&mut self, ev: &gpui::MouseDownEvent, cx: &mut Context<Self>) {
        if ev.button != gpui::MouseButton::Left {
            return;
        }
        let on_text = if self.modal_open() { None } else { self.tour_runs.hit(ev.position) };
        match on_text {
            Some(spot) => {
                self.tour_sel = Some(match ev.click_count {
                    1 => crate::tour::Selection { anchor: spot, head: spot },
                    n => self.tour_runs.extent(spot, n >= 3),
                });
                self.tour_dragging = ev.click_count == 1;
            }
            None => {
                self.tour_dragging = false;
                if self.tour_sel.take().is_none() {
                    return;
                }
            }
        }
        cx.notify();
    }

    /// The pointer moved with the button down while selecting tour text.
    pub fn tour_drag(&mut self, ev: &gpui::MouseMoveEvent, cx: &mut Context<Self>) {
        if ev.pressed_button != Some(gpui::MouseButton::Left) {
            return self.tour_release();
        }
        if let (Some(sel), Some(head)) = (&mut self.tour_sel, self.tour_runs.drag_to(ev.position))
            && sel.head != head
        {
            sel.head = head;
            cx.notify();
        }
    }

    pub fn tour_release(&mut self) {
        self.tour_dragging = false;
    }

    pub fn tour_dragging(&self) -> bool {
        self.tour_dragging
    }

    /// ⌘C on selected tour text. False if there is none, or the keys belong to a text box.
    fn copy_tour_selection(&mut self, window: &Window, cx: &mut Context<Self>) -> bool {
        let in_a_box = self.settings_ui.is_some()
            || self.palette.is_some()
            || (self.diff_search.is_some() && self.diff_search_field.is_focused(window))
            || self.composer.as_ref().is_some_and(|c| !c.caret.selection(&c.text).is_empty());
        let Some(sel) = self.tour_sel.filter(|s| !s.is_empty() && !in_a_box) else { return false };
        let text = self.tour_runs.text(&sel);
        if text.is_empty() {
            return false;
        }
        cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        true
    }

    /// Scroll the diff to a cell of the tour, showing the file it's in again if it was hidden.
    pub fn tour_goto(&mut self, note: NoteId, cx: &mut Context<Self>) {
        if self.composer.is_some() {
            self.error = Some("Send or cancel your comment before changing tour stops".into());
            return cx.notify();
        }
        let Some(tour) = self.tour.clone() else { return };
        self.set_mode(ViewMode::Branch, cx);
        let path = match note {
            NoteId::Stop(i) if !self.tour_stale => tour.stops.get(i).and_then(|s| self.review_path(s.side, &s.path)),
            _ => None,
        };
        if path.as_deref().is_some_and(|p| self.hides(p)) {
            self.set_show_ignored(true, cx);
        }
        if !self.tour_open {
            self.tour_open = true;
            self.rebuild(true);
        }
        let row = self.shared.note_rows.iter().find(|(_, n)| *n == note).map(|(ix, _)| *ix);
        match (row, path) {
            (Some(ix), _) => self.list.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.) }),
            // A file marked reviewed is folded, and its cells with it: show the file instead.
            (None, Some(path)) => self.goto_file(&path, cx),
            (None, None) => {}
        }
        cx.notify();
    }

    /// The file a tour anchor means, under the name the diff shows it by.
    fn review_path(&self, side: Side, path: &str) -> Option<String> {
        let file = self.review.files.iter().find(|f| match side {
            Side::Old => f.old_path.as_deref() == Some(path),
            Side::New => f.new_path.as_deref() == Some(path),
        })?;
        Some(file.path().to_string())
    }

    /// Show the code of a tour anchor: its whole file is revealed so the lines are there, and
    /// they're selected so a comment can start from them.
    pub fn tour_goto_code(&mut self, anchor: revu_core::tour::TourLocation, cx: &mut Context<Self>) {
        if self.composer.is_some() {
            self.error = Some("Send or cancel your comment before changing tour stops".into());
            return cx.notify();
        }
        // Stale line numbers must never look like current anchors.
        if self.tour_stale || self.tour_error.is_some() {
            return cx.notify();
        }
        self.set_mode(ViewMode::Branch, cx);
        let Some(path) = self.review_path(anchor.side, &anchor.path) else { return cx.notify() };
        if self.hides(&path) { self.set_show_ignored(true, cx); }
        self.goto_file(&path, cx);
        let Some(fi) = self.files.iter().position(|f| f.path() == path) else { return cx.notify(); };
        if let Some(text) = self.text_of(&path) {
            self.files[fi].reveal_all(&text);
            self.expanded.insert(path.clone());
        }
        self.sel = Some(Sel { path, side: anchor.side, anchor: anchor.start_line, head: anchor.end_line });
        self.rebuild(true);
        let row = self.shared.rows.iter().position(|row| {
            let line = match row {
                Row::Line(f, h, l) if *f == fi => Some(&self.files[*f].hunks[*h].lines[*l]),
                Row::Split(f, h, sr) if *f == fi => match anchor.side { Side::Old => sr.left, Side::New => sr.right }.map(|l| &self.files[*f].hunks[*h].lines[l]),
                _ => None,
            };
            line.is_some_and(|l| match anchor.side { Side::Old => l.old_lineno, Side::New => l.new_lineno } == Some(anchor.start_line))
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
        // Most reviews have no comment and no selection, and then there's nothing to hang off a line.
        let anchors = branch && (!self.comments.is_empty() || self.sel.is_some());
        // The tour reads as part of the diff: each stop's text sits right above the code it covers.
        // Those cells only fit the branch's own diff; one commit shown alone has no place for them.
        let (mut plan, notes) = match self.tour.clone().filter(|_| branch && self.tour_open) {
            Some(tour) => {
                let (plan, notes) = notes::plan(tour, self.tour_content.clone(), &self.files, |path| self.is_reviewed(path), !self.tour_stale);
                (plan, Some(Rc::new(notes)))
            }
            None => (notes::Plan::default(), None),
        };
        rows.extend(plan.top.drain(..).map(Row::Note));
        let mut file_starts = Vec::with_capacity(self.files.len());
        for (fi, f) in self.files.iter().enumerate() {
            file_starts.push((rows.len(), fi));
            rows.push(Row::File(fi));
            // A comment on the old side is stored under the file's old name.
            let old_anchor = f.old_path.as_deref().unwrap_or(f.path());
            if self.is_reviewed(f.path()) {
                continue;
            }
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
                            rows.extend(plan.before.remove(&(fi, hi, li)).into_iter().flatten().map(Row::Note));
                            rows.push(Row::Line(fi, hi, li));
                            if anchors {
                                self.push_anchored(&mut rows, f.path(), old_anchor, Side::Old, l.old_lineno);
                                self.push_anchored(&mut rows, f.path(), f.path(), Side::New, l.new_lineno);
                            }
                        }
                    }
                    Layout::Split => {
                        for sr in h.split_rows() {
                            // A row holds a line from each side; a cell on either goes above it.
                            for li in [sr.left, sr.right].into_iter().flatten() {
                                rows.extend(plan.before.remove(&(fi, hi, li)).into_iter().flatten().map(Row::Note));
                            }
                            rows.push(Row::Split(fi, hi, sr));
                            if anchors {
                                // Old-side threads hang off the left cell, new-side off the right.
                                self.push_anchored(&mut rows, f.path(), old_anchor, Side::Old, sr.left.and_then(|i| h.lines[i].old_lineno));
                                self.push_anchored(&mut rows, f.path(), f.path(), Side::New, sr.right.and_then(|i| h.lines[i].new_lineno));
                            }
                        }
                    }
                }
            }
            rows.extend(plan.at_end.remove(&fi).into_iter().flatten().map(Row::Note));
            if !f.hunks.is_empty() && f.hidden(f.hunks.len(), self.total_lines(f)) > 0 {
                rows.push(Row::Tail(fi));
            }
        }
        let note_rows: Vec<(usize, NoteId)> = rows.iter().enumerate().filter_map(|(ix, r)| if let Row::Note(n) = r { Some((ix, *n)) } else { None }).collect();

        let info = self
            .files
            .iter()
            .map(|f| FileInfo {
                total: self.total_lines(f),
                expanded: self.expanded.contains(f.path()),
                ignored: self.ignored.contains(f.path()),
                reviewed: self.is_reviewed(f.path()),
            })
            .collect();
        // A file whose diff didn't change keeps the copy the last rebuild made.
        let before = &self.shared.files;
        let mut files_changed = before.len() != self.files.len();
        let files: Vec<Rc<FileDiff>> = self
            .files
            .iter()
            .enumerate()
            .map(|(i, f)| match before.get(i) {
                Some(old) if **old == *f => old.clone(),
                _ => {
                    files_changed = true;
                    Rc::new(f.clone())
                }
            })
            .collect();
        // Measuring every line is the slow part of a rebuild, and only the files can change it.
        if files_changed {
            self.max_cols = files
                .iter()
                .flat_map(|f| f.hunks.iter().flat_map(|h| h.lines.iter()))
                .map(|l| l.text.chars().map(|c| if c == '\t' { 4 } else { 1 }).sum::<usize>())
                .max()
                .unwrap_or(0);
        }
        let mut search_marks = HashMap::new();
        if let Some(search) = &mut self.diff_search {
            let key = (search.query.clone(), search.regex);
            // Walking every line is slow on a big diff, so only do it for a new query or new files.
            if files_changed || search.computed.as_ref() != Some(&key) {
                match find_diff_hits(&self.files, &search.query, search.regex) {
                    Ok(hits) => { if search.hits != hits { search.visited = false; } search.hits = hits; search.error = None; }
                    Err(error) => { search.hits.clear(); search.error = Some(error); }
                }
                search.computed = Some(key);
            }
            search.selected = search.selected.min(search.hits.len().saturating_sub(1));
            for hit in &search.hits {
                search_marks.entry((hit.file, hit.hunk, hit.line)).or_insert_with(Vec::new).push(hit.range.clone());
            }
        }
        if layout_changed || !keep_scroll {
            self.hscroll = [px(0.); 2];
        }
        let top = self.list.logical_scroll_top();
        let spot = self.spot_at(top.item_ix);
        let top_is_spot = matches!(self.shared.rows.get(top.item_ix), Some(Row::File(_) | Row::Hunk(..) | Row::Line(..) | Row::Split(..)));
        let n = rows.len();
        self.shared = Rc::new(Shared {
            totals: (self.files.iter().map(|f| f.additions()).sum(), self.files.iter().map(|f| f.deletions()).sum()),
            files,
            file_starts,
            info,
            syntax: self.syntax.clone(),
            flash: self.flash.clone(),
            rows,
            origins: self.origins.clone(),
            comments: self.comments.clone(),
            colors: self.colors.clone(),
            commits: self.review.provenance.commits.iter().map(|c| (c.sha.clone(), c.clone())).collect(),
            mode: self.mode.clone(),
            search: search_marks,
            font: fonts::code_font(&self.installed_fonts, &self.settings.font_family),
            font_size: self.settings.font_size,
            notes,
            note_rows,
        });
        self.list.reset(n);
        if keep_scroll {
            // Rows can appear above the viewport (a file's "more lines" bar once its text has been
            // read), so a line stays where it was by identity, not by row number.
            let found = spot.and_then(|s| self.row_of(s));
            let ix = if layout_changed { found.unwrap_or(0) } else if top_is_spot { found.unwrap_or(top.item_ix) } else { top.item_ix };
            let offset = if layout_changed { px(0.) } else { top.offset_in_item };
            self.list.scroll_to(ListOffset { item_ix: ix.min(n.saturating_sub(1)), offset_in_item: offset });
        }
    }

    /// Threads, then the selection bar / composer, that belong under line `no` of `side`.
    fn push_anchored(&self, rows: &mut Vec<Row>, path: &str, anchor_path: &str, side: Side, no: Option<u32>) {
        let Some(no) = no else { return };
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

    pub fn set_font_family(&mut self, family: &str, cx: &mut Context<Self>) {
        if self.settings.font_family == family {
            return;
        }
        self.settings.font_family = family.to_string();
        self.persist();
        self.hscroll = [px(0.); 2];
        self.rebuild(true);
        cx.notify();
    }

    pub fn set_font_size(&mut self, size: f32, cx: &mut Context<Self>) {
        let size = size.clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
        if self.settings.font_size == size {
            return;
        }
        self.settings.font_size = size;
        self.persist();
        // The old sideways offset may be past the end of the resized lines.
        self.hscroll = [px(0.); 2];
        self.rebuild(true);
        cx.notify();
    }

    pub fn step_font_size(&mut self, by: f32, cx: &mut Context<Self>) {
        self.set_font_size(self.settings.font_size + by, cx);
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
        self.apply_filter(cx);
        cx.notify();
    }

    /// The file's changes (on the whole branch) are marked reviewed and haven't changed since.
    pub fn is_reviewed(&self, path: &str) -> bool {
        self.review.files.iter().find(|f| f.path() == path).is_some_and(|f| self.reviewed.is_reviewed(f))
    }

    /// Mark or unmark file `fi` as reviewed. Marking folds it to its header, which stays where it
    /// was on screen so the next file comes up beneath it.
    pub fn toggle_reviewed(&mut self, fi: usize, cx: &mut Context<Self>) {
        let Some(path) = self.files.get(fi).map(|f| f.path().to_string()) else { return };
        // Folding the file would take the comment being written with it.
        if self.composer.is_some() {
            self.error = Some("Send or cancel your comment before marking the file reviewed".into());
            return cx.notify();
        }
        let Some(file) = self.review.files.iter().find(|f| f.path() == path).cloned() else { return };
        let mark = !self.reviewed.is_reviewed(&file);
        if let Err(e) = self.reviewed.set(&file, mark) {
            self.error = Some(format!("couldn't save reviewed files: {e:#}"));
        }
        if mark && self.sel.as_ref().is_some_and(|s| s.path == path) {
            self.sel = None;
        }
        let header = self.shared.rows.iter().position(|r| matches!(r, Row::File(i) if *i == fi));
        let top = self.list.logical_scroll_top();
        self.rebuild(true);
        // If the header was above the viewport, keep it at the top instead of losing your place.
        if let Some(ix) = header.filter(|ix| *ix <= top.item_ix) {
            self.list.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.) });
        }
        cx.notify();
    }

    /// How much of each file in `files` is on screen, from where the diff list last laid out its
    /// rows. Rows above the top of the list, or not laid out yet, count as off screen.
    pub fn file_visibility(&self) -> Vec<Visibility> {
        let rows = &self.shared.rows;
        let view = self.list.viewport_bounds();
        let mut out = vec![Visibility::Hidden; self.files.len()];
        if view.size.height <= px(0.) {
            return out;
        }
        let top_ix = self.list.logical_scroll_top().item_ix;
        // Where a row's edge sits; a row that isn't laid out is above the list's top or below its end.
        let edge = |ix: usize, top: bool| match self.list.bounds_for_item(ix) {
            Some(b) => if top { b.top() } else { b.bottom() },
            None if ix < top_ix => view.top() - px(1.),
            None => view.bottom() + px(1.),
        };
        let starts = &self.shared.file_starts;
        for (n, &(start, fi)) in starts.iter().enumerate() {
            let end = starts.get(n + 1).map_or(rows.len(), |&(next, _)| next) - 1;
            // Files wholly above or below the screen can't be on it; skip measuring them.
            if end < top_ix || fi >= out.len() {
                continue;
            }
            let (top, bottom) = (edge(start, true), edge(end, false));
            if top >= view.bottom() {
                break;
            }
            out[fi] = if bottom <= view.top() {
                Visibility::Hidden
            } else if top >= view.top() && bottom <= view.bottom() + px(0.5) {
                Visibility::Full
            } else {
                Visibility::Partial
            };
        }
        out
    }

    /// ⌘↓ / ⌘↑: bring the next file's header to the top, or go back to the start of the file
    /// you're in (and, from there, the one before it).
    pub fn jump_file(&mut self, back: bool, cx: &mut Context<Self>) {
        let top = self.list.logical_scroll_top();
        let mut starts = self.shared.rows.iter().enumerate().filter(|(_, r)| matches!(r, Row::File(_))).map(|(ix, _)| ix);
        let target = if back {
            starts.rfind(|&ix| ix < top.item_ix || (ix == top.item_ix && top.offset_in_item > px(0.))).unwrap_or(0)
        } else {
            match starts.find(|&ix| ix > top.item_ix) {
                Some(ix) => ix,
                None => return,
            }
        };
        self.land_on_file_at(target);
        cx.notify();
    }

    /// Scroll so the file header at row `header` is at the top, with the cursor on its first line.
    fn land_on_file_at(&mut self, header: usize) {
        self.list.scroll_to(ListOffset { item_ix: header, offset_in_item: px(0.) });
        // A file folded to its header has no lines; don't borrow the next file's.
        let end = self.shared.rows.iter().enumerate().skip(header + 1).find(|(_, r)| matches!(r, Row::File(_))).map_or(self.shared.rows.len(), |(ix, _)| ix);
        self.cursor_to_row(header, end);
    }

    /// Rows where a change starts: the first added or removed line after a context line, a file
    /// header or a hunk header. Comment threads in the middle of a change don't split it.
    fn change_starts(&self) -> Vec<usize> {
        let files = &self.shared.files;
        let changed = |f: usize, h: usize, l: usize| files[f].hunks[h].lines[l].kind != revu_core::LineKind::Context;
        let mut starts = Vec::new();
        let mut in_change = false;
        for (ix, row) in self.shared.rows.iter().enumerate() {
            let now = match row {
                Row::Line(f, h, l) => changed(*f, *h, *l),
                Row::Split(f, h, sr) => sr.left.is_some_and(|l| changed(*f, *h, l)) || sr.right.is_some_and(|l| changed(*f, *h, l)),
                Row::Thread(_) | Row::SelectBar | Row::Composer => continue,
                _ => false,
            };
            if now && !in_change {
                starts.push(ix);
            }
            in_change = now;
        }
        starts
    }

    /// Shift-⌘↓ / Shift-⌘↑: the next or previous change, landing a few lines below the top so
    /// the code just before it shows.
    pub fn jump_change(&mut self, back: bool, cx: &mut Context<Self>) {
        let here = self.list.logical_scroll_top().item_ix + CHANGE_LEAD;
        let starts = self.change_starts();
        let target = if back { starts.into_iter().rfind(|&ix| ix < here) } else { starts.into_iter().find(|&ix| ix > here) };
        let Some(target) = target else { return };
        self.list.scroll_to(ListOffset { item_ix: target.saturating_sub(CHANGE_LEAD), offset_in_item: px(0.) });
        self.cursor_to_row(target, target + 1);
        cx.notify();
    }

    /// The file whose rows are at the top of the diff.
    fn file_at_top(&self) -> Option<usize> {
        match self.spot_at(self.list.logical_scroll_top().item_ix)? {
            Spot::File(f) | Spot::Hunk(f, _) | Spot::Line(f, _, _) => Some(f),
        }
    }

    pub fn scroll_to_file(&mut self, fi: usize, cx: &mut Context<Self>) {
        if let Some(ix) = self.shared.rows.iter().position(|r| matches!(r, Row::File(i) if *i == fi)) {
            self.land_on_file_at(ix);
            cx.notify();
        }
    }

    /// Lines `f` has at head, or 0 if we couldn't read it (then nothing is hidden).
    fn total_lines(&self, f: &FileDiff) -> u32 {
        self.totals.get(f.path()).copied().unwrap_or(0)
    }

    /// The head-side lines of `path`. Files far from the viewport don't keep theirs, so one that's
    /// asked for (to reveal context) is read on the spot: one `git show`, only on a click.
    fn text_of(&mut self, path: &str) -> Option<Rc<Vec<String>>> {
        if let Some(t) = self.text.get(path) {
            return Some(t.clone());
        }
        let f = self.files.iter().find(|f| f.path() == path)?;
        let new_path = f.new_path.as_ref()?;
        let src = self.review.repo.git(["show", &format!("{}:{new_path}", self.load_ctx.as_ref().map_or(&self.review.range.head_sha, |c| &c.new_rev))]).ok()?;
        let lines = Rc::new(split_lines(&src));
        self.text.insert(path.to_string(), lines.clone());
        Some(lines)
    }

    /// Reveal up to `n` lines of the gap above hunk `gap` of file `fi` (the gap after the last
    /// hunk when `gap == hunks.len()`), growing the hunk on the `dir` side of it.
    pub fn expand(&mut self, fi: usize, gap: usize, dir: Grow, n: u32, cx: &mut Context<Self>) {
        let Some(path) = self.files.get(fi).map(|f| f.path().to_string()) else { return };
        let Some(text) = self.text_of(&path) else { return };
        let f = &mut self.files[fi];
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
        let Some(path) = self.files.get(fi).map(|f| f.path().to_string()) else { return };
        let Some(text) = self.text_of(&path) else { return };
        let f = &mut self.files[fi];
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
        self.cursor = Some(Cursor { path: path.clone(), side, no });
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

    /// The lines the cursor can stop on, in order: (row, the old-side line, the new-side line).
    /// A unified row has one side; a split row may have both.
    fn cursor_stops(&self) -> Vec<(usize, Option<Cursor>, Option<Cursor>)> {
        let files = &self.shared.files;
        let at = |f: usize, h: usize, l: usize, side: Side| {
            let line = &files[f].hunks[h].lines[l];
            let no = if side == Side::Old { line.old_lineno } else { line.new_lineno }?;
            Some(Cursor { path: files[f].path().to_string(), side, no })
        };
        self.shared.rows.iter().enumerate().filter_map(|(ix, row)| match *row {
            Row::Line(f, h, l) => {
                let removed = files[f].hunks[h].lines[l].kind == revu_core::LineKind::Removed;
                Some(if removed { (ix, at(f, h, l, Side::Old), None) } else { (ix, None, at(f, h, l, Side::New)) })
            }
            Row::Split(f, h, sr) => Some((ix, sr.left.and_then(|l| at(f, h, l, Side::Old)), sr.right.and_then(|l| at(f, h, l, Side::New)))),
            _ => None,
        }).collect()
    }

    /// ↑ / ↓: move the cursor a line, scrolling only if it would leave the screen. With `extend`
    /// (shift), the selection grows from where the cursor was. A cursor that's off screen (or
    /// none yet) starts on the first line showing.
    pub fn move_cursor(&mut self, down: bool, extend: bool, cx: &mut Context<Self>) {
        let stops = self.cursor_stops();
        if stops.is_empty() {
            return;
        }
        let view = self.list.viewport_bounds();
        let shows = |row: usize| self.list.bounds_for_item(row).is_some_and(|b| b.bottom() > view.top() && b.top() < view.bottom());
        let here = self.cursor.as_ref().and_then(|c| {
            stops.iter().position(|(_, old, new)| old.as_ref() == Some(c) || new.as_ref() == Some(c))
        }).filter(|&i| shows(stops[i].0));
        let next = match here {
            Some(i) if down => (i + 1).min(stops.len() - 1),
            Some(i) => i.saturating_sub(1),
            None => stops.iter().position(|(row, ..)| shows(*row)).unwrap_or(0),
        };
        let side = self.cursor.as_ref().map_or(Side::New, |c| c.side);
        let (row, old, new) = &stops[next];
        let row = *row;
        // Stay on the side you're on when this row has it.
        let Some(to) = (if side == Side::Old { old.clone().or(new.clone()) } else { new.clone().or(old.clone()) }) else { return };
        let from = self.cursor.replace(to.clone());
        if extend && self.mode == ViewMode::Branch && self.composer.is_none() {
            self.sel = Some(match self.sel.take() {
                Some(mut s) if s.path == to.path && s.side == to.side => {
                    s.head = to.no;
                    s
                }
                // A new selection starts where the cursor was, if that's on the same side of the same file.
                _ => {
                    let anchor = from.filter(|f| f.path == to.path && f.side == to.side).map_or(to.no, |f| f.no);
                    Sel { path: to.path.clone(), side: to.side, anchor, head: to.no }
                }
            });
            self.rebuild(true);
        } else if !extend && self.composer.is_none() && self.sel.take().is_some() {
            self.rebuild(true);
        }
        // Rows after a selection shift by its comment bar, so look the cursor's row up again.
        let row = self.cursor_stops().iter().find(|(_, o, n)| o.as_ref() == Some(&to) || n.as_ref() == Some(&to)).map_or(row, |s| s.0);
        self.list.scroll_to_reveal_item(row);
        cx.notify();
    }

    /// ⌘↵: comment on the selection, or on the cursor's line when nothing is selected.
    pub fn comment_here(&mut self, cx: &mut Context<Self>) {
        if self.mode != ViewMode::Branch {
            self.error = Some("Comments are added to the whole branch: press \"← All changes\" first".into());
            return cx.notify();
        }
        if self.sel.is_none()
            && let Some(c) = &self.cursor
        {
            self.sel = Some(Sel { path: c.path.clone(), side: c.side, anchor: c.no, head: c.no });
        }
        self.start_composer(cx);
    }

    pub fn start_composer(&mut self, cx: &mut Context<Self>) {
        if let Some(sel) = self.sel.clone() {
            let focus = cx.focus_handle().tab_stop(true);
            self.pending_focus = Some(focus.clone());
            self.composer = Some(Composer {
                focus,
                sel,
                text: String::new(),
                caret: Caret::default(),
                kind: Kind::Confusion,
            });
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

    pub fn compare(&mut self, base: Option<&str>, cx: &mut Context<Self>) {
        if self.composer.is_some() {
            return;
        }
        // Branch compares include uncommitted work; the last commit is exactly `HEAD~1..HEAD`.
        let head = match base {
            Some(LAST_COMMIT) | None => None,
            Some(_) => Some("WORKTREE"),
        };
        let result = Review::load_source(self.review.repo.clone(), base, head, 3)
            .and_then(|review| review.store().map(|store| (review, store)));
        match result {
            Ok((review, store)) => {
                self.head_label = if review.range.head_ref == "WORKTREE" {
                    "Pending changes".into()
                } else if review.range.base_ref == LAST_COMMIT {
                    "Last commit".into()
                } else {
                    self.review
                        .repo
                        .current_branch()
                        .unwrap_or_else(|| "HEAD".into())
                };
                self.colors = review
                    .provenance
                    .commits
                    .iter()
                    .enumerate()
                    .map(|(i, c)| (c.sha.clone(), theme::commit_color(i)))
                    .collect();
                self.view_files = review.files.clone();
                self.review = review;
                self.parent_base = self.review.repo.parent_base().ok().flatten();
                self.compare_open = self.review.files.is_empty();
                self.store = store;
                self.mode = ViewMode::Branch;
                self.pending_review = None;
                self.collapsed.clear();
                self.error = None;
                self.reload_comments();
                self.reload_tour();
                self.apply_filter(cx);
            }
            Err(e) => self.error = Some(format!("{e:#}")),
        }
        cx.notify();
    }

    pub fn submit_composer(&mut self, cx: &mut Context<Self>) {
        let Some(c) = self.composer.clone() else {
            return;
        };
        if c.text.trim().is_empty() {
            return;
        }
        let (s, e) = c.sel.range();
        let path = if c.sel.side == Side::Old {
            self.review
                .files
                .iter()
                .find(|f| f.path() == c.sel.path)
                .and_then(|f| f.old_path.as_deref())
                .unwrap_or(&c.sel.path)
                .to_string()
        } else {
            c.sel.path.clone()
        };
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

    /// Whether a dialog (or the comment box) is up, taking the keyboard from the page behind it.
    pub fn modal_open(&self) -> bool {
        self.compare_open
            || self.settings_ui.is_some()
            || self.palette.is_some()
            || self.composer.is_some()
    }

    /// Called at the top of every render, before any controls are built.
    pub fn prepare_focus(&mut self, window: &mut Window, _cx: &mut Context<Self>) {
        if let Some(handle) = self.pending_focus.take() {
            window.focus(&handle);
        }
        let mut reveal = std::mem::take(&mut self.reveal_next);
        if let Some(claim) = self.list_claim.take() {
            if claim.found() {
                reveal = true;
            } else if claim.seen() && self.page_list(claim.back()) {
                // A page with no controls on it (a long run of unchanged lines): keep going.
                self.list_claim = Some(claim);
            } else if claim.seen() {
                // The end of the list: wrap around like Tab does everywhere else.
                window.focus(&self.focus);
                if claim.back() { window.focus_prev() } else { window.focus_next() }
                reveal = true;
            } else {
                self.list_claim = Some(claim);
            }
        }
        let claim = self.list_claim.clone();
        if let Some(claim) = &claim {
            claim.mark_seen();
            // Nothing else may redraw after this frame; make sure the claim gets its verdict.
            window.on_next_frame(|window, _| window.refresh());
        }
        focus::begin_frame(self.modal_open(), self.keyboard_nav, reveal, claim);
    }

    /// Move the diff from the keyboard.
    fn scroll_diff(&mut self, how: Scroll, cx: &mut Context<Self>) {
        match how {
            Scroll::Page(back) => {
                self.page_list(back);
            }
            Scroll::Top => self.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) }),
            Scroll::Bottom => self.list.scroll_to(ListOffset { item_ix: self.shared.rows.len(), offset_in_item: px(0.) }),
        }
        cx.notify();
    }

    /// Scroll the diff list a page. False if it's already at that end.
    fn page_list(&self, back: bool) -> bool {
        let viewport = self.list.viewport_bounds().size.height;
        let scrolled = -self.list.scroll_px_offset_for_scrollbar().y;
        let room = self.list.max_offset_for_scrollbar().height - scrolled;
        if (back && scrolled <= px(0.)) || (!back && room <= px(1.)) {
            return false;
        }
        self.list.scroll_by(if back { -viewport * 0.9 } else { viewport * 0.9 });
        true
    }

    /// A mouse press: the focus ring is for keyboard users, so drop it.
    pub fn pointer_used(&mut self, cx: &mut Context<Self>) {
        if self.keyboard_nav {
            self.keyboard_nav = false;
            cx.notify();
        }
    }

    /// Focus is on a button, chip or row, rather than the page or a text area. Those own Enter and
    /// Space, and don't take typing.
    fn on_control(&self, window: &Window, cx: &App) -> bool {
        let Some(focused) = window.focused(cx) else {
            return false;
        };
        let text_areas = [
            &self.focus,
            &self.palette_field,
            &self.diff_search_field,
            &self.prompt_field,
            &self.tour_name_field,
            &self.draft_field,
        ];
        !(text_areas.contains(&&focused)
            || self.composer.as_ref().is_some_and(|c| c.focus == focused))
    }

    /// Tab and Shift-Tab. In the palette they step through the results; everywhere else they
    /// move focus to the next control, wrapping at the ends.
    fn move_focus(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.keyboard_nav = true;
        if self.palette.is_some() {
            return self.move_selection(if back { -1 } else { 1 }, cx);
        }
        let from = window.focused(cx);
        if back {
            window.focus_prev();
        } else {
            window.focus_next();
        }
        // Tabbing out of the diff list while more of it is off screen: its controls aren't drawn
        // yet, so scroll to them instead of jumping past them.
        if let (Some(from), Some(to)) = (from, window.focused(cx))
            && !self.modal_open()
            && focus::in_list(&from)
            && !focus::in_list(&to)
            && self.page_list(back)
        {
            window.focus(&from);
            self.list_claim = Some(focus::Claim::new(back, from));
            cx.notify();
            return;
        }
        self.reveal_next = true;
        cx.notify();
    }

    pub fn on_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        // ⌘, ⌃ and ⌥ with Tab belong to the OS (app and window switching).
        if k.key == "tab" && !m.platform && !m.control && !m.alt {
            return self.move_focus(m.shift, window, cx);
        }
        if self.on_control(window, cx) {
            // GPUI clicks the focused control when Enter or Space comes back up. Acting on the
            // press as well would do it twice (and type a space into a comment).
            if matches!(k.key.as_str(), "enter" | "space") && !m.modified() {
                return;
            }
            // And a focused button isn't a text box: keep letters out of whatever dialog is open.
            if self.modal_open() && types_text(k) {
                return;
            }
        }
        if self.compare_open {
            if k.key == "escape" {
                self.compare_open = false;
                cx.notify();
            }
            return;
        }
        if m.platform && !m.shift && k.key == "c" && self.copy_tour_selection(window, cx) {
            return;
        }
        if m.platform && k.key == "k" {
            return self.toggle_palette(cx);
        }
        if m.platform && k.key == "f" && self.settings_ui.is_none() && self.palette.is_none() && self.composer.is_none() {
            return self.open_diff_search(cx);
        }
        if m.platform && k.key == "," {
            return self.toggle_settings(cx);
        }
        if m.platform && k.key == "/" && !self.modal_open() {
            return self.toggle_explorer(Some(window), cx);
        }
        if m.platform {
            // `=` is the unshifted `+` key.
            match k.key.as_str() {
                "=" | "+" => return self.step_font_size(1., cx),
                "-" => return self.step_font_size(-1., cx),
                "0" => return self.set_font_size(DEFAULT_FONT_SIZE, cx),
                _ => {}
            }
        }
        if self.settings_ui.is_some() {
            return self.settings_key(ev, window, cx);
        }
        if self.palette.is_some() {
            return self.palette_key(ev, cx);
        }
        if self.diff_search.is_some() {
            if k.key == "escape" { return self.close_diff_search(cx); }
            if self.diff_search_field.is_focused(window) { return self.diff_search_key(ev, cx); }
        }
        if let Some(c) = &mut self.composer {
            match k.key.as_str() {
                "escape" => return self.cancel_composer(cx),
                "enter" if m.platform || m.control => return self.submit_composer(cx),
                // Tab walks the controls now, so changing the type moves to ⌘[ and ⌘].
                "]" if m.platform => c.kind = cycle_kind(c.kind, false),
                "[" if m.platform => c.kind = cycle_kind(c.kind, true),
                _ => {
                    if !c.caret.apply(&mut c.text, k, true, &mut **cx) {
                        return;
                    }
                }
            }
            cx.notify();
            return;
        }
        let plain = !m.platform && !m.control && !m.alt;
        match k.key.as_str() {
            // `d` hands the keyboard back to the diff from a button or the file tree, so the keys
            // below scroll it.
            "d" if plain => {
                window.focus(&self.focus);
                cx.notify();
            }
            "v" if plain => {
                if let Some(fi) = self.file_at_top() {
                    self.toggle_reviewed(fi, cx);
                }
            }
            "down" if m.platform && m.shift => self.jump_change(false, cx),
            "up" if m.platform && m.shift => self.jump_change(true, cx),
            "down" if m.platform => self.jump_file(false, cx),
            "up" if m.platform => self.jump_file(true, cx),
            "enter" if m.platform && !m.shift => self.comment_here(cx),
            "down" if plain => self.move_cursor(true, m.shift, cx),
            "up" if plain => self.move_cursor(false, m.shift, cx),
            "j" if plain && !m.shift => self.move_cursor(true, false, cx),
            "k" if plain && !m.shift => self.move_cursor(false, false, cx),
            // Space only reaches here with the diff focused; on a control it presses it.
            "pagedown" => self.scroll_diff(Scroll::Page(false), cx),
            "space" if plain => self.scroll_diff(Scroll::Page(m.shift), cx),
            "pageup" => self.scroll_diff(Scroll::Page(true), cx),
            "home" => self.scroll_diff(Scroll::Top, cx),
            "end" => self.scroll_diff(Scroll::Bottom, cx),
            "g" if plain && !m.shift => self.scroll_diff(Scroll::Top, cx),
            "g" if plain => self.scroll_diff(Scroll::Bottom, cx),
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
            // The prompt box starts on the tour the panel is showing.
            let tour = self.settings.tours.iter().position(|t| t.name == self.tour_name).unwrap_or(0);
            self.settings_ui = Some(SettingsState { draft: String::new(), draft_caret: Caret::default(), tour, tour_draft: String::new(), tour_caret: Caret::default(), prompt_caret: Caret::default(), scroll: ScrollHandle::new() });
            self.pending_focus = Some(self.draft_field.clone());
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
        self.apply_filter(cx);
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

    /// The tour preset the settings screen is editing.
    fn edited_tour(&mut self) -> Option<&mut revu_core::TourPreset> {
        let ix = self.settings_ui.as_ref()?.tour;
        self.settings.tours.get_mut(ix)
    }

    pub fn edit_tour(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(ui) = &mut self.settings_ui
            && ix < self.settings.tours.len()
        {
            ui.tour = ix;
            ui.prompt_caret = Caret::default();
            cx.notify();
        }
    }

    pub fn reset_tour_prompt(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.edited_tour() {
            *t = revu_core::TourPreset::overview();
            self.persist();
            cx.notify();
        }
    }

    /// Add a tour named by what's typed in the new-tour box, and start editing its prompt.
    pub fn submit_tour_draft(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = &mut self.settings_ui else { return };
        match self.settings.add_tour(&ui.tour_draft) {
            Ok(ix) => {
                ui.tour = ix;
                ui.tour_draft.clear();
                self.pending_focus = Some(self.prompt_field.clone());
                self.persist();
                self.reload_tour();
            }
            Err(e) => self.error = Some(e),
        }
        cx.notify();
    }

    /// Delete the edited tour's preset. The overview stays; it's what `revu tour prompt` reads.
    /// Tours already saved under that name are left on disk, just no longer shown.
    pub fn delete_tour(&mut self, cx: &mut Context<Self>) {
        let Some(ui) = &mut self.settings_ui else { return };
        if ui.tour == 0 || ui.tour >= self.settings.tours.len() {
            return;
        }
        self.settings.tours.remove(ui.tour);
        ui.tour -= 1;
        self.persist();
        self.reload_tour();
        cx.notify();
    }

    fn settings_key(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let Some(ui) = &mut self.settings_ui else { return };
        // Typing goes to the prompt or the new-tour box while one has focus, and to the pattern box otherwise.
        if self.prompt_field.is_focused(window) {
            // Finishing the edit hands focus to the pattern box, still inside the sheet.
            if k.key == "escape" {
                window.focus(&self.draft_field);
                self.persist();
                return cx.notify();
            }
            let mut caret = std::mem::take(&mut ui.prompt_caret);
            let Some(prompt) = self.edited_tour().map(|t| &mut t.prompt) else { return };
            let before = prompt.clone();
            let handled = caret.apply(prompt, k, true, &mut **cx);
            let changed = *prompt != before;
            if let Some(ui) = &mut self.settings_ui {
                ui.prompt_caret = caret;
            }
            if !handled {
                return;
            }
            if changed {
                self.persist();
            }
            return cx.notify();
        }
        if self.tour_name_field.is_focused(window) {
            match k.key.as_str() {
                "escape" if ui.tour_draft.is_empty() => window.focus(&self.draft_field),
                "escape" => ui.tour_draft.clear(),
                "enter" => return self.submit_tour_draft(cx),
                _ if !ui.tour_caret.apply(&mut ui.tour_draft, k, false, &mut **cx) => return,
                _ => {}
            }
            return cx.notify();
        }
        match k.key.as_str() {
            // First Esc abandons what you were typing; the next closes the screen.
            "escape" if ui.draft.is_empty() => return self.close_settings(cx),
            "escape" => ui.draft.clear(),
            "enter" => return self.submit_ignore_draft(cx),
            _ if !ui.draft_caret.apply(&mut ui.draft, k, false, &mut **cx) => return,
            _ => {}
        }
        cx.notify();
    }

    // ── ⌘K palette ──────────────────────────────────────────────────────────

    pub fn open_diff_search(&mut self, cx: &mut Context<Self>) {
        if self.diff_search.is_none() {
            self.diff_search = Some(DiffSearch { computed: None, query: String::new(), caret: Caret::default(), regex: false, hits: Vec::new(), error: None, selected: 0, visited: false, scroll: ScrollHandle::new() });
        }
        self.pending_focus = Some(self.diff_search_field.clone());
        cx.notify();
    }

    pub fn close_diff_search(&mut self, cx: &mut Context<Self>) {
        self.diff_search = None;
        self.rebuild(true);
        self.pending_focus = Some(self.focus.clone());
        cx.notify();
    }

    pub fn toggle_diff_regex(&mut self, cx: &mut Context<Self>) {
        if let Some(search) = &mut self.diff_search {
            search.regex = !search.regex;
            search.selected = 0;
            search.visited = false;
            self.rebuild(true);
            self.pending_focus = Some(self.diff_search_field.clone());
            cx.notify();
        }
    }

    pub fn select_diff_hit(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(search) = &mut self.diff_search else { return };
        let Some(hit) = search.hits.get(index).cloned() else { return };
        search.selected = index;
        search.visited = true;
        search.scroll.scroll_to_item(index % HIT_PAGE);
        if let Some(row) = self.row_of(Spot::Line(hit.file, hit.hunk, hit.line)) {
            self.list.scroll_to(ListOffset { item_ix: row.saturating_sub(3), offset_in_item: px(0.) });
        }
        cx.notify();
    }

    fn diff_search_key(&mut self, ev: &KeyDownEvent, cx: &mut Context<Self>) {
        let k = &ev.keystroke;
        let m = k.modifiers;
        if m.platform && k.key == "r" { return self.toggle_diff_regex(cx); }
        if matches!(k.key.as_str(), "enter" | "down" | "up") {
            let search = self.diff_search.as_ref().unwrap();
            if search.hits.is_empty() { return; }
            let next = if !search.visited { 0 } else {
                let delta = if k.key == "up" || m.shift { search.hits.len() - 1 } else { 1 };
                (search.selected + delta) % search.hits.len()
            };
            return self.select_diff_hit(next, cx);
        }
        let search = self.diff_search.as_mut().unwrap();
        let before = search.query.clone();
        if !search.caret.apply(&mut search.query, k, false, &mut **cx) {
            return;
        }
        // Moving the caret or copying doesn't change what's searched for.
        if search.query == before {
            return cx.notify();
        }
        search.selected = 0;
        search.visited = false;
        self.rebuild(true);
        cx.notify();
    }

    pub fn toggle_palette(&mut self, cx: &mut Context<Self>) {
        if self.palette.is_some() {
            self.close_palette(cx);
        } else {
            let sections = palette::search(self, "");
            self.settings_ui = None;
            self.palette = Some(PaletteState { query: String::new(), caret: Caret::default(), selected: 0, sections, scroll: ScrollHandle::new() });
            self.pending_focus = Some(self.palette_field.clone());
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
        let before = p.query.clone();
        if !p.caret.apply(&mut p.query, k, false, &mut **cx) {
            return;
        }
        if p.query == before {
            return cx.notify();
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
                Cmd::FontLarger => self.step_font_size(1., cx),
                Cmd::FontSmaller => self.step_font_size(-1., cx),
                Cmd::FontReset => self.set_font_size(DEFAULT_FONT_SIZE, cx),
                Cmd::ToggleExplorer => self.toggle_explorer(None, cx),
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
        let cursor = self.cursor.clone();
        let composer = self.composer.clone();
        let app = cx.weak_entity();
        let app_weak = app.clone();
        let hscroll = self.hscroll;
        let width = self.diff_width.clone();
        let (runs, tour_sel) = (self.tour_runs.clone(), self.tour_sel);
        let rows = list(self.list.clone(), move |ix, _window, _cx| {
            view::render_row(ix, &shared, sel.as_ref(), cursor.as_ref(), composer.as_ref(), hscroll, (&runs, tour_sel.as_ref()), &app)
        })
        .size_full();
        // Tour text records where it's painted, so each frame starts from nothing. This paints before the rows do.
        let fresh = self.tour_runs.clone();
        let reset = gpui::canvas(|_, _, _| {}, move |_, _, _, _| fresh.clear()).absolute().size_full();
        // The list is as wide as the pane, so a zero-cost canvas over it tells us how much code fits.
        let probe = gpui::canvas(move |bounds, _, _| width.set(bounds.size.width), |_, _, _, _| {}).absolute().size_full();
        let pinned = self.pinned_file().map(|(fi, top)| {
            // Over the list, and a mouse that lands on it is not also a mouse on the rows beneath
            // (the wheel still gets through, so the list keeps scrolling).
            gpui::div()
                .absolute()
                .top(px(top))
                .left_0()
                .w_full()
                .block_mouse_except_scroll()
                .child(view::file_header(&self.shared, fi, &app_weak, true))
        });
        gpui::div().relative().overflow_hidden().size_full().child(reset).child(rows).child(probe).children(pinned).into_any_element()
    }

    /// The file header to pin over the top of the diff, and how far down (≤ 0) to draw it.
    ///
    /// That's the last header the list has scrolled past. The next file's header pushes it up and
    /// out as it arrives, so the two never overlap.
    fn pinned_file(&self) -> Option<(usize, f32)> {
        let (pad, head) = (view::FILE_HEAD_PAD, view::FILE_HEAD_HEIGHT);
        let rows = &self.shared.rows;
        let top = self.list.logical_scroll_top();
        let at = top.item_ix.min(rows.len().checked_sub(1)?);
        let header_at_or_before = |ix: usize| rows[..=ix].iter().rposition(|r| matches!(r, Row::File(_)));
        let mut file_row = header_at_or_before(at)?;
        // Where the next file's bar sits below the top edge, if we can tell.
        let mut next_bar = None;
        if file_row == at && f32::from(top.offset_in_item) <= pad {
            // This file's own bar hasn't reached the top yet, so the file before it is still pinned.
            next_bar = Some(pad - f32::from(top.offset_in_item));
            file_row = header_at_or_before(at.checked_sub(1)?)?;
        } else if let Some(offset) = rows[at + 1..].iter().position(|r| matches!(r, Row::File(_))) {
            // Not laid out means far below the screen: nothing to push away.
            next_bar = self.list.bounds_for_item(at + 1 + offset).map(|b| f32::from(b.top() - self.list.viewport_bounds().top()) + pad);
        }
        let Row::File(fi) = rows[file_row] else { return None };
        Some((fi, next_bar.map_or(0., |y| (y - head).min(0.))))
    }

    /// Room for code in one half of the diff: the rest of the row once its gutters are out.
    fn code_width(&self) -> Pixels {
        let full = self.diff_width.get();
        match self.layout {
            Layout::Unified => full - px(view::unified_chrome(self.settings.font_size)),
            Layout::Split => (full - px(funnel::GUTTER)) / 2. - px(view::split_chrome(self.settings.font_size)),
        }
    }

    /// Scroll one half of the diff sideways by `dx` (a wheel delta: positive moves the content right).
    pub fn scroll_x(&mut self, half: usize, dx: Pixels, window: &Window, cx: &mut Context<Self>) {
        let advance = window
            .text_system()
            .advance(window.text_system().resolve_font(&self.shared.font), px(self.settings.font_size), 'm')
            .map_or(px(self.settings.font_size * 0.6), |s| s.width);
        let reach = (advance * self.max_cols as f32 - self.code_width()).max(px(0.));
        // Old and new are the same code a few lines apart, so in a split they pan together.
        let from = self.hscroll[half.min(1)];
        let next = (from - dx).max(px(0.)).min(reach);
        if next != from {
            match self.layout {
                Layout::Split => self.hscroll = [next; 2],
                Layout::Unified => self.hscroll[0] = next,
            }
            cx.notify();
        }
    }
}

/// The next (or, `back`, previous) comment type, wrapping.
fn cycle_kind(kind: Kind, back: bool) -> Kind {
    const ALL: [Kind; 4] = [Kind::Confusion, Kind::Question, Kind::Concern, Kind::Note];
    let at = ALL.iter().position(|k| *k == kind).unwrap_or(0);
    ALL[(at + if back { ALL.len() - 1 } else { 1 }) % ALL.len()]
}

/// Would this key press put a character in (or take one out of) a text box?
fn types_text(k: &Keystroke) -> bool {
    let m = k.modifiers;
    match k.key.as_str() {
        "enter" | "escape" | "tab" => false,
        "backspace" | "delete" => true,
        "v" | "x" | "a" | "z" if m.platform => true,
        _ => k.key_char.is_some() && !m.platform && !m.control,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};
    use revu_core::{Author, Repo};
    use std::path::Path;
    use std::process::Command;

    #[test]
    fn diff_search_finds_each_token_and_reports_bad_regex() {
        let files = revu_core::diff::parse_unified("diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-Token token\n+token TOKEN\n");
        let hits = find_diff_hits(&files, "token", false).unwrap();
        assert_eq!(hits.len(), 4);
        assert_eq!(hits[0].range, 0..5);
        assert_eq!(hits[1].range, 6..11);
        assert_eq!(find_diff_hits(&files, "T[A-Z]+", true).unwrap().len(), 1);
        assert!(find_diff_hits(&files, "(", true).is_err());
        assert!(find_diff_hits(&files, "^", true).unwrap().is_empty());
    }

    /// Each tour cell in the diff, and the line it sits right above (its number on the new side).
    fn cells(app: &ReviewApp) -> Vec<(NoteId, Option<u32>)> {
        let rows = &app.shared.rows;
        app.shared.note_rows.iter().map(|&(ix, note)| {
            let line = match rows.get(ix + 1) {
                Some(Row::Line(f, h, l)) => app.files[*f].hunks[*h].lines[*l].new_lineno,
                Some(Row::Split(f, h, sr)) => sr.right.and_then(|l| app.files[*f].hunks[*h].lines[l].new_lineno),
                _ => None,
            };
            (note, line)
        }).collect()
    }

    /// What the background poll does every couple of seconds, done inline so a test can see the result.
    fn poll_disk_now(app: &mut ReviewApp, cx: &mut Context<ReviewApp>) {
        let found = app.disk_poll().read();
        app.refresh_from_disk(found, cx);
    }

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

    #[gpui::test]
    fn marking_files_reviewed_folds_them_and_persists(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let rows_of = |app: &ReviewApp, fi: usize| app.shared.rows.iter().filter(|r| match r {
            Row::File(f) | Row::Hunk(f, _) | Row::Line(f, _, _) | Row::Tail(f) => *f == fi,
            _ => false,
        }).count();
        let users = window.update(cx, |app, _, cx| {
            let users = app.files.iter().position(|f| f.path() == "src/users.rs").unwrap();
            assert!(rows_of(app, users) > 1 && !app.shared.info[users].reviewed);
            app.toggle_reviewed(users, cx);
            assert!(app.shared.info[users].reviewed);
            assert_eq!(rows_of(app, users), 1, "a reviewed file is just its header");
            assert!(!app.shared.rows.iter().any(|r| matches!(r, Row::Thread(_))), "its comments fold away too");
            users
        }).unwrap();
        // Saved: a fresh look at the branch still has the mark.
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let file = review.files.iter().find(|f| f.path() == "src/users.rs").unwrap();
        assert!(revu_core::Reviewed::open(&review.repo, &review.range).unwrap().is_reviewed(file));
        // The header's checkbox is a control of its own: pressing it unmarks without the header's
        // own click (show the full file) also firing.
        while !on(&window, cx, "file-reviewed") || !at(&window, cx).contains(&format!("(\"file-reviewed\", {users})")) {
            press(cx, "tab");
        }
        press(cx, "space");
        window.update(cx, |app, _, _| {
            assert!(!app.shared.info[users].reviewed);
            assert!(rows_of(app, users) > 1);
            assert!(!app.expanded.contains("src/users.rs"));
        }).unwrap();
        // `v` marks the file at the top of the diff.
        press(cx, "d");
        window.update(cx, |app, _, cx| app.scroll_to_file(0, cx)).unwrap();
        cx.run_until_parked();
        press(cx, "v");
        window.update(cx, |app, _, _| assert!(app.shared.info[0].reviewed)).unwrap();
        press(cx, "v");
        window.update(cx, |app, _, _| assert!(!app.shared.info[0].reviewed)).unwrap();
    }

    #[gpui::test]
    fn cmd_arrows_jump_by_file_and_by_change_and_the_tree_shades_what_shows(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let d = tmp.path();
        let long = |edit: bool| (1..=300).map(|i| match i {
            30..=150 | 200 | 202 if edit => format!("changed {i}\n"),
            _ => format!("line {i}\n"),
        }).collect::<String>();
        git(d, &["checkout", "-q", "main"]);
        write(d, "src/zlong.rs", &long(false));
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "long base"]);
        git(d, &["checkout", "-q", "feat"]);
        git(d, &["merge", "-q", "main", "-m", "merge"]);
        write(d, "src/zlong.rs", &long(true));
        git(d, &["commit", "-qam", "edit long"]);
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let top = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.list.logical_scroll_top()).unwrap();
        let headers = window.update(cx, |app, _, _| {
            app.shared.rows.iter().enumerate().filter(|(_, r)| matches!(r, Row::File(_))).map(|(ix, _)| ix).collect::<Vec<_>>()
        }).unwrap();
        assert_eq!(headers.len(), 4);
        // ⌘↓ walks the file headers, and stops at the last one.
        for &h in &headers[1..] {
            press(cx, "cmd-down");
            cx.run_until_parked();
            assert_eq!(top(cx).item_ix, h);
        }
        press(cx, "cmd-down");
        assert_eq!(top(cx).item_ix, headers[3]);
        // ⌘↑ from part way into a file goes back to its header first, then to the one before.
        window.update(cx, |app, _, _| app.list.scroll_by(px(30.))).unwrap();
        press(cx, "cmd-up");
        assert_eq!((top(cx).item_ix, top(cx).offset_in_item), (headers[3], px(0.)));
        press(cx, "cmd-up");
        assert_eq!(top(cx).item_ix, headers[2]);

        // Shift-⌘↓ visits each run of changed lines, including two in one hunk (200 and 202).
        let starts = window.update(cx, |app, _, cx| {
            app.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
            cx.notify();
            app.change_starts()
        }).unwrap();
        let long_file = window.update(cx, |app, _, _| app.files.iter().position(|f| f.path() == "src/zlong.rs").unwrap()).unwrap();
        let in_long = window.update(cx, |app, _, _| starts.iter().filter(|&&ix| matches!(app.shared.rows[ix], Row::Line(f, ..) if f == long_file)).count()).unwrap();
        assert_eq!(in_long, 3, "lines 30-150, line 200 and line 202 are separate changes");
        // From the very top, a change in the first few rows is already on screen, so the first
        // jump goes past it. Each jump puts the change on screen, a few rows down where there's
        // room (at the end of the diff the list can't scroll further, but the change still shows).
        let on_screen = |cx: &mut VisualTestContext, ix: usize| window.update(cx, |app, _, _| {
            let view = app.list.viewport_bounds();
            app.list.bounds_for_item(ix).is_some_and(|b| b.top() >= view.top() && b.bottom() <= view.bottom())
        }).unwrap();
        let mut previous = 0;
        for &start in starts.iter().filter(|&&ix| ix > CHANGE_LEAD) {
            press(cx, "cmd-shift-down");
            cx.run_until_parked();
            let now = top(cx).item_ix;
            assert!(now >= previous && now <= start - CHANGE_LEAD, "row {start}: top {now}");
            assert!(on_screen(cx, start), "change at row {start} is on screen");
            previous = now;
        }
        // Back up from the middle of the long file to the change before.
        window.update(cx, |app, _, cx| {
            app.list.scroll_to(ListOffset { item_ix: starts[starts.len() - 2] - CHANGE_LEAD, offset_in_item: px(0.) });
            cx.notify();
        }).unwrap();
        cx.run_until_parked();
        press(cx, "cmd-shift-up");
        cx.run_until_parked();
        assert_eq!(top(cx).item_ix, starts[starts.len() - 3] - CHANGE_LEAD);

        // The tree shades the files on screen: whole ones strongly, cut-off ones lightly.
        window.update(cx, |app, _, cx| {
            app.list.scroll_to(ListOffset { item_ix: 0, offset_in_item: px(0.) });
            cx.notify();
        }).unwrap();
        cx.run_until_parked();
        let vis = window.update(cx, |app, _, _| app.file_visibility()).unwrap();
        assert_eq!(vis[0], Visibility::Full, "{vis:?}");
        window.update(cx, |app, _, cx| app.scroll_to_file(long_file, cx)).unwrap();
        cx.run_until_parked();
        window.update(cx, |app, _, _| app.list.scroll_by(px(200.))).unwrap();
        cx.run_until_parked();
        let vis = window.update(cx, |app, _, _| app.file_visibility()).unwrap();
        assert_eq!(vis[long_file], Visibility::Partial, "{vis:?}");
        assert!(vis.iter().enumerate().all(|(i, v)| i == long_file || *v != Visibility::Full || i > long_file), "{vis:?}");
        assert!(vis[..long_file].iter().all(|v| *v == Visibility::Hidden), "files above are off screen: {vis:?}");
    }

    #[gpui::test]
    fn d_focuses_the_diff_and_keys_scroll_it(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let long: String = (0..400).map(|i| format!("line {i}\n")).collect();
        write(tmp.path(), "src/zlong.rs", &long);
        git(tmp.path(), &["add", "."]);
        git(tmp.path(), &["commit", "-qm", "long file"]);
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let scrolled = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| -app.list.scroll_px_offset_for_scrollbar().y).unwrap();
        // Focus wanders off to a control...
        while !on(&window, cx, "file") {
            press(cx, "tab");
        }
        // ...and `d` brings the keyboard back to the diff.
        press(cx, "d");
        assert_eq!(at(&window, cx), "page");
        press(cx, "space");
        cx.run_until_parked();
        let after_line = scrolled(cx);
        assert!(after_line > px(0.), "space pages");
        press(cx, "pagedown");
        cx.run_until_parked();
        assert!(scrolled(cx) > after_line, "page down pages");
        press(cx, "end");
        cx.run_until_parked();
        let bottom = scrolled(cx);
        press(cx, "home");
        cx.run_until_parked();
        assert_eq!(scrolled(cx), px(0.));
        assert!(bottom > after_line);
    }

    #[gpui::test]
    fn the_cursor_moves_by_line_selects_and_comments_with_cmd_enter(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let long: String = (0..400).map(|i| format!("line {i}\n")).collect();
        write(tmp.path(), "src/zlong.rs", &long);
        git(tmp.path(), &["add", "."]);
        git(tmp.path(), &["commit", "-qm", "long file"]);
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let cursor = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.cursor.clone()).unwrap();
        let at_line = |path: &str, side: Side, no: u32| Some(Cursor { path: path.into(), side, no });
        // The first ↓ lands on the first line showing; the next moves on, crossing to the side that row has.
        press(cx, "down");
        assert_eq!(cursor(cx), at_line("docs/guide.md", Side::Old, 1));
        press(cx, "j");
        assert_eq!(cursor(cx), at_line("docs/guide.md", Side::New, 1));
        press(cx, "k");
        assert_eq!(cursor(cx), at_line("docs/guide.md", Side::Old, 1));
        while cursor(cx).is_none_or(|c| c.path != "src/users.rs") {
            press(cx, "down");
        }
        // users.rs opens with its removed line, then the three added ones.
        assert_eq!(cursor(cx), at_line("src/users.rs", Side::Old, 1));
        press(cx, "down");
        assert_eq!(cursor(cx), at_line("src/users.rs", Side::New, 1));
        // Shift extends a selection from the cursor; ⌘↵ comments on it.
        press(cx, "shift-down");
        press(cx, "shift-down");
        window.update(cx, |app, _, _| assert_eq!(app.sel.as_ref().unwrap().range(), (1, 3))).unwrap();
        press(cx, "cmd-enter");
        cx.run_until_parked();
        window.update(cx, |app, _, _| assert_eq!(app.composer.as_ref().unwrap().sel.range(), (1, 3))).unwrap();
        press(cx, "escape");
        // A plain move drops the selection; then ⌘↵ comments on just the cursor's line, and ⌘↵ sends.
        press(cx, "up");
        window.update(cx, |app, _, _| assert!(app.sel.is_none())).unwrap();
        assert_eq!(cursor(cx), at_line("src/users.rs", Side::New, 2));
        press(cx, "cmd-enter");
        cx.run_until_parked();
        cx.simulate_input("why two?");
        press(cx, "cmd-enter");
        cx.run_until_parked();
        window.update(cx, |app, _, _| {
            assert!(app.composer.is_none());
            let c = app.store.comments.iter().find(|c| c.body == "why two?").expect("comment saved");
            assert_eq!((c.anchor.path.as_str(), c.anchor.start_line, c.anchor.end_line), ("src/users.rs", 2, 2));
        }).unwrap();
        // Walking down a long file keeps the cursor on screen, scrolling as it goes.
        for _ in 0..80 {
            press(cx, "down");
            cx.run_until_parked();
        }
        let c = cursor(cx).unwrap();
        assert_eq!(c.path, "src/zlong.rs");
        window.update(cx, |app, _, _| {
            let view = app.list.viewport_bounds();
            let row = app.cursor_stops().into_iter().find(|(_, _, n)| n.as_ref() == Some(&c)).unwrap().0;
            let b = app.list.bounds_for_item(row).expect("the cursor's row is laid out");
            assert!(b.top() >= view.top() && b.bottom() <= view.bottom() + px(1.), "cursor row {b:?} is inside {view:?}");
            assert!(app.list.logical_scroll_top().item_ix > 0, "the list scrolled");
        }).unwrap();
    }

    /// The fixture with files tall enough that the list can scroll any file's header to the top.
    fn tall_fixture() -> tempfile::TempDir {
        let tmp = fixture();
        let tall = |name: &str| (0..300).map(|i| format!("{name} {i}\n")).collect::<String>();
        write(tmp.path(), "docs/guide.md", &tall("guide"));
        write(tmp.path(), "src/auth.rs", &tall("auth"));
        write(tmp.path(), "src/zlong.rs", &tall("zlong"));
        git(tmp.path(), &["add", "."]);
        git(tmp.path(), &["commit", "-qm", "tall files"]);
        tmp
    }

    #[gpui::test]
    fn the_cursor_follows_jumps_between_files_and_changes(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = tall_fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let cursor = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.cursor.clone()).unwrap();
        let on = |cx: &mut VisualTestContext, path: &str| cursor(cx).is_some_and(|c| c.path == path);
        // ⌘↓ brings the next file to the top, and the cursor with it.
        press(cx, "cmd-down");
        cx.run_until_parked();
        assert!(on(cx, "src/auth.rs"), "{:?}", cursor(cx));
        press(cx, "cmd-down");
        cx.run_until_parked();
        assert!(on(cx, "src/users.rs"), "{:?}", cursor(cx));
        // ↓ carries on from there, not from wherever the cursor was before the jump.
        press(cx, "down");
        assert!(on(cx, "src/users.rs"));
        press(cx, "cmd-up");
        cx.run_until_parked();
        assert!(on(cx, "src/auth.rs"), "{:?}", cursor(cx));
        // Clicking a file in the sidebar does the same.
        window.update(cx, |app, _, cx| app.goto_file("src/zlong.rs", cx)).unwrap();
        cx.run_until_parked();
        assert!(on(cx, "src/zlong.rs"));
        // ⇧⌘↑ / ⇧⌘↓ land on the first line of a change.
        press(cx, "shift-cmd-up");
        cx.run_until_parked();
        let c = cursor(cx).unwrap();
        window.update(cx, |app, _, _| {
            let row = app.cursor_stops().into_iter().find(|(_, o, n)| o.as_ref() == Some(&c) || n.as_ref() == Some(&c)).unwrap().0;
            assert!(app.change_starts().contains(&row), "{c:?} is on the start of a change");
        }).unwrap();
    }

    #[gpui::test]
    fn the_cursor_keeps_its_place_when_the_comparison_changes(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = tall_fixture();
        let mut edited: Vec<String> = (0..300).map(|i| format!("zlong {i}\n")).collect();
        edited[200] = "changed\n".into();
        write(tmp.path(), "src/zlong.rs", &edited.concat());
        git(tmp.path(), &["commit", "-qam", "touch zlong"]);
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        window.update(cx, |app, _, cx| app.compare(Some(LAST_COMMIT), cx)).unwrap();
        cx.run_until_parked();
        let cursor = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.cursor.clone()).unwrap();
        // The last commit is just the one changed line of zlong.rs; put the cursor on it.
        let want = Cursor { path: "src/zlong.rs".into(), side: Side::New, no: 201 };
        for _ in 0..20 {
            if cursor(cx).as_ref() == Some(&want) {
                break;
            }
            press(cx, "down");
        }
        assert_eq!(cursor(cx), Some(want.clone()));
        // The whole branch is a very different, much taller diff, but the same line is in it:
        // still the cursor's line, with the view scrolled to it instead of reset to the top.
        window.update(cx, |app, _, cx| app.compare(Some("main"), cx)).unwrap();
        cx.run_until_parked();
        assert_eq!(cursor(cx), Some(want));
        window.update(cx, |app, _, _| {
            let row = app.cursor_stops().into_iter().find(|(_, _, n)| n.as_ref() == app.cursor.as_ref()).unwrap().0;
            assert!(row > 300, "the file is far down this view");
            assert_eq!(app.list.logical_scroll_top().item_ix, row - CHANGE_LEAD);
        }).unwrap();
        // A file the new view doesn't have leaves nothing to follow: back at the top, no stale cursor.
        window.update(cx, |app, _, cx| {
            app.cursor = Some(Cursor { path: "src/health.rs".into(), side: Side::New, no: 1 });
            app.compare(Some(LAST_COMMIT), cx);
            assert_eq!(app.cursor, None);
            assert_eq!(app.list.logical_scroll_top().item_ix, 0);
        }).unwrap();
    }

    #[gpui::test]
    fn dragging_the_explorer_edge_resizes_it_within_limits(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1200.), px(700.)));
        cx.run_until_parked();
        let none = gpui::Modifiers::default();
        let left = Some(gpui::MouseButton::Left);
        let width = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.explorer_width(1200.)).unwrap();
        assert_eq!(width(cx), revu_core::settings::DEFAULT_EXPLORER_WIDTH);
        // Grab the strip just right of the explorer and pull it out.
        let y = px(300.);
        cx.simulate_mouse_down(gpui::point(px(282.), y), gpui::MouseButton::Left, none);
        window.update(cx, |app, _, _| assert!(app.resizing_explorer)).unwrap();
        cx.simulate_mouse_move(gpui::point(px(400.), y), left, none);
        assert_eq!(width(cx), 400.);
        // Too far in stops at the minimum; too far out stops at the maximum.
        cx.simulate_mouse_move(gpui::point(px(20.), y), left, none);
        assert_eq!(width(cx), MIN_EXPLORER_WIDTH);
        cx.simulate_mouse_move(gpui::point(px(1190.), y), left, none);
        assert_eq!(width(cx), MAX_EXPLORER_WIDTH);
        cx.simulate_mouse_move(gpui::point(px(450.), y), left, none);
        cx.simulate_mouse_up(gpui::point(px(450.), y), gpui::MouseButton::Left, none);
        window.update(cx, |app, _, _| assert!(!app.resizing_explorer)).unwrap();
        // Letting go is final: a later move without the button doesn't keep dragging.
        cx.simulate_mouse_move(gpui::point(px(700.), y), None, none);
        assert_eq!(width(cx), 450.);
        // A release we never saw (outside the window) ends the drag at the next move.
        cx.simulate_mouse_down(gpui::point(px(452.), y), gpui::MouseButton::Left, none);
        cx.simulate_mouse_move(gpui::point(px(900.), y), None, none);
        window.update(cx, |app, _, _| assert!(!app.resizing_explorer)).unwrap();
        assert_eq!(width(cx), 450.);
        // A narrow window squeezes the saved width rather than the diff, but never below the minimum.
        window.update(cx, |app, _, _| {
            assert_eq!(app.explorer_width(700.), 700. - MIN_DIFF_WIDTH);
            assert_eq!(app.explorer_width(300.), MIN_EXPLORER_WIDTH);
        }).unwrap();
    }

    #[gpui::test]
    fn text_boxes_take_the_usual_editing_keys(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        window.update(cx, |app, _, cx| {
            app.sel = Some(Sel { path: "src/users.rs".into(), side: Side::New, anchor: 1, head: 1 });
            app.start_composer(cx);
        }).unwrap();
        cx.run_until_parked();
        let text = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.composer.as_ref().unwrap().text.clone()).unwrap();
        cx.simulate_input("hello world");
        // The caret moves, and typing lands where it is.
        cx.simulate_keystrokes("left left left left left");
        cx.simulate_input("big ");
        assert_eq!(text(cx), "hello big world");
        // Option moves and deletes by word; shift selects; typing replaces the selection.
        cx.simulate_keystrokes("alt-backspace");
        assert_eq!(text(cx), "hello world");
        cx.simulate_keystrokes("shift-right shift-right shift-right shift-right shift-right");
        cx.simulate_input("there");
        assert_eq!(text(cx), "hello there");
        // Select all, copy it, wipe it, and undo brings it back; paste puts it in again.
        cx.simulate_keystrokes("cmd-a cmd-c");
        assert_eq!(cx.read_from_clipboard().and_then(|i| i.text()).as_deref(), Some("hello there"));
        cx.simulate_keystrokes("backspace");
        assert_eq!(text(cx), "");
        cx.simulate_keystrokes("cmd-z");
        assert_eq!(text(cx), "hello there");
        cx.simulate_keystrokes("cmd-a backspace cmd-v cmd-v");
        assert_eq!(text(cx), "hello therehello there");
        // Lines: Enter adds one, ⌘↑ goes to the very start, ⌘⌫ deletes to the start of a line.
        cx.simulate_keystrokes("enter");
        cx.simulate_input("second");
        cx.simulate_keystrokes("cmd-backspace");
        assert_eq!(text(cx), "hello therehello there\n");
        cx.simulate_keystrokes("cmd-up delete");
        assert_eq!(text(cx), "ello therehello there\n");
    }

    #[gpui::test]
    fn moving_the_caret_in_the_palette_keeps_the_selected_result(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        press(cx, "cmd-k");
        cx.run_until_parked();
        cx.simulate_input("us");
        press(cx, "down");
        let state = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| {
            let p = app.palette.as_ref().unwrap();
            (p.query.clone(), p.selected)
        }).unwrap();
        let (_, selected) = state(cx);
        assert_eq!(selected, 1);
        // Caret moves, select-all and copy aren't edits: the query and the highlighted row stay.
        cx.simulate_keystrokes("left cmd-a cmd-c right");
        assert_eq!(state(cx), ("us".to_string(), 1));
        // Typing in the middle is an edit, so the results start over.
        cx.simulate_keystrokes("left");
        cx.simulate_input("e");
        assert_eq!(state(cx), ("ues".to_string(), 0));
    }

    #[gpui::test]
    fn tour_text_can_be_selected_by_dragging_and_copied(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(1200.), px(800.)));
        window.update(cx, |app, _, cx| {
            app.toggle_tour(cx);
            let mut tour = revu_core::Tour {
                title: "Users API".into(), body: "## How it works\n\nThe list is now typed.".into(), head_sha: String::new(), merge_base: String::new(),
                stops: vec![revu_core::TourStop {
                    title: "Return users".into(), body: "Stop body.".into(), path: "src/users.rs".into(),
                    side: Side::New, start_line: 2, end_line: 3, related: Vec::new(),
                }],
            };
            tour.save(&app.review, "overview").unwrap();
            poll_disk_now(app, cx);
        }).unwrap();
        cx.run_until_parked();
        let none = gpui::Modifiers::default();
        let left = gpui::MouseButton::Left;
        // The overview is the diff's first row. Its runs, in order: the title, the heading, the paragraph.
        let bounds = |cx: &mut VisualTestContext, run: usize| window.update(cx, |app, _, _| app.tour_runs.bounds((0, run))).unwrap().expect("run is on screen");
        let (title, heading, para) = (bounds(cx, 0), bounds(cx, 1), bounds(cx, 2));
        let selected = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.tour_sel.map(|s| app.tour_runs.text(&s))).unwrap();
        // Drag from the start of the title into the middle of the paragraph.
        let start = gpui::point(title.left() + px(1.), title.center().y);
        cx.simulate_mouse_down(start, left, none);
        cx.simulate_mouse_move(gpui::point(para.left() + px(40.), para.center().y), Some(left), none);
        cx.simulate_mouse_up(gpui::point(para.left() + px(40.), para.center().y), left, none);
        cx.run_until_parked();
        let text = selected(cx).expect("something is selected");
        assert!(text.starts_with("Users API\n\nHow it works\n\nThe"), "{text:?}");
        assert!(text.len() < "Users API\n\nHow it works\n\nThe list is now typed.".len(), "{text:?}");
        // ⌘C puts exactly that on the clipboard.
        cx.simulate_keystrokes("cmd-c");
        assert_eq!(cx.read_from_clipboard().and_then(|i| i.text()), Some(text));
        // A double click takes a word; a click on blank space lets go.
        let at = gpui::point(heading.left() + px(2.), heading.center().y);
        cx.simulate_event(gpui::MouseDownEvent { position: at, modifiers: none, button: left, click_count: 2, first_mouse: false });
        assert_eq!(selected(cx).as_deref(), Some("How"));
        // (The outline at the left has no selectable text; the stop's cell is somewhere in the diff.)
        cx.simulate_mouse_down(gpui::point(px(100.), px(700.)), left, none);
        assert_eq!(selected(cx), None);
    }

    #[gpui::test]
    fn finding_in_diff_opens_results_and_jumps(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        press(cx, "cmd-f");
        assert!(on(&window, cx, "diff-search-field"));
        cx.simulate_input("vec");
        window.update(cx, |app, _, _| {
            let search = app.diff_search.as_ref().unwrap();
            assert_eq!(search.hits.len(), 2);
            assert_eq!(app.shared.search.len(), 2);
        }).unwrap();
        press(cx, "enter");
        window.update(cx, |app, _, _| {
            let hit = &app.diff_search.as_ref().unwrap().hits[0];
            assert!(app.row_of(Spot::Line(hit.file, hit.hunk, hit.line)).is_some());
            assert_eq!(app.diff_search.as_ref().unwrap().selected, 0);
        }).unwrap();
        press(cx, "enter");
        window.update(cx, |app, _, _| assert_eq!(app.diff_search.as_ref().unwrap().selected, 1)).unwrap();
        press(cx, "cmd-r");
        window.update(cx, |app, _, _| assert!(app.diff_search.as_ref().unwrap().regex)).unwrap();
        press(cx, "escape");
        window.update(cx, |app, _, _| {
            assert!(app.diff_search.is_none());
            assert!(app.shared.search.is_empty());
        }).unwrap();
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
    fn compare_picker_changes_review(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Dark);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        window
            .update(cx, |app, _, cx| app.compare(Some("main"), cx))
            .unwrap();
        window
            .update(cx, |app, _, _| {
                assert_eq!(app.review.range.base_ref, "main")
            })
            .unwrap();
        window
            .update(cx, |app, _, cx| {
                app.compare(Some(LAST_COMMIT), cx);
                assert_eq!(app.review.range.base_ref, "HEAD~1");
                assert_eq!(app.review.range.head_ref, "HEAD");
                assert_eq!(app.head_label, "Last commit");
            })
            .unwrap();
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
                    related: vec![revu_core::tour::TourLocation { path: "src/users.rs".into(), side: Side::New, start_line: 1, end_line: 1 }],
                }],
            };
            tour.save(&app.review, "overview").unwrap();
            poll_disk_now(app, cx);
            assert_eq!(app.tour.as_ref().unwrap().title, "Users API");
            // The tour is part of the diff: the overview opens it, and the stop sits just above
            // the first line it covers (users.rs line 2), which is also washed with color.
            assert_eq!(cells(app), [(NoteId::Overview, None), (NoteId::Stop(0), Some(2))]);
            let users = app.files.iter().position(|f| f.path() == "src/users.rs").unwrap();
            assert!(app.shared.notes.as_ref().unwrap().covers(users, Side::New, 3));
            assert!(matches!(app.shared.rows[0], Row::Note(NoteId::Overview)));
            // A split layout puts it above the same line.
            app.set_layout(Layout::Split, cx);
            assert_eq!(cells(app), [(NoteId::Overview, None), (NoteId::Stop(0), Some(2))]);
            app.set_layout(Layout::Unified, cx);
            // The Files tab is the plain diff again.
            app.toggle_tour(cx);
            assert!(app.shared.note_rows.is_empty() && app.shared.notes.is_none());
            app.toggle_tour(cx);
            assert_eq!(app.shared.note_rows.len(), 2);
            // A second kind of tour: the diff shows one at a time.
            app.settings.add_tour("security").unwrap();
            let mut security = tour.clone();
            security.title = "Security pass".into();
            security.save(&app.review, "security").unwrap();
            poll_disk_now(app, cx);
            assert_eq!(app.tours_saved, HashSet::from(["overview".to_string(), "security".to_string()]));
            app.select_tour("security", cx);
            assert_eq!(app.tour.as_ref().unwrap().title, "Security pass");
            assert_eq!(app.shared.notes.as_ref().unwrap().tour.title, "Security pass");
            app.select_tour("overview", cx);
            assert_eq!(app.shared.notes.as_ref().unwrap().tour.title, "Users API");
            // A stop whose file the ignore patterns hide has no cell; one commit alone has none at all.
            app.sel = None;
            app.settings.add_ignore("src/");
            app.ignore_changed(cx);
            assert!(app.hides("src/users.rs"));
            assert_eq!(cells(app), [(NoteId::Overview, None)]);
            app.set_mode(ViewMode::Commit(app.review.range.head_sha.clone()), cx);
            assert!(app.shared.note_rows.is_empty());
            // Going to the stop shows the branch and the hidden file again, and lands on its cell.
            app.tour_goto(NoteId::Stop(0), cx);
            assert_eq!(app.mode, ViewMode::Branch);
            assert!(!app.hides("src/users.rs"));
            let at = app.shared.note_rows.iter().find(|(_, n)| *n == NoteId::Stop(0)).unwrap().0;
            assert_eq!(app.list.logical_scroll_top().item_ix, at);
            assert_eq!(app.current_note(), Some(NoteId::Stop(0)));
            // A related location selects its lines.
            app.tour_goto_code(tour.stops[0].related[0].clone(), cx);
            assert_eq!(app.sel.as_ref().unwrap().range(), (1, 1));
            assert_eq!(app.sel.as_ref().unwrap().path, "src/users.rs");
            // Reimported tours replace the diff's cells live.
            tour.title = "Updated tour".into();
            tour.save(&app.review, "overview").unwrap();
            poll_disk_now(app, cx);
            assert_eq!(app.tour.as_ref().unwrap().title, "Updated tour");
            assert_eq!(app.shared.notes.as_ref().unwrap().tour.title, "Updated tour");
            // Commits the tour wasn't written for leave its cells stacked at the top, unattached.
            git(tmp.path(), &["commit", "--allow-empty", "-qm", "advance head"]);
            poll_disk_now(app, cx);
            assert!(app.tour_stale);
            assert!(app.shared.notes.as_ref().unwrap().stale);
            assert!(matches!(app.shared.rows[..2], [Row::Note(NoteId::Overview), Row::Note(NoteId::Stop(0))]));
            app.sel = None;
            app.tour_goto_code(tour.stops[0].related[0].clone(), cx);
            assert!(app.sel.is_none(), "stale tour must not select current code");
            app.open_settings(cx);
        }).unwrap();
        // Editing the prompt means it has focus (a click or Tab puts it there).
        cx.run_until_parked();
        window.update(cx, |app, window, _| window.focus(&app.prompt_field)).unwrap();
        cx.simulate_keystrokes("cmd-a backspace");
        cx.simulate_input("Explain the architecture");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("Include a diagram");
        window.update(cx, |app, _, cx| {
            assert_eq!(app.settings.tours[0].prompt, "Explain the architecture\nInclude a diagram");
            app.reset_tour_prompt(cx);
            assert_eq!(app.settings.tours[0].prompt, revu_core::tour::DEFAULT_PROMPT);
        }).unwrap();
        // Name a new tour, and typing then goes to its prompt.
        window.update(cx, |app, window, _| window.focus(&app.tour_name_field)).unwrap();
        cx.simulate_input("Perf");
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        cx.simulate_input("Find hot loops");
        window.update(cx, |app, _, cx| {
            assert_eq!(app.settings.tour("perf").unwrap().prompt, "Find hot loops");
            assert_eq!(app.settings_ui.as_ref().unwrap().tour, 2);
            // Deleting the tour on screen falls back to the overview.
            app.select_tour("security", cx);
            app.edit_tour(1, cx);
            app.delete_tour(cx);
            assert!(app.settings.tour("security").is_none());
            assert_eq!(app.tour_name, "overview");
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

    #[gpui::test]
    fn font_settings_apply_to_the_diff_and_are_saved(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = lock_fixture();
        let cfg = tempfile::tempdir().unwrap();
        let settings_path = cfg.path().join("settings.json");
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let store = review.store().unwrap();
        let launch = Launch { settings_path: Some(settings_path.clone()), ..Launch::default() };
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, launch, window, cx));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.simulate_resize(gpui::size(px(900.), px(600.)));
        let line_height = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            window
                .update(cx, |app, _, _| {
                    let ix = app.shared.rows.iter().position(|r| matches!(r, Row::Line(..))).unwrap();
                    app.list.bounds_for_item(ix).unwrap().size.height
                })
                .unwrap()
        };
        let saved = || Settings::load(&settings_path).0.font_size;

        assert_eq!(line_height(cx), px(20.));
        cx.simulate_keystrokes("cmd-= cmd-=");
        assert_eq!((line_height(cx), saved()), (px(23.), 14.5));
        cx.simulate_keystrokes("cmd--");
        assert_eq!(saved(), 13.5);
        cx.simulate_keystrokes("cmd-0");
        assert_eq!((line_height(cx), saved()), (px(20.), DEFAULT_FONT_SIZE));

        window.update(cx, |app, _, cx| app.set_font_size(1000., cx)).unwrap();
        assert_eq!(saved(), MAX_FONT_SIZE);

        // The family is saved and reaches the rows being drawn, with any Nerd Font behind it.
        window
            .update(cx, |app, _, cx| {
                app.installed_fonts = ["Menlo", "Monaco", "Symbols Nerd Font Mono"].map(String::from).to_vec();
                app.set_font_family("Monaco", cx);
                assert_eq!(app.shared.font.family.as_ref(), "Monaco");
                assert_eq!(app.shared.font.fallbacks.as_ref().unwrap().fallback_list(), ["Symbols Nerd Font Mono"]);
            })
            .unwrap();
        assert_eq!(Settings::load(&settings_path).0.font_family, "Monaco");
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
            watch: false,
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

    /// `notes/long.txt` as committed (edits at 10 and 60), plus an uncommitted edit at `extra`.
    fn pending_long(extra: &[usize]) -> String {
        (1..=100)
            .map(|i| match i {
                10 | 60 => format!("line {i} edited\n"),
                _ if extra.contains(&i) => format!("line {i} pending\n"),
                _ => format!("line {i}\n"),
            })
            .collect()
    }

    fn open_pending(tmp: &tempfile::TempDir, watch: bool, cx: &mut TestAppContext) -> gpui::WindowHandle<ReviewApp> {
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), None, Some("WORKTREE"), 3).unwrap();
        let store = review.store().unwrap();
        let launch = Launch { theme: Some(theme::Preset::Light), watch, ..Launch::default() };
        cx.add_window(|window, cx| ReviewApp::new(review, store, launch, window, cx))
    }

    /// What the watcher does once the tree has gone quiet, minus the waiting.
    fn refresh_now(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext) {
        window
            .update(cx, |app, _, cx| {
                let (repo, range) = (app.review.repo.clone(), app.review.range.clone());
                if let Some(fresh) = Review::refreshed(&repo, &range, 3).unwrap() {
                    app.offer_review(fresh, cx);
                }
            })
            .unwrap();
    }

    #[gpui::test]
    fn pending_changes_refresh_without_losing_your_place(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = long_fixture();
        let dir = tmp.path();
        write(dir, "notes/long.txt", &pending_long(&[30]));
        let window = open_pending(&tmp, false, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let long = "notes/long.txt";
        assert_eq!(paths(&window, cx), [long]);

        // Show the whole file and click a line in it.
        window.update(cx, |app, _, cx| app.toggle_full(0, cx)).unwrap();
        window.update(cx, |app, _, cx| app.click_line(long.into(), Side::New, 5, false, cx)).unwrap();
        let whole = shape(&window, cx, long);
        assert_eq!((whole.0, whole.1), (1, 0));

        // A different file changes: it appears, and nothing about `long.txt` moves.
        write(dir, "readme.txt", "hello\n");
        refresh_now(&window, cx);
        assert_eq!(paths(&window, cx), [long, "readme.txt"]);
        assert_eq!(shape(&window, cx, long), whole, "revealed context survives");
        window.update(cx, |app, _, _| assert_eq!(app.sel.as_ref().map(|s| s.range()), Some((5, 5)))).unwrap();

        // Nothing changed since: no work, no reset.
        refresh_now(&window, cx);
        assert_eq!(shape(&window, cx, long), whole);

        // The file itself changes: its diff is new, so the stale selection and reveal go.
        write(dir, "notes/long.txt", &pending_long(&[30, 80]));
        refresh_now(&window, cx);
        let (hunks, hidden, _) = shape(&window, cx, long);
        assert_eq!(hunks, 2);
        assert!(hidden > 0, "it starts from the changes again");
        window.update(cx, |app, _, _| assert!(app.sel.is_none() && app.expanded.is_empty())).unwrap();

        // Mid-comment the diff is held back, so the comment lands on the lines it was written on.
        window.update(cx, |app, _, cx| {
            app.click_line("readme.txt".into(), Side::New, 1, false, cx);
            app.start_composer(cx);
            assert!(app.composer.is_some());
        }).unwrap();
        write(dir, "readme.txt", "hello again\n");
        refresh_now(&window, cx);
        window.update(cx, |app, _, _| {
            assert!(app.pending_review.is_some());
            let readme = app.files.iter().find(|f| f.path() == "readme.txt").unwrap();
            assert!(readme.hunks[0].lines.iter().any(|l| l.text == "hello"), "still the diff the reviewer saw");
        }).unwrap();
        // The next poll after the comment is done picks it up.
        window.update(cx, |app, _, cx| {
            app.composer = None;
            poll_disk_now(app, cx);
            assert!(app.pending_review.is_none());
            let readme = app.files.iter().find(|f| f.path() == "readme.txt").unwrap();
            assert!(readme.hunks[0].lines.iter().any(|l| l.text == "hello again"));
        }).unwrap();

        // Committing moves the base itself; the review follows it and empties out.
        let before = window.update(cx, |app, _, _| app.review.range.base_sha.clone()).unwrap();
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-qm", "land it"]);
        refresh_now(&window, cx);
        assert!(paths(&window, cx).is_empty());
        window.update(cx, |app, _, _| assert_ne!(app.review.range.base_sha, before)).unwrap();
    }

    #[gpui::test]
    fn editing_a_file_updates_the_open_diff(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = long_fixture();
        let dir = tmp.path();
        let window = open_pending(&tmp, true, cx);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        assert!(paths(&window, cx).is_empty());

        // The OS delivers events on its own thread, so poll in real time while stepping the
        // test clock past the quiet period.
        let wait_for = |want: Vec<&str>, cx: &mut VisualTestContext| {
            for _ in 0..200 {
                cx.executor().advance_clock(Duration::from_millis(300));
                cx.run_until_parked();
                if paths(&window, cx) == want {
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            panic!("diff never became {want:?}, is {:?}", paths(&window, cx));
        };
        write(dir, "readme.txt", "edited while open\n");
        wait_for(vec!["readme.txt"], cx);
        // Ignored files are not part of the diff, so writing one changes nothing.
        write(dir, ".gitignore", "*.log\n");
        write(dir, "build.log", "noise\n");
        wait_for(vec![".gitignore", "readme.txt"], cx);
        std::fs::remove_file(dir.join("readme.txt")).unwrap();
        git(dir, &["checkout", "--", "readme.txt"]);
        wait_for(vec![".gitignore"], cx);
    }

    // ── keyboard focus ──────────────────────────────────────────────────────

    /// Where focus is: `"page"` for the review itself, else the element path of the focused control.
    fn at(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext) -> String {
        window
            .update(cx, |app, window, cx| {
                if app.focus.is_focused(window) {
                    "page".to_string()
                } else {
                    focus::seen::focused_path(window, cx).unwrap_or_else(|| "nowhere".into())
                }
            })
            .unwrap()
    }

    /// Is focus on the control with this id (the last part of its path)?
    fn on(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext, id: &str) -> bool {
        at(window, cx).rsplit('/').next().is_some_and(|last| last.contains(&format!("\"{id}\"")))
    }

    /// One key press, as a keyboard does it: Enter and Space also come back up, and that is
    /// when a focused control is clicked.
    fn press(cx: &mut VisualTestContext, key: &str) {
        cx.simulate_keystrokes(key);
        if matches!(key, "enter" | "space") {
            cx.simulate_event(gpui::KeyUpEvent { keystroke: Keystroke::parse(key).unwrap() });
        }
    }

    /// Tab until focus is back where it started; every stop visited, in order.
    fn tab_cycle(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext) -> Vec<String> {
        press(cx, "tab");
        let first = at(window, cx);
        assert_ne!(first, "page", "Tab must leave the page and land on a control");
        let mut stops = vec![first.clone()];
        for _ in 0..600 {
            press(cx, "tab");
            let here = at(window, cx);
            if here == first {
                return stops;
            }
            assert!(!stops.contains(&here), "Tab visited {here} twice before wrapping: {stops:?}");
            stops.push(here);
        }
        panic!("Tab never wrapped around: {stops:?}");
    }

    fn has(stops: &[String], id: &str) -> bool {
        stops.iter().any(|s| s.rsplit('/').next().is_some_and(|last| last.contains(&format!("\"{id}\""))))
    }

    #[gpui::test]
    fn tab_visits_every_page_control_and_wraps(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        assert_eq!(at(&window, cx), "page");

        let stops = tab_cycle(&window, cx);
        for id in [
            "open-palette",
            "open-settings",
            "layout-unified",
            "layout-split",
            "chip",
            "explorer-tree",
            "explorer-flat",
            "files-tab",
            "tour-tab",
            "fold-all",
            "dir",
            "file",
            "resolve",
        ] {
            assert!(has(&stops, id), "Tab never reaches `{id}`: {stops:?}");
        }
        // The header comes before the sidebar, and the sidebar before the diff.
        let first = |id: &str| {
            stops
                .iter()
                .position(|s| {
                    s.rsplit('/')
                        .next()
                        .is_some_and(|l| l.contains(&format!("\"{id}\"")))
                })
                .unwrap()
        };
        assert!(
            first("open-palette") < first("chip")
                && first("chip") < first("fold-all")
                && first("fold-all") < first("resolve")
        );
        // A file whose every line is already showing has nothing to toggle, so its header isn't a stop.
        assert!(!has(&stops, "file-head"), "{stops:?}");

        // Shift-Tab walks the same stops backwards.
        press(cx, "shift-tab");
        assert_eq!(at(&window, cx), *stops.last().unwrap(), "from the first stop, back wraps to the last");
        press(cx, "shift-tab");
        assert_eq!(at(&window, cx), stops[stops.len() - 2]);
    }

    #[gpui::test]
    fn enter_and_space_press_the_focused_control(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        while !on(&window, cx, "layout-split") {
            press(cx, "tab");
        }
        assert_eq!(window.update(cx, |app, _, _| app.layout).unwrap(), Layout::Unified);
        press(cx, "space");
        assert_eq!(window.update(cx, |app, _, _| app.layout).unwrap(), Layout::Split, "space presses a focused button");
        assert!(on(&window, cx, "layout-split"), "pressing a control keeps focus on it");
        press(cx, "shift-tab");
        assert!(on(&window, cx, "layout-unified"));
        press(cx, "enter");
        assert_eq!(window.update(cx, |app, _, _| app.layout).unwrap(), Layout::Unified, "so does enter");

        // A page shortcut still works from a focused control.
        press(cx, "s");
        assert_eq!(window.update(cx, |app, _, _| app.layout).unwrap(), Layout::Split);
    }

    #[gpui::test]
    fn settings_tab_order_and_text_areas(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let page = tab_cycle(&window, cx);
        window.update(cx, |app, window, _| window.focus(&app.focus)).unwrap();

        cx.simulate_keystrokes("cmd-,");
        cx.run_until_parked();
        assert!(on(&window, cx, "ignore-pattern-input"), "the pattern box is focused on open: {}", at(&window, cx));
        cx.simulate_input("*.snap");
        assert_eq!(window.update(cx, |app, _, _| app.settings_ui.as_ref().unwrap().draft.clone()).unwrap(), "*.snap");

        let stops = tab_cycle(&window, cx);
        for id in [
            "tour-preset", "tour-prompt-input", "reset-tour-prompt", "tour-name-input", "add-tour", "theme-card", "layout-unified", "layout-split",
            "show-ignored-switch", "pattern-remove", "ignore-pattern-input", "add-pattern", "reset-ignore",
        ] {
            assert!(has(&stops, id), "settings stop `{id}` missing: {stops:?}");
        }
        assert!(stops.iter().all(|s| s.contains("settings-box")), "every stop is inside the sheet: {stops:?}");
        assert!(stops.iter().all(|s| !page.contains(s)), "focus leaked to the page: {stops:?}");
        let pos = |id: &str| stops.iter().position(|s| s.rsplit('/').next().is_some_and(|l| l.contains(&format!("\"{id}\"")))).unwrap();
        assert!(pos("tour-prompt-input") < pos("theme-card") && pos("theme-card") < pos("show-ignored-switch"));

        // Typing goes where focus is: the prompt when it has focus...
        while !on(&window, cx, "tour-prompt-input") {
            press(cx, "tab");
        }
        let prompt = window.update(cx, |app, _, _| app.settings.tours[0].prompt.clone()).unwrap();
        cx.simulate_input("Q");
        assert_eq!(window.update(cx, |app, _, _| app.settings.tours[0].prompt.clone()).unwrap(), format!("{prompt}Q"));
        assert_eq!(window.update(cx, |app, _, _| app.settings_ui.as_ref().unwrap().draft.clone()).unwrap(), "*.snap", "not the pattern box");
        // ...esc finishes editing without closing the sheet...
        press(cx, "escape");
        assert!(on(&window, cx, "ignore-pattern-input"));
        assert!(window.update(cx, |app, _, _| app.settings_ui.is_some()).unwrap());
        // ...and a button takes no typing at all.
        while !on(&window, cx, "reset-tour-prompt") {
            press(cx, "tab");
        }
        cx.simulate_input("nope");
        assert_eq!(window.update(cx, |app, _, _| app.settings_ui.as_ref().unwrap().draft.clone()).unwrap(), "*.snap");
        assert_eq!(window.update(cx, |app, _, _| app.settings.tours[0].prompt.clone()).unwrap(), format!("{prompt}Q"));
        press(cx, "enter");
        assert_eq!(window.update(cx, |app, _, _| app.settings.tours[0].prompt.clone()).unwrap(), revu_core::tour::DEFAULT_PROMPT, "Enter pressed Reset prompt");

        // Esc closes the sheet (the draft first clears), and focus returns to the page.
        press(cx, "escape");
        press(cx, "escape");
        cx.run_until_parked();
        assert!(window.update(cx, |app, _, _| app.settings_ui.is_none()).unwrap());
        assert_eq!(at(&window, cx), "page");
    }

    #[gpui::test]
    fn the_palette_steps_results_with_tab(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        cx.simulate_keystrokes("cmd-k");
        cx.run_until_parked();
        let selected = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.palette.as_ref().unwrap().selected).unwrap();
        assert_eq!(selected(cx), 0);
        press(cx, "tab");
        assert_eq!(selected(cx), 1);
        press(cx, "tab");
        assert_eq!(selected(cx), 2);
        press(cx, "shift-tab");
        assert_eq!(selected(cx), 1);
        press(cx, "shift-tab");
        press(cx, "shift-tab");
        assert!(selected(cx) > 2, "Shift-Tab wraps to the last result");
        assert!(window.update(cx, |app, window, _| app.palette_field.is_focused(window)).unwrap(), "focus stays in the search box");
        cx.simulate_input("users");
        assert_eq!(window.update(cx, |app, _, _| app.palette.as_ref().unwrap().query.clone()).unwrap(), "users");
        press(cx, "escape");
        cx.run_until_parked();
        assert_eq!(at(&window, cx), "page");
    }

    #[gpui::test]
    fn the_comment_box_owns_tab_and_keeps_text_safe(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        window
            .update(cx, |app, _, cx| {
                app.click_line("src/users.rs".into(), Side::New, 2, false, cx);
                app.start_composer(cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(on(&window, cx, "composer-text"), "the comment box starts focused: {}", at(&window, cx));
        cx.simulate_input("why?");
        let text = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.composer.as_ref().unwrap().text.clone()).unwrap();
        let kind = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.composer.as_ref().unwrap().kind).unwrap();
        assert_eq!(text(cx), "why?");
        assert_eq!(kind(cx), Kind::Confusion);

        // Tab moves between the box's controls; it no longer changes the type.
        let stops = tab_cycle(&window, cx);
        assert_eq!(kind(cx), Kind::Confusion);
        for id in ["kind", "composer-text", "cancel", "send"] {
            assert!(has(&stops, id), "comment box stop `{id}` missing: {stops:?}");
        }
        assert_eq!(stops.len(), 7, "four types, the text, cancel, send: {stops:?}");
        // Nothing from the page behind it can be reached.
        for forbidden in [
            "open-palette",
            "file",
            "chip",
            "fold-all",
            "file-head",
            "expand",
        ] {
            assert!(
                !has(&stops, forbidden),
                "`{forbidden}` is reachable behind the comment box: {stops:?}"
            );
        }

        // ⌘] / ⌘[ are the new way to change type.
        cx.simulate_keystrokes("cmd-]");
        assert_eq!(kind(cx), Kind::Question);
        cx.simulate_keystrokes("cmd-[ cmd-[");
        assert_eq!(kind(cx), Kind::Note);

        // A focused type chip is a button: Space picks it and types nothing.
        while !on(&window, cx, "kind") {
            press(cx, "tab");
        }
        press(cx, "space");
        assert_eq!(text(cx), "why?", "space on a chip must not type a space");
        cx.simulate_input("xyz");
        assert_eq!(text(cx), "why?", "letters aren't text while a chip has focus");

        // Back in the box, typing resumes; Enter there is a newline, not a click.
        while !on(&window, cx, "composer-text") {
            press(cx, "tab");
        }
        cx.simulate_input("!");
        press(cx, "enter");
        assert_eq!(text(cx), "why?!\n");

        // Cancel by keyboard.
        while !on(&window, cx, "cancel") {
            press(cx, "tab");
        }
        press(cx, "enter");
        cx.run_until_parked();
        assert!(window.update(cx, |app, _, _| app.composer.is_none()).unwrap());
        assert_eq!(at(&window, cx), "page");
    }

    /// Draw a frame, then the one a mid-frame scroll asks for. (A real window gets both from its
    /// display link; the test platform only draws when told.)
    fn settle(_window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext) {
        for _ in 0..2 {
            cx.update(|window, cx| window.draw(cx).clear());
        }
    }

    /// The number in the last part of a path like `NamedInteger("file", 17)`.
    fn index_of(path: &str) -> Option<usize> {
        path.rsplit('/').next()?.rsplit_once(", ")?.1.trim_end_matches(')').parse().ok()
    }

    fn many_files() -> tempfile::TempDir {
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        for i in 0..60 {
            write(d, &format!("pkg/file{i:02}.txt"), "one\n");
        }
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "base"]);
        git(d, &["checkout", "-qb", "feat"]);
        for i in 0..60 {
            write(d, &format!("pkg/file{i:02}.txt"), "two\n");
        }
        git(d, &["commit", "-qam", "edit all"]);
        tmp
    }

    /// Is sidebar row `ix` fully inside the sidebar's viewport? (GPUI records child bounds without
    /// the scroll offset applied, so add it back to get where the row really is.)
    fn sidebar_row_in_view(window: &gpui::WindowHandle<ReviewApp>, cx: &mut VisualTestContext, ix: usize) -> Result<(), String> {
        window
            .update(cx, |app, _, _| {
                let (view, offset) = (app.sidebar_scroll.bounds(), app.sidebar_scroll.offset().y);
                let row = app.sidebar_scroll.bounds_for_item(ix).ok_or("the focused row was never laid out")?;
                let (top, bottom) = (row.top() + offset, row.bottom() + offset);
                if top >= view.top() && bottom <= view.bottom() {
                    Ok(())
                } else {
                    Err(format!("row {ix} spans {top:?}..{bottom:?}, outside the sidebar's {:?}..{:?}", view.top(), view.bottom()))
                }
            })
            .unwrap()
    }

    #[gpui::test]
    fn tabbing_keeps_the_focused_sidebar_row_in_view(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = many_files();
        let review = Review::load(Repo::discover(tmp.path()).unwrap(), Some("main"), None, 3).unwrap();
        let store = review.store().unwrap();
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, Launch::default(), window, cx));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        settle(&window, cx);

        // At every stop in the tree, the focused row is fully inside the sidebar, going down...
        let mut rows_checked = 0;
        for _ in 0..150 {
            press(cx, "tab");
            settle(&window, cx);
            let here = at(&window, cx);
            // Past the tree's last row (into the diff's controls): the walk down is done.
            let (Some(ix), true) = (index_of(&here), on(&window, cx, "file") || on(&window, cx, "dir")) else {
                if rows_checked > 0 { break; }
                continue;
            };
            sidebar_row_in_view(&window, cx, ix).unwrap();
            rows_checked += 1;
        }
        assert!(rows_checked > 50, "only {rows_checked} sidebar rows were checked");
        assert!(window.update(cx, |app, _, _| app.sidebar_scroll.offset().y < gpui::px(-200.)).unwrap(), "the sidebar must have scrolled");

        // ...and coming back up from the bottom.
        window.update(cx, |app, window, _| window.focus(&app.focus)).unwrap();
        for _ in 0..150 {
            press(cx, "shift-tab");
            settle(&window, cx);
            let (Some(ix), true) = (index_of(&at(&window, cx)), on(&window, cx, "file") || on(&window, cx, "dir")) else { continue };
            sidebar_row_in_view(&window, cx, ix).unwrap_or_else(|e| panic!("going up: {e}"));
        }
    }

    #[gpui::test]
    fn tabbing_down_a_long_diff_scrolls_the_list(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        let body = |edited: bool| {
            (1..=2000)
                .map(|i| if edited && i % 50 == 0 { format!("line {i} edited\n") } else { format!("line {i}\n") })
                .collect::<String>()
        };
        git(d, &["init", "-q", "-b", "main"]);
        write(d, "big.txt", &body(false));
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "base"]);
        git(d, &["checkout", "-qb", "feat"]);
        write(d, "big.txt", &body(true));
        git(d, &["commit", "-qam", "edit often"]);
        let review = Review::load(Repo::discover(d).unwrap(), Some("main"), None, 3).unwrap();
        let store = review.store().unwrap();
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, Launch::default(), window, cx));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        settle(&window, cx);

        // Forty hunks, each with its own expand arrows. Only rows near the window exist at any
        // moment, so reaching a deep arrow is only possible if the list follows focus.
        let mut deepest = 0;
        for _ in 0..260 {
            press(cx, "tab");
            settle(&window, cx);
            if on(&window, cx, "expand") {
                // (file * 4096 + hunk) * 2 + direction
                deepest = deepest.max(index_of(&at(&window, cx)).unwrap() / 2);
            }
        }
        assert!(deepest >= 25, "Tab only got as far as hunk {deepest}; the diff list isn't following focus");
        let deep = window.update(cx, |app, _, _| app.list.logical_scroll_top().item_ix).unwrap();
        assert!(deep > 100);

        // And back up again with Shift-Tab: the list follows in reverse.
        for _ in 0..200 {
            press(cx, "shift-tab");
            settle(&window, cx);
        }
        let up = window.update(cx, |app, _, _| app.list.logical_scroll_top().item_ix).unwrap();
        assert!(up < deep, "Shift-Tab left the list at row {up} (was {deep}); it isn't following focus back");
    }
    /// Scroll the wheel sideways at each height down the window until some row takes it.
    fn wheel_sideways(cx: &mut VisualTestContext, x: f32, dx: f32) {
        for y in (80..600).step_by(10) {
            cx.simulate_event(gpui::ScrollWheelEvent {
                position: gpui::point(px(x), px(y as f32)),
                delta: gpui::ScrollDelta::Pixels(gpui::point(px(dx), px(0.))),
                modifiers: gpui::Modifiers::default(),
                touch_phase: gpui::TouchPhase::Moved,
            });
        }
    }

    #[gpui::test]
    fn long_lines_scroll_sideways(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = tempfile::tempdir().unwrap();
        let d = tmp.path();
        git(d, &["init", "-q", "-b", "main"]);
        write(d, "a.txt", "short\n");
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "base"]);
        git(d, &["checkout", "-qb", "feat"]);
        write(d, "a.txt", &format!("short\n{}\n", "wide ".repeat(400)));
        git(d, &["commit", "-qam", "long line"]);
        let review = Review::load(Repo::discover(d).unwrap(), Some("main"), None, 3).unwrap();
        let store = review.store().unwrap();
        let window = cx.add_window(|window, cx| ReviewApp::new(review, store, Launch::default(), window, cx));
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        settle(&window, cx);

        // Unified: one offset; the wheel moves it, and it stops at the end of the longest line.
        wheel_sideways(cx, 400., -30.);
        settle(&window, cx);
        let at = window.update(cx, |app, _, _| app.hscroll[0]).unwrap();
        assert!(at > px(0.), "a sideways wheel over the diff must scroll it");
        for _ in 0..100 {
            wheel_sideways(cx, 400., -400.);
        }
        settle(&window, cx);
        let (end, reach) = window.update(cx, |app, _, _| (app.hscroll[0], px(7.0 * 2000.) )).unwrap();
        assert!(end > at && end < reach, "stops at the end of the line, not further: {end:?}");
        wheel_sideways(cx, 400., 100_000.);
        settle(&window, cx);
        assert_eq!(window.update(cx, |app, _, _| app.hscroll[0]).unwrap(), px(0.), "and back to the start");

        // Split: old and new pan together, whichever half the wheel is over.
        window.update(cx, |app, _, cx| app.set_layout(Layout::Split, cx)).unwrap();
        settle(&window, cx);
        let width = window.update(cx, |app, _, _| app.diff_width.get()).unwrap();
        wheel_sideways(cx, f32::from(width) * 0.9, -50.);
        settle(&window, cx);
        let [left, right] = window.update(cx, |app, _, _| app.hscroll).unwrap();
        assert!(right > px(0.) && left == right, "both halves move together: {left:?} {right:?}");
        // Window coordinates: past the 280px explorer, over the old half.
        wheel_sideways(cx, 280. + f32::from(width) * 0.1, 20.);
        settle(&window, cx);
        let [left2, right2] = window.update(cx, |app, _, _| app.hscroll).unwrap();
        assert!(left2 < left && left2 == right2, "from the left half too: {left2:?} {right2:?}");
    }

    #[gpui::test]
    fn the_file_name_sticks_to_the_top_while_its_file_scrolls(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let d = tmp.path();
        git(d, &["checkout", "-q", "main"]);
        write(d, "src/zlong.rs", &(1..=300).map(|i| format!("line {i}\n")).collect::<String>());
        git(d, &["add", "."]);
        git(d, &["commit", "-qm", "long base"]);
        git(d, &["checkout", "-q", "feat"]);
        git(d, &["merge", "-q", "main", "-m", "merge"]);
        write(d, "src/zlong.rs", &(1..=300).map(|i| if i % 3 == 0 { format!("changed {i}\n") } else { format!("line {i}\n") }).collect::<String>());
        git(d, &["commit", "-qam", "edit long"]);
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        let headers = window.update(cx, |app, _, _| {
            app.shared.rows.iter().enumerate().filter_map(|(ix, r)| if let Row::File(f) = r { Some((ix, *f)) } else { None }).collect::<Vec<_>>()
        }).unwrap();
        let go = |cx: &mut VisualTestContext, item_ix: usize, offset: f32| {
            window.update(cx, |app, _, cx| {
                app.list.scroll_to(ListOffset { item_ix, offset_in_item: px(offset) });
                cx.notify();
            }).unwrap();
            cx.run_until_parked();
            window.update(cx, |app, _, _| app.pinned_file()).unwrap()
        };
        let (last_row, last) = headers[3];
        let (_, third) = headers[2];

        assert_eq!(go(cx, 0, 0.), None, "at the top the real header is showing");
        // Part way down a file, its name is pinned flat against the top.
        assert_eq!(go(cx, last_row + 12, 0.), Some((last, 0.)));
        assert_eq!(go(cx, last_row, 20.), Some((last, 0.)), "once its own bar has scrolled off");
        // As the next file arrives its bar shoves the pinned one up and out; no overlap.
        let (fi, y) = go(cx, last_row, 4.).unwrap();
        assert_eq!(fi, third);
        assert!((y - (-22. - 4.)).abs() < 0.01, "pushed up by the bar coming in: {y}");
    }

    #[gpui::test]
    fn cmd_slash_hides_and_shows_the_explorer(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();
        settle(&window, cx);
        let width = |cx: &mut VisualTestContext| window.update(cx, |app, _, _| app.diff_width.get()).unwrap();
        let narrow = width(cx);
        assert!(has(&tab_cycle(&window, cx), "file"), "the explorer starts open");

        cx.simulate_keystrokes("cmd-/");
        settle(&window, cx);
        assert!(!window.update(cx, |app, _, _| app.explorer_open).unwrap());
        assert!(width(cx) > narrow, "the diff takes the room the explorer gave up");
        let stops = tab_cycle(&window, cx);
        assert!(!has(&stops, "file") && !has(&stops, "explorer-flat"), "a hidden explorer can't be tabbed into: {stops:?}");

        cx.simulate_keystrokes("cmd-/");
        settle(&window, cx);
        assert!(window.update(cx, |app, _, _| app.explorer_open).unwrap());
        assert_eq!(width(cx), narrow, "and it comes back");
    }

    #[gpui::test]
    fn explorer_flips_between_tree_and_flat(cx: &mut TestAppContext) {
        let _turn = one_window_at_a_time();
        let tmp = fixture();
        let window = open(&tmp, cx, theme::Preset::Light);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        cx.run_until_parked();

        let stops = tab_cycle(&window, cx);
        for id in ["explorer-tree", "explorer-flat", "dir", "fold-all"] {
            assert!(has(&stops, id), "tree view is missing `{id}`: {stops:?}");
        }

        window.update(cx, |app, _, cx| app.set_flat_files(true, cx)).unwrap();
        cx.run_until_parked();
        let stops = tab_cycle(&window, cx);
        assert!(has(&stops, "file") && has(&stops, "explorer-tree"), "flat view keeps files and the toggle: {stops:?}");
        assert!(!has(&stops, "dir") && !has(&stops, "fold-all"), "flat view has no directories to fold: {stops:?}");

        window.update(cx, |app, _, cx| app.set_flat_files(false, cx)).unwrap();
        cx.run_until_parked();
        assert!(has(&tab_cycle(&window, cx), "dir"), "and back to the tree");
    }
}
