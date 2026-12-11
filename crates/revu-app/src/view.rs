//! Drawing: rows of the diff list plus the chrome around it.

use crate::app::{Composer, Cursor, EXPAND_STEP, Layout, ReviewApp, Row, Sel, Shared, ViewMode, Visibility};
use crate::edit::Caret;
use crate::focus::{self, Scope, Scroller, field, tab};
use crate::fonts;
use crate::funnel;
use crate::notes::NoteId;
use crate::palette::{self, Tag};
use crate::tour::{Runs, Selection};
use crate::theme::{self, MONO, line_h};
use crate::app::LAST_COMMIT;
use crate::{CompareLastCommit, CompareMain, CompareParent, ComparePending};
use gpui::{
    AnyElement, ClickEvent, Context, CursorStyle, Div, FontStyle, FontWeight, HighlightStyle, Hsla, IntoElement, KeyDownEvent, MouseButton, MouseMoveEvent,
    ParentElement, Pixels, Render, SharedString, Stateful, Styled, StyledText, WeakEntity, Window, combine_highlights, div,
    prelude::*, px,
};
use revu_core::settings::{DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE};
use revu_core::{Funnel, Grow, Kind, LineKind, LineSource, Location, Origin, Side, SplitRow, Status};
use std::time::{SystemTime, UNIX_EPOCH};

fn ago(ts: i64) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    match (now - ts).max(0) {
        0..=59 => "just now".into(),
        d @ 60..=3599 => format!("{}m ago", d / 60),
        d @ 3600..=86399 => format!("{}h ago", d / 3600),
        d => format!("{}d ago", d / 86400),
    }
}

/// Tabs render unpredictably in a proportional-width layout, so expand them.
/// Returns the new text and, for every old byte offset, its offset in the new text
/// (so highlight ranges computed on the original can be remapped).
fn expand_tabs(text: &str) -> (String, Vec<usize>) {
    let mut out = String::with_capacity(text.len());
    let mut map = vec![0usize; text.len() + 1];
    for (i, ch) in text.char_indices() {
        map[i] = out.len();
        if ch == '\t' {
            out.push_str("    ");
        } else {
            out.push(ch);
        }
    }
    map[text.len()] = out.len();
    (out, map)
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Confusion => "Confusion",
        Kind::Question => "Question",
        Kind::Concern => "Concern",
        Kind::Note => "Note",
    }
}

/// A keycap-style hint: `[ ⌘K ]`.
fn kbd(label: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(theme::border())
        .text_size(px(10.5))
        .text_color(theme::dim())
        .child(label.into())
}

/// A text box's contents with the caret drawn where it is (▏), or the selection highlighted.
fn edited_text(text: &str, caret: &Caret) -> StyledText {
    let selected = caret.selection(text);
    if selected.is_empty() {
        let at = caret.position(text);
        StyledText::new(format!("{}\u{258f}{}", &text[..at], &text[at..]))
    } else {
        let style = HighlightStyle { background_color: Some(theme::accent().opacity(0.35)), ..Default::default() };
        StyledText::new(text.to_string()).with_highlights(vec![(selected, style)])
    }
}

/// Left indent of each of a list icon's three bars, in px.
const TREE_ICON: [f32; 3] = [0., 4., 4.];
const FLAT_ICON: [f32; 3] = [0., 0., 0.];

/// A 12px icon of three stacked bars, each indented by `indents`: a nested list or a flat one.
/// Built from plain boxes so it needs no icon font and takes whatever `color` it's given.
fn list_icon(indents: [f32; 3], color: Hsla) -> Div {
    div().flex().flex_col().justify_center().gap(px(2.)).w(px(12.)).h(px(10.)).flex_none().children(
        indents.map(|indent| div().h(px(2.)).ml(px(indent)).w(px(12. - indent)).rounded_full().bg(color)),
    )
}

fn pill(label: impl Into<SharedString>, color: Hsla) -> Div {
    div()
        .px(px(6.))
        .py(px(1.))
        .rounded(px(4.))
        .bg(color.opacity(0.16))
        .text_color(color)
        .text_size(px(10.5))
        .font_weight(FontWeight::SEMIBOLD)
        .child(label.into())
}

/// A bordered button the keyboard can reach: Tab focuses it, Enter or Space click it.
fn button(
    id: impl Into<gpui::ElementId>,
    label: &str,
    color: Hsla,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> focus::Tab {
    let label = label.to_string();
    tab(id, move |d| {
        d.px(px(9.))
            .py(px(3.))
            .rounded(px(5.))
            .border_1()
            .border_color(color.opacity(0.5))
            .text_color(color)
            .text_size(px(11.5))
            .cursor_pointer()
            .hover(move |s| s.bg(color.opacity(0.14)))
            .child(label)
            .on_click(on_click)
    })
}

pub fn render_row(
    ix: usize,
    shared: &Shared,
    sel: Option<&Sel>,
    cursor: Option<&Cursor>,
    composer: Option<&Composer>,
    hscroll: [Pixels; 2],
    reading: Reading,
    app: &WeakEntity<ReviewApp>,
) -> AnyElement {
    // The composer owns the keyboard while it's open; every other row is part of the page.
    // Either way, Tab landing on a control in the list scrolls the list to it.
    let scope = if matches!(shared.rows[ix], Row::Composer) { Scope::Modal } else { Scope::Page };
    let _region = focus::region(scope, Scroller::List);
    match &shared.rows[ix] {
        Row::File(fi) => file_header(shared, *fi, app, false),
        Row::Hunk(fi, hi) => hunk_header(shared, *fi, *hi, app),
        Row::Tail(fi) => tail_bar(shared, *fi, app),
        Row::Line(fi, hi, li) => line_row(ix, shared, *fi, *hi, *li, (sel, cursor), hscroll, app),
        Row::Split(fi, hi, sr) => split_row(ix, shared, (*fi, *hi), *sr, (sel, cursor), hscroll, app),
        Row::Thread(ci) => thread_card(shared, *ci, app),
        Row::SelectBar => select_bar(sel, app),
        Row::Composer => composer_card(composer, app),
        Row::Empty => div().px(px(16.)).py(px(10.)).text_color(theme::dim()).child("Binary file not shown").into_any_element(),
        Row::Note(note) => note_card(ix, shared, *note, reading, app),
    }
}

/// The tour text on screen, and the part of it the reviewer has selected.
pub type Reading<'a> = (&'a Runs, Option<&'a Selection>);

/// The widest a cell grows: prose is easier to read in a column than across a wide diff.
const NOTE_WIDTH: f32 = 880.;

/// A cell of the tour: its Markdown above the code it explains, as in a notebook.
fn note_card(ix: usize, shared: &Shared, note: NoteId, (runs, sel): Reading, app: &WeakEntity<ReviewApp>) -> AnyElement {
    let Some(notes) = shared.notes.as_ref() else { return div().into_any_element() };
    let total = notes.tour.stops.len();
    let (label, title, md_ix, stop) = match note {
        NoteId::Overview => ("OVERVIEW".to_string(), notes.tour.title.as_str(), 0, None),
        NoteId::Stop(i) => {
            let stop = &notes.tour.stops[i];
            (format!("STOP {} OF {total}", notes.number[i]), stop.title.as_str(), i + 1, Some(stop))
        }
    };
    let go = |note: Option<NoteId>, id: &'static str, label: &'static str| {
        note.map(|note| {
            let app = app.clone();
            button((id, ix), label, theme::dim(), move |_ev: &ClickEvent, _w, cx| {
                app.update(cx, |this, cx| this.tour_goto(note, cx)).ok();
            })
        })
    };
    let (prev, next) = (go(notes.neighbor(note, false), "note-prev", "\u{2191} Previous"), go(notes.neighbor(note, true), "note-next", "Next \u{2193}"));
    let accent = theme::accent();
    // Where the cell's code is, and what else it touches. Neither can be trusted once the tour is stale.
    let anchored = !notes.stale;
    let related: Vec<_> = stop.filter(|_| anchored).map(|s| s.related.clone()).unwrap_or_default();
    let content = div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(14.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(accent).child(label))
                .when_some(stop.filter(|_| anchored), |d, s| {
                    d.child(div().min_w_0().truncate().font_family(MONO).text_size(px(11.)).text_color(theme::faint()).child(format!("{}:{}-{}", s.path, s.start_line, s.end_line)))
                })
                .when(notes.stale && matches!(note, NoteId::Overview), |d| {
                    d.child(div().text_size(px(11.)).text_color(theme::rem_fg()).child("This tour was written for other commits, so it isn't placed in the code. Ask your agent to regenerate it."))
                })
                .child(div().flex_1())
                .children(prev)
                .children(next),
        )
        .child(div().text_size(px(17.)).font_weight(FontWeight::BOLD).cursor_text().child(runs.run((ix, 0), title, Vec::new(), sel)))
        .children(notes.content.get(md_ix).map(|m| m.render(runs, sel, (ix, 1))))
        .when(!related.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(6.))
                    .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme::dim()).child("ALSO SEE"))
                    .children(related.into_iter().enumerate().map(|(j, r)| {
                        let app = app.clone();
                        let label = format!("{}:{}-{}", r.path, r.start_line, r.end_line);
                        button(("note-related", ix * 1000 + j), &label, accent, move |_ev: &ClickEvent, _w, cx| {
                            let anchor = r.clone();
                            app.update(cx, |this, cx| this.tour_goto_code(anchor, cx)).ok();
                        })
                    })),
            )
        });
    div()
        .w_full()
        .px(px(14.))
        .py(px(12.))
        .child(
            div()
                .max_w(px(NOTE_WIDTH))
                .flex()
                .overflow_hidden()
                .rounded(px(8.))
                .border_1()
                .border_color(theme::border())
                .bg(theme::panel())
                .child(div().w(px(4.)).flex_none().bg(accent))
                .child(content),
        )
        .into_any_element()
}

/// Vertical room above a file header's bar in the list, and the bar's own height.
pub const FILE_HEAD_PAD: f32 = 14.;
pub const FILE_HEAD_HEIGHT: f32 = 36.;

