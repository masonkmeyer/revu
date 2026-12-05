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
}
