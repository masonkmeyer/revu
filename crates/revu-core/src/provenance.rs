//! "Where did this change come from?"
//!
//! Two questions, both answered from git itself:
//!
//! 1. *Which commit on the branch last touched this line?* — `git blame`
//!    restricted to `head ^merge-base`. Lines whose blame lands on a
//!    "boundary" commit predate the branch.
//! 2. *Was that commit written by a human or an agent?* — sniffed from
//!    `Co-Authored-By` trailers and author identity.

use crate::git::{Range, Repo};
use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Origin {
    Human,
    Agent { name: String },
}

impl Origin {
    pub fn label(&self) -> String {
        match self {
            Origin::Human => "human".into(),
            Origin::Agent { name } => format!("agent:{name}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitInfo {
    pub sha: String,
    pub short: String,
    pub author: String,
    pub email: String,
    pub time: i64,
    pub summary: String,
    pub body: String,
    pub origin: Origin,
}

/// Where one line of the head file came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum LineSource {
    /// Present in the working directory, but not committed.
    Uncommitted,
    /// Last written by this commit, which is on the branch under review.
    Branch { sha: String },
    /// Already existed before the branch. If the diff nonetheless shows the
    /// line as added, it was moved or copied from `from_path:from_line`.
    PreExisting { from_path: String, from_line: u32 },
}

/// Commits on the branch (oldest first) plus a sha → info index.
#[derive(Debug, Clone, Default)]
pub struct Provenance {
    pub commits: Vec<CommitInfo>,
    index: HashMap<String, usize>,
}

const FIELD: char = '\x1f';
const RECORD: char = '\x1e';

impl Provenance {
    pub fn load(repo: &Repo, range: &Range) -> Result<Self> {
        let fmt = format!("--format=%H{FIELD}%an{FIELD}%ae{FIELD}%at{FIELD}%s{FIELD}%b{RECORD}");
        let raw = repo.git([
            "log".to_string(),
            "--reverse".into(),
            fmt,
            format!("{}..{}", range.merge_base, range.head_sha),
        ])?;
        let commits: Vec<_> = raw
            .split(RECORD)
            .filter_map(|rec| parse_commit(rec.trim_start_matches('\n')))
            .collect();
        let index = commits.iter().enumerate().map(|(i, c)| (c.sha.clone(), i)).collect();
        Ok(Self { commits, index })
    }

    pub fn get(&self, sha: &str) -> Option<&CommitInfo> {
        self.index.get(sha).map(|&i| &self.commits[i])
    }

    /// Look up a branch commit by sha prefix (as typed on a command line).
    pub fn find(&self, prefix: &str) -> Result<&CommitInfo> {
        if prefix.len() < 4 {
            bail!("commit prefix `{prefix}` is too short (need at least 4 characters)");
        }
        let mut hits = self.commits.iter().filter(|c| c.sha.starts_with(prefix));
        match (hits.next(), hits.next()) {
            (Some(c), None) => Ok(c),
            (Some(_), Some(_)) => bail!("commit prefix `{prefix}` is ambiguous"),
            _ => bail!("`{prefix}` isn't a commit on this branch (see `revu log`)"),
        }
    }

    /// Every branch commit that touched `path` lines `start..=end` at head,
    /// oldest first. Unlike blame this includes commits whose lines were
    /// later overwritten — the full story of how the code got this way.
    pub fn line_history(&self, repo: &Repo, range: &Range, path: &str, start: u32, end: u32) -> Result<Vec<CommitInfo>> {
        let spec = format!("-L{start},{end}:{path}");
        let raw = repo.git([
            "log".to_string(),
            spec,
            "-s".into(),
            "--format=%x01%H".into(),
            format!("{}..{}", range.merge_base, range.head_sha),
        ])?;
        // \x01 marks our lines, so any patch text git emits regardless is ignored.
        let mut out: Vec<CommitInfo> = raw
            .lines()
            .filter_map(|l| l.strip_prefix('\x01'))
            .filter_map(|sha| self.get(sha.trim()).cloned())
            .collect();
        out.reverse(); // git log is newest-first
        Ok(out)
    }

    /// Per-line origin for the head version of `path`; index 0 is line 1.
    pub fn blame(&self, repo: &Repo, range: &Range, path: &str) -> Result<Vec<LineSource>> {
        Self::blame_at(repo, range, path)
    }

    /// [`Self::blame`] needs nothing from the commit list, so it can run without one.
    pub fn blame_at(repo: &Repo, range: &Range, path: &str) -> Result<Vec<LineSource>> {
        let raw = repo.git([
            "blame",
            "--line-porcelain",
            "-M",
            "-C",
            &range.head_sha,
            &format!("^{}", range.merge_base),
            "--",
            path,
        ])?;
        parse_blame(&raw)
    }
}

fn parse_commit(rec: &str) -> Option<CommitInfo> {
    let mut f = rec.split(FIELD);
    let sha = f.next()?.trim().to_string();
    if sha.len() != 40 {
        return None;
    }
    let author = f.next()?.to_string();
    let email = f.next()?.to_string();
    let time = f.next()?.parse().ok()?;
    let summary = f.next()?.to_string();
    let body = f.next().unwrap_or("").trim().to_string();
    let origin = detect_origin(&author, &email, &body);
    Some(CommitInfo { short: sha[..7].to_string(), sha, author, email, time, summary, body, origin })
}

/// Agents leave fingerprints: trailers like `Co-Authored-By: Claude …`, or
/// commits authored under a bot identity.
pub fn detect_origin(author: &str, email: &str, body: &str) -> Origin {
    const KNOWN: &[(&str, &str)] = &[
        ("claude", "Claude"),
        ("anthropic", "Claude"),
        ("codex", "Codex"),
        ("copilot", "Copilot"),
        ("cursor", "Cursor"),
        ("aider", "Aider"),
        ("devin", "Devin"),
        ("gemini", "Gemini"),
    ];
    let haystacks = body
        .lines()
        .filter(|l| l.to_ascii_lowercase().starts_with("co-authored-by:"))
        .map(str::to_ascii_lowercase)
        .chain([author.to_ascii_lowercase(), email.to_ascii_lowercase()]);
    for h in haystacks {
        for (needle, name) in KNOWN {
            if h.contains(needle) {
                return Origin::Agent { name: (*name).to_string() };
            }
        }
    }
    if author.ends_with("[bot]") {
        return Origin::Agent { name: author.trim_end_matches("[bot]").trim().to_string() };
    }
    Origin::Human
}

/// Parse `git blame --line-porcelain`. Every line carries a full metadata
/// block, so no cross-line state is needed (plain `--porcelain` only prints
/// `filename`/`boundary` the first time it sees a commit).
fn parse_blame(raw: &str) -> Result<Vec<LineSource>> {
    let mut out: Vec<(u32, LineSource)> = Vec::new();
    let mut sha = String::new();
    let (mut orig_line, mut final_line) = (0u32, 0u32);
    let (mut boundary, mut filename) = (false, String::new());

    for line in raw.split('\n') {
        if let Some(content) = line.strip_prefix('\t') {
            let _ = content; // the source text itself; we only want the origin
            let src = if boundary {
                LineSource::PreExisting { from_path: filename.clone(), from_line: orig_line }
            } else {
                LineSource::Branch { sha: sha.clone() }
            };
            out.push((final_line, src));
            boundary = false;
            continue;
        }
        let mut parts = line.split(' ');
        match parts.next() {
            Some(h) if h.len() == 40 && h.bytes().all(|b| b.is_ascii_hexdigit()) => {
                sha = h.to_string();
                orig_line = parts.next().and_then(|n| n.parse().ok()).context("bad blame header")?;
                final_line = parts.next().and_then(|n| n.parse().ok()).context("bad blame header")?;
            }
            Some("boundary") => boundary = true,
            Some("filename") => filename = line["filename ".len()..].to_string(),
            _ => {}
        }
    }

    out.sort_by_key(|(n, _)| *n);
    let Some(&(last, _)) = out.last() else {
        return Ok(Vec::new());
    };
    if last as usize != out.len() {
        bail!("blame output had gaps ({} entries, last line {last})", out.len());
    }
    Ok(out.into_iter().map(|(_, s)| s).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_agents() {
        assert_eq!(detect_origin("Mason", "m@x.io", "fix\n\nCo-Authored-By: Claude <noreply@anthropic.com>"), Origin::Agent { name: "Claude".into() });
        assert_eq!(detect_origin("dependabot[bot]", "d@x.io", ""), Origin::Agent { name: "dependabot".into() });
        assert_eq!(detect_origin("Mason", "m@x.io", "just a human"), Origin::Human);
    }
}
