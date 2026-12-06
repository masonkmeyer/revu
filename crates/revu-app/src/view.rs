//! Drawing: rows of the diff list plus the chrome around it.

use crate::app::{Composer, EXPAND_STEP, Layout, ReviewApp, Row, Sel, Shared, ViewMode};
use crate::focus::{self, Scope, Scroller, field, tab};
use crate::funnel;
use crate::palette::{self, Tag};
use crate::theme::{self, FONT_PX, LINE_H, MONO};
use gpui::{
    AnyElement, ClickEvent, Context, Div, FontStyle, FontWeight, HighlightStyle, Hsla, IntoElement, KeyDownEvent, MouseButton,
    ParentElement, Pixels, Render, SharedString, Stateful, Styled, StyledText, WeakEntity, Window, combine_highlights, div,
    prelude::*, px,
};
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
    composer: Option<&Composer>,
    hscroll: [Pixels; 2],
    app: &WeakEntity<ReviewApp>,
) -> AnyElement {
    // The composer owns the keyboard while it's open; every other row is part of the page.
    // Either way, Tab landing on a control in the list scrolls the list to it.
    let scope = if matches!(shared.rows[ix], Row::Composer) { Scope::Modal } else { Scope::Page };
    let _region = focus::region(scope, Scroller::List);
    match &shared.rows[ix] {
        Row::File(fi) => file_header(shared, *fi, app),
        Row::Hunk(fi, hi) => hunk_header(shared, *fi, *hi, app),
        Row::Tail(fi) => tail_bar(shared, *fi, app),
        Row::Line(fi, hi, li) => line_row(ix, shared, *fi, *hi, *li, sel, hscroll, app),
        Row::Split(fi, hi, sr) => split_row(ix, shared, (*fi, *hi), *sr, sel, hscroll, app),
        Row::Thread(ci) => thread_card(shared, *ci, app),
        Row::SelectBar => select_bar(sel, app),
        Row::Composer => composer_card(composer, app),
        Row::Empty => div().px(px(16.)).py(px(10.)).text_color(theme::dim()).child("Binary file not shown").into_any_element(),
    }
}