/// A file's header bar. `pinned` draws the copy that floats over the top of the list while the
/// real one is scrolled away: the same look and clicks, but no padding, and no Tab stops (the
/// real header owns those, and a second one would be visited twice).
pub fn file_header(shared: &Shared, fi: usize, app: &WeakEntity<ReviewApp>, pinned: bool) -> AnyElement {
    let f = &shared.files[fi];
    let info = shared.info[fi];
    // Clicking the header flips between the changes alone and the whole file (a reviewed file
    // shows neither, so its header has nothing to flip).
    let toggle = if info.reviewed {
        None
    } else if f.hidden_total(info.total) > 0 {
        Some("Show full file")
    } else if info.expanded {
        Some("Show changes only")
    } else {
        None
    };
    let app = app.clone();
    let path = f.path();
    let (dir, name) = path.rsplit_once('/').map_or(("", path), |(d, n)| (d, n));
    let open = shared
        .comments
        .iter()
        .filter(|c| c.comment.anchor.path == path && c.comment.status == Status::Open)
        .count();
    let letter = match f.status {
        revu_core::FileStatus::Added => "A",
        revu_core::FileStatus::Modified => "M",
        revu_core::FileStatus::Deleted => "D",
        revu_core::FileStatus::Renamed => "R",
    };
    let (additions, deletions) = (f.additions(), f.deletions());
    let (dir, name, status) = (dir.to_string(), name.to_string(), f.status);
    let reviewed = info.reviewed;
    let mark_app = app.clone();
    // Its own tab stop, and its click doesn't also reach the header's.
    let checkbox = move |d: Stateful<Div>| {
        d.flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .py(px(2.))
            .rounded(px(5.))
            .border_1()
            .border_color(if reviewed { theme::add_fg().opacity(0.5) } else { theme::border() })
            .text_size(px(11.5))
            .text_color(if reviewed { theme::add_fg() } else { theme::dim() })
            .cursor_pointer()
            .hover(|s| s.bg(theme::hover_wash()))
            .on_mouse_down(MouseButton::Left, |_ev, _w, cx| cx.stop_propagation())
            .on_click(move |_ev: &ClickEvent, _w, cx| {
                cx.stop_propagation();
                mark_app.update(cx, |this, cx| this.toggle_reviewed(fi, cx)).ok();
            })
            .child(if reviewed { "\u{2611}" } else { "\u{2610}" })
            .child("Reviewed")
    };
    let checkbox = if pinned { checkbox(div().id(("pinned-reviewed", fi))).into_any_element() } else { tab(("file-reviewed", fi), checkbox).into_any_element() };
    let head = move |d: Stateful<Div>| {
        d.flex()
            .items_center()
            .gap(px(10.))
            .h(px(FILE_HEAD_HEIGHT))
            .px(px(14.))
            .bg(theme::panel())
            .border_y_1()
            .border_color(theme::border())
            .when(toggle.is_some(), |d| {
                d.cursor_pointer().hover(|s| s.bg(theme::raised())).on_click(move |_ev: &ClickEvent, _w, cx| {
                    app.update(cx, |this, cx| this.toggle_full(fi, cx)).ok();
                })
            })
            .child(pill(letter, theme::file_status_color(status)))
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .child(div().text_color(theme::dim()).child(if dir.is_empty() { String::new() } else { format!("{dir}/") }))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name)),
            )
            .child(div().text_color(theme::add_fg()).text_size(px(12.)).child(format!("+{additions}")))
            .child(div().text_color(theme::rem_fg()).text_size(px(12.)).child(format!("−{deletions}")))
            .when(info.ignored, |d| d.child(pill("ignored", theme::dim())))
            .when(open > 0, |d| d.child(pill(format!("{open} open"), theme::kind_color(Kind::Confusion))))
            .child(div().flex_1())
            .when_some(toggle, |d, label| d.child(div().text_size(px(11.)).text_color(theme::dim()).child(label)))
            .child(checkbox)
    };
    // A header with nothing to toggle is just a label, not something to Tab to.
    if pinned {
        return head(div().id(("pinned-head", fi))).into_any_element();
    }
    let head = if toggle.is_some() { tab(("file-head", fi), head).into_any_element() } else { head(div().id(("file-head", fi))).into_any_element() };
    div().pt(px(FILE_HEAD_PAD)).w_full().child(head).into_any_element()
}

/// Room for the expand arrows at the left of a gap bar, so the text beside them lines up.
const ARROW_SLOT: f32 = 50.;

fn hunk_header(shared: &Shared, fi: usize, hi: usize, app: &WeakEntity<ReviewApp>) -> AnyElement {
    let f = &shared.files[fi];
    let h = &f.hunks[hi];
    // The unchanged lines between the previous hunk (or the top of the file) and this one.
    let hidden = f.hidden(hi, shared.info[fi].total);
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(24.))
        .px(px(14.))
        .bg(theme::hunk_bg())
        .font(shared.font.clone())
        .text_size(px(11.))
        .text_color(theme::faint())
        .child(div().w(px(ARROW_SLOT)).flex_none().child(expand_arrows(fi, hi, hidden, hi == 0, false, app)))
        .child(format!("@@ −{} +{}", h.old_start, h.new_start))
        .when(!h.section.is_empty(), |d| d.child(div().text_color(theme::dim()).child(h.section.clone())))
        .when(hidden > 0, |d| d.child(div().flex_1()).child(format!("{hidden} hidden")))
        .into_any_element()
}

/// After a file's last hunk: whatever the diff never reached, down to the end of the file.
fn tail_bar(shared: &Shared, fi: usize, app: &WeakEntity<ReviewApp>) -> AnyElement {
    let f = &shared.files[fi];
    let gap = f.hunks.len();
    let hidden = f.hidden(gap, shared.info[fi].total);
    div()
        .w_full()
        .flex()
        .items_center()
        .gap(px(10.))
        .h(px(24.))
        .px(px(14.))
        .bg(theme::hunk_bg())
        .font(shared.font.clone())
        .text_size(px(11.))
        .text_color(theme::faint())
        .child(div().w(px(ARROW_SLOT)).flex_none().child(expand_arrows(fi, gap, hidden, false, true, app)))
        .child(format!("{hidden} more {}", if hidden == 1 { "line" } else { "lines" }))
        .into_any_element()
}

/// The ↑ / ↓ buttons of a gap bar. A gap bigger than one step offers a step in each
/// direction that has a hunk to grow; a small one is revealed whole by a single click.
fn expand_arrows(fi: usize, gap: usize, hidden: u32, first: bool, last: bool, app: &WeakEntity<ReviewApp>) -> Div {
    let lines = |n: u32| if n == 1 { "line".to_string() } else { "lines".to_string() };
    let actions: Vec<(&str, Grow, u32, String)> = if hidden == 0 {
        Vec::new()
    } else if hidden <= EXPAND_STEP {
        let (glyph, dir) = if first {
            ("\u{2191}", Grow::Up)
        } else if last {
            ("\u{2193}", Grow::Down)
        } else {
            ("\u{2195}", Grow::Up)
        };
        vec![(glyph, dir, u32::MAX, format!("show the {hidden} hidden {}", lines(hidden)))]
    } else {
        let mut v = Vec::new();
        if !first {
            v.push(("\u{2193}", Grow::Down, EXPAND_STEP, format!("show {EXPAND_STEP} more lines below the previous change")));
        }
        if !last {
            v.push(("\u{2191}", Grow::Up, EXPAND_STEP, format!("show {EXPAND_STEP} more lines above the next change")));
        }
        v
    };
    div().flex().gap(px(2.)).children(actions.into_iter().enumerate().map(|(k, (glyph, dir, n, hint))| {
        let (hover_app, click_app) = (app.clone(), app.clone());
        tab(("expand", (fi * 4096 + gap) * 2 + k), move |d| {
            d.flex()
                .items_center()
                .justify_center()
                .w(px(22.))
                .h(px(18.))
                .rounded(px(4.))
                .cursor_pointer()
                .text_color(theme::dim())
                .hover(|s| s.bg(theme::raised()).text_color(theme::accent()))
                .on_hover(move |hovered, _w, cx| {
                    if *hovered {
                        let hint = hint.clone();
                        hover_app.update(cx, |this, cx| this.set_hover(Some(hint), cx)).ok();
                    }
                })
                .on_click(move |_ev: &ClickEvent, _w, cx| {
                    click_app.update(cx, |this, cx| this.expand(fi, gap, dir, n, cx)).ok();
                })
                .child(glyph)
        })
    }))
}

/// How a line cell is laid out.
#[derive(Clone, Copy, PartialEq)]
enum Cell {
    /// Full width, both line-number columns.
    Unified,
    /// Left half of a split row: old side only.
    Left,
    /// Right half of a split row: new side only, with the provenance bar.
    Right,
}

#[allow(clippy::too_many_arguments)]
fn line_row(
    ix: usize,
    shared: &Shared,
    fi: usize,
    hi: usize,
    li: usize,
    marks: Marks,
    hscroll: [Pixels; 2],
    app: &WeakEntity<ReviewApp>,
) -> AnyElement {
    let side = if shared.files[fi].hunks[hi].lines[li].kind == LineKind::Removed { Side::Old } else { Side::New };
    cell(("line", ix), shared, (fi, hi, li), side, Cell::Unified, marks, hscroll[0], app).into_any_element()
}

fn split_row(
    ix: usize,
    shared: &Shared,
    (fi, hi): (usize, usize),
    sr: SplitRow,
    marks: Marks,
    hscroll: [Pixels; 2],
    app: &WeakEntity<ReviewApp>,
) -> AnyElement {
    // A missing side (e.g. a pure addition) is a quiet filler, so the eye reads it as "nothing here".
    // It still takes the wheel, or the empty half of an added file couldn't scroll its neighbour.
    let height = line_h(shared.font_size);
    let filler = |half: usize| {
        let blank = div().id(("filler", ix * 2 + half)).flex_1().min_w_0().h(px(height)).bg(theme::panel());
        scrolls_sideways(blank, half, height, app).into_any_element()
    };
    let l = sr.left.map_or_else(|| filler(0), |li| cell(("l", ix), shared, (fi, hi, li), Side::Old, Cell::Left, marks, hscroll[0], app).into_any_element());
    let r = sr.right.map_or_else(|| filler(1), |li| cell(("r", ix), shared, (fi, hi, li), Side::New, Cell::Right, marks, hscroll[1], app).into_any_element());
    let gutter = div()
        .w(px(funnel::GUTTER))
        .h(px(height))
        .flex_none()
        .bg(theme::panel())
        .when_some(sr.funnel, |d, f| d.child(ribbon(f, height).size_full()));
    div().flex().flex_row().w_full().child(l).child(gutter).child(r).into_any_element()
}

/// This row's slice of the ribbon joining a removed block to its replacement.
fn ribbon(f: Funnel, height: f32) -> gpui::Canvas<()> {
    use gpui::{ContentMask, PathBuilder, canvas, linear_color_stop, linear_gradient, point};
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _cx| {
            let Some(curve) = funnel::bottom_edge(f, height) else { return };
            let [left, control_a, control_b, right] = curve.map(|(x, y)| {
                point(bounds.origin.x + bounds.size.width * x, bounds.origin.y + px(y))
            });
            let top = bounds.origin.y - px(f.row as f32 * height);
            let mut fill = PathBuilder::fill();
            fill.move_to(point(left.x, top));
            fill.line_to(point(right.x, top));
            fill.line_to(right);
            fill.cubic_bezier_to(left, control_b, control_a);
            fill.close();

            // Red where it leaves the removed block, green where it lands: a change shows both.
            let (paint, edge): (gpui::Background, Hsla) = match (f.left_len > 0, f.right_len > 0) {
                (true, true) => (
                    linear_gradient(90., linear_color_stop(theme::ribbon_rem(), 0.), linear_color_stop(theme::ribbon_add(), 1.)),
                    theme::dim().opacity(0.5),
                ),
                (false, _) => (gpui::solid_background(theme::ribbon_add()), theme::add_fg().opacity(0.6)),
                (_, false) => (gpui::solid_background(theme::ribbon_rem()), theme::rem_fg().opacity(0.6)),
            };
            // Clip the complete curve, rather than rebuilding its edge at each row boundary.
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                if let Ok(path) = fill.build() {
                    window.paint_path(path, paint);
                }
                if f.left_len != f.right_len {
                    let mut stroke = PathBuilder::stroke(px(1.));
                    stroke.move_to(left);
                    stroke.cubic_bezier_to(right, control_a, control_b);
                    if let Ok(path) = stroke.build() {
                        window.paint_path(path, edge);
                    }
                }
            });
        },
    )
}

