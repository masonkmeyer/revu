//! The façade both frontends (CLI and GPUI app) talk to.

use crate::comments::{Author, Comment, Location, Side, Status, Store};
use crate::diff::{self, FileDiff, LineKind};
use crate::git::{Range, Repo};
use crate::provenance::{CommitInfo, LineSource, Provenance};
use crate::syntax::{self, Span};
use anyhow::{Context, Result};
use serde::Serialize;
use std::collections::HashMap;

pub struct Review {
    pub source: Option<crate::SourceControl>,
    pub repo: Repo,
    pub range: Range,
    pub files: Vec<FileDiff>,
    pub provenance: Provenance,
}

/// The answer to "why is this line here?"
#[derive(Debug, Clone, Serialize)]
pub struct Explanation {
    pub path: String,
    pub line: u32,
    pub text: String,
    /// Did the diff add/change this line (vs. it being untouched context)?
    pub changed_in_branch: bool,
    pub source: LineSource,
    pub commit: Option<CommitInfo>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextLine {
    pub line: u32,
    pub text: String,
    /// Inside the commented range (as opposed to surrounding context).
    pub in_range: bool,
}

/// A comment plus everything an agent needs to act on it without opening
/// the viewer: where the code is now, what surrounds it, and which commits
/// wrote it.
#[derive(Debug, Clone, Serialize)]
pub struct AgentComment {
    #[serde(flatten)]
    pub comment: Comment,
    pub location: Location,
    pub context: Vec<ContextLine>,
    pub introduced_by: Vec<CommitInfo>,
}

impl Review {
    pub fn load(repo: Repo, base: Option<&str>, head: Option<&str>, context: u32) -> Result<Self> {
        let range = repo.resolve_range(base, head)?;
        Self::from_range(repo, range, context)
    }

    fn from_range(repo: Repo, range: Range, context: u32) -> Result<Self> {
        let files = diff::load(&repo, &range, context)?;
        let provenance = if range.head_ref == "WORKTREE" { Provenance::default() } else { Provenance::load(&repo, &range)? };
        Ok(Self { repo, range, files, provenance, source: None })
    }

    /// The review of `old` as of now: resolve the same two refs again and, if either has moved
    /// (a pending-changes snapshot moves whenever a file does), load the new diff.
    ///
    /// `None` means nothing changed. That is cheap to find out, because a snapshot's id depends
    /// only on the files it holds, so callers can ask as often as events arrive.
    pub fn refreshed(repo: &Repo, old: &Range, context: u32) -> Result<Option<Self>> {
        let range = repo.resolve_range(Some(&old.base_ref), Some(&old.head_ref))?;
        if range == *old {
            return Ok(None);
        }
        Self::from_range(repo.clone(), range, context).map(Some)
    }

    pub fn load_source(repo: Repo, base: Option<&str>, head: Option<&str>, pr: Option<&str>, context: u32) -> Result<Self> {
        let Some(input) = pr else {
            let head = head.or_else(|| base.is_none().then_some("WORKTREE"));
            return Self::load(repo, base, head, context);
        };
        anyhow::ensure!(base.is_none() && head.is_none(), "--pr cannot be combined with --base or --head");
        let pr = crate::PullRequest::load(&repo, input)?;
        let (base, head) = pr.fetch(&repo)?;
        let mut review = Self::load(repo, Some(&base), Some(&head), context)?;
        anyhow::ensure!(review.range.head_sha == pr.head_sha && review.range.base_sha == pr.base_sha,
            "PR refs changed while loading; reopen the PR");
        review.source = Some(crate::SourceControl::GitHub(pr));
        Ok(review)
    }