fn file_header(shared: &Shared, fi: usize, app: &WeakEntity<ReviewApp>) -> AnyElement {
    let f = &shared.files[fi];
    let info = shared.info[fi];
    // Clicking the header flips between the changes alone and the whole file.
    let toggle = if f.hidden_total(info.total) > 0 {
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
    let head = move |d: Stateful<Div>| {
        d.flex()
            .items_center()
            .gap(px(10.))
            .h(px(36.))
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
            .when_some(toggle, |d, label| {
                d.child(div().flex_1()).child(div().text_size(px(11.)).text_color(theme::dim()).child(label))
            })
    };
    // A header with nothing to toggle is just a label, not something to Tab to.
    let head = if toggle.is_some() { tab(("file-head", fi), head).into_any_element() } else { head(div().id(("file-head", fi))).into_any_element() };
    div().pt(px(14.)).w_full().child(head).into_any_element()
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
        .font_family(MONO)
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
        .font_family(MONO)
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
    sel: Option<&Sel>,
    hscroll: [Pixels; 2],
    app: &WeakEntity<ReviewApp>,
) -> AnyElement {
    let side = if shared.files[fi].hunks[hi].lines[li].kind == LineKind::Removed { Side::Old } else { Side::New };
    cell(("line", ix), shared, (fi, hi, li), side, Cell::Unified, sel, hscroll[0], app).into_any_element()
}

fn split_row(
    ix: usize,
    shared: &Shared,
    (fi, hi): (usize, usize),
    sr: SplitRow,
    sel: Option<&Sel>,
    hscroll: [Pixels; 2],
    app: &WeakEntity<ReviewApp>,
) -> AnyElement {
    // A missing side (e.g. a pure addition) is a quiet filler, so the eye reads it as "nothing here".
    // It still takes the wheel, or the empty half of an added file couldn't scroll its neighbour.
    let filler = |half: usize| {
        scrolls_sideways(div().id(("filler", ix * 2 + half)).flex_1().min_w_0().h(px(LINE_H)).bg(theme::panel()), half, app).into_any_element()
    };
    let l = sr.left.map_or_else(|| filler(0), |li| cell(("l", ix), shared, (fi, hi, li), Side::Old, Cell::Left, sel, hscroll[0], app).into_any_element());
    let r = sr.right.map_or_else(|| filler(1), |li| cell(("r", ix), shared, (fi, hi, li), Side::New, Cell::Right, sel, hscroll[1], app).into_any_element());
    let gutter = div()
        .w(px(funnel::GUTTER))
        .h(px(LINE_H))
        .flex_none()
        .bg(theme::panel())
        .when_some(sr.funnel, |d, f| d.child(ribbon(f).size_full()));
    div().flex().flex_row().w_full().child(l).child(gutter).child(r).into_any_element()
}

/// This row's slice of the ribbon joining a removed block to its replacement.
fn ribbon(f: Funnel) -> gpui::Canvas<()> {
    use gpui::{ContentMask, PathBuilder, canvas, linear_color_stop, linear_gradient, point};
    canvas(
        |_, _, _| (),
        move |bounds, _, window, _cx| {
            let Some(curve) = funnel::bottom_edge(f, LINE_H) else { return };
            let [left, control_a, control_b, right] = curve.map(|(x, y)| {
                point(bounds.origin.x + bounds.size.width * x, bounds.origin.y + px(y))
            });
            let top = bounds.origin.y - px(f.row as f32 * LINE_H);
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

/// Fixed width beside the code in a unified row: bar, two number columns, sign.
pub const UNIFIED_CHROME: f32 = 4. + 46. * 2. + 18.;
/// The same in one half of a split row: bar, one number column, sign.
pub const SPLIT_CHROME: f32 = 4. + 46. + 18.;

/// Let the wheel pan this half of the diff sideways. (The list itself only knows up and down.)
fn scrolls_sideways(d: Stateful<Div>, half: usize, app: &WeakEntity<ReviewApp>) -> Stateful<Div> {
    let app = app.clone();
    d.on_scroll_wheel(move |ev, window, cx| {
        let dx = ev.delta.pixel_delta(px(LINE_H)).x;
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
    sel: Option<&Sel>,
    hx: Pixels,
    app: &WeakEntity<ReviewApp>,
) -> Stateful<Div> {
    let f = &shared.files[fi];
    let l = &f.hunks[hi].lines[li];
    let no = if side == Side::Old { l.old_lineno } else { l.new_lineno }.unwrap_or(0);
    let path = f.path().to_string();

    let selected = sel.is_some_and(|s| s.path == path && s.side == side && (s.range().0..=s.range().1).contains(&no));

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
        .h(px(LINE_H))
        .bg(bg)
        .font_family(MONO)
        .text_size(px(FONT_PX))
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
    let row = scrolls_sideways(row, if layout == Cell::Right { 1 } else { 0 }, app);

    let bar = div().w(px(4.)).h_full().flex_none().bg(source.map_or(gpui::transparent_black(), |(c, _)| c));
    let numbers = match layout {
        Cell::Unified => div().flex().flex_none().child(num_cell(l.old_lineno, selected)).child(num_cell(l.new_lineno, selected)),
        Cell::Left => div().flex().flex_none().child(num_cell(l.old_lineno, selected)),
        Cell::Right => div().flex().flex_none().child(num_cell(l.new_lineno, selected)),
    };
    row.when(layout != Cell::Left, |d| d.child(bar))
        .when(layout == Cell::Left, |d| d.child(div().w(px(4.)).flex_none())) // keep text aligned with the right half
        .child(numbers)
        .child(div().w(px(18.)).flex_none().text_color(sign_fg).child(sign))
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

fn num_cell(n: Option<u32>, selected: bool) -> Div {
    div()
        .w(px(46.))
        .flex_none()
        .pr(px(8.))
        .text_right()
        .text_color(if selected { theme::text() } else { theme::faint() })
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
                    if c.remote_url.is_some() { if resolved { "Reopen locally" } else { "Resolve locally" } } else if resolved { "Reopen" } else { "Resolve" },
                    theme::dim(),
                    move |_ev: &ClickEvent, _w, cx| {
                        let id = id.clone();
                        app.update(cx, |this, cx| this.toggle_resolved(&id, cx)).ok();
                    },
                )),
        )
        .child(div().text_color(theme::text()).child(c.body.clone()))
        .children(c.remote_url.as_ref().map(|url| {
            let url = url.clone();
            button(("github-comment", ci), "View on GitHub ↗", theme::accent(), move |_ev: &ClickEvent, _w, cx| cx.open_url(&url))
        }))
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
                    .font_family(MONO)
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
    let label = if s == e { format!("line {s}") } else { format!("lines {s}–{e}") };
    let (cancel_app, send_app, destination_app) = (app.clone(), app.clone(), app.clone());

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
        div().child(format!("{}▏", c.text)).into_any_element()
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
                        .when(c.github_available, |d| d.child(button("destination", if c.github { "GitHub ▾" } else { "Local ▾" }, theme::accent(),
                            move |_ev: &ClickEvent, _w, cx| {
                                destination_app.update(cx, |this, cx| this.toggle_comment_destination(cx)).ok();
                            })))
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
                        .child(button("cancel", "Cancel", theme::dim(), move |_ev: &ClickEvent, _w, cx| {
                            cancel_app.update(cx, |this, cx| this.cancel_composer(cx)).ok();
                        }))
                        .child(button("send", if c.sending { "Posting…" } else if c.github { "Post to GitHub" } else { "Comment locally" }, theme::accent(), move |_ev: &ClickEvent, _w, cx| {
                            send_app.update(cx, |this, cx| this.submit_composer(cx)).ok();
                        })),
                ),
        )
        .into_any_element()
}

impl Render for ReviewApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.prepare_focus(window, cx);
        let diff = self.diff_list(cx);
        div()
            .id("root")
            .relative()
            .key_context("Review")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| this.on_key(ev, window, cx)))
            // Reaching for the mouse ends keyboard navigation, and with it the focus ring.
            .capture_any_mouse_down(cx.listener(|this, _ev, _w, cx| this.pointer_used(cx)))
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
                    .child(if self.tour_open { self.tour_panel(cx).into_any_element() } else { self.sidebar(cx).into_any_element() })
                    .child(div().flex_1().min_w_0().h_full().child(diff))
                    .children(self.diff_search_panel(cx)),
            )
            .child(self.status_bar())
            .children(self.palette_overlay(cx))
            .children(self.settings_overlay(window, cx))
            .children(self.pr_overlay(cx))
    }
}