/// Widths of the line-number and sign columns, which grow with the code beside them.
fn gutter_widths(font: f32) -> (f32, f32) {
    let scale = font / DEFAULT_FONT_SIZE;
    (46. * scale, 18. * scale)
}

/// Width beside the code in a unified row: bar, two number columns, sign.
pub fn unified_chrome(font: f32) -> f32 {
    let (number, sign) = gutter_widths(font);
    4. + number * 2. + sign
}

/// The same in one half of a split row: bar, one number column, sign.
pub fn split_chrome(font: f32) -> f32 {
    let (number, sign) = gutter_widths(font);
    4. + number + sign
}

/// Let the wheel pan this half of the diff sideways. (The list itself only knows up and down.)
fn scrolls_sideways(d: Stateful<Div>, half: usize, line: f32, app: &WeakEntity<ReviewApp>) -> Stateful<Div> {
    let app = app.clone();
    d.on_scroll_wheel(move |ev, window, cx| {
        let dx = ev.delta.pixel_delta(px(line)).x;
        if dx != px(0.) {
            app.update(cx, |this, cx| this.scroll_x(half, dx, window, cx)).ok();
        }
    })
}

#[allow(clippy::too_many_arguments)]
fn cell(
    id: (&'static str, usize),
    shared: &Shared,
    (fi, hi, li): (usize, usize, usize),
    side: Side,
    layout: Cell,
    (sel, cursor): Marks,
    hx: Pixels,
    app: &WeakEntity<ReviewApp>,
) -> Stateful<Div> {
    let f = &shared.files[fi];
    let l = &f.hunks[hi].lines[li];
    let no = if side == Side::Old { l.old_lineno } else { l.new_lineno }.unwrap_or(0);
    let path = f.path().to_string();

    let selected = sel.is_some_and(|s| s.path == path && s.side == side && (s.range().0..=s.range().1).contains(&no));
    let at_cursor = cursor.is_some_and(|c| c.path == path && c.side == side && c.no == no);

    // Provenance: which commit wrote this added line?
    let source = if l.kind == LineKind::Added {
        match &shared.mode {
            ViewMode::Commit(sha) => shared.colors.get(sha).map(|c| (*c, shared.commits.get(sha).cloned())),
            ViewMode::Branch => match shared.origins.get(&path).and_then(|o| o.get(no as usize - 1)) {
                Some(LineSource::Branch { sha }) => shared.colors.get(sha).map(|c| (*c, shared.commits.get(sha).cloned())),
                Some(LineSource::Uncommitted) => Some((theme::accent(), None)),
                Some(LineSource::PreExisting { .. }) => Some((theme::moved(), None)),
                None => None,
            },
        }
    } else {
        None
    };

    let (bg, hl_bg, sign, sign_fg) = match l.kind {
        LineKind::Added => (theme::add_bg(), theme::add_hl(), "+", theme::add_fg()),
        LineKind::Removed => (theme::rem_bg(), theme::rem_hl(), "\u{2212}", theme::rem_fg()),
        LineKind::Context => (theme::bg(), theme::bg(), " ", theme::faint()),
    };
    let bg = if selected { bg.blend(theme::select_bg()) } else { bg };
    // Lines a tour cell is about get a faint wash, so it's clear how far the cell reaches.
    let bg = if shared.notes.as_ref().is_some_and(|n| n.covers(fi, side, no)) { bg.blend(theme::accent().opacity(0.07)) } else { bg };
    // The keyboard cursor: a tint and an accented line number, so it reads even inside a selection.
    let bg = if at_cursor { bg.blend(theme::accent().opacity(0.14)) } else { bg };

    let (text, map) = expand_tabs(&l.text);
    // Two independent layers: syntax sets the text color, the word-diff sets a background.
    // `combine_highlights` merges them wherever they overlap.
    let syntax_runs: Vec<_> = no
        .checked_sub(1)
        .and_then(|n| shared.syntax.get(&(path.clone(), side))?.get(n as usize))
        .map(|spans| {
            spans
                .iter()
                .filter(|s| (s.end as usize) < map.len()) // file and diff disagree (e.g. CRLF)? draw plain
                .map(|s| {
                    let style = HighlightStyle {
                        color: Some(theme::syntax(s.token)),
                        font_style: (s.token == revu_core::Token::Comment).then_some(FontStyle::Italic),
                        ..Default::default()
                    };
                    (map[s.start as usize]..map[s.end as usize], style)
                })
                .collect()
        })
        .unwrap_or_default();
    let diff_runs: Vec<_> = l
        .highlights
        .iter()
        .map(|&(a, b)| (map[a as usize]..map[b as usize], HighlightStyle { background_color: Some(hl_bg), ..Default::default() }))
        .collect();
    let search_runs: Vec<_> = shared.search.get(&(fi, hi, li)).into_iter().flatten()
        .filter(|r| r.end < map.len())
        .map(|r| (map[r.start]..map[r.end], HighlightStyle { background_color: Some(theme::search_bg()), ..Default::default() }))
        .collect();
    let styled = StyledText::new(text).with_highlights(combine_highlights(combine_highlights(syntax_runs, diff_runs), search_runs));

    let uncommitted = shared.origins.get(&path).and_then(|o| no.checked_sub(1).and_then(|n| o.get(n as usize)))
        == Some(&LineSource::Uncommitted);
    let hover_text = match (&source, l.kind) {
        _ if uncommitted => format!("line {no} · uncommitted change"),
        (Some((_, Some(c))), _) => {
            format!("line {no}  \u{b7}  {} {}  \u{b7}  {}  \u{b7}  {}", c.short, c.summary, c.origin.label(), ago(c.time))
        }
        (Some((_, None)), _) => format!("line {no}  \u{b7}  moved or copied from code that existed before this branch"),
        (None, LineKind::Removed) => format!("line {no}  \u{b7}  removed from the base"),
        (None, _) => format!("line {no}  \u{b7}  unchanged"),
    };

    let (a, b) = (app.clone(), app.clone());
    let click_path = path.clone();
    let row = div()
        .id(id)
        .flex()
        .flex_row()
        .h(px(line_h(shared.font_size)))
        .bg(bg)
        .font(shared.font.clone())
        .text_size(px(shared.font_size))
        .cursor_pointer()
        .on_hover(move |hovered, _w, cx| {
            if *hovered {
                let t = hover_text.clone();
                a.update(cx, |this, cx| this.set_hover(Some(t), cx)).ok();
            }
        })
        .on_mouse_down(MouseButton::Left, move |ev, _w, cx| {
            let (p, shift) = (click_path.clone(), ev.modifiers.shift);
            b.update(cx, |this, cx| this.click_line(p, side, no, shift, cx)).ok();
        });
    // Halves share the row equally and clip; a unified row spans it.
    let row = if layout == Cell::Unified { row.w_full() } else { row.flex_1().min_w_0().overflow_hidden() };
    let row = scrolls_sideways(row, if layout == Cell::Right { 1 } else { 0 }, line_h(shared.font_size), app);

    let bar = div().w(px(4.)).h_full().flex_none().bg(source.map_or(gpui::transparent_black(), |(c, _)| c));
    let (number_w, sign_w) = gutter_widths(shared.font_size);
    let number = |n| num_cell(n, number_w, selected, at_cursor);
    let numbers = match layout {
        Cell::Unified => div().flex().flex_none().child(number(l.old_lineno)).child(number(l.new_lineno)),
        Cell::Left => div().flex().flex_none().child(number(l.old_lineno)),
        Cell::Right => div().flex().flex_none().child(number(l.new_lineno)),
    };
    row.when(layout != Cell::Left, |d| d.child(bar))
        .when(layout == Cell::Left, |d| d.child(div().w(px(4.)).flex_none())) // keep text aligned with the right half
        .child(numbers)
        .child(div().w(px(sign_w)).flex_none().text_color(sign_fg).child(sign))
        .child(
            // The text keeps its full width, pulled left by the scroll offset and clipped by this box.
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .relative()
                .child(div().absolute().top_0().left(-hx).whitespace_nowrap().child(styled)),
        )
}

/// What a line can be marked with: the selection, and the keyboard cursor.
type Marks<'a> = (Option<&'a Sel>, Option<&'a Cursor>);

fn num_cell(n: Option<u32>, width: f32, selected: bool, at_cursor: bool) -> Div {
    div()
        .w(px(width))
        .flex_none()
        .pr(px(8.))
        .text_right()
        .when(at_cursor, |d| d.font_weight(FontWeight::BOLD))
        .text_color(if at_cursor { theme::accent() } else if selected { theme::text() } else { theme::faint() })
        .child(n.map_or(String::new(), |n| n.to_string()))
}

fn thread_card(shared: &Shared, ci: usize, app: &WeakEntity<ReviewApp>) -> AnyElement {
    let ac = &shared.comments[ci];
    let c = &ac.comment;
    let resolved = c.status == Status::Resolved;
    let flashed = shared.flash.as_deref() == Some(c.id.as_str());
    let id = c.id.clone();
    let app = app.clone();
    let agent_author = |a: &revu_core::Author| matches!(a, revu_core::Author::Agent { .. });

    let location_tag = match ac.location {
        Location::Outdated => Some(("code changed since this comment", theme::rem_fg())),
        Location::Moved { .. } => Some(("moved", theme::dim())),
        Location::Exact { .. } => None,
    };

    let card = div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(12.))
        .rounded(px(8.))
        .bg(if flashed { theme::raised().blend(theme::accent().opacity(0.14)) } else { theme::raised() })
        .border_1()
        .border_color(if flashed { theme::accent() } else { theme::kind_color(c.kind).opacity(0.35) })
        .when(resolved, |d| d.opacity(0.55))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(pill(format!("{:?}", c.kind).to_uppercase(), theme::kind_color(c.kind)))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if agent_author(&c.author) { theme::agent() } else { theme::text() })
                        .child(c.author.label()),
                )
                .child(div().text_color(theme::dim()).text_size(px(11.5)).child(ago(c.created_at)))
                .when_some(location_tag, |d, (t, col)| d.child(pill(t, col)))
                .child(div().flex_1())
                .child(button(
                    ("resolve", ci),
                    if resolved { "Reopen" } else { "Resolve" },
                    theme::dim(),
                    move |_ev: &ClickEvent, _w, cx| {
                        let id = id.clone();
                        app.update(cx, |this, cx| this.toggle_resolved(&id, cx)).ok();
                    },
                )),
        )
        .child(div().text_color(theme::text()).child(c.body.clone()))
        .children(c.replies.iter().map(|r| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .pl(px(10.))
                .border_l_2()
                .border_color(if agent_author(&r.author) { theme::agent().opacity(0.6) } else { theme::border() })
                .child(
                    div()
                        .flex()
                        .gap(px(8.))
                        .text_size(px(11.5))
                        .child(
                            div()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(if agent_author(&r.author) { theme::agent() } else { theme::text() })
                                .child(r.author.label()),
                        )
                        .child(div().text_color(theme::dim()).child(ago(r.created_at))),
                )
                .child(div().child(r.body.clone()))
        }))
        .when(matches!(ac.location, Location::Outdated), |d| {
            d.child(
                div()
                    .p(px(8.))
                    .rounded(px(4.))
                    .bg(theme::bg())
                    .font(shared.font.clone())
                    .text_size(px(11.5))
                    .text_color(theme::dim())
                    .children(c.anchor.snippet.iter().map(|l| div().whitespace_nowrap().child(l.clone()))),
            )
        })
        .when(!ac.introduced_by.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .text_size(px(11.))
                    .text_color(theme::dim())
                    .child("introduced by")
                    .children(ac.introduced_by.iter().map(|ci| {
                        let col = shared.colors.get(&ci.sha).copied().unwrap_or(theme::dim());
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .child(div().size(px(8.)).rounded_full().bg(col))
                            .child(div().font_family(MONO).text_color(col).child(ci.short.clone()))
                            .child(div().text_color(theme::text()).child(ci.summary.clone()))
                            .child(pill(
                                match &ci.origin {
                                    Origin::Human => "you".to_string(),
                                    Origin::Agent { name } => name.clone(),
                                },
                                if matches!(ci.origin, Origin::Agent { .. }) { theme::agent() } else { theme::human() },
                            ))
                    })),
            )
        });

    div().w_full().pl(px(72.)).pr(px(20.)).py(px(8.)).bg(theme::bg()).child(card).into_any_element()
}

