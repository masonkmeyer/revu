//! Which files the reviewer has marked as reviewed, stored per branch beside comments and tours.
//!
//! A mark remembers the diff it was made against. When that file's changes differ later (a new
//! commit, an edit in the working tree), the mark no longer counts and the file needs review again.
use crate::{FileDiff, LineKind, Range, Repo};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewed {
    /// Path → fingerprint of the diff that was reviewed.
    pub files: BTreeMap<String, String>,
    #[serde(skip)]
    path: PathBuf,
}

impl Reviewed {
    pub fn open(repo: &Repo, range: &Range) -> Result<Self> {
        let directory = if range.head_ref == "WORKTREE" { "working-reviewed" } else { "reviewed" };
        let path = repo.state_dir()?.join(directory).join(format!("{}.json", crate::tour::review_key(repo, range)));
        let mut reviewed: Self = match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).with_context(|| format!("invalid reviewed files at {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        reviewed.path = path;
        Ok(reviewed)
    }

    /// Marked, and the file's changes are still the ones that were reviewed.
    pub fn is_reviewed(&self, file: &FileDiff) -> bool {
        self.files.get(file.path()).is_some_and(|f| *f == fingerprint(file))
    }

    /// Mark or unmark `file` and save.
    pub fn set(&mut self, file: &FileDiff, reviewed: bool) -> Result<()> {
        if reviewed {
            self.files.insert(file.path().to_string(), fingerprint(file));
        } else {
            self.files.remove(file.path());
        }
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n")?;
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// A stable hash (FNV-1a) of what a file's diff changes: its paths, status and added and removed
/// lines. Context lines and line numbers are left out, so showing more context or a shift
/// elsewhere in the file doesn't reset a review.
pub fn fingerprint(file: &FileDiff) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    let mut feed = |bytes: &[u8]| {
        for b in bytes.iter().chain([&0xff]) {
            hash = (hash ^ *b as u64).wrapping_mul(0x100000001b3);
        }
    };
    feed(file.old_path.as_deref().unwrap_or("").as_bytes());
    feed(file.new_path.as_deref().unwrap_or("").as_bytes());
    feed(format!("{:?}{}", file.status, file.binary).as_bytes());
    for line in file.hunks.iter().flat_map(|h| &h.lines) {
        match line.kind {
            LineKind::Added => feed(b"+"),
            LineKind::Removed => feed(b"-"),
            _ => continue,
        }
        feed(line.text.as_bytes());
    }
    format!("{hash:016x}")
}
