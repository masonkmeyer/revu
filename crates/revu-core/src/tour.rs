//! Agent-authored tours, stored per branch alongside review comments.
use crate::{Range, Repo, Review, Side};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The tour every settings file has, and the one CLI commands use without `--name`.
pub const DEFAULT_TOUR: &str = "overview";

/// The overview tour's instructions. Users edit these; [`prompt`] adds the output format.
pub const DEFAULT_PROMPT: &str = r#"Create a guided tour of this branch for a human reviewer. Read `revu files --json`,
`revu diff`, and the relevant code. Group related changes into a few stops by purpose,
even when they span files. Explain why each group exists, its behavior and tradeoffs,
and what deserves careful review. Tell the overall story in the overview. Avoid
a stop for every hunk or file. Account for all meaningful changes in the overview
or stops; group mechanical changes briefly.
Use concise Markdown, code examples, and fenced mermaid diagrams where they clarify
data flow or relationships. Do not invent behavior or claim tests ran without evidence.
"#;

/// The default prompt before tours were read inside the diff. A saved prompt that is still
/// exactly this one was never edited, so it is replaced by [`DEFAULT_PROMPT`] when settings load.
pub(crate) const PREVIOUS_DEFAULT_PROMPT: &str = r#"Create a guided tour of this branch for a human reviewer. Read `revu files --json`,
`revu diff`, and the relevant code. Group related changes into a few stops by purpose,
even when they span files. Explain why each group exists, its behavior and tradeoffs,
and what deserves careful review. Order stops by the story, not file order. Avoid
a stop for every hunk or file. Account for all meaningful changes in the overview
or stops; group mechanical changes briefly.
Use concise Markdown, code examples, and fenced mermaid diagrams where they clarify
data flow or relationships. Do not invent behavior or claim tests ran without evidence.
"#;

/// The fixed half of every tour prompt: the JSON shape and how to import it.
const FORMAT: &str = r#"
The reviewer reads the tour inside the diff, like a notebook: the overview opens the diff, and each
stop's text sits directly above the first line of its anchor, which is tinted so they can see what
it covers. Stops appear in code order (files as `revu files` lists them, top to bottom), whatever
order you list them in. So each stop must make sense on its own, anchored to the lines it explains
rather than to a whole file, and the overview carries the story that connects them.
Write a JSON file with this shape:
{
  "title": "A short tour title",
  "body": "Markdown overview, optionally including ```mermaid\nflowchart LR\n A --> B\n```",
  "stops": [
    {"title": "Why this change matters", "body": "Markdown explanation of the group",
     "path": "src/example.rs", "side": "new", "start_line": 10, "end_line": 20,
     "related": [
       {"path": "src/other.rs", "side": "new", "start_line": 4, "end_line": 12}
     ]}
  ]
}
Each stop has a primary anchor and may have related anchors in other files or ranges; related
anchors show as "also see" links under the stop.
Every anchor must reference a changed file and a valid 1-based inclusive line range.
Use side "old" for removed code (merge-base lines), "new" for head lines.
Import it with `revu tour import --name {name} <file.json>` using the same -C, --base and --head
options as the review. This records the reviewed commits and makes it appear in the app.
The import replaces the branch's previous "{name}" tour. The app does not call an LLM itself.
"#;

/// The full prompt an agent reads: the user's instructions for this tour, then the format.
pub fn prompt(name: &str, instructions: &str) -> String {
    let mut out = instructions.trim_end().to_string();
    out.push('\n');
    out.push_str(&FORMAT.replace("{name}", name));
    out
}

/// Tour names appear in commands and file names: lowercase letters, digits and dashes.
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 40
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.starts_with('-')
}

/// A file-name-safe key for the branch under review: one per branch (or per branch's
/// pending changes), so state follows the branch rather than a moving commit.
pub(crate) fn review_key(repo: &Repo, range: &Range) -> String {
    let key = if range.head_ref == "WORKTREE" {
        format!("worktree-{}", repo.current_branch().unwrap_or_else(|| range.base_sha.clone()))
    } else if range.head_ref == "HEAD" {
        repo.current_branch().unwrap_or_else(|| format!("detached-{}", range.head_sha))
    } else {
        range.head_ref.clone()
    };
    // Hex encoding keeps branch names distinct and cannot escape the state directory.
    key.bytes().map(|b| format!("{b:02x}")).collect()
}

