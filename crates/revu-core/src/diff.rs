//! Unified-diff model and parser.

use crate::git::{Range, Repo};
use anyhow::Result;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Added,
    Modified,
    Deleted,
    Renamed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Context,
    Added,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffLine {
    pub kind: LineKind,
    /// 1-based line number on the old (merge-base) side. `None` for added lines.
    pub old_lineno: Option<u32>,
    /// 1-based line number on the new (head) side. `None` for removed lines.
    pub new_lineno: Option<u32>,
    pub text: String,
    /// Git reported "\ No newline at end of file" after this line.
    pub no_newline: bool,
    /// Byte ranges within `text` that differ from the paired line on the
    /// other side. Empty for context lines and unpaired/dissimilar edits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hunk {
    pub old_start: u32,
    pub old_len: u32,
    pub new_start: u32,
    pub new_len: u32,
    /// Text after the second `@@` — usually the enclosing function.
    pub section: String,
    pub lines: Vec<DiffLine>,
}

/// Which hunk a reveal grows into the unchanged lines between two hunks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grow {
    /// Extend the hunk *below* the gap upward (lines just above that hunk).
    Up,
    /// Extend the hunk *above* the gap downward (lines just under that hunk).
    Down,
}

/// Where a split row sits inside one change chunk (a run of removed lines laid
/// against the run of added lines that replaced them). The viewer uses this to
/// draw a ribbon from the left block to the right block across the gutter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Funnel {
    /// This row's index within the chunk (0 = first row).
    pub row: usize,
    /// Rows the chunk occupies on the left (removed lines). 0 for a pure addition.
    pub left_len: usize,
    /// Rows the chunk occupies on the right (added lines). 0 for a pure removal.
    pub right_len: usize,
}

/// One row of a side-by-side view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SplitRow {
    /// Index into `Hunk::lines` for the left cell, if any.
    pub left: Option<usize>,
    /// Index into `Hunk::lines` for the right cell, if any.
    pub right: Option<usize>,
    /// `Some` for rows that belong to a change; `None` for plain context.
    pub funnel: Option<Funnel>,
}

impl Hunk {
    // Git numbers an empty side by the line *before* the change (`@@ -4,0 +5 @@`
    // inserts after old line 4), so "first line covered" is start + 1 there.
    // Everything below works in first/last terms to keep that quirk in one place.
    fn old_first(&self) -> u32 {
        self.old_start + u32::from(self.old_len == 0)
    }

    fn new_first(&self) -> u32 {
        self.new_start + u32::from(self.new_len == 0)
    }

    /// Last line covered (`first - 1` when the side is empty). `first >= 1`, so no underflow.
    fn old_end(&self) -> u32 {
        self.old_first() + self.old_len - 1
    }

    fn new_end(&self) -> u32 {
        self.new_first() + self.new_len - 1
    }

    /// Rewrite the header from first/len pairs, restoring git's empty-side convention.
    fn set_span(&mut self, old_first: u32, old_len: u32, new_first: u32, new_len: u32) {
        let start = |first: u32, len: u32| if len == 0 { first - 1 } else { first };
        (self.old_start, self.old_len) = (start(old_first, old_len), old_len);
        (self.new_start, self.new_len) = (start(new_first, new_len), new_len);
    }