impl ReviewApp {
    fn diff_search_panel(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let search = self.diff_search.as_ref()?;
        let _region = focus::region(Scope::Page, Scroller::Handle(search.scroll.clone()));
        let rows: Vec<_> = search.hits.iter().enumerate().map(|(index, hit)| {
            let file = &self.files[hit.file];
            let line = &file.hunks[hit.hunk].lines[hit.line];
            let no = if line.kind == LineKind::Removed { line.old_lineno } else { line.new_lineno }.unwrap_or(0);
            let label = format!("{}:{}", file.path(), no);
            let range = hit.range.clone();
            let (text, map) = expand_tabs(&line.text);
            let mark = (map[range.start]..map[range.end], HighlightStyle { background_color: Some(theme::search_bg()), ..Default::default() });
            let selected = index == search.selected;
            let click = cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.select_diff_hit(index, cx));
            tab(("diff-hit", index), move |d| d.flex().flex_col().gap(px(3.)).p(px(9.))
                .border_b_1().border_color(theme::border()).cursor_pointer()
                .when(selected, |d| d.bg(theme::accent().opacity(0.14)))
                .hover(|d| d.bg(theme::raised()))
                .child(div().text_size(px(10.5)).text_color(theme::dim()).truncate().child(label))
                .child(div().font_family(MONO).text_size(px(11.)).overflow_hidden().whitespace_nowrap()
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
                .child(if search.query.is_empty() { "Search diff… ▏".to_string() } else { format!("{}▏", search.query) })))
            .child(div().flex().items_center().gap(px(8.)).p(px(10.))
                .child(button("diff-regex", if search.regex { ".* Regex on" } else { ".* Regex off" }, theme::accent(),
                    cx.listener(|this, _ev: &ClickEvent, _w, cx| this.toggle_diff_regex(cx))))
                .child(div().text_size(px(11.)).text_color(theme::dim()).child(format!("{} matches", search.hits.len()))))
            .children(search.error.as_ref().map(|e| div().px(px(10.)).text_color(theme::rem_fg()).child(e.clone())))
            .child(div().id("diff-search-results").flex_1().min_h_0().overflow_y_scroll().track_scroll(&search.scroll).children(rows))
            .child(div().p(px(8.)).text_size(px(10.5)).text_color(theme::dim()).child("↵ next  ·  ⇧↵ previous  ·  ⌘R regex  ·  esc close")))
    }