fn select_bar(sel: Option<&Sel>, app: &WeakEntity<ReviewApp>) -> AnyElement {
    let Some(sel) = sel else { return div().into_any_element() };
    let (s, e) = sel.range();
    let label = if s == e { format!("line {s}") } else { format!("lines {s}–{e}") };
    let app = app.clone();
    div()
        .w_full()
        .pl(px(72.))
        .py(px(6.))
        .flex()
        .items_center()
        .gap(px(10.))
        .bg(theme::bg())
        .child(button("comment", &format!("Comment on {label}"), theme::accent(), move |_ev: &ClickEvent, _w, cx| {
            app.update(cx, |this, cx| this.start_composer(cx)).ok();
        }))
        .child(div().text_size(px(11.)).text_color(theme::faint()).child("or press c  ·  shift-click extends"))
        .into_any_element()
}

fn composer_card(composer: Option<&Composer>, app: &WeakEntity<ReviewApp>) -> AnyElement {
    let Some(c) = composer else { return div().into_any_element() };
    let (s, e) = c.sel.range();
    let label = if s == e {
        format!("line {s}")
    } else {
        format!("lines {s}–{e}")
    };
    let (cancel_app, send_app) = (app.clone(), app.clone());

    let kinds = [Kind::Confusion, Kind::Question, Kind::Concern, Kind::Note].into_iter().enumerate().map(|(i, k)| {
        let on = k == c.kind;
        let col = theme::kind_color(k);
        let app = app.clone();
        tab(("kind", i), move |d| {
            d.px(px(8.))
                .py(px(3.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_size(px(11.5))
                .when(on, |d| d.bg(col.opacity(0.2)).text_color(col).border_1().border_color(col.opacity(0.6)))
                .when(!on, |d| d.text_color(theme::dim()).border_1().border_color(theme::border()))
                .child(format!("{k:?}"))
                .on_click(move |_ev: &ClickEvent, _w, cx| {
                    app.update(cx, |this, cx| this.set_kind(k, cx)).ok();
                })
        })
    });

    let body: AnyElement = if c.text.is_empty() {
        div().text_color(theme::faint()).child("What's confusing here? Your agent will read this…").into_any_element()
    } else {
        div().child(edited_text(&c.text, &c.caret)).into_any_element()
    };

    div()
        .w_full()
        .pl(px(72.))
        .pr(px(20.))
        .py(px(8.))
        .bg(theme::bg())
        .child(
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .p(px(12.))
                .rounded(px(8.))
                .bg(theme::raised())
                .border_1()
                .border_color(theme::accent().opacity(0.6))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().text_color(theme::dim()).text_size(px(11.5)).child(format!("New comment on {label}")))
                        .child(div().flex_1())
                        .children(kinds),
                )
                // The comment text. Typing lands here whenever this (or nothing in particular) has focus.
                .child(field("composer-text", &c.focus, |d| {
                    d.min_h(px(64.)).p(px(8.)).rounded(px(5.)).bg(theme::bg()).border_1().border_color(theme::bg()).child(body)
                }))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(div().text_size(px(11.)).text_color(theme::faint()).child("⌘↵ send  ·  esc cancel  ·  tab moves  ·  ⌘[ ⌘] changes type"))
                        .child(div().flex_1())
                        .child(button(
                            "cancel",
                            "Cancel",
                            theme::dim(),
                            move |_ev: &ClickEvent, _w, cx| {
                                cancel_app
                                    .update(cx, |this, cx| this.cancel_composer(cx))
                                    .ok();
                            },
                        ))
                        .child(button(
                            "send",
                            "Comment locally",
                            theme::accent(),
                            move |_ev: &ClickEvent, _w, cx| {
                                send_app
                                    .update(cx, |this, cx| this.submit_composer(cx))
                                    .ok();
                            },
                        )),
                ),
        )
        .into_any_element()
}

impl Render for ReviewApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_focus(window, cx);
        let width = self.explorer_width(f32::from(window.viewport_size().width));
        // The file tree shades from where the diff's rows were laid out. Right after a jump the
        // new top row hasn't been measured, so draw again once it has (a bounded number of times).
        let top = self.list.logical_scroll_top().item_ix;
        if top < self.shared.rows.len() && self.list.bounds_for_item(top).is_none() {
            if self.shade_retries.get() < 2 {
                self.shade_retries.set(self.shade_retries.get() + 1);
                window.on_next_frame(|window, _| window.refresh());
            }
        } else {
            self.shade_retries.set(0);
        }
        let diff = self.diff_list(cx);
        div()
            .id("root")
            .relative()
            .key_context("Review")
            .track_focus(&self.focus)
            .on_key_down(
                cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)),
            )
            .on_action(cx.listener(|this, _: &ComparePending, _window, cx| this.compare(None, cx)))
            .on_action(cx.listener(|this, _: &CompareLastCommit, _window, cx| {
                this.compare(Some(LAST_COMMIT), cx)
            }))
            .on_action(
                cx.listener(|this, _: &CompareMain, _window, cx| this.compare(Some("main"), cx)),
            )
            .on_action(
                cx.listener(|this, _: &CompareParent, _window, cx| {
                    this.compare(Some("parent"), cx)
                }),
            )
            // Reaching for the mouse ends keyboard navigation, and with it the focus ring.
            .capture_any_mouse_down(cx.listener(|this, ev: &gpui::MouseDownEvent, _w, cx| {
                this.pointer_used(cx);
                this.tour_mouse_down(ev, cx);
            }))
            // Dragging the explorer's edge: the pointer leaves the thin handle at once, so the whole
            // window follows it. A move without the button down means the release was missed.
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, window, cx| {
                if this.tour_dragging() {
                    return this.tour_drag(ev, cx);
                }
                if !this.resizing_explorer {
                    return;
                }
                if ev.pressed_button == Some(MouseButton::Left) {
                    this.drag_explorer_to(f32::from(ev.position.x), f32::from(window.viewport_size().width), cx);
                } else {
                    this.end_resize_explorer(cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _ev, _w, cx| {
                this.tour_release();
                this.end_resize_explorer(cx);
            }))
            .when(self.resizing_explorer, |d| d.cursor(CursorStyle::ResizeLeftRight))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::bg())
            .text_color(theme::text())
            .text_size(px(13.))
            .child(self.header_bar(cx))
            .child(self.commit_strip(cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .children(self.explorer_open.then(|| if self.tour_open { self.tour_panel(cx).into_any_element() } else { self.sidebar(width, cx).into_any_element() }))
                    .children((self.explorer_open && !self.tour_open).then(|| self.explorer_handle(cx)))
                    .child(div().flex_1().min_w_0().h_full().child(diff))
                    .children(self.diff_search_panel(cx)),
            )
            .child(self.status_bar())
            .children(self.palette_overlay(cx))
            .children(self.settings_overlay(window, cx))
            .children(self.compare_overlay(cx))
    }
}

