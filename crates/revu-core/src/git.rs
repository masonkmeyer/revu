//! Thin wrapper around the `git` binary.
//!
//! We shell out rather than link libgit2: `git blame -C` and `git diff -M`
//! are the reference implementations for the provenance features, and
//! matching their behaviour exactly is the whole point.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone)]
pub struct Repo {
    root: PathBuf,
}

/// The two ends of a review: "what did `head` change relative to `base`".
///
/// The comparison is against the *merge base*, so commits
/// that landed on `base` after the branch forked don't show up as reverts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub base_ref: String,
    pub head_ref: String,
    pub base_sha: String,
    pub head_sha: String,
    pub merge_base: String,
}

impl Repo {
    pub fn discover(start: impl AsRef<Path>) -> Result<Self> {
        let out = Command::new("git")
            .arg("-C")
            .arg(start.as_ref())
            .args(["rev-parse", "--show-toplevel"])
            .output()
            .context("failed to run `git` (is it installed?)")?;
        if !out.status.success() {
            bail!(
                "not inside a git repository: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(Self {
            root: PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Run git and return stdout. Errors carry git's stderr.
    pub fn git<I, S>(&self, args: I) -> Result<String>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let args: Vec<_> = args.into_iter().collect();
        let out = Command::new("git")
            .arg("-C")
            .arg(&self.root)
            // Don't octal-escape non-ASCII paths in diff headers.
            .args(["-c", "core.quotepath=false"])
            .args(&args)
            .env("LC_ALL", "C")
            .output()
            .context("failed to run `git`")?;
        if !out.status.success() {
            let shown: Vec<_> = args.iter().map(|a| a.as_ref().to_string_lossy()).collect();
            bail!(
                "git {} failed: {}",
                shown.join(" "),
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// Freeze pending files in an isolated index. Objects are private snapshots,
    /// with no branch/ref updates and no changes to the user's index or files.
    fn working_range(&self, base: Option<&str>) -> Result<Range> {
        let temp = tempfile::tempdir()?;
        let index = temp.path().join("index");
        let snapshot_git = |args: &[&str]| -> Result<String> {
            let out = Command::new("git").arg("-C").arg(&self.root).args(["-c", "commit.gpgsign=false"]).args(args)
                .env("GIT_INDEX_FILE", &index)
                .env("GIT_AUTHOR_NAME", "revu snapshot").env("GIT_AUTHOR_EMAIL", "snapshot@revu.local")
                .env("GIT_COMMITTER_NAME", "revu snapshot").env("GIT_COMMITTER_EMAIL", "snapshot@revu.local")
                // Stable metadata makes the snapshot ID depend only on the files and parent.
                .env("GIT_AUTHOR_DATE", "@0 +0000").env("GIT_COMMITTER_DATE", "@0 +0000")
                .output().context("creating working-directory snapshot")?;
            anyhow::ensure!(out.status.success(), "git snapshot failed: {}", String::from_utf8_lossy(&out.stderr).trim());
            Ok(String::from_utf8(out.stdout)?.trim().to_string())
        };
        let head = match self.verify_commit("HEAD") {
            Ok(head) => head,
            Err(_) => {
                snapshot_git(&["read-tree", "--empty"])?;
                let empty = snapshot_git(&["write-tree"])?;
                snapshot_git(&["commit-tree", &empty, "-m", "Empty repository"])?
            }
        };
        snapshot_git(&["read-tree", &head])?;
        snapshot_git(&["add", "--all", "--", "."])?;
        let tree = snapshot_git(&["write-tree"])?;
        let head_sha = if self.git(["rev-parse", &format!("{head}^{{tree}}")])?.trim() == tree {
            head.clone()
        } else {
            snapshot_git(&["commit-tree", &tree, "-p", &head, "-m", "Pending changes"])?
        };
        let base_ref = match base {
            Some("main") => self.default_base()?,
            Some("parent") => self.parent_base()?.unwrap_or(self.default_base()?),
            Some(b) => b.to_string(),
            None => "HEAD".into(),
        };
        let base_sha = if base.is_none() || base == Some("HEAD") {
            head
        } else {
            self.verify_commit(&base_ref)?
        };
        let merge_base = self
            .git(["merge-base", &base_sha, &head_sha])?
            .trim()
            .to_string();
        Ok(Range {
            base_ref,
            head_ref: "WORKTREE".into(),
            base_sha,
            head_sha,
            merge_base,
        })
    }

    fn verify_commit(&self, rev: &str) -> Result<String> {
        let spec = format!("{rev}^{{commit}}");
        self.git(["rev-parse", "--verify", "--quiet", &spec])
            .map(|s| s.trim().to_string())
            .with_context(|| format!("`{rev}` is not a commit in this repository"))
    }

    /// The local trunk branch. Remote-tracking refs are never consulted.
    pub fn default_base(&self) -> Result<String> {
        for cand in ["main", "master", "trunk", "develop"] {
            if self
                .git([
                    "show-ref",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{cand}"),
                ])
                .is_ok()
            {
                return Ok(cand.to_string());
            }
        }
        bail!("couldn't find a local main branch; pass --base <ref>")
    }

    /// Nearest local branch that forked before HEAD, excluding the trunk.
    pub fn parent_base(&self) -> Result<Option<String>> {
        let current = self.current_branch();
        let trunk = self.default_base()?;
        if current.as_deref() == Some(&trunk) {
            return Ok(None);
        }
        let mut nearest: Option<(usize, String)> = None;
        for branch in self
            .git(["for-each-ref", "--format=%(refname:short)", "refs/heads"])?
            .lines()
        {
            if Some(branch) == current.as_deref() || branch == trunk {
                continue;
            }
            let Ok(fork) = self.git(["merge-base", "HEAD", branch]) else {
                continue;
            };
            if fork.trim() == self.verify_commit("HEAD")? {
                continue;
            }
            let distance = self
                .git(["rev-list", "--count", &format!("{}..HEAD", fork.trim())])?
                .trim()
                .parse::<usize>()?;
            if nearest.as_ref().is_none_or(|(best, _)| distance < *best) {
                nearest = Some((distance, branch.to_string()));
            }
        }
        let trunk_fork = self.git(["merge-base", "HEAD", &trunk])?;
        let trunk_distance = self
            .git([
                "rev-list",
                "--count",
                &format!("{}..HEAD", trunk_fork.trim()),
            ])?
            .trim()
            .parse::<usize>()?;
        Ok(nearest
            .filter(|(distance, _)| *distance < trunk_distance)
            .map(|(_, branch)| branch))
    }

    pub fn current_branch(&self) -> Option<String> {
        let b = self.git(["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
        let b = b.trim();
        (b != "HEAD" && !b.is_empty()).then(|| b.to_string())
    }

    pub fn resolve_range(&self, base: Option<&str>, head: Option<&str>) -> Result<Range> {
        if head == Some("WORKTREE") { return self.working_range(base); }
        let head_ref = head.unwrap_or("HEAD").to_string();
        let base_ref = match base {
            Some("main") => self.default_base()?,
            Some("parent") => self.parent_base()?.unwrap_or(self.default_base()?),
            Some(b) => b.to_string(),
            None => self.default_base()?,
        };
        let base_sha = self.verify_commit(&base_ref)?;
        let head_sha = self.verify_commit(&head_ref)?;
        let merge_base = self
            .git(["merge-base", &base_sha, &head_sha])
            .with_context(|| format!("`{base_ref}` and `{head_ref}` share no history"))?
            .trim()
            .to_string();
        Ok(Range { base_ref, head_ref, base_sha, head_sha, merge_base })
    }

    /// File contents at a revision, split into lines. `None` if absent there.
    pub fn file_lines_at(&self, rev: &str, path: &str) -> Option<Vec<String>> {
        let spec = format!("{rev}:{path}");
        let text = self.git(["show", &spec]).ok()?;
        Some(split_lines(&text))
    }

    /// Where review state lives: `<git-common-dir>/revu`. Inside `.git`, so it
    /// never shows up in `git status` and is shared across worktrees.
    pub fn state_dir(&self) -> Result<PathBuf> {
        let dir = self.git(["rev-parse", "--path-format=absolute", "--git-common-dir"])?;
        Ok(PathBuf::from(dir.trim()).join("revu"))
    }

    pub fn user_name(&self) -> String {
        self.git(["config", "user.name"])
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "me".into())
    }
}

/// Split file text into lines the way a diff counts them: a trailing newline
/// ends the last line rather than starting an empty one.
pub fn split_lines(text: &str) -> Vec<String> {
    let mut v: Vec<String> = text.split('\n').map(str::to_owned).collect();
    if v.last().is_some_and(String::is_empty) {
        v.pop();
    }
    v
}