    fn pr_overlay(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let input = self.pr_input.as_ref()?;
        let _region = focus::region(Scope::Modal, Scroller::Fixed);
        Some(div().absolute().inset_0().flex().items_center().justify_center().bg(theme::bg().opacity(0.9))
            .child(div().w(px(560.)).p(px(24.)).rounded(px(10.)).bg(theme::panel()).border_1().border_color(theme::border())
                .flex().flex_col().gap(px(16.))
                .child(div().text_size(px(20.)).child("Open GitHub pull request"))
                .child(div().text_color(theme::dim()).child("Paste a PR URL, or enter a number for this repository. Uses gh auth login."))
                .child(field("pr-field", &self.pr_field, |d| d.p(px(12.)).bg(theme::bg()).font_family(MONO).border_1().border_color(theme::bg())
                    .child(if input.text.is_empty() { "https://github.com/owner/repo/pull/123 ▏".into() } else { format!("{}▏", input.text) })))
                .children(self.error.as_ref().map(|e| div().text_color(theme::rem_fg()).child(e.clone())))
                .child(div().flex().gap(px(12.))
                    .child(button("pr-diff", if input.loading { "Loading…" } else { "Open diff ↵" }, theme::accent(),
                        cx.listener(|this, _ev: &ClickEvent, _w, cx| this.start_pr(false, cx))))
                    .child(button("pr-tour", "Open tour ⇧↵", theme::accent(),
                        cx.listener(|this, _ev: &ClickEvent, _w, cx| this.start_pr(true, cx))))
                    .child(button("pr-cancel", "Cancel", theme::dim(),
                        cx.listener(|this, _ev: &ClickEvent, _w, cx| {
                            if !this.pr_input.as_ref().is_some_and(|i| i.loading) { this.pr_input = None; cx.notify(); }
                        }))))))
    }