    /// Prepare an inline PR comment, validating against the original PR diff (never a single-commit view).
    pub fn github_comment(&self, path: &str, side: Side, start: u32, end: u32, body: &str) -> Result<serde_json::Value> {
        let Some(crate::SourceControl::GitHub(pr)) = &self.source else { anyhow::bail!("open a PR with --pr before posting to GitHub") };
        let file = self.files.iter().find(|f| match side {
            Side::Old => f.old_path.as_deref() == Some(path),
            Side::New => f.new_path.as_deref() == Some(path),
        }).context("file is not in the PR diff")?;
        // GitHub uses the new path for renamed files, including LEFT-side comments.
        let path = file.path();
        let contains = |n| file.hunks.iter().flat_map(|h| &h.lines).any(|l| match side {
            Side::Old => l.old_lineno == Some(n), Side::New => l.new_lineno == Some(n),
        });
        anyhow::ensure!(start > 0 && end >= start && contains(start) && contains(end),
            "GitHub comments must start and end on lines in the PR diff; use a local comment for revealed context");
        pr.comment_payload(path, side, start, end, body)
    }

    pub fn file(&self, path: &str) -> Option<&FileDiff> {
        self.files.iter().find(|f| f.path() == path)
    }

    pub fn store(&self) -> Result<Store> {
        Store::open(&self.repo, &self.range)
    }

    /// `path` as it existed at `rev`; `None` if it isn't there.
    pub fn text_at(&self, rev: &str, path: &str) -> Option<String> {
        self.repo.git(["show", &format!("{rev}:{path}")]).ok()
    }

    /// Syntax tokens for `path` as it existed at `rev` (`result[n]` = line `n + 1`).
    /// `None` for unknown languages, huge files, or a path that isn't there.
    pub fn syntax_at(&self, rev: &str, path: &str) -> Option<Vec<Vec<Span>>> {
        if !syntax::supports(path) {
            return None;
        }
        syntax::highlight(path, &self.text_at(rev, path)?)
    }

    /// The diff for just one branch commit (sha prefix accepted).
    pub fn commit_diff(&self, prefix: &str, context: u32) -> Result<(CommitInfo, Vec<FileDiff>)> {
        let c = self.provenance.find(prefix)?.clone();
        let files = diff::load_commit(&self.repo, &c.sha, context)?;
        Ok((c, files))
    }

    /// Every commit that shaped `path:start-end` at head, oldest first.
    pub fn history(&self, path: &str, start: u32, end: u32) -> Result<Vec<CommitInfo>> {
        let len = self
            .repo
            .file_lines_at(&self.range.head_sha, path)
            .with_context(|| format!("`{path}` doesn't exist at head"))?
            .len() as u32;
        if start == 0 || end < start || end > len {
            anyhow::bail!("`{path}` has {len} lines at head; can't take {start}-{end}");
        }
        self.provenance.line_history(&self.repo, &self.range, path, start, end)
    }

    /// Per-line origin for the head version of `path` (index 0 = line 1).
    pub fn origins(&self, path: &str) -> Result<Vec<LineSource>> {
        let mut origins = self.provenance.blame(&self.repo, &self.range, path)?;
        if self.range.head_ref == "WORKTREE" {
            for origin in &mut origins {
                if matches!(origin, LineSource::Branch { sha } if sha == &self.range.head_sha) {
                    *origin = LineSource::Uncommitted;
                }
            }
        }
        Ok(origins)
    }

    pub fn explain(&self, path: &str, line: u32) -> Result<Explanation> {
        let origins = self.origins(path).with_context(|| format!("can't blame `{path}` at head"))?;
        let source = origins
            .get(line.checked_sub(1).context("lines are 1-based")? as usize)
            .cloned()
            .with_context(|| format!("`{path}` has only {} lines at head", origins.len()))?;
        let text = self
            .repo
            .file_lines_at(&self.range.head_sha, path)
            .and_then(|l| l.get(line as usize - 1).cloned())
            .unwrap_or_default();
        let changed_in_branch = self.file(path).is_some_and(|f| {
            f.hunks
                .iter()
                .flat_map(|h| &h.lines)
                .any(|l| l.kind == LineKind::Added && l.new_lineno == Some(line))
        });
        let commit = match &source {
            LineSource::Branch { sha } => self.provenance.get(sha).cloned(),
            LineSource::PreExisting { .. } | LineSource::Uncommitted => None,
        };
        Ok(Explanation { path: path.into(), line, text, changed_in_branch, source, commit })
    }