impl ReviewApp {
    fn diff_search_panel(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let search = self.diff_search.as_ref()?;
        let _region = focus::region(Scope::Page, Scroller::Handle(search.scroll.clone()));
        // Only one page of matches is drawn; the page follows the selected one.
        let first = search.selected / crate::app::HIT_PAGE * crate::app::HIT_PAGE;
        let page = search.hits.get(first..).unwrap_or_default().iter().take(crate::app::HIT_PAGE);
        let rows: Vec<_> = page.enumerate().map(|(offset, hit)| {
            let index = first + offset;
            let file = &self.files[hit.file];
            let line = &file.hunks[hit.hunk].lines[hit.line];
            let no = if line.kind == LineKind::Removed { line.old_lineno } else { line.new_lineno }.unwrap_or(0);
            let label = format!("{}:{}", file.path(), no);
            let range = hit.range.clone();
            let (text, map) = expand_tabs(&line.text);
            let mark = (map[range.start]..map[range.end], HighlightStyle { background_color: Some(theme::search_bg()), ..Default::default() });
            let selected = index == search.selected;
            let click = cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.select_diff_hit(index, cx));
            let code_font = self.shared.font.clone();
            tab(("diff-hit", index), move |d| d.flex().flex_col().gap(px(3.)).p(px(9.))
                .border_b_1().border_color(theme::border()).cursor_pointer()
                .when(selected, |d| d.bg(theme::accent().opacity(0.14)))
                .hover(|d| d.bg(theme::raised()))
                .child(div().text_size(px(10.5)).text_color(theme::dim()).truncate().child(label))
                .child(div().font(code_font.clone()).text_size(px(11.)).overflow_hidden().whitespace_nowrap()
                    .child(StyledText::new(text.clone()).with_highlights(vec![mark.clone()])))
                .on_click(click))
        }).collect();
        Some(div().w(px(330.)).flex_none().h_full().flex().flex_col()
            .border_l_1().border_color(theme::border()).bg(theme::panel())
            .child(div().flex().items_center().gap(px(8.)).p(px(10.))
                .child(div().flex_1().font_weight(FontWeight::BOLD).child("Find in diff"))
                .child(button("close-diff-search", "×", theme::dim(), cx.listener(|this, _ev: &ClickEvent, _w, cx| this.close_diff_search(cx)))))
            .child(field("diff-search-field", &self.diff_search_field, |d| d.mx(px(10.)).p(px(8.))
                .bg(theme::bg()).border_1().border_color(theme::border()).font_family(MONO)
                .child(if search.query.is_empty() { div().child("Search diff… ▏") } else { div().child(edited_text(&search.query, &search.caret)) })))
            .child(div().flex().items_center().gap(px(8.)).p(px(10.))
                .child(button("diff-regex", if search.regex { ".* Regex on" } else { ".* Regex off" }, theme::accent(),
                    cx.listener(|this, _ev: &ClickEvent, _w, cx| this.toggle_diff_regex(cx))))
                .child(div().text_size(px(11.)).text_color(theme::dim()).child({
                    let n = search.hits.len();
                    let more = if n >= crate::app::MAX_HITS { "+" } else { "" };
                    if n > crate::app::HIT_PAGE { format!("{n}{more} matches  ·  showing {}\u{2013}{}", first + 1, (first + crate::app::HIT_PAGE).min(n)) } else { format!("{n}{more} matches") }
                })))
            .children(search.error.as_ref().map(|e| div().px(px(10.)).text_color(theme::rem_fg()).child(e.clone())))
            .child(div().id("diff-search-results").flex_1().min_h_0().overflow_y_scroll().track_scroll(&search.scroll).children(rows))
            .child(div().p(px(8.)).text_size(px(10.5)).text_color(theme::dim()).child("↵ next  ·  ⇧↵ previous  ·  ⌘R regex  ·  esc close")))
    }

    fn compare_overlay(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        if !self.compare_open {
            return None;
        }
        let _region = focus::region(Scope::Modal, Scroller::Fixed);
        let parent = self.parent_base.clone();
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::bg().opacity(0.9))
                .child(
                    div()
                        .w(px(480.))
                        .p(px(24.))
                        .rounded(px(10.))
                        .bg(theme::panel())
                        .border_1()
                        .border_color(theme::border())
                        .flex()
                        .flex_col()
                        .gap(px(16.))
                        .child(div().text_size(px(20.)).child("Choose changes to review"))
                        .child(
                            div()
                                .text_color(theme::dim())
                                .child("Compare this working tree with a local branch, or review the last commit."),
                        )
                        .children(
                            self.error
                                .as_ref()
                                .map(|e| div().text_color(theme::rem_fg()).child(e.clone())),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap(px(12.))
                                .child(button(
                                    "compare-pending",
                                    "Pending changes",
                                    theme::accent(),
                                    cx.listener(|this, _ev: &ClickEvent, _w, cx| {
                                        this.compare(None, cx)
                                    }),
                                ))
                                .child(button(
                                    "compare-last-commit",
                                    "Last commit",
                                    theme::accent(),
                                    cx.listener(|this, _ev: &ClickEvent, _w, cx| {
                                        this.compare(Some(LAST_COMMIT), cx)
                                    }),
                                ))
                                .child(button(
                                    "compare-main",
                                    "Against main",
                                    theme::accent(),
                                    cx.listener(|this, _ev: &ClickEvent, _w, cx| {
                                        this.compare(Some("main"), cx)
                                    }),
                                ))
                                .children(parent.map(|_| {
                                    button(
                                        "compare-parent",
                                        "Against parent",
                                        theme::accent(),
                                        cx.listener(|this, _ev: &ClickEvent, _w, cx| {
                                            this.compare(Some("parent"), cx)
                                        }),
                                    )
                                }))
                                .child(button(
                                    "compare-cancel",
                                    "Close",
                                    theme::dim(),
                                    cx.listener(|this, _ev: &ClickEvent, _w, cx| {
                                        this.compare_open = false;
                                        cx.notify();
                                    }),
                                )),
                        ),
                ),
        )
    }

    /// The left panel while the Tour tab is open: an outline of the cells that are now part of the
    /// diff. The text itself is in the code, so this only says where you are and takes you elsewhere.
    fn tour_panel(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div().w(px(300.)).flex_none().h_full().flex().flex_col()
            .border_r_1().border_color(theme::border()).bg(theme::panel())
            .child(self.review_tabs(cx));
        // With more than one kind of tour configured, choose which one is in the diff. A dot marks
        // the ones your agent has written for this review.
        if self.settings.tours.len() > 1 {
            panel = panel.child(div().px(px(16.)).pb(px(12.)).flex().flex_wrap().gap(px(6.))
                .children(self.settings.tours.iter().enumerate().map(|(i, t)| {
                    let name = t.name.clone();
                    let saved = if self.tours_saved.contains(&t.name) { " •" } else { "" };
                    button(("tour-pick", i), &format!("{}{saved}", t.name), if t.name == self.tour_name { theme::accent() } else { theme::dim() },
                        cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.select_tour(&name, cx)))
                })));
        }
        if let Some(error) = &self.tour_error {
            panel = panel.child(div().p(px(16.)).text_color(theme::rem_fg()).child(error.clone()));
        }
        let Some(tour) = &self.tour else {
            let name = &self.tour_name;
            return panel.child(div().p(px(16.)).flex().flex_col().gap(px(12.))
                .child(format!("Ask your agent to create the {name} tour of this branch."))
                .child(div().font_family(MONO).child(format!("revu tour prompt --name {name}")))
                .child(format!("In this repository, the agent imports it with revu tour import --name {name} <file.json>. Its text appears in the diff, above the code it explains, as soon as it's saved. Customize tours in Settings.")));
        };
        let current = self.current_note();
        // Stops in the order the diff shows them (a stop in a hidden file trails the others).
        let order: Vec<usize> = self.shared.notes.as_ref().map_or_else(|| (0..tour.stops.len()).collect(), |n| n.order.clone());
        let entry = |ix: usize, note: NoteId, number: Option<usize>, title: &str, place: Option<String>, cx: &mut Context<Self>| {
            let on = current == Some(note);
            let title = title.to_string();
            tab(("tour-note", ix), move |d| {
                d.flex()
                    .items_start()
                    .gap(px(10.))
                    .px(px(14.))
                    .py(px(7.))
                    .cursor_pointer()
                    .when(on, |d| d.bg(theme::accent().opacity(0.14)))
                    .hover(|s| s.bg(theme::raised()))
                    .on_click(cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.tour_goto(note, cx)))
                    .child(div().w(px(18.)).flex_none().text_size(px(11.5)).text_color(if on { theme::accent() } else { theme::faint() })
                        .child(number.map_or("\u{25cf}".to_string(), |n| n.to_string())))
                    .child(div().flex_1().min_w_0().flex().flex_col().gap(px(2.))
                        .child(div().text_size(px(12.5)).when(on, |d| d.font_weight(FontWeight::SEMIBOLD)).child(title))
                        .children(place.map(|p| div().truncate().font_family(MONO).text_size(px(10.5)).text_color(theme::faint()).child(p))))
            })
        };
        let mut rows = vec![entry(0, NoteId::Overview, None, &tour.title, None, cx)];
        rows.extend(order.iter().enumerate().map(|(k, &i)| {
            let stop = &tour.stops[i];
            let number = self.shared.notes.as_ref().map_or(k + 1, |n| n.number[i]);
            entry(k + 1, NoteId::Stop(i), Some(number), &stop.title, Some(format!("{}:{}-{}", stop.path, stop.start_line, stop.end_line)), cx)
        }));
        // The outline scrolls; Tab landing on an entry below the fold brings it up.
        let _region = focus::region(Scope::Page, Scroller::Handle(self.tour_scroll.clone()));
        panel
            .when(self.tour_stale, |d| d.child(div().p(px(12.)).text_color(theme::rem_fg())
                .child("This tour was written for other commits. Its cells are stacked at the top of the diff, not placed in the code. Ask your agent to regenerate it.")))
            .when(self.mode != ViewMode::Branch, |d| d.child(div().px(px(14.)).pb(px(8.)).text_size(px(11.5)).text_color(theme::dim())
                .child("Showing one commit. Pick a stop to return to all changes, where the tour's cells are.")))
            .child(div().flex().items_center().h(px(30.)).px(px(14.)).border_y_1().border_color(theme::border())
                .text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme::faint())
                .child(format!("TOUR  \u{b7}  {} {}", tour.stops.len(), if tour.stops.len() == 1 { "STOP" } else { "STOPS" })))
            .child(div().id("tour-scroll").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.tour_scroll).py(px(6.)).children(rows))
    }

        fn header_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let r = &self.review.range;
        let (adds, dels) = self.shared.totals;
        let open = self.open_count();
        div()
            .flex()
            .items_center()
            .gap(px(14.))
            .h(px(44.))
            .px(px(16.))
            .pl(px(100.)) // clear the traffic lights
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(div().font_weight(FontWeight::BOLD).text_color(theme::accent()).child("revu"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .font_family(MONO)
                    .text_size(px(12.))
                    .child(div().text_color(theme::text()).child(self.head_label.clone()))
                    .child(div().text_color(theme::faint()).child("←"))
                    .child(div().text_color(theme::dim()).child(r.base_ref.clone())),
            )
            .child(div().text_color(theme::dim()).text_size(px(12.)).child(if self.files.len() == 1 { "1 file".to_string() } else { format!("{} files", self.files.len()) }))
            .child(div().text_color(theme::add_fg()).text_size(px(12.)).child(format!("+{adds}")))
            .child(div().text_color(theme::rem_fg()).text_size(px(12.)).child(format!("−{dels}")))
            .when(open > 0, |d| d.child(pill(format!("{open} open comments"), theme::kind_color(Kind::Confusion))))
            .children(self.ignored_pill(cx))
            .child(div().flex_1())
            .children(self.parent_base.as_ref().map(|_| {
                button(
                    "compare-parent-menu",
                    "Parent",
                    theme::accent(),
                    cx.listener(|this, _ev: &ClickEvent, _w, cx| this.compare(Some("parent"), cx)),
                )
            }))
            .child(self.search_button(cx))
            .child(button("open-diff-search", "Find in diff  ⌘F", theme::accent(),
                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.open_diff_search(cx))))
            .child(self.settings_button(cx))
            .child(self.layout_toggle(cx))
            .when_some(
                match &self.mode {
                    ViewMode::Commit(sha) => self.commit_label(sha),
                    ViewMode::Branch => None,
                },
                |d, label| {
                    d.child(div().text_color(theme::dim()).text_size(px(12.)).child(format!("viewing {label}"))).child(
                        button("back", "← All changes", theme::accent(), cx.listener(
                            |this, _ev: &ClickEvent, _w, cx| this.set_mode(ViewMode::Branch, cx),
                        )),
                    )
                },
            )
    }

    /// A pill-shaped two-way switch: `[ A | B ]`, the active side tinted.
    fn segmented<A: IntoElement, B: IntoElement>(a: A, b: B) -> Div {
        div()
            .flex()
            .overflow_hidden()
            .rounded(px(6.))
            .border_1()
            .border_color(theme::border())
            .child(a)
            .child(b)
    }

    fn review_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        Self::segmented(
            Self::segment("files-tab", "Files", !self.tour_open,
                cx.listener(|this, _ev: &ClickEvent, _w, cx| { if this.tour_open { this.toggle_tour(cx); } })),
            Self::segment("tour-tab", "Tour", self.tour_open,
                cx.listener(|this, _ev: &ClickEvent, _w, cx| { if !this.tour_open { this.toggle_tour(cx); } })),
        )
    }

    fn segment(id: &'static str, label: &'static str, on: bool, on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static) -> focus::Tab {
        Self::segment_with(id, label, None, on, on_click)
    }

    /// A segment with a small list icon before its label (see [`list_icon`]).
    fn segment_with(id: &'static str, label: &'static str, icon: Option<[f32; 3]>, on: bool, on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static) -> focus::Tab {
        tab(id, move |d| {
            let color = if on { theme::accent() } else { theme::dim() };
            d.px(px(10.))
                .py(px(3.))
                .text_size(px(11.5))
                .flex()
                .items_center()
                .gap(px(5.))
                .cursor_pointer()
                .when(on, |d| d.bg(theme::accent().opacity(0.18)).text_color(theme::accent()))
                .when(!on, |d| d.text_color(theme::dim()).hover(|s| s.text_color(theme::text())))
                // The icon is drawn in the segment's own color, so it follows hover too.
                .when_some(icon, |d, indents| d.child(list_icon(indents, color)))
                .child(label)
                .on_click(on_click)
        })
    }

    fn layout_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pick = |id, label, which: Layout, cx: &mut Context<Self>| {
            Self::segment(id, label, self.layout == which, cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_layout(which, cx)))
        };
        Self::segmented(pick("layout-unified", "Unified", Layout::Unified, cx), pick("layout-split", "Split", Layout::Split, cx))
    }

    /// Tree | Flat, at the foot of the file explorer.
    fn explorer_view_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pick = |id, label, icon, flat: bool, cx: &mut Context<Self>| {
            Self::segment_with(id, label, Some(icon), self.flat_files == flat, cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_flat_files(flat, cx)))
        };
        // A tree nests its rows; a flat list doesn't.
        Self::segmented(pick("explorer-tree", "Tree", TREE_ICON, false, cx), pick("explorer-flat", "Flat", FLAT_ICON, true, cx))
    }

    /// One changed file in the explorer. `dir` is shown dimmed after the name (flat view only);
    /// `indent` is the left padding, which the tree uses to nest it under its directory.
    #[allow(clippy::too_many_arguments)]
    fn file_row(&self, ix: usize, index: usize, name: String, dir: Option<String>, indent: f32, bg: Option<Hsla>, cx: &mut Context<Self>) -> focus::Tab {
        let f = &self.files[index];
        let open = self.comments_in(f.path());
        let ignored = self.shared.info.get(index).is_some_and(|i| i.ignored);
        let reviewed = self.shared.info.get(index).is_some_and(|i| i.reviewed);
        let click = cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.scroll_to_file(index, cx));
        tab(("file", ix), move |d| {
            d.when(ignored || reviewed, |d| d.opacity(0.55))
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(26.))
                .pl(px(indent))
                .pr(px(10.))
                .cursor_pointer()
                .when_some(bg, |d, bg| d.bg(bg))
                .hover(|s| s.bg(theme::raised()))
                .on_click(click)
                .child(div().size(px(7.)).flex_none().rounded_full().bg(theme::file_status_color(f.status)))
                .child(div().when(dir.is_none(), |d| d.flex_1()).min_w_0().truncate().text_size(px(12.5)).child(name))
                .when_some(dir, |d, dir| d.child(div().flex_1().min_w_0().truncate().text_size(px(11.)).text_color(theme::faint()).child(dir)))
                .when(open > 0, |d| d.child(pill(open.to_string(), theme::kind_color(Kind::Confusion))))
                .when(reviewed, |d| d.child(div().text_size(px(11.)).text_color(theme::add_fg()).child("\u{2713}")))
        })
    }

    /// One chip per branch commit, colored to match its gutter bars.
    fn commit_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // The strip scrolls sideways; Tab landing on a chip off the edge slides it into view.
        let _region = focus::region(Scope::Page, Scroller::Handle(self.strip_scroll.clone()));
        let chips: Vec<_> = self.commit_lines.iter().enumerate().map(|(i, (c, n))| {
            let col = self.colors.get(&c.sha).copied().unwrap_or(theme::dim());
            let active = self.mode == ViewMode::Commit(c.sha.clone());
            let sha = c.sha.clone();
            let agent = matches!(c.origin, Origin::Agent { .. });
            let click = cx.listener(move |this, _ev: &ClickEvent, _w, cx| {
                let mode = if this.mode == ViewMode::Commit(sha.clone()) {
                    ViewMode::Branch
                } else {
                    ViewMode::Commit(sha.clone())
                };
                this.set_mode(mode, cx);
            });
            tab(("chip", i), move |d| d
                .flex_none()
                .w(px(210.))
                .flex()
                .flex_col()
                .overflow_hidden()
                .rounded(px(6.))
                .bg(if active { col.opacity(0.14) } else { theme::raised() })
                .border_1()
                .border_color(if active { col.opacity(0.9) } else { theme::border() })
                .cursor_pointer()
                .hover(|s| s.bg(theme::raised().blend(theme::hover_wash())))
                .on_click(click)
                .child(div().h(px(3.)).w_full().bg(col))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .px(px(10.))
                        .py(px(6.))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(div().font_family(MONO).text_size(px(11.)).text_color(col).child(c.short.clone()))
                                .child(pill(
                                    match &c.origin {
                                        Origin::Human => "you".to_string(),
                                        Origin::Agent { name } => name.clone(),
                                    },
                                    if agent { theme::agent() } else { theme::human() },
                                ))
                                .child(div().flex_1())
                                .child(div().text_size(px(11.)).text_color(theme::dim()).child(format!("+{n}"))),
                        )
                        .child(div().truncate().text_size(px(12.)).child(c.summary.clone())),
                ))
        }).collect();
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(14.))
            .py(px(8.))
            .bg(theme::panel())
            .border_b_1()
            .border_color(theme::border())
            .child(
                div()
                    .id("strip")
                    .flex()
                    .gap(px(8.))
                    .flex_1()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.strip_scroll)
                    .children(chips),
            )
    }

    /// The changed files as a real directory tree, expanded by default.
    /// The strip between the explorer and the diff that you drag to resize the explorer.
    fn explorer_handle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("explorer-resize")
            .w(px(5.))
            .h_full()
            .flex_none()
            .cursor(CursorStyle::ResizeLeftRight)
            .when(self.resizing_explorer, |d| d.bg(theme::accent().opacity(0.5)))
            .when(!self.resizing_explorer, |d| d.hover(|s| s.bg(theme::accent().opacity(0.3))))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _ev, _w, cx| this.begin_resize_explorer(cx)))
    }

    fn sidebar(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        use revu_core::tree::{self, TreeRow};
        let paths: Vec<&str> = self.files.iter().map(|f| f.path()).collect();
        // Shade the files the diff is showing: stronger when the whole file fits on screen.
        let visibility = self.file_visibility();
        let shade = |v: Visibility| match v {
            Visibility::Full => Some(theme::accent().opacity(0.20)),
            Visibility::Partial => Some(theme::accent().opacity(0.08)),
            Visibility::Hidden => None,
        };
        // A folded directory stands in for its files: it takes the strongest shade among them.
        let dir_shade = |dir: &str| {
            let prefix = format!("{dir}/");
            paths.iter().zip(&visibility).filter(|(p, _)| p.starts_with(&prefix)).map(|(_, v)| *v)
                .max_by_key(|v| match v { Visibility::Hidden => 0, Visibility::Partial => 1, Visibility::Full => 2 })
                .and_then(shade)
        };
        // The rows scroll; the header above them doesn't. Build the rows first, under their own region.
        let region = focus::region(Scope::Page, Scroller::Handle(self.sidebar_scroll.clone()));
        let tree_rows = if self.flat_files { Vec::new() } else { tree::flatten(&paths, &self.collapsed) };
        let flat_rows = self.files.iter().enumerate().filter(|_| self.flat_files).map(|(ix, f)| {
            let (dir, name) = f.path().rsplit_once('/').map_or((None, f.path()), |(d, n)| (Some(d.to_string()), n));
            self.file_row(ix, ix, name.to_string(), dir, 10., visibility.get(ix).copied().and_then(shade), cx)
        }).collect::<Vec<_>>();
        let rows: Vec<_> = tree_rows.into_iter().enumerate().map(|(ix, row)| match row {
            TreeRow::Dir { path, name, depth, files, expanded } => {
                let open = self.comments_under(&path);
                let bg = if expanded { None } else { dir_shade(&path) };
                let toggle_path = path.clone();
                let click = cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.toggle_dir(&toggle_path, cx));
                tab(("dir", ix), move |d| {
                    d.flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        .pl(px(10. + depth as f32 * 14.))
                        .pr(px(10.))
                        .cursor_pointer()
                        .when_some(bg, |d, bg| d.bg(bg))
                        .hover(|s| s.bg(theme::raised()))
                        .on_click(click)
                        .child(div().w(px(12.)).flex_none().font_family(MONO).text_size(px(12.)).text_color(theme::dim()).child(if expanded { "\u{25be}" } else { "\u{25b8}" }))
                        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).text_color(theme::dim()).child(name))
                        // Folded directories say how much they're hiding.
                        .when(!expanded, |d| d.child(div().text_size(px(11.)).text_color(theme::faint()).child(files.to_string())))
                        .when(open > 0, |d| d.child(pill(open.to_string(), theme::kind_color(Kind::Confusion))))
                })
            }
            // +18 (chevron 12 + gap 6) lines file names up under their directory's *name*.
            TreeRow::File { index, name, depth } => {
                self.file_row(ix, index, name, None, 10. + depth as f32 * 14. + 18., visibility.get(index).copied().and_then(shade), cx)
            }
        }).chain(flat_rows).collect();
        drop(region);

        let all_open = self.collapsed.is_empty();
        div()
            .w(px(width))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme::panel())
            .border_r_1()
            .border_color(theme::border())
            .child(self.review_tabs(cx))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(30.))
                    .px(px(12.))
                    .border_b_1()
                    .border_color(theme::border())
                    .child(div().flex_1().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme::faint()).child({
                        let done = self.shared.info.iter().filter(|i| i.reviewed).count();
                        if done == 0 {
                            format!("CHANGED FILES  \u{b7}  {}", self.files.len())
                        } else {
                            format!("CHANGED FILES  \u{b7}  {done}/{} REVIEWED", self.files.len())
                        }
                    }))
                    // Folding means nothing in a flat list.
                    .when(!self.flat_files, |d| d.child(tab("fold-all", |d| {
                        d.text_size(px(11.))
                            .text_color(theme::dim())
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::accent()))
                            .child(if all_open { "Collapse all" } else { "Expand all" })
                            .on_click(cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_all_collapsed(all_open, cx)))
                    }))),
            )
            .child(div().id("sidebar").flex_1().min_h_0().py(px(6.)).overflow_y_scroll().track_scroll(&self.sidebar_scroll).children(rows))
            .child(
                div()
                    .flex()
                    .items_center()
                    .px(px(12.))
                    .py(px(8.))
                    .border_t_1()
                    .border_color(theme::border())
                    .child(self.explorer_view_toggle(cx)),
            )
    }

    /// "3 ignored hidden" (or "showing 3 ignored"): says what the ignore patterns are doing
    /// to this view, and flips it with a click. Warns if a hidden file holds an open comment.
    fn ignored_pill(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let n = self.ignored_count();
        if n == 0 {
            return None;
        }
        let showing = self.settings.show_ignored;
        let with_comments = self.hidden_open_comments();
        let (label, color) = if showing {
            (format!("showing {n} ignored"), theme::accent())
        } else if with_comments > 0 {
            (format!("{n} ignored hidden \u{b7} {with_comments} open comment{}", if with_comments == 1 { "" } else { "s" }), theme::kind_color(Kind::Confusion))
        } else {
            (format!("{n} ignored hidden"), theme::dim())
        };
        Some(tab("ignored-pill", |d| {
            d.px(px(8.))
                .py(px(2.))
                .rounded(px(5.))
                .border_1()
                .border_color(color.opacity(0.45))
                .text_color(color)
                .text_size(px(11.5))
                .cursor_pointer()
                .hover(move |s| s.bg(color.opacity(0.12)))
                .child(label)
                .on_click(cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_show_ignored(!showing, cx)))
        }))
    }

    fn settings_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        tab("open-settings", |d| {
            d.flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .border_1()
                .border_color(theme::border())
                .text_size(px(11.5))
                .text_color(theme::dim())
                .cursor_pointer()
                .hover(|s| s.text_color(theme::text()).border_color(theme::faint()))
                .child("Settings")
                .child(kbd("\u{2318},"))
                .on_click(cx.listener(|this, _ev: &ClickEvent, _w, cx| this.toggle_settings(cx)))
        })
    }

    /// A tiny code sample in a theme's own colors: enough to judge it before picking it.
    fn theme_preview(sw: [Hsla; 6]) -> Div {
        let [bg, _panel, text, accent, add, rem] = sw;
        let bar = |color: Hsla, w: f32| div().h(px(4.)).w(px(w)).flex_none().rounded(px(2.)).bg(color);
        let line = |wash: Hsla| div().flex().items_center().gap(px(4.)).h(px(10.)).px(px(4.)).rounded(px(2.)).bg(wash);
        div()
            .flex_1()
            .min_w_0()
            .h(px(64.))
            .overflow_hidden()
            .flex()
            .flex_col()
            .gap(px(3.))
            .p(px(7.))
            .bg(bg)
            .child(line(gpui::transparent_black()).child(bar(accent, 14.)).child(bar(text.opacity(0.55), 40.)))
            .child(line(add.opacity(0.18)).child(bar(add, 6.)).child(bar(text.opacity(0.55), 52.)))
            .child(line(rem.opacity(0.18)).child(bar(rem, 6.)).child(bar(text.opacity(0.55), 36.)))
            .child(line(gpui::transparent_black()).child(bar(text.opacity(0.35), 26.)).child(bar(accent.opacity(0.7), 18.)))
    }

    /// The settings screen: a sheet over the diff, like the palette. Everything on it saves as you change it.
    fn settings_overlay(&self, window: &Window, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let ui = self.settings_ui.as_ref()?;
        let s = &self.settings;
        // The sheet owns the keyboard, and its body scrolls: Tab to a control below the fold reveals it.
        let _region = focus::region(Scope::Modal, Scroller::Handle(ui.scroll.clone()));
        let editing_prompt = self.prompt_field.is_focused(window);
        let edited = s.tours.get(ui.tour);

        let heading = |title: &'static str, hint: &'static str| {
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme::faint()).child(title))
                .child(div().text_size(px(11.5)).text_color(theme::dim()).child(hint))
        };

        // ── appearance: one card per theme, "match system" first
        let current = theme::preset();
        let cards = std::iter::once(None).chain(theme::Preset::ALL.into_iter().map(Some)).enumerate().map(|(i, choice)| {
            let selected = match choice {
                None => self.follow_system,
                Some(p) => !self.follow_system && current == p,
            };
            let (name, preview) = match choice {
                None => (
                    "Match system",
                    // Half light, half dark: it follows whichever the OS is using.
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .child(Self::theme_preview(theme::Preset::Light.palette().swatch()))
                        .child(Self::theme_preview(theme::Preset::Dark.palette().swatch())),
                ),
                Some(p) => (p.name(), div().flex_1().min_w_0().flex().child(Self::theme_preview(p.palette().swatch()))),
            };
            let click = cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.choose_theme(choice, cx));
            tab(("theme-card", i), move |d| {
                d.w(px(152.))
                    .flex_none()
                    .flex()
                    .flex_col()
                    .gap(px(7.))
                    .p(px(6.))
                    .rounded(px(9.))
                    .border_1()
                    .border_color(if selected { theme::accent() } else { theme::border() })
                    .when(selected, |d| d.bg(theme::accent().opacity(0.08)))
                    .cursor_pointer()
                    .hover(|d| d.border_color(theme::dim()))
                    .on_click(click)
                    .child(div().flex().rounded(px(6.)).overflow_hidden().border_1().border_color(theme::border()).child(preview))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .px(px(2.))
                            .text_size(px(12.))
                            .child(div().flex_1().child(name))
                            .when(selected, |d| d.child(div().size(px(7.)).rounded_full().bg(theme::accent()))),
                    )
            })
        });
        let cards: Vec<_> = cards.collect();

        // ── ignored files
        let on = s.show_ignored;
        let switch = tab("show-ignored-switch", |d| {
            d.w(px(36.))
                .h(px(20.))
                .flex_none()
                .flex()
                .items_center()
                .px(px(2.))
                .rounded_full()
                .cursor_pointer()
                .border_1()
                .border_color(gpui::transparent_black())
                .bg(if on { theme::accent() } else { theme::border() })
                .when(on, |d| d.justify_end())
                .child(div().size(px(14.)).rounded_full().bg(gpui::hsla(0., 0., 1., 1.)))
                .on_click(cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_show_ignored(!on, cx)))
        });

        let patterns = s.ignore.iter().enumerate().map(|(i, pattern)| {
            let n = self.matches_of(pattern);
            div()
                .id(("pattern", i))
                .flex()
                .items_center()
                .gap(px(10.))
                .h(px(30.))
                .px(px(10.))
                .rounded(px(6.))
                .hover(|d| d.bg(theme::hover_wash()))
                .child(div().flex_1().min_w_0().truncate().font_family(MONO).text_size(px(12.5)).child(pattern.clone()))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(if n > 0 { theme::dim() } else { theme::faint() })
                        .child(match n {
                            0 => "nothing here".to_string(),
                            1 => "1 file here".to_string(),
                            n => format!("{n} files here"),
                        }),
                )
                .child(tab(("pattern-remove", i), |d| {
                    d.flex()
                        .items_center()
                        .justify_center()
                        .size(px(20.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(theme::dim())
                        .hover(|d| d.bg(theme::rem_fg().opacity(0.16)).text_color(theme::rem_fg()))
                        .child("\u{d7}")
                        .on_click(cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.remove_ignore(i, cx)))
                }))
        });
        let patterns: Vec<_> = patterns.collect();

        let draft_empty = ui.draft.trim().is_empty();
        let input = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(field("ignore-pattern-input", &self.draft_field, |d| {
                d.flex_1()
                    .h(px(32.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .bg(theme::bg())
                    .border_1()
                    .border_color(theme::border())
                    .font_family(MONO)
                    .text_size(px(12.5))
                    .child(if ui.draft.is_empty() {
                        div().text_color(theme::faint()).child("Add a pattern:  *.snap   dist/   docs/generated/**")
                    } else {
                        div().child(edited_text(&ui.draft, &ui.draft_caret))
                    })
            }))
            .child(button("add-pattern", "Add", if draft_empty { theme::faint() } else { theme::accent() },
                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.submit_ignore_draft(cx))));

        let families = div().flex().flex_wrap().gap(px(6.)).children(fonts::choices(&self.installed_fonts).into_iter().enumerate().map(|(i, name)| {
            let color = if name == s.font_family { theme::accent() } else { theme::dim() };
            let family = name.clone();
            button(("font-family", i), &name, color, cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_font_family(&family, cx)))
        }));
        let symbols = match fonts::symbol_fallbacks(&self.installed_fonts).first() {
            Some(name) => format!("Icon glyphs the font lacks come from {name}."),
            None => "Install a Nerd Font to show icon glyphs the font lacks.".to_string(),
        };

        let size = s.font_size;
        let stepper = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(button("font-smaller", "\u{2212}", if size > MIN_FONT_SIZE { theme::accent() } else { theme::faint() },
                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.step_font_size(-1., cx))))
            .child(div().w(px(48.)).flex().justify_center().text_size(px(12.)).child(format!("{size} px")))
            .child(button("font-larger", "+", if size < MAX_FONT_SIZE { theme::accent() } else { theme::faint() },
                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.step_font_size(1., cx))))
            .child(button("font-reset", "Reset", theme::dim(),
                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.set_font_size(DEFAULT_FONT_SIZE, cx))));

        let saved_to = match &self.settings_path_label() {
            Some(path) => format!("Saved automatically to {path}"),
            None => "Not saved: no home directory".to_string(),
        };

        let body = div()
            .id("settings-scroll")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&ui.scroll)
            .flex()
            .flex_col()
            .gap(px(26.))
            .p(px(22.))
            .child(div().flex().flex_col().gap(px(10.))
                .child(heading("TOURS", "What each tour focuses on. Your agent reads one with `revu tour prompt --name <name>`, which adds the JSON format and import command. Click to edit; changes save automatically."))
                .child(div().flex().flex_wrap().gap(px(6.)).children(s.tours.iter().enumerate().map(|(i, t)| {
                    button(("tour-preset", i), &t.name, if i == ui.tour { theme::accent() } else { theme::dim() },
                        cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.edit_tour(i, cx)))
                })))
                // Focus is what "editing" means: click it or Tab to it and type; esc or Tab moves on.
                .child(field("tour-prompt-input", &self.prompt_field, |d| d.p(px(10.)).rounded(px(6.)).bg(theme::bg()).border_1()
                    .h(px(180.)).overflow_y_scroll()
                    .border_color(theme::border())
                    .font_family(MONO).text_size(px(11.)).cursor_text()
                    .child(match edited.map(|t| t.prompt.as_str()) {
                        Some("") if !editing_prompt => div().text_color(theme::faint())
                            .child("What should this tour focus on? e.g. Walk through security-relevant changes: auth, input validation, secrets, and anything that widens what an attacker can reach."),
                        Some(p) if editing_prompt => div().child(edited_text(p, &ui.prompt_caret)),
                        p => div().child(p.unwrap_or_default().to_string()),
                    })))
                .child(div().text_size(px(11.)).text_color(theme::dim()).child("⌘A select all · ⌘Z undo · esc or tab to finish editing"))
                .child(div().flex().items_center().gap(px(8.))
                    .child(if ui.tour == 0 {
                        button("reset-tour-prompt", "Reset prompt", theme::dim(), cx.listener(|this, _ev: &ClickEvent, _w, cx| this.reset_tour_prompt(cx)))
                    } else {
                        button("delete-tour", "Delete tour", theme::rem_fg(), cx.listener(|this, _ev: &ClickEvent, _w, cx| this.delete_tour(cx)))
                    })
                    .child(div().flex_1())
                    .child(field("tour-name-input", &self.tour_name_field, |d| d.w(px(180.)).h(px(28.)).px(px(10.)).flex().items_center()
                        .rounded(px(6.)).bg(theme::bg()).border_1().border_color(theme::border()).font_family(MONO).text_size(px(12.))
                        .child(if ui.tour_draft.is_empty() {
                            div().text_color(theme::faint()).child("New tour: security")
                        } else {
                            div().child(edited_text(&ui.tour_draft, &ui.tour_caret))
                        })))
                    .child(button("add-tour", "Add", if ui.tour_draft.trim().is_empty() { theme::faint() } else { theme::accent() },
                        cx.listener(|this, _ev: &ClickEvent, _w, cx| this.submit_tour_draft(cx))))))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(heading("COLOR THEME", "Match your system, or pin one. Applies immediately."))
                    .child(div().flex().flex_wrap().gap(px(10.)).children(cards)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(div().flex_1().child(heading("DIFF LAYOUT", "Unified stacks old and new; split puts them side by side.")))
                    .child(self.layout_toggle(cx)),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .child(heading("CODE FONT", "The font for code in the diff."))
                    .child(families)
                    .child(div().text_size(px(11.)).text_color(theme::faint()).child(symbols)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(16.))
                    .child(div().flex_1().child(heading("FONT SIZE", "Size of the code in the diff. ⌘+ and ⌘− change it, ⌘0 resets.")))
                    .child(stepper),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(12.))
                    .child(heading("IGNORED FILES", "Lockfiles and generated files that bury the changes worth reading."))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(14.))
                            .child(
                                div()
                                    .flex_1()
                                    .flex()
                                    .flex_col()
                                    .child(div().text_size(px(13.)).child("Show ignored files"))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .text_color(theme::dim())
                                            .child("Off: they're left out of the diff, the file tree, search and the totals. The header says how many are hidden."),
                                    ),
                            )
                            .child(switch),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .p(px(4.))
                            .rounded(px(8.))
                            .border_1()
                            .border_color(theme::border())
                            .bg(theme::panel())
                            .children(patterns)
                            .when(s.ignore.is_empty(), |d| {
                                d.child(div().px(px(10.)).py(px(8.)).text_color(theme::dim()).child("No patterns: every changed file is shown."))
                            }),
                    )
                    .child(input)
                    .child(
                        div().flex().items_center().gap(px(10.)).child(
                            div()
                                .flex_1()
                                .text_size(px(11.))
                                .text_color(theme::faint())
                                .child("Like .gitignore: `*.lock` matches at any depth, `dist/` a whole directory, `docs/gen/*.md` is from the repo root."),
                        )
                        .child(
                            button("reset-ignore", "Reset list", theme::dim(),
                                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.reset_ignore(cx))),
                        ),
                    ),
            );

        let backdrop = match theme::mode() {
            theme::Mode::Dark => gpui::hsla(0., 0., 0., 0.50),
            theme::Mode::Light => gpui::hsla(0.6, 0.2, 0.2, 0.30),
        };
        Some(
            div()
                .id("settings-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude()
                .flex()
                .justify_center()
                .py(px(48.))
                .bg(backdrop)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _ev, _w, cx| this.close_settings(cx)))
                .child(
                    div()
                        .id("settings-box")
                        .w(px(720.))
                        .max_h_full()
                        .flex()
                        .flex_col()
                        .rounded(px(12.))
                        .bg(theme::raised())
                        .border_1()
                        .border_color(theme::border())
                        .shadow_lg()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_ev, _w, cx| cx.stop_propagation())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .h(px(50.))
                                .px(px(22.))
                                .border_b_1()
                                .border_color(theme::border())
                                .child(div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Settings"))
                                .child(div().flex_1())
                                .child(kbd("esc")),
                        )
                        .child(body)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .h(px(30.))
                                .px(px(22.))
                                .border_t_1()
                                .border_color(theme::border())
                                .text_size(px(11.))
                                .text_color(theme::faint())
                                .child(saved_to),
                        ),
                ),
        )
    }

    fn search_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        tab("open-palette", |d| {
            d.flex()
                .items_center()
                .gap(px(10.))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(6.))
                .border_1()
                .border_color(theme::border())
                .text_size(px(11.5))
                .text_color(theme::dim())
                .cursor_pointer()
                .hover(|s| s.text_color(theme::text()).border_color(theme::faint()))
                .child("Search\u{2026}")
                .child(kbd("\u{2318}K"))
                .on_click(cx.listener(|this, _ev: &ClickEvent, _w, cx| this.toggle_palette(cx)))
        })
    }

    /// The ⌘K palette: dimmed backdrop, search box, grouped results.
    fn palette_overlay(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let p = self.palette.as_ref()?;
        let total = palette::total(&p.sections);

        let mut rows: Vec<AnyElement> = Vec::new();
        let mut flat = 0usize;
        for section in &p.sections {
            rows.push(
                div()
                    .px(px(20.))
                    .pt(px(10.))
                    .pb(px(3.))
                    .text_size(px(10.5))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::faint())
                    .child(section.title)
                    .into_any_element(),
            );
            for hit in &section.hits {
                let ix = flat;
                flat += 1;
                let selected = ix == p.selected;
                let (label, color) = match hit.tag {
                    Tag::Command => ("Command", theme::dim()),
                    Tag::Setting => ("Setting", theme::accent()),
                    Tag::File(status) => ("File", theme::file_status_color(status)),
                    Tag::Comment(kind) => (kind_label(kind), theme::kind_color(kind)),
                    Tag::Commit { agent } => ("Commit", if agent { theme::agent() } else { theme::human() }),
                };
                // Char positions -> byte ranges, to emphasise the letters that matched.
                let marks: Vec<_> = {
                    let idx: Vec<(usize, char)> = hit.title.char_indices().collect();
                    hit.positions
                        .iter()
                        .filter_map(|&c| idx.get(c).map(|&(b, ch)| (b..b + ch.len_utf8(), HighlightStyle {
                            color: Some(theme::accent()),
                            font_weight: Some(FontWeight::BOLD),
                            ..Default::default()
                        })))
                        .collect()
                };
                rows.push(
                    div()
                        .id(("hit", ix))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .h(px(32.))
                        .mx(px(8.))
                        .px(px(12.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .when(selected, |d| d.bg(theme::accent().opacity(0.16)))
                        .on_hover(cx.listener(move |this, hovered: &bool, _w, cx| {
                            if *hovered {
                                this.palette_select(ix, cx);
                            }
                        }))
                        .on_click(cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.palette_run(ix, cx)))
                        .child(div().w(px(78.)).flex_none().child(pill(label, color)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_size(px(13.))
                                .child(StyledText::new(hit.title.clone()).with_highlights(marks)),
                        )
                        .when(!hit.detail.is_empty(), |d| {
                            d.child(
                                div()
                                    .flex_none()
                                    .max_w(px(230.))
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(theme::dim())
                                    .child(hit.detail.clone()),
                            )
                        })
                        .when(hit.active, |d| d.child(div().size(px(7.)).flex_none().rounded_full().bg(theme::accent())))
                        .when(!hit.shortcut.is_empty(), |d| d.child(kbd(hit.shortcut)))
                        .into_any_element(),
                );
            }
        }
        if total == 0 {
            rows.push(
                div()
                    .px(px(20.))
                    .py(px(24.))
                    .text_color(theme::dim())
                    .child(format!("Nothing matches \u{201c}{}\u{201d}", p.query))
                    .into_any_element(),
            );
        }

        let input = div()
            .id("palette-input")
            .track_focus(&self.palette_field)
            .flex()
            .items_center()
            .gap(px(10.))
            .h(px(50.))
            .px(px(18.))
            .border_b_1()
            .border_color(theme::border())
            .child(div().text_color(theme::accent()).font_weight(FontWeight::BOLD).child("\u{203a}"))
            .child(if p.query.is_empty() {
                div().flex_1().text_size(px(14.)).text_color(theme::faint()).child("Search files, comments, commands\u{2026}")
            } else {
                div().flex_1().text_size(px(14.)).child(edited_text(&p.query, &p.caret))
            })
            .child(kbd("esc"));

        let footer = div()
            .flex()
            .items_center()
            .gap(px(14.))
            .h(px(30.))
            .px(px(18.))
            .border_t_1()
            .border_color(theme::border())
            .text_size(px(11.))
            .text_color(theme::faint())
            .child("\u{2191}\u{2193} move")
            .child("\u{21b5} open")
            .child(div().flex_1())
            .child("> commands   / files   @ comments   # commits");

        let backdrop = match theme::mode() {
            theme::Mode::Dark => gpui::hsla(0., 0., 0., 0.50),
            theme::Mode::Light => gpui::hsla(0.6, 0.2, 0.2, 0.30),
        };
        Some(
            div()
                .id("palette-backdrop")
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .occlude() // nothing underneath should hover or scroll while this is up
                .flex()
                .justify_center()
                .pt(px(84.))
                .bg(backdrop)
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _ev, _w, cx| this.close_palette(cx)))
                .child(
                    div()
                        .id("palette-box")
                        .w(px(700.))
                        .max_h(px(640.))
                        .h_auto()
                        .flex()
                        .flex_col()
                        .rounded(px(12.))
                        .bg(theme::raised())
                        .border_1()
                        .border_color(theme::border())
                        .shadow_lg()
                        .overflow_hidden()
                        .on_mouse_down(MouseButton::Left, |_ev, _w, cx| cx.stop_propagation())
                        .child(input)
                        .child(
                            div()
                                .id("palette-results")
                                .flex_1()
                                .min_h_0()
                                .py(px(6.))
                                .overflow_y_scroll()
                                .track_scroll(&p.scroll)
                                .children(rows),
                        )
                        .child(footer),
                ),
        )
    }

    fn status_bar(&self) -> impl IntoElement {
        let (text, color) = match (&self.error, &self.hover) {
            (Some(e), _) => (e.clone(), theme::rem_fg()),
            (None, Some(h)) => (h.clone(), theme::dim()),
            _ => ("hover a line to see which commit wrote it".to_string(), theme::faint()),
        };
        div()
            .flex()
            .items_center()
            .h(px(26.))
            .px(px(14.))
            .bg(theme::panel())
            .border_t_1()
            .border_color(theme::border())
            .font_family(MONO)
            .text_size(px(11.))
            .text_color(color)
            .child(div().flex_1().child(text))
            .when_some(self.loading, |d, (done, total)| {
                d.child(div().flex_none().text_color(theme::dim()).child(format!("reading files for blame and colors  {done}/{total}")))
            })
    }
}
