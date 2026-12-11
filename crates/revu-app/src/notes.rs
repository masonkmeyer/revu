//! Tour stops as notebook cells: where each one sits in the diff, above the code it explains.
//!
//! The planning is pure (a tour and the files on screen in, row positions out) so it can be
//! tested without a window; `ReviewApp::rebuild` only has to splice the cells into its rows.
use crate::tour::Markdown;
use revu_core::{FileDiff, Side, Tour};
use std::collections::HashMap;
use std::rc::Rc;

/// One cell of the tour: its overview, or one of its stops (by position in the saved tour).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NoteId {
    Overview,
    Stop(usize),
}

/// What the cells need to draw, shared by every row.
pub struct Notes {
    pub tour: Rc<Tour>,
    /// Parsed Markdown: the overview first, then each stop's body.
    pub content: Rc<Vec<Markdown>>,
    /// The tour was written for other commits, so its line numbers can't be trusted. Its cells
    /// are stacked at the top of the diff, unattached to any code.
    pub stale: bool,
    /// Stops in the order the diff shows them, which is by position in the code.
    pub order: Vec<usize>,
    /// Each stop's place in `order`, 1-based.
    pub number: Vec<usize>,
    /// Primary line ranges per (file, side), tinted so you can see what a cell is about.
    pub covered: HashMap<(usize, Side), Vec<(u32, u32)>>,
}

impl Notes {
    pub fn covers(&self, file: usize, side: Side, no: u32) -> bool {
        self.covered.get(&(file, side)).is_some_and(|ranges| ranges.iter().any(|&(a, b)| (a..=b).contains(&no)))
    }

    /// The cell before or after `note` in reading order.
    pub fn neighbor(&self, note: NoteId, forward: bool) -> Option<NoteId> {
        let at = match note {
            NoteId::Overview => None,
            NoteId::Stop(i) => Some(self.number[i] - 1),
        };
        let next = match (at, forward) {
            (None, true) => 0,
            (None, false) => return None,
            (Some(a), true) => a + 1,
            (Some(a), false) => match a.checked_sub(1) {
                Some(p) => p,
                None => return Some(NoteId::Overview),
            },
        };
        self.order.get(next).map(|&i| NoteId::Stop(i))
    }
}

/// Where the diff's rows should put each cell.
#[derive(Default)]
pub struct Plan {
    /// Cells that open the diff.
    pub top: Vec<NoteId>,
    /// Cells drawn just before the line (file, hunk, line) of the diff.
    pub before: HashMap<(usize, usize, usize), Vec<NoteId>>,
    /// Cells for code past a file's last hunk (or in a file with no lines to show).
    pub at_end: HashMap<usize, Vec<NoteId>>,
}

/// Lay out `tour` over `files`. `folded` says which files draw nothing but their header, and
/// `anchored` is false when the tour no longer matches the code it was written against.
pub fn plan(tour: Rc<Tour>, content: Rc<Vec<Markdown>>, files: &[FileDiff], folded: impl Fn(&str) -> bool, anchored: bool) -> (Plan, Notes) {
    let mut plan = Plan { top: vec![NoteId::Overview], ..Plan::default() };
    let count = tour.stops.len();
    let mut covered: HashMap<(usize, Side), Vec<(u32, u32)>> = HashMap::new();
    if !anchored {
        plan.top.extend((0..count).map(NoteId::Stop));
        let notes = Notes { tour, content, stale: true, order: (0..count).collect(), number: (1..=count).collect(), covered };
        return (plan, notes);
    }
    // (where the stop lands, its index): sorting these is reading order. A stop whose file isn't
    // on screen has nowhere to land, and trails the rest.
    let mut placed: Vec<((usize, usize, usize), usize)> = Vec::new();
    let mut homeless = Vec::new();
    for (i, stop) in tour.stops.iter().enumerate() {
        let file = files.iter().position(|f| match stop.side {
            Side::Old => f.old_path.as_deref() == Some(stop.path.as_str()),
            Side::New => f.new_path.as_deref() == Some(stop.path.as_str()),
        });
        match file.filter(|&fi| !folded(files[fi].path())) {
            Some(fi) => {
                covered.entry((fi, stop.side)).or_default().push((stop.start_line, stop.end_line));
                placed.push((landing(&files[fi], fi, stop.side, stop.start_line), i));
            }
            None => homeless.push(i),
        }
    }
    // Stable, so stops that land on the same line keep the order they were written in.
    placed.sort_by_key(|&(at, _)| at);
    for &((fi, hi, li), i) in &placed {
        if hi == usize::MAX {
            plan.at_end.entry(fi).or_default().push(NoteId::Stop(i));
        } else {
            plan.before.entry((fi, hi, li)).or_default().push(NoteId::Stop(i));
        }
    }
    let order: Vec<usize> = placed.iter().map(|&(_, i)| i).chain(homeless).collect();
    let mut number = vec![0; count];
    for (n, &i) in order.iter().enumerate() {
        number[i] = n + 1;
    }
    (plan, Notes { tour, content, stale: false, order, number, covered })
}