/// A stable hash naming the changeset under review: the branch (or its pending changes) plus the
/// point it forked from (`merge_base`).
///
/// It stays put while the branch gains commits or pending files are edited, so comments can
/// still relocate by snippet. It changes when you pick another base, rebase, or commit your
/// pending changes, which is when state written for the old changeset no longer applies.
pub(crate) fn changeset_id(repo: &Repo, range: &Range) -> String {
    // FNV-1a rather than `DefaultHasher`: it must not change between runs or Rust versions,
    // because the id is saved on disk.
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in review_key(repo, range).bytes().chain([0xff]).chain(range.merge_base.bytes()) {
        hash = (hash ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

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
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<TourLocation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TourLocation {
    pub path: String,
    pub side: Side,
    pub start_line: u32,
    pub end_line: u32,
}

impl Tour {
    /// Where the `name` tour of this review lives. Each changeset can hold one tour per name,
    /// so a tour written for another base or batch of changes never shows up here.
    pub fn path(repo: &Repo, range: &Range, name: &str) -> Result<PathBuf> {
        ensure!(valid_name(name), "invalid tour name {name:?}: use lowercase letters, digits and dashes");
        let key = changeset_id(repo, range);
        let directory = if range.head_ref == "WORKTREE" { "working-tours" } else { "tours" };
        // The overview keeps the name tours had before there were several, so they still load.
        let file = if name == DEFAULT_TOUR { format!("{key}.json") } else { format!("{key}.{name}.json") };
        Ok(repo.state_dir()?.join(directory).join(file))
    }

    pub fn load(repo: &Repo, range: &Range, name: &str) -> Result<Option<Self>> {
        let path = Self::path(repo, range, name)?;
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(serde_json::from_str(&text).with_context(|| format!("invalid tour at {}", path.display()))?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    pub fn is_stale(&self, range: &Range) -> bool {
        self.head_sha != range.head_sha || self.merge_base != range.merge_base
    }

    pub fn save(&mut self, review: &Review, name: &str) -> Result<()> {
        ensure!(!self.title.trim().is_empty(), "tour title is empty");
        ensure!(!self.stops.is_empty(), "tour needs at least one stop");
        ensure!(self.stops.len() <= 100, "tour has more than 100 stops");
        // Reject explicitly stamped input for a different revision instead of silently relabeling it.
        ensure!(self.head_sha.is_empty() || self.head_sha == review.range.head_sha, "tour head does not match this review");
        ensure!(self.merge_base.is_empty() || self.merge_base == review.range.merge_base, "tour base does not match this review");
        for stop in &self.stops {
            ensure!(!stop.title.trim().is_empty() && !stop.body.trim().is_empty(), "stop title and body are required");
            let primary = TourLocation { path: stop.path.clone(), side: stop.side, start_line: stop.start_line, end_line: stop.end_line };
            for location in std::iter::once(&primary).chain(&stop.related) {
                let file = review
                    .files
                    .iter()
                    .find(|f| match location.side {
                        Side::Old => f.old_path.as_deref() == Some(location.path.as_str()),
                        Side::New => f.new_path.as_deref() == Some(location.path.as_str()),
                    })
                    .with_context(|| format!("{} is not a changed file on the {:?} side", location.path, location.side))?;
                ensure!(!file.binary, "cannot anchor a tour to binary file {}", location.path);
                let rev = match location.side {
                    Side::Old => &review.range.merge_base,
                    Side::New => &review.range.head_sha,
                };
                let lines = review.repo.file_lines_at(rev, &location.path).with_context(|| format!("cannot read {}", location.path))?;
                ensure!(
                    location.start_line > 0 && location.end_line >= location.start_line && location.end_line as usize <= lines.len(),
                    "invalid tour range {}:{}-{}",
                    location.path,
                    location.start_line,
                    location.end_line
                );
            }
        }
        self.head_sha = review.range.head_sha.clone();
        self.merge_base = review.range.merge_base.clone();
        let path = Self::path(&review.repo, &review.range, name)?;
        std::fs::create_dir_all(path.parent().unwrap())?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_name_their_own_import_command() {
        let p = prompt("security", "Focus on auth.\n\n");
        assert!(p.starts_with("Focus on auth.\n\n") && p.contains("\nWrite a JSON file"));
        assert!(p.contains("revu tour import --name security <file.json>"));
        assert!(!p.contains("{name}"));
    }

    #[test]
    fn prompts_explain_that_stops_sit_in_the_diff() {
        let p = prompt("overview", DEFAULT_PROMPT);
        assert!(p.contains("directly above the first line of its anchor") && p.contains("code order"));
        assert!(!DEFAULT_PROMPT.contains("Order stops by the story"));
    }

    #[test]
    fn names_are_safe_in_commands_and_file_names() {
        for ok in ["overview", "security", "perf-2"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "Security", "a b", "../x", "a.b", "-x", &"a".repeat(41)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