    /// Rows for a side-by-side view.
    ///
    /// Context lines appear on both sides. A run of removed lines is laid
    /// against the run of added lines that follows it, pairwise; whichever
    /// run is longer overhangs against an empty cell.
    pub fn split_rows(&self) -> Vec<SplitRow> {
        let mut rows = Vec::new();
        let mut i = 0;
        let run = |from: usize, kind: LineKind| {
            self.lines[from..].iter().take_while(|l| l.kind == kind).count()
        };
        while i < self.lines.len() {
            match self.lines[i].kind {
                LineKind::Context => {
                    rows.push(SplitRow { left: Some(i), right: Some(i), funnel: None });
                    i += 1;
                }
                LineKind::Added => {
                    // Additions with nothing removed before them: the ribbon fans out of a point.
                    let add = run(i, LineKind::Added);
                    for k in 0..add {
                        rows.push(SplitRow {
                            left: None,
                            right: Some(i + k),
                            funnel: Some(Funnel { row: k, left_len: 0, right_len: add }),
                        });
                    }
                    i += add;
                }
                LineKind::Removed => {
                    let rem = run(i, LineKind::Removed);
                    let add = run(i + rem, LineKind::Added);
                    for k in 0..rem.max(add) {
                        rows.push(SplitRow {
                            left: (k < rem).then_some(i + k),
                            right: (k < add).then_some(i + rem + k),
                            funnel: Some(Funnel { row: k, left_len: rem, right_len: add }),
                        });
                    }
                    i += rem + add;
                }
            }
        }
        rows
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDiff {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub status: FileStatus,
    pub binary: bool,
    pub hunks: Vec<Hunk>,
}

impl FileDiff {
    /// The path to show: where the file lives at head, else where it lived.
    pub fn path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    pub fn additions(&self) -> usize {
        self.count(LineKind::Added)
    }

    pub fn deletions(&self) -> usize {
        self.count(LineKind::Removed)
    }

    fn count(&self, kind: LineKind) -> usize {
        self.hunks
            .iter()
            .flat_map(|h| &h.lines)
            .filter(|l| l.kind == kind)
            .count()
    }

    // ── Revealing unchanged lines ───────────────────────────────────────────
    //
    // A diff only carries a few lines of context. The rest of the file is split
    // into *gaps*: gap `g` is the unchanged stretch just above hunk `g`, and the
    // last gap (`g == hunks.len()`) runs from the final hunk to the end of the
    // file. `total` is the file's line count at head; pass 0 when the text isn't
    // available and nothing is reported hidden.

    /// Head-side line numbers (inclusive) that gap `g` hides, if any.
    fn gap_span(&self, g: usize, total: u32) -> Option<(u32, u32)> {
        let first = match g.checked_sub(1) {
            Some(prev) => self.hunks.get(prev)?.new_end() + 1,
            None => 1,
        };
        let last = self.hunks.get(g).map_or(total, |h| (h.new_first() - 1).min(total));
        (first <= last).then_some((first, last))
    }

    /// How many lines gap `g` hides.
    pub fn hidden(&self, g: usize, total: u32) -> u32 {
        self.gap_span(g, total).map_or(0, |(first, last)| last - first + 1)
    }

    /// Lines hidden across the whole file. A file with no hunks (a pure rename,
    /// a mode change) hides all of it.
    pub fn hidden_total(&self, total: u32) -> u32 {
        (0..=self.hunks.len()).map(|g| self.hidden(g, total)).sum()
    }

    /// Reveal up to `n` of the lines gap `g` hides, growing the hunk on one side
    /// of it. `lines` is the head version of the file. Hunks whose gap closes
    /// merge into one, so no two hunks ever touch.
    pub fn reveal(&mut self, g: usize, dir: Grow, n: u32, lines: &[String]) {
        let Some((first, last)) = self.gap_span(g, lines.len() as u32) else { return };
        let n = n.min(last - first + 1);
        if n == 0 {
            return;
        }
        // Unchanged lines sit at the same offset on both sides; the hunk above
        // the gap says what it is (before any hunk, the numbering still agrees).
        let shift = g
            .checked_sub(1)
            .and_then(|prev| self.hunks.get(prev))
            .map_or(0, |h| i64::from(h.new_end()) - i64::from(h.old_end()));
        let context = |no: u32| context_line((i64::from(no) - shift) as u32, no, &lines[no as usize - 1]);
        match dir {
            Grow::Down => {
                let Some(h) = g.checked_sub(1).and_then(|prev| self.hunks.get_mut(prev)) else { return };
                h.lines.extend((first..first + n).map(context));
                h.set_span(h.old_first(), h.old_len + n, h.new_first(), h.new_len + n);
            }
            Grow::Up => {
                let Some(h) = self.hunks.get_mut(g) else { return };
                h.lines.splice(0..0, (last + 1 - n..=last).map(context));
                h.set_span(h.old_first() - n, h.old_len + n, h.new_first() - n, h.new_len + n);
            }
        }
        self.merge_touching();
    }

    /// Show the whole file: every gap revealed, leaving a single hunk.
    pub fn reveal_all(&mut self, lines: &[String]) {
        let total = lines.len() as u32;
        if self.hunks.is_empty() {
            // Nothing changed in the text (a pure rename or mode change): the
            // file is one hunk of context, numbered the same on both sides.
            if total > 0 {
                self.hunks.push(Hunk {
                    old_start: 1,
                    old_len: total,
                    new_start: 1,
                    new_len: total,
                    section: String::new(),
                    lines: (1..=total).map(|no| context_line(no, no, &lines[no as usize - 1])).collect(),
                });
            }
            return;
        }
        // Each pass closes one gap, and closing a gap merges hunks, so this ends.
        while let Some(g) = (0..=self.hunks.len()).find(|&g| self.hidden(g, total) > 0) {
            self.reveal(g, if g < self.hunks.len() { Grow::Up } else { Grow::Down }, u32::MAX, lines);
        }
    }

    fn merge_touching(&mut self) {
        let mut i = 0;
        while i + 1 < self.hunks.len() {
            if self.hunks[i].new_end() + 1 != self.hunks[i + 1].new_first() {
                i += 1;
                continue;
            }
            let next = self.hunks.remove(i + 1);
            let h = &mut self.hunks[i];
            let (old_len, new_len) = (h.old_len + next.old_len, h.new_len + next.new_len);
            h.lines.extend(next.lines);
            h.set_span(h.old_first(), old_len, h.new_first(), new_len);
        }
    }
}

fn context_line(old: u32, new: u32, text: &str) -> DiffLine {
    DiffLine {
        kind: LineKind::Context,
        old_lineno: Some(old),
        new_lineno: Some(new),
        text: text.to_string(),
        no_newline: false,
        highlights: Vec::new(),
    }
}

/// Everything `head` changed since it forked from `base`.
pub fn load(repo: &Repo, range: &Range, context: u32) -> Result<Vec<FileDiff>> {
    between(repo, &range.merge_base, &range.head_sha, context)
}

/// What a single commit changed (against its first parent), so the viewer
/// can drill from "the whole branch" into "just this step".
pub fn load_commit(repo: &Repo, sha: &str, context: u32) -> Result<Vec<FileDiff>> {
    between(repo, &format!("{sha}^1"), sha, context)
}

fn between(repo: &Repo, from: &str, to: &str, context: u32) -> Result<Vec<FileDiff>> {
    let ctx = format!("-U{context}");
    let raw = repo.git(["diff", "--no-color", "--no-ext-diff", "--no-textconv", "-M", &ctx, from, to])?;
    Ok(parse_unified(&raw))
}

fn parse_hunk_header(line: &str) -> Option<Hunk> {
    // @@ -a[,b] +c[,d] @@ section
    let rest = line.strip_prefix("@@ -")?;
    let (ranges, section) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(" +")?;
    let span = |s: &str| -> Option<(u32, u32)> {
        match s.split_once(',') {
            Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_len) = span(old)?;
    let (new_start, new_len) = span(new)?;
    Some(Hunk {
        old_start,
        old_len,
        new_start,
        new_len,
        section: section.trim().to_string(),
        lines: Vec::new(),
    })
}

/// For `a/P b/P` (no rename) recover `P`. Ambiguous when paths contain
/// spaces *and* differ, but renames are handled by `rename from/to` instead.
fn same_path_from_git_header(rest: &str) -> Option<String> {
    // "a/" + P + " " + "b/" + P  =>  2|P| + 5 bytes.
    let len = rest.len();
    if len < 5 || !(len - 5).is_multiple_of(2) {
        return None;
    }
    let n = (len - 5) / 2;
    let (a, b) = (&rest[..2 + n], &rest[3 + n..]);
    (a.starts_with("a/") && b.starts_with("b/") && a[2..] == b[2..]).then(|| a[2..].to_string())
}

fn strip_ab(p: &str) -> Option<String> {
    let p = p.split('\t').next().unwrap_or(p); // git appends \t after paths with spaces
    if p == "/dev/null" {
        return None;
    }
    Some(p.strip_prefix("a/").or_else(|| p.strip_prefix("b/")).unwrap_or(p).to_string())
}

pub fn parse_unified(input: &str) -> Vec<FileDiff> {
    let mut files: Vec<FileDiff> = Vec::new();
    let mut cur: Option<FileDiff> = None;
    let mut hunk: Option<Hunk> = None;
    // Lines still owed to the open hunk. While > 0 every line is hunk body —
    // this is what stops a removed line like `-- foo` being misread as `--- a/x`.
    let (mut old_left, mut new_left) = (0u32, 0u32);
    let (mut old_ln, mut new_ln) = (0u32, 0u32);

    fn flush_hunk(cur: &mut Option<FileDiff>, hunk: &mut Option<Hunk>) {
        if let (Some(f), Some(h)) = (cur.as_mut(), hunk.take()) {
            f.hunks.push(h);
        }
    }

    let mut it = input.split('\n').peekable();
    while let Some(line) = it.next() {
        if it.peek().is_none() && line.is_empty() {
            break;
        }

        // Checked first: it's never body content (body lines start with
        // ' ', '+' or '-'), and must not be swallowed if counts are off.
        if line.starts_with('\\') {
            if let Some(l) = hunk.as_mut().and_then(|h| h.lines.last_mut()) {
                l.no_newline = true;
            }
            continue;
        }

        if let Some(h) = hunk.as_mut().filter(|_| old_left > 0 || new_left > 0) {
            let (kind, text) = match line.as_bytes().first() {
                Some(b'+') => (LineKind::Added, &line[1..]),
                Some(b'-') => (LineKind::Removed, &line[1..]),
                Some(b' ') => (LineKind::Context, &line[1..]),
                _ => (LineKind::Context, line), // tolerate a stripped blank context line
            };
            let (o, n) = match kind {
                LineKind::Added => {
                    new_left = new_left.saturating_sub(1);
                    new_ln += 1;
                    (None, Some(new_ln))
                }
                LineKind::Removed => {
                    old_left = old_left.saturating_sub(1);
                    old_ln += 1;
                    (Some(old_ln), None)
                }
                LineKind::Context => {
                    old_left = old_left.saturating_sub(1);
                    new_left = new_left.saturating_sub(1);
                    old_ln += 1;
                    new_ln += 1;
                    (Some(old_ln), Some(new_ln))
                }
            };
            h.lines.push(DiffLine {
                kind,
                old_lineno: o,
                new_lineno: n,
                text: text.to_string(),
                no_newline: false,
                highlights: Vec::new(),
            });
            continue;
        }

        if let Some(rest) = line.strip_prefix("diff --git ") {
            flush_hunk(&mut cur, &mut hunk);
            files.extend(cur.take());
            let p = same_path_from_git_header(rest);
            cur = Some(FileDiff {
                old_path: p.clone(),
                new_path: p,
                status: FileStatus::Modified,
                binary: false,
                hunks: Vec::new(),
            });
            continue;
        }

        let Some(f) = cur.as_mut() else { continue };

        if line.starts_with("new file mode") {
            f.status = FileStatus::Added;
            f.old_path = None;
        } else if line.starts_with("deleted file mode") {
            f.status = FileStatus::Deleted;
            f.new_path = None;
        } else if let Some(p) = line.strip_prefix("rename from ") {
            f.status = FileStatus::Renamed;
            f.old_path = Some(p.to_string());
        } else if let Some(p) = line.strip_prefix("rename to ") {
            f.status = FileStatus::Renamed;
            f.new_path = Some(p.to_string());
        } else if line.starts_with("Binary files ") || line.starts_with("GIT binary patch") {
            f.binary = true;
        } else if let Some(p) = line.strip_prefix("--- ") {
            if f.status != FileStatus::Added {
                f.old_path = strip_ab(p).or(f.old_path.take());
            }
        } else if let Some(p) = line.strip_prefix("+++ ") {
            if f.status != FileStatus::Deleted {
                f.new_path = strip_ab(p).or(f.new_path.take());
            }
        } else if let Some(h) = parse_hunk_header(line) {
            flush_hunk(&mut cur, &mut hunk);
            // Counters hold "last line consumed". A zero-length side consumes
            // nothing, so git's odd start value for it (the line *before* the
            // change) never gets used.
            (old_ln, new_ln) = (h.old_start.saturating_sub(1), h.new_start.saturating_sub(1));
            (old_left, new_left) = (h.old_len, h.new_len);
            hunk = Some(h);
        }
    }
    flush_hunk(&mut cur, &mut hunk);
    files.extend(cur);
    for h in files.iter_mut().flat_map(|f| &mut f.hunks) {
        crate::intraline::highlight_hunk(h);
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
diff --git a/src/a.rs b/src/a.rs
index 111..222 100644
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,4 +1,4 @@ fn main() {
 one
-two
+TWO
+extra
 three
-- four
\\ No newline at end of file
diff --git a/new.txt b/new.txt
new file mode 100644
index 000..333
--- /dev/null
+++ b/new.txt
@@ -0,0 +1,2 @@
+hello
+world
diff --git a/img.png b/img.png
index 1..2 100644
Binary files a/img.png and b/img.png differ
diff --git a/old name.rs b/new name.rs
similarity index 90%
rename from old name.rs
rename to new name.rs
";

    #[test]
    fn parses_modify_add_binary_rename() {
        let files = parse_unified(SAMPLE);
        assert_eq!(files.len(), 4);

        let a = &files[0];
        assert_eq!(a.path(), "src/a.rs");
        assert_eq!(a.hunks.len(), 1);
        let h = &a.hunks[0];
        assert_eq!(h.section, "fn main() {");
        assert_eq!((h.old_start, h.old_len, h.new_start, h.new_len), (1, 4, 1, 4));
        assert_eq!((a.additions(), a.deletions()), (2, 2));
        // `-- four` must stay a removed line, not become a bogus `--- ` header.
        let last = h.lines.last().unwrap();
        assert_eq!((last.kind, last.text.as_str()), (LineKind::Removed, "- four"));
        assert!(last.no_newline);
        let added: Vec<_> = h.lines.iter().filter(|l| l.kind == LineKind::Added).map(|l| l.new_lineno.unwrap()).collect();
        assert_eq!(added, [2, 3]);

        let n = &files[1];
        assert_eq!((n.status, n.path()), (FileStatus::Added, "new.txt"));
        assert_eq!(n.hunks[0].lines[0].new_lineno, Some(1));
        assert_eq!(n.hunks[0].lines[0].old_lineno, None);

        assert!(files[2].binary);
        assert_eq!(files[2].path(), "img.png");

        // Side by side: context both sides; -two pairs with +TWO; +extra overhangs
        // on the right; three is context; `- four` has nothing opposite.
        let rows = h.split_rows();
        assert_eq!(
            rows.iter().map(|r| (r.left, r.right)).collect::<Vec<_>>(),
            [(Some(0), Some(0)), (Some(1), Some(2)), (None, Some(3)), (Some(4), Some(4)), (Some(5), None)]
        );
        // The 1-removed/2-added chunk spans two rows and widens from 1 to 2;
        // context carries no funnel; a lone removal narrows to nothing.
        let f = |row, left_len, right_len| Some(Funnel { row, left_len, right_len });
        assert_eq!(rows.iter().map(|r| r.funnel).collect::<Vec<_>>(), [None, f(0, 1, 2), f(1, 1, 2), None, f(0, 1, 0)]);

        let r = &files[3];
        assert_eq!(r.status, FileStatus::Renamed);
        assert_eq!(r.old_path.as_deref(), Some("old name.rs"));
        assert_eq!(r.new_path.as_deref(), Some("new name.rs"));
    }

    // ── revealing context ───────────────────────────────────────────────────

    fn lines(n: u32) -> Vec<String> {
        (1..=n).map(|i| format!("line {i}")).collect()
    }

    /// Diff `old` against `new` the way `git diff -U<ctx>` would, via `similar`.
    fn diff_of(old: &[String], new: &[String], ctx: usize) -> FileDiff {
        let join = |v: &[String]| v.iter().map(|l| format!("{l}\n")).collect::<String>();
        let body = similar::TextDiff::from_lines(&join(old), &join(new))
            .unified_diff()
            .context_radius(ctx)
            .header("a/f", "b/f")
            .to_string();
        let mut files = parse_unified(&format!("diff --git a/f b/f\n{body}"));
        files.pop().unwrap_or(FileDiff {
            old_path: Some("f".into()),
            new_path: Some("f".into()),
            status: FileStatus::Modified,
            binary: false,
            hunks: Vec::new(),
        })
    }

    /// Everything a reveal must preserve: numbers match the real files, headers
    /// match their lines, and hunks never touch.
    fn check(f: &FileDiff, old: &[String], new: &[String]) {
        for h in &f.hunks {
            let (mut o, mut n) = (h.old_first(), h.new_first());
            for l in &h.lines {
                if l.kind != LineKind::Added {
                    assert_eq!(l.old_lineno, Some(o), "old numbering in {h:?}");
                    assert_eq!(l.text, old[o as usize - 1], "old text at {o}");
                    o += 1;
                }
                if l.kind != LineKind::Removed {
                    assert_eq!(l.new_lineno, Some(n), "new numbering in {h:?}");
                    assert_eq!(l.text, new[n as usize - 1], "new text at {n}");
                    n += 1;
                }
            }
            assert_eq!((o - h.old_first(), n - h.new_first()), (h.old_len, h.new_len), "header lengths of {h:?}");
        }
        for w in f.hunks.windows(2) {
            assert!(w[0].new_end() + 1 < w[1].new_first(), "touching hunks: {w:?}");
            assert!(w[0].old_end() + 1 < w[1].old_first(), "touching hunks: {w:?}");
        }
    }

    fn changes(f: &FileDiff) -> Vec<(LineKind, String)> {
        f.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind != LineKind::Context).map(|l| (l.kind, l.text.clone())).collect()
    }

    #[test]
    fn reveal_grows_the_hunk_a_step_at_a_time() {
        let old = lines(40);
        let mut new = old.clone();
        new[19] = "CHANGED".into(); // line 20
        let mut f = diff_of(&old, &new, 3);
        let total = 40;
        // Hunk covers 17..=23: 16 hidden above, 17 below.
        assert_eq!((f.hidden(0, total), f.hidden(1, total), f.hidden_total(total)), (16, 17, 33));

        f.reveal(0, Grow::Up, 5, &new);
        assert_eq!((f.hunks[0].old_start, f.hunks[0].new_start, f.hunks[0].new_len), (12, 12, 12));
        assert_eq!(f.hunks[0].lines[0].text, "line 12");
        assert_eq!(f.hidden(0, total), 11);

        f.reveal(1, Grow::Down, 4, &new);
        assert_eq!(f.hunks[0].lines.last().unwrap().text, "line 27");
        assert_eq!(f.hidden(1, total), 13);
        check(&f, &old, &new);

        // Asking for more than is hidden stops at the file's edge; the lines
        // merge into the hunk but there is still exactly one.
        f.reveal(1, Grow::Down, 100, &new);
        f.reveal(0, Grow::Up, 100, &new);
        assert_eq!(f.hunks.len(), 1);
        assert_eq!((f.hunks[0].new_start, f.hunks[0].new_len), (1, 40));
        assert_eq!(f.hidden_total(total), 0);
        check(&f, &old, &new);
    }

    #[test]
    fn revealing_a_whole_gap_between_hunks_merges_them() {
        let old = lines(60);
        let mut new = old.clone();
        new[4] = "A".into(); // line 5
        new[34] = "B".into(); // line 35
        let mut f = diff_of(&old, &new, 3);
        assert_eq!(f.hunks.len(), 2);
        // Hunks cover 2..=8 and 32..=38, so lines 9..=31 are hidden between them.
        assert_eq!(f.hidden(1, 60), 23);

        f.reveal(1, Grow::Down, 10, &new);
        f.reveal(1, Grow::Up, 12, &new);
        assert_eq!((f.hunks.len(), f.hidden(1, 60)), (2, 1), "one line left, so still two hunks");
        check(&f, &old, &new);

        f.reveal(1, Grow::Down, 1, &new);
        // Gap indices shift when hunks merge: gap 1 is now the tail, lines 39..=60.
        assert_eq!((f.hunks.len(), f.hidden(1, 60)), (1, 22), "gap closed, hunks merged");
        assert_eq!((f.hunks[0].new_start, f.hunks[0].new_len), (2, 37));
        check(&f, &old, &new);
    }

    #[test]
    fn full_file_covers_both_sides_exactly() {
        let old = lines(30);
        let mut new = old.clone();
        new.remove(10); // old line 11 gone: later numbers shift by one
        new.insert(20, "inserted".into());
        let mut f = diff_of(&old, &new, 3);
        let before = changes(&f);
        f.reveal_all(&new);
        assert_eq!(f.hunks.len(), 1);
        check(&f, &old, &new);
        assert_eq!(changes(&f), before, "revealing context never touches the changes");
        let side = |keep: LineKind| f.hunks[0].lines.iter().filter(|l| l.kind != keep).map(|l| l.text.clone()).collect::<Vec<_>>();
        assert_eq!(side(LineKind::Added), old);
        assert_eq!(side(LineKind::Removed), new);
    }

    #[test]
    fn a_file_with_no_hunks_reveals_as_one_block_of_context() {
        // A pure rename: git reports no hunks at all.
        let new = lines(5);
        let mut f = diff_of(&new, &new, 3);
        assert!(f.hunks.is_empty());
        assert_eq!(f.hidden_total(5), 5);
        f.reveal_all(&new);
        check(&f, &new, &new);
        assert_eq!((f.hunks.len(), f.hunks[0].lines.len(), f.hidden_total(5)), (1, 5, 0));
        // And with no text to show, it stays empty rather than inventing lines.
        let mut empty = diff_of(&[], &[], 3);
        empty.reveal_all(&[]);
        assert!(empty.hunks.is_empty());
    }

    #[test]
    fn without_the_text_nothing_is_hidden() {
        // Binary or unreadable files pass total = 0: no buttons, and no way to index past the end.
        let old = lines(40);
        let mut new = old.clone();
        new[19] = "x".into();
        let mut f = diff_of(&old, &new, 3);
        assert_eq!(f.hidden_total(0), 0);
        let before = f.clone();
        f.reveal(0, Grow::Up, 10, &[]);
        f.reveal_all(&[]);
        assert_eq!(f, before);
    }

    /// Random edits at random context sizes, then random reveals: the invariants hold after every step.
    #[test]
    fn fuzz_reveals_keep_numbering_exact() {
        let mut seed = 0x5eed_u64;
        let mut rnd = move |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize % n.max(1)
        };
        let (mut multi_hunk, mut zero_context) = (0, 0);
        for case in 0..400 {
            let old = lines(rnd(70) as u32);
            let mut new = old.clone();
            for k in 0..=rnd(5) {
                let at = rnd(new.len() + 1);
                match rnd(3) {
                    0 if at < new.len() => drop(new.drain(at..(at + 1 + rnd(4)).min(new.len()))),
                    1 => new.splice(at..at, (0..=rnd(3)).map(|j| format!("new {case}.{k}.{j}"))).for_each(drop),
                    _ if at < new.len() => new[at] = format!("edit {case}.{k}"),
                    _ => {}
                }
            }
            let ctx = rnd(5);
            let total = new.len() as u32;
            let mut f = diff_of(&old, &new, ctx);
            let changed = changes(&f);
            check(&f, &old, &new);
            multi_hunk += usize::from(f.hunks.len() > 1);
            zero_context += usize::from(ctx == 0 && !f.hunks.is_empty());

            for _ in 0..8 {
                let g = rnd(f.hunks.len() + 1);
                let dir = if rnd(2) == 0 { Grow::Up } else { Grow::Down };
                let n = [1, 3, 20, u32::MAX][rnd(4)];
                let (hidden, all) = (f.hidden(g, total), f.hidden_total(total));
                let valid = match dir {
                    Grow::Up => g < f.hunks.len(),
                    Grow::Down => g > 0,
                };
                f.reveal(g, dir, n, &new);
                let took = if valid { n.min(hidden) } else { 0 };
                assert_eq!(f.hidden_total(total), all - took, "case {case}: {dir:?} gap {g} by {n}");
                check(&f, &old, &new);
                assert_eq!(changes(&f), changed, "case {case}");
            }

            f.reveal_all(&new);
            check(&f, &old, &new);
            assert_eq!(f.hidden_total(total), 0, "case {case}");
            if !f.hunks.is_empty() {
                assert_eq!(f.hunks.len(), 1, "case {case}");
            }
        }
        // Guard against a vacuous fuzz: it must actually reach the interesting shapes.
        assert!(multi_hunk > 60 && zero_context > 30, "only {multi_hunk} multi-hunk / {zero_context} zero-context cases");
    }
}