/// The first line of `file` at or after `start` on `side`: a cell goes right above it, so a range
/// whose first lines are hidden context still lands beside the change that follows. Past the
/// last hunk it lands at the file's end (`hunk == usize::MAX`, which also sorts it last).
fn landing(file: &FileDiff, fi: usize, side: Side, start: u32) -> (usize, usize, usize) {
    for (hi, hunk) in file.hunks.iter().enumerate() {
        for (li, line) in hunk.lines.iter().enumerate() {
            let no = match side {
                Side::Old => line.old_lineno,
                Side::New => line.new_lineno,
            };
            if no.is_some_and(|n| n >= start) {
                return (fi, hi, li);
            }
        }
    }
    (fi, usize::MAX, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use revu_core::diff::parse_unified as parse_diff;
    use revu_core::TourStop;

    fn files() -> Vec<FileDiff> {
        parse_diff(
            "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,2 +1,3 @@\n one\n+two\n three\n@@ -20,2 +21,3 @@\n x\n+y\n z\n\
             diff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1,2 @@\n b\n+c\n",
        )
    }

    fn stop(path: &str, side: Side, start: u32, end: u32) -> TourStop {
        TourStop { title: "t".into(), body: "b".into(), path: path.into(), side, start_line: start, end_line: end, related: Vec::new() }
    }

    fn tour(stops: Vec<TourStop>) -> Rc<Tour> {
        Rc::new(Tour { title: "T".into(), body: "overview".into(), stops, head_sha: String::new(), merge_base: String::new() })
    }

    fn make(stops: Vec<TourStop>, folded: &[&str], anchored: bool) -> (Plan, Notes) {
        let content = Rc::new(vec![Markdown::parse("overview")]);
        plan(tour(stops), content, &files(), |p| folded.contains(&p), anchored)
    }

    #[test]
    fn cells_go_above_their_code_in_reading_order_not_authoring_order() {
        // Written as a story: b.rs first, then a.rs's second hunk, then a.rs's first.
        let (plan, notes) = make(vec![stop("b.rs", Side::New, 2, 2), stop("a.rs", Side::New, 22, 22), stop("a.rs", Side::New, 2, 2)], &[], true);
        assert_eq!(plan.top, [NoteId::Overview]);
        assert_eq!(plan.before[&(0, 0, 1)], [NoteId::Stop(2)]);
        assert_eq!(plan.before[&(0, 1, 1)], [NoteId::Stop(1)]);
        assert_eq!(plan.before[&(1, 0, 1)], [NoteId::Stop(0)]);
        assert_eq!(notes.order, [2, 1, 0]);
        assert_eq!(notes.number, [3, 2, 1]);
    }

    #[test]
    fn neighbors_walk_the_diff_from_the_overview() {
        let (_, notes) = make(vec![stop("b.rs", Side::New, 2, 2), stop("a.rs", Side::New, 2, 2)], &[], true);
        assert_eq!(notes.neighbor(NoteId::Overview, true), Some(NoteId::Stop(1)));
        assert_eq!(notes.neighbor(NoteId::Overview, false), None);
        assert_eq!(notes.neighbor(NoteId::Stop(1), true), Some(NoteId::Stop(0)));
        assert_eq!(notes.neighbor(NoteId::Stop(1), false), Some(NoteId::Overview));
        assert_eq!(notes.neighbor(NoteId::Stop(0), true), None);
    }

    #[test]
    fn a_range_in_hidden_context_lands_on_the_next_visible_line() {
        // Line 10 is between the hunks: it lands above the second hunk's first line.
        let (plan, _) = make(vec![stop("a.rs", Side::New, 10, 12)], &[], true);
        assert_eq!(plan.before[&(0, 1, 0)], [NoteId::Stop(0)]);
        // Past the last hunk it lands at the end of the file.
        let (plan, _) = make(vec![stop("a.rs", Side::New, 90, 91)], &[], true);
        assert_eq!(plan.at_end[&0], [NoteId::Stop(0)]);
    }

    #[test]
    fn old_side_stops_find_removed_lines() {
        let removed = parse_diff("diff --git a/r.rs b/r.rs\n--- a/r.rs\n+++ b/r.rs\n@@ -1,3 +1,2 @@\n keep\n-gone\n tail\n");
        let content = Rc::new(vec![Markdown::parse("o")]);
        let (plan, notes) = super::plan(tour(vec![stop("r.rs", Side::Old, 2, 2)]), content, &removed, |_| false, true);
        assert_eq!(plan.before[&(0, 0, 1)], [NoteId::Stop(0)]);
        assert!(notes.covers(0, Side::Old, 2) && !notes.covers(0, Side::New, 2) && !notes.covers(0, Side::Old, 3));
    }

    #[test]
    fn stops_without_a_visible_file_trail_and_draw_nothing() {
        let (plan, notes) = make(vec![stop("nowhere.rs", Side::New, 1, 1), stop("a.rs", Side::New, 2, 2), stop("b.rs", Side::New, 2, 2)], &["b.rs"], true);
        assert_eq!(plan.before.len(), 1);
        assert_eq!(notes.order, [1, 0, 2]);
        assert_eq!(notes.number, [2, 1, 3]);
    }

    #[test]
    fn a_stale_tour_is_stacked_at_the_top() {
        let (plan, notes) = make(vec![stop("b.rs", Side::New, 2, 2), stop("a.rs", Side::New, 2, 2)], &[], false);
        assert_eq!(plan.top, [NoteId::Overview, NoteId::Stop(0), NoteId::Stop(1)]);
        assert!(plan.before.is_empty() && notes.stale && notes.covered.is_empty());
    }
}