    /// Lines contributed per branch commit, oldest commit first — the data
    /// behind a "who wrote what" gutter or summary bar.
    pub fn lines_by_commit(&self) -> Result<Vec<(CommitInfo, usize)>> {
        self.lines_by_commit_in(|_| true)
    }

    /// Like [`Self::lines_by_commit`], counting only files whose path `keep` accepts
    /// (so files the viewer hides don't inflate a commit's tally).
    pub fn lines_by_commit_in(&self, keep: impl Fn(&str) -> bool) -> Result<Vec<(CommitInfo, usize)>> {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for f in self.files.iter().filter(|f| !f.binary && f.new_path.is_some() && keep(f.path())) {
            let origins = self.origins(f.path())?;
            for l in f.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == LineKind::Added) {
                if let Some(LineSource::Branch { sha }) = l.new_lineno.and_then(|n| origins.get(n as usize - 1)) {
                    *counts.entry(sha.clone()).or_default() += 1;
                }
            }
        }
        Ok(self
            .provenance
            .commits
            .iter()
            .map(|c| (c.clone(), counts.get(c.sha.as_str()).copied().unwrap_or(0)))
            .collect())
    }

    /// Comments enriched for an agent. `context` = surrounding lines to include.
    pub fn export_comments(&self, store: &Store, status: Option<Status>, context: u32) -> Vec<AgentComment> {
        // One blame per file, however many comments land in it.
        let mut blame_cache = HashMap::new();
        store
            .comments
            .iter()
            .filter(|c| status.is_none_or(|s| c.status == s))
            .map(|c| self.export_one(store, c, context, &mut blame_cache))
            .collect()
    }

    pub fn export_comment(&self, store: &Store, id: &str, context: u32) -> Result<AgentComment> {
        let c = store.get(id)?;
        Ok(self.export_one(store, c, context, &mut HashMap::new()))
    }

    fn export_one(
        &self,
        store: &Store,
        c: &Comment,
        context: u32,
        blame_cache: &mut HashMap<String, Option<Vec<LineSource>>>,
    ) -> AgentComment {
        let location = store.locate(&self.repo, &self.range, c);
        let rev = match c.anchor.side {
            Side::Old => &self.range.merge_base,
            Side::New => &self.range.head_sha,
        };
        let (mut ctx, mut by) = (Vec::new(), Vec::<CommitInfo>::new());
        if let (Some((s, e)), Some(lines)) = (location.lines(), self.repo.file_lines_at(rev, &c.anchor.path)) {
            let (lo, hi) = (s.saturating_sub(context).max(1), (e + context).min(lines.len() as u32));
            ctx = (lo..=hi)
                .map(|n| ContextLine { line: n, text: lines[n as usize - 1].clone(), in_range: (s..=e).contains(&n) })
                .collect();
            // Only the head side has branch history to blame.
            if c.anchor.side == Side::New {
                let origins = blame_cache.entry(c.anchor.path.clone()).or_insert_with(|| self.origins(&c.anchor.path).ok());
                for src in origins.iter().flatten().skip(s as usize - 1).take((e - s + 1) as usize) {
                    if let LineSource::Branch { sha } = src
                        && let Some(ci) = self.provenance.get(sha)
                        && !by.iter().any(|x| x.sha == ci.sha)
                    {
                        by.push(ci.clone());
                    }
                }
            }
        }
        AgentComment { comment: c.clone(), location, context: ctx, introduced_by: by }
    }
}

/// Convenience used by frontends when adding a human comment.
pub fn human(repo: &Repo) -> Author {
    Author::Human { name: repo.user_name() }
}