    fn tour_panel(&self, cx: &mut Context<Self>) -> Div {
        let mut panel = div().w(px(410.)).flex_none().h_full().flex().flex_col()
            .border_r_1().border_color(theme::border()).bg(theme::panel())
            .child(self.review_tabs(cx));
        if let Some(error) = &self.tour_error {
            panel = panel.child(div().p(px(16.)).text_color(theme::rem_fg()).child(error.clone()));
        }
        let Some(tour) = &self.tour else {
            let import = match &self.review.source {
                Some(revu_core::SourceControl::GitHub(pr)) => format!("revu --pr {} tour import <file.json>", pr.url()),
                None => "revu tour import <file.json>".into(),
            };
            return panel.child(div().p(px(16.)).flex().flex_col().gap(px(12.))
                .child("Ask your agent to create a tour of this branch.")
                .child(div().font_family(MONO).child("revu tour prompt"))
                .child(format!("In this repository, the agent imports its tour with {import}. It appears here automatically. Customize the prompt in Settings.")));
        };
        let page = self.tour_page;
        let stop = page.checked_sub(1).and_then(|i| tour.stops.get(i));
        let title = stop.map_or(&tour.title, |s| &s.title);
        panel = panel
            .when(self.tour_stale, |d| d.child(div().p(px(12.)).text_color(theme::rem_fg())
                .child("Tour and review commits differ. Reopen the viewer after branch changes; ask your agent to regenerate older tours. Code jumps are disabled.")))
            .child(div().px(px(16.)).pb(px(12.)).flex().items_center().gap(px(8.))
                .child(button("tour-prev", "←", theme::accent(), cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.tour_goto(page.saturating_sub(1), cx))))
                .child(div().flex_1().child(if page == 0 { format!("Overview · {} stops", tour.stops.len()) } else { format!("Stop {page} of {}", tour.stops.len()) }))
                .child(button("tour-next", "→", theme::accent(), cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.tour_goto(page + 1, cx)))));
        // The stop list scrolls; Tab landing on a stop below the fold brings it up.
        let _region = focus::region(Scope::Page, Scroller::Handle(self.tour_scroll.clone()));
        panel = panel
            .child(div().id("tour-scroll").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.tour_scroll)
                .p(px(16.)).flex().flex_col().gap(px(16.))
                .child(div().text_size(px(20.)).font_weight(FontWeight::BOLD).child(title.clone()))
                .children(self.tour_content.get(page).map(|m| m.render()))
                .children(stop.map(|s| div().flex().flex_col().gap(px(6.))
                    .child(div().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme::dim()).child("RELATED CODE"))
                    .children(std::iter::once((s.path.as_str(), s.side, s.start_line, s.end_line))
                        .chain(s.related.iter().map(|r| (r.path.as_str(), r.side, r.start_line, r.end_line)))
                        .enumerate().map(|(i, (path, side, start, end))| {
                            button(("tour-location", i), &format!("{}:{}-{} ({:?}){}", path, start, end, side,
                                if i == self.tour_location { "  ◀" } else { "" }), theme::accent(),
                                cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.tour_goto_location(page, i, cx)))
                        }))))
                .children((page == 0).then(|| div().flex().flex_col().gap(px(8.)).children(tour.stops.iter().enumerate().map(|(i, s)| {
                    button(("tour-stop", i), &format!("{}. {}", i + 1, s.title), theme::accent(),
                        cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.tour_goto(i + 1, cx)))
                })))));
        panel
    }

    fn header_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let r = &self.review.range;
        let adds: usize = self.files.iter().map(|f| f.additions()).sum();
        let dels: usize = self.files.iter().map(|f| f.deletions()).sum();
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
            .child(button("open-pr", "Open PR", theme::accent(), cx.listener(|this, _ev: &ClickEvent, _w, cx| this.open_pr_input(cx))))
            .child(self.search_button(cx))
            .child(button("open-diff-search", "Find in diff  ⌘F", theme::accent(),
                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.open_diff_search(cx))))
            .child(self.settings_button(cx))
            .child(self.theme_toggle(cx))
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
        tab(id, move |d| {
            d.px(px(10.))
                .py(px(3.))
                .text_size(px(11.5))
                .cursor_pointer()
                .when(on, |d| d.bg(theme::accent().opacity(0.18)).text_color(theme::accent()))
                .when(!on, |d| d.text_color(theme::dim()).hover(|s| s.text_color(theme::text())))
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

    fn theme_toggle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pick = |id, label, which: theme::Mode, cx: &mut Context<Self>| {
            Self::segment(id, label, theme::mode() == which, cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_theme(which, cx)))
        };
        Self::segmented(pick("theme-light", "Light", theme::Mode::Light, cx), pick("theme-dark", "Dark", theme::Mode::Dark, cx))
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
    fn sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use revu_core::tree::{self, TreeRow};
        let paths: Vec<&str> = self.files.iter().map(|f| f.path()).collect();
        // The rows scroll; the header above them doesn't. Build the rows first, under their own region.
        let region = focus::region(Scope::Page, Scroller::Handle(self.sidebar_scroll.clone()));
        let rows: Vec<_> = tree::flatten(&paths, &self.collapsed).into_iter().enumerate().map(|(ix, row)| match row {
            TreeRow::Dir { path, name, depth, files, expanded } => {
                let open = self.comments_under(&path);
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
                        .hover(|s| s.bg(theme::raised()))
                        .on_click(click)
                        .child(div().w(px(12.)).flex_none().font_family(MONO).text_size(px(12.)).text_color(theme::dim()).child(if expanded { "\u{25be}" } else { "\u{25b8}" }))
                        .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::MEDIUM).text_size(px(12.5)).text_color(theme::dim()).child(name))
                        // Folded directories say how much they're hiding.
                        .when(!expanded, |d| d.child(div().text_size(px(11.)).text_color(theme::faint()).child(files.to_string())))
                        .when(open > 0, |d| d.child(pill(open.to_string(), theme::kind_color(Kind::Confusion))))
                })
            }
            TreeRow::File { index, name, depth } => {
                let f = &self.files[index];
                let open = self.comments_in(f.path());
                let ignored = self.shared.info.get(index).is_some_and(|i| i.ignored);
                let click = cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.scroll_to_file(index, cx));
                tab(("file", ix), move |d| {
                    d.when(ignored, |d| d.opacity(0.55))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .h(px(26.))
                        // +18 (chevron 12 + gap 6) lines file names up under their directory's *name*.
                        .pl(px(10. + depth as f32 * 14. + 18.))
                        .pr(px(10.))
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::raised()))
                        .on_click(click)
                        .child(div().size(px(7.)).flex_none().rounded_full().bg(theme::file_status_color(f.status)))
                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.5)).child(name))
                        .when(open > 0, |d| d.child(pill(open.to_string(), theme::kind_color(Kind::Confusion))))
                })
            }
        }).collect();
        drop(region);

        let all_open = self.collapsed.is_empty();
        div()
            .w(px(280.))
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
                    .child(div().flex_1().text_size(px(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme::faint()).child(format!("CHANGED FILES  \u{b7}  {}", self.files.len())))
                    .child(tab("fold-all", |d| {
                        d.text_size(px(11.))
                            .text_color(theme::dim())
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::accent()))
                            .child(if all_open { "Collapse all" } else { "Expand all" })
                            .on_click(cx.listener(move |this, _ev: &ClickEvent, _w, cx| this.set_all_collapsed(all_open, cx)))
                    })),
            )
            .child(div().id("sidebar").flex_1().min_h_0().py(px(6.)).overflow_y_scroll().track_scroll(&self.sidebar_scroll).children(rows))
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
                        div().child(format!("{}\u{258f}", ui.draft))
                    })
            }))
            .child(button("add-pattern", "Add", if draft_empty { theme::faint() } else { theme::accent() },
                cx.listener(|this, _ev: &ClickEvent, _w, cx| this.submit_ignore_draft(cx))));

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
                .child(heading("TOUR PROMPT", "Your agent reads this with `revu tour prompt`. Click to edit; changes save automatically."))
                // Focus is what "editing" means: click it or Tab to it and type; esc or Tab moves on.
                .child(field("tour-prompt-input", &self.prompt_field, |d| d.p(px(10.)).rounded(px(6.)).bg(theme::bg()).border_1()
                    .h(px(180.)).overflow_y_scroll()
                    .border_color(theme::border())
                    .font_family(MONO).text_size(px(11.)).cursor_text()
                    .child(format!("{}{}", s.tour_prompt, if editing_prompt { "▏" } else { "" }))))
                .child(div().text_size(px(11.)).text_color(theme::dim()).child("⌘V paste · ⌘backspace clear · esc or tab to finish editing"))
                .child(button("reset-tour-prompt", "Reset prompt", theme::dim(), cx.listener(|this, _ev: &ClickEvent, _w, cx| {
                    this.reset_tour_prompt(cx);
                }))))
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
                div().flex_1().text_size(px(14.)).child(format!("{}\u{258f}", p.query))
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
            .child(text)
    }
}
