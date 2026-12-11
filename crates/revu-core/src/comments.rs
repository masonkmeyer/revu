//! Review comments, stored as one JSON file per branch inside `.git/revu/`.
//!
//! A comment anchors to a line range on one side of the diff *and* remembers
//! the text it was anchored to. Branches keep moving while you review, so line
//! numbers alone rot; the snippet lets us find the code again (or admit we
//! can't and mark the comment outdated).

use crate::git::{Range, Repo};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Side {
    /// The merge-base version (what was removed / context before).
    Old,
    /// The head version (what was added / context after).
    New,
}

/// What the reviewer is signalling. `Confusion` is the one this tool exists
/// for: it tells the agent *where its code failed to explain itself*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    #[default]
    Confusion,
    Question,
    Concern,
    Note,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    #[default]
    Open,
    Resolved,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Author {
    Human { name: String },
    Agent { name: String },
}

impl Author {
    pub fn label(&self) -> String {
        match self {
            Author::Human { name } => name.clone(),
            Author::Agent { name } => format!("{name} (agent)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Anchor {
    pub path: String,
    pub side: Side,
    /// 1-based, inclusive.
    pub start_line: u32,
    pub end_line: u32,
    /// The exact lines this comment was written against.
    pub snippet: Vec<String>,
    /// Head commit at the time of writing.
    pub head_sha: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub author: Author,
    pub body: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Comment {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remote_url: Option<String>,
    pub id: String,
    pub kind: Kind,
    pub status: Status,
    pub anchor: Anchor,
    pub body: String,
    pub author: Author,
    pub created_at: i64,
    #[serde(default)]
    pub replies: Vec<Reply>,
}

/// Where a comment's code lives *now*.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum Location {
    /// Still at the recorded lines.
    Exact { start_line: u32, end_line: u32 },
    /// Same code, found at different lines.
    Moved { start_line: u32, end_line: u32 },
    /// The anchored code no longer exists (rewritten or deleted).
    Outdated,
}

impl Location {
    pub fn lines(&self) -> Option<(u32, u32)> {
        match *self {
            Location::Exact { start_line, end_line } | Location::Moved { start_line, end_line } => {
                Some((start_line, end_line))
            }
            Location::Outdated => None,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Store {
    pub comments: Vec<Comment>,
    #[serde(skip)]
    path: PathBuf,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// `feature/foo bar` → `feature_foo_bar`; safe as a file name.
fn slug(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-') { c } else { '_' })
        .collect()
}

impl Store {
    /// One store per reviewed branch. Detached HEADs key on the short sha.
    pub fn open(repo: &Repo, range: &Range) -> Result<Self> {
        let key = if range.head_ref == "WORKTREE" {
            format!("worktree-{}", repo.current_branch().unwrap_or_else(|| range.base_sha.clone()))
        } else if range.head_ref == "HEAD" {
            repo.current_branch().unwrap_or_else(|| format!("detached-{}", &range.head_sha[..7]))
        } else {
            range.head_ref.clone()
        };
        let key = slug(&key);
        let directory = if range.head_ref == "WORKTREE" { "working-comments" } else { "comments" };
        let path = repo.state_dir()?.join(directory).join(format!("{key}.json"));
        let mut store = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str::<Store>(&text)
                .with_context(|| format!("corrupt comment store at {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Store::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        store.path = path;
        store.resolve_outdated(repo, range);
        Ok(store)
    }

    /// A comment is about particular code. Once that code is rewritten or gone (a new commit, an
    /// edit, another base that no longer contains it) there is nothing left to discuss, so the
    /// comment resolves instead of lingering. Code that merely moved is still the same code.
    ///
    /// This only changes the loaded copy; it reaches disk with the next [`Self::save`], so merely
    /// looking at another comparison never rewrites the file.
    fn resolve_outdated(&mut self, repo: &Repo, range: &Range) {
        let outdated: Vec<usize> = (0..self.comments.len())
            .filter(|&i| {
                let c = &self.comments[i];
                c.status == Status::Open && self.locate(repo, range, c) == Location::Outdated
            })
            .collect();
        for i in outdated {
            self.comments[i].status = Status::Resolved;
        }
    }

    pub fn save(&self) -> Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // Write-then-rename so a crash (or the agent reading mid-write)
        // never sees half a file.
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)?)?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    fn next_id(&self) -> String {
        let max = self
            .comments
            .iter()
            .filter_map(|c| c.id.strip_prefix('c')?.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("c{}", max + 1)
    }

    pub fn get(&self, id: &str) -> Result<&Comment> {
        self.comments.iter().find(|c| c.id == id).with_context(|| format!("no comment `{id}`"))
    }

    fn get_mut(&mut self, id: &str) -> Result<&mut Comment> {
        self.comments.iter_mut().find(|c| c.id == id).with_context(|| format!("no comment `{id}`"))
    }

    /// Add a comment, capturing the anchored text from git so the caller
    /// can't anchor to lines that don't exist.
    #[allow(clippy::too_many_arguments)]
    pub fn add(
        &mut self,
        repo: &Repo,
        range: &Range,
        path: &str,
        side: Side,
        start_line: u32,
        end_line: u32,
        kind: Kind,
        body: String,
        author: Author,
    ) -> Result<&Comment> {
        if start_line == 0 || end_line < start_line {
            bail!("invalid line range {start_line}-{end_line}");
        }
        let rev = rev_for(range, side);
        let lines = repo
            .file_lines_at(rev, path)
            .with_context(|| format!("`{path}` doesn't exist on the {side:?} side"))?;
        if end_line as usize > lines.len() {
            bail!("`{path}` has only {} lines on the {side:?} side", lines.len());
        }
        let snippet = lines[(start_line - 1) as usize..end_line as usize].to_vec();
        let comment = Comment {
            remote_url: None,
            id: self.next_id(),
            kind,
            status: Status::Open,
            anchor: Anchor { path: path.into(), side, start_line, end_line, snippet, head_sha: range.head_sha.clone() },
            body,
            author,
            created_at: now(),
            replies: Vec::new(),
        };
        self.comments.push(comment);
        Ok(self.comments.last().unwrap())
    }

    pub fn reply(&mut self, id: &str, author: Author, body: String) -> Result<()> {
        self.get_mut(id)?.replies.push(Reply { author, body, created_at: now() });
        Ok(())
    }

    pub fn set_status(&mut self, id: &str, status: Status) -> Result<()> {
        self.get_mut(id)?.status = status;
        Ok(())
    }

    pub fn delete(&mut self, id: &str) -> Result<()> {
        let before = self.comments.len();
        self.comments.retain(|c| c.id != id);
        if self.comments.len() == before {
            bail!("no comment `{id}`");
        }
        Ok(())
    }

    /// Find the comment's code in the *current* range.
    pub fn locate(&self, repo: &Repo, range: &Range, comment: &Comment) -> Location {
        let a = &comment.anchor;
        let Some(lines) = repo.file_lines_at(rev_for(range, a.side), &a.path) else {
            return Location::Outdated;
        };
        locate_snippet(&lines, &a.snippet, a.start_line)
    }
}

fn rev_for(range: &Range, side: Side) -> &str {
    match side {
        Side::Old => &range.merge_base,
        Side::New => &range.head_sha,
    }
}

/// Find `snippet` in `lines`, preferring the match nearest `hint` (1-based).
pub fn locate_snippet(lines: &[String], snippet: &[String], hint: u32) -> Location {
    let n = snippet.len();
    if n == 0 || n > lines.len() {
        return Location::Outdated;
    }
    let matches_at = |i: usize| lines[i..i + n] == *snippet;
    let hint0 = (hint as usize).saturating_sub(1);
    let end = |start0: usize| (start0 + 1) as u32 + n as u32 - 1;
    if hint0 + n <= lines.len() && matches_at(hint0) {
        return Location::Exact { start_line: hint, end_line: end(hint0) };
    }
    (0..=lines.len() - n)
        .filter(|&i| matches_at(i))
        .min_by_key(|&i| i.abs_diff(hint0))
        .map_or(Location::Outdated, |i| Location::Moved {
            start_line: (i + 1) as u32,
            end_line: end(i),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn relocates_snippet() {
        let file = v(&["a", "b", "x", "y", "c"]);
        assert_eq!(locate_snippet(&file, &v(&["x", "y"]), 3), Location::Exact { start_line: 3, end_line: 4 });
        assert_eq!(locate_snippet(&file, &v(&["x", "y"]), 1), Location::Moved { start_line: 3, end_line: 4 });
        assert_eq!(locate_snippet(&file, &v(&["gone"]), 1), Location::Outdated);
    }

    #[test]
    fn prefers_nearest_duplicate() {
        let file = v(&["x", "a", "x", "b", "x"]);
        assert_eq!(locate_snippet(&file, &v(&["x"]), 4), Location::Moved { start_line: 3, end_line: 3 });
    }
}
