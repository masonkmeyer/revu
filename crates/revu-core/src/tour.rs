//! Agent-authored tours, stored per branch alongside review comments.
use crate::{Range, Repo, Review, Side};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub const DEFAULT_PROMPT: &str = r#"Create a guided tour of this branch for a human reviewer. Read `revu files --json`,
`revu diff`, and the relevant code. Explain the intent, architecture, behavior changes,
tradeoffs, and what deserves careful review. Order stops by the story, not file order.
Use concise Markdown, code examples, and fenced mermaid diagrams where they clarify
data flow or relationships. Do not invent behavior or claim tests ran without evidence.

Write a JSON file with this shape:
{
  "title": "A short tour title",
  "body": "Markdown overview, optionally including ```mermaid\nflowchart LR\n A --> B\n```",
  "stops": [
    {"title": "Why this change matters", "body": "Markdown explanation",
     "path": "src/example.rs", "side": "new", "start_line": 10, "end_line": 20}
  ]
}
Each stop must reference a file changed in this branch and a valid 1-based inclusive
line range. Use side "old" for removed code (merge-base lines), "new" for head lines.
Import it with `revu tour import <file.json>` using the same -C, --base and --head
(or --pr) options as the review. This records the reviewed commits and makes it appear in the app.
The import replaces the branch's previous tour. The app does not call an LLM itself.
"#;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tour {
    pub title: String,
    pub body: String,
    pub stops: Vec<TourStop>,
    #[serde(default)]
    pub head_sha: String,
    #[serde(default)]
    pub merge_base: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TourStop {
    pub title: String,
    pub body: String,
    pub path: String,
    pub side: Side,
    pub start_line: u32,
    pub end_line: u32,
}

impl Tour {
    pub fn path(repo: &Repo, range: &Range) -> Result<PathBuf> {
        let key = if range.head_ref == "WORKTREE" {
            format!("worktree-{}", repo.current_branch().unwrap_or_else(|| range.base_sha.clone()))
        } else if range.head_ref == "HEAD" {
            repo.current_branch().unwrap_or_else(|| format!("detached-{}", range.head_sha))
        } else {
            range.head_ref.clone()
        };
        // Hex encoding keeps branch names distinct and cannot escape the state directory.
        let key: String = key.bytes().map(|b| format!("{b:02x}")).collect();
        let directory = if range.head_ref == "WORKTREE" { "working-tours" } else { "tours" };
        Ok(repo.state_dir()?.join(directory).join(format!("{key}.json")))
    }

    pub fn load(repo: &Repo, range: &Range) -> Result<Option<Self>> {
        let path = Self::path(repo, range)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(serde_json::from_str(&text).with_context(|| format!("invalid tour at {}", path.display()))?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn is_stale(&self, range: &Range) -> bool {
        self.head_sha != range.head_sha || self.merge_base != range.merge_base
    }

    pub fn save(&mut self, review: &Review) -> Result<()> {
        ensure!(!self.title.trim().is_empty(), "tour title is empty");
        ensure!(!self.stops.is_empty(), "tour needs at least one stop");
        ensure!(self.stops.len() <= 100, "tour has more than 100 stops");
        // Reject explicitly stamped input for a different revision instead of silently relabeling it.
        ensure!(self.head_sha.is_empty() || self.head_sha == review.range.head_sha, "tour head does not match this review");
        ensure!(self.merge_base.is_empty() || self.merge_base == review.range.merge_base, "tour base does not match this review");
        for stop in &self.stops {
            ensure!(!stop.title.trim().is_empty() && !stop.body.trim().is_empty(), "stop title and body are required");
            let file = review
                .files
                .iter()
                .find(|f| match stop.side {
                    Side::Old => f.old_path.as_deref() == Some(stop.path.as_str()),
                    Side::New => f.new_path.as_deref() == Some(stop.path.as_str()),
                })
                .with_context(|| format!("{} is not a changed file on the {:?} side", stop.path, stop.side))?;
            ensure!(!file.binary, "cannot anchor a tour to binary file {}", stop.path);
            let rev = match stop.side {
                Side::Old => &review.range.merge_base,
                Side::New => &review.range.head_sha,
            };
            let lines = review.repo.file_lines_at(rev, &stop.path).with_context(|| format!("cannot read {}", stop.path))?;
            ensure!(
                stop.start_line > 0 && stop.end_line >= stop.start_line && stop.end_line as usize <= lines.len(),
                "invalid tour range {}:{}-{}",
                stop.path,
                stop.start_line,
                stop.end_line
            );
        }
        self.head_sha = review.range.head_sha.clone();
        self.merge_base = review.range.merge_base.clone();
        let path = Self::path(&review.repo, &review.range)?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}
