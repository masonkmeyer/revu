//! Noticing that the working tree changed, so a view of pending changes can refresh itself.
//!
//! The watcher is deliberately dumb: it reports *which* paths were touched and leaves the
//! question "did the diff actually change?" to [`crate::Review::refreshed`]. What it does
//! filter out is everything that can't matter, because revu's own work generates events:
//! snapshotting writes objects under `.git/`, and comments are saved in `.git/revu/`.

use crate::git::Repo;
use anyhow::{Context, Result, ensure};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Watches a repository's working tree for as long as it's alive.
pub struct WorkTreeWatcher {
    _watcher: RecommendedWatcher,
}

impl WorkTreeWatcher {
    /// Start watching `repo`'s working tree. `on_change` runs on the watcher's own thread with
    /// the paths (relative to the repo root) that changed; it must be quick and must not block.
    /// Nothing under `.git/` is ever reported.
    pub fn start(repo: &Repo, on_change: impl Fn(Vec<PathBuf>) + Send + 'static) -> Result<Self> {
        let root = repo.root().to_path_buf();
        // FSEvents reports real paths, so on macOS a root reached through a symlink
        // (`/var` -> `/private/var`) would never match the prefix we strip.
        let real = root.canonicalize().unwrap_or_else(|_| root.clone());
        let watched = real.clone();
        let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let Ok(event) = event else { return };
            // Reading a file isn't changing it (and our own `git add` reads everything).
            if matches!(event.kind, EventKind::Access(_)) {
                return;
            }
            let mut paths: Vec<PathBuf> = event.paths.iter().filter_map(|p| relative(&root, &real, p)).collect();
            // The OS dropped events: we can't know what changed, so say "everything".
            if event.need_rescan() {
                paths.push(PathBuf::new());
            }
            if !paths.is_empty() {
                on_change(paths);
            }
        })
        .context("couldn't start the file watcher")?;
        watcher
            .watch(&watched, RecursiveMode::Recursive)
            .with_context(|| format!("couldn't watch {}", watched.display()))?;
        Ok(Self { _watcher: watcher })
    }
}

/// `path` relative to the working tree, or `None` if it's outside it or inside `.git`.
fn relative(root: &Path, real_root: &Path, path: &Path) -> Option<PathBuf> {
    let rel = path.strip_prefix(real_root).or_else(|_| path.strip_prefix(root)).ok()?;
    let in_git_dir = rel.components().next().is_some_and(|c| c.as_os_str() == ".git");
    (!in_git_dir).then(|| rel.to_path_buf())
}

impl Repo {
    /// Whether a change to any of `paths` (relative to the root) could alter what's pending:
    /// false only when git ignores every one of them, so a build writing into `target/` doesn't
    /// count. Tracked files always count, even if a pattern matches them. If git can't answer,
    /// say yes: an extra refresh is cheap, a missed one is a stale screen.
    pub fn any_unignored(&self, paths: &[PathBuf]) -> bool {
        self.try_any_unignored(paths).unwrap_or(true)
    }

    fn try_any_unignored(&self, paths: &[PathBuf]) -> Result<bool> {
        let wanted: BTreeSet<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        // The empty path is the root itself, standing in for "something we missed".
        if wanted.is_empty() || wanted.contains("") {
            return Ok(true);
        }
        let mut child = Command::new("git")
            .arg("-C")
            .arg(self.root())
            .args(["check-ignore", "--stdin", "-z"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("failed to run `git check-ignore`")?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        let input: Vec<u8> = wanted.iter().flat_map(|p| p.bytes().chain(Some(0))).collect();
        // Feed git from a thread: with thousands of paths, writing everything before reading
        // anything would deadlock once both pipes fill. Dropping `stdin` ends the input.
        let writer = std::thread::spawn(move || stdin.write_all(&input));
        let out = child.wait_with_output()?;
        let _ = writer.join();
        // 0 = at least one path ignored, 1 = none; anything else is a real failure.
        ensure!(matches!(out.status.code(), Some(0 | 1)), "git check-ignore failed");
        let ignored: BTreeSet<&[u8]> = out.stdout.split(|b| *b == 0).filter(|p| !p.is_empty()).collect();
        Ok(ignored.len() < wanted.len())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    fn repo() -> (tempfile::TempDir, Repo) {
        let tmp = tempfile::tempdir().unwrap();
        git(tmp.path(), &["init", "-q", "-b", "main"]);
        std::fs::write(tmp.path().join(".gitignore"), "target/\n*.log\n").unwrap();
        std::fs::write(tmp.path().join("tracked.log"), "kept\n").unwrap();
        git(tmp.path(), &["add", "-f", ".gitignore", "tracked.log"]);
        let repo = Repo::discover(tmp.path()).unwrap();
        (tmp, repo)
    }

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    #[test]
    fn git_dir_and_outside_paths_are_dropped() {
        let (root, real) = (Path::new("/tmp/r"), Path::new("/private/tmp/r"));
        assert_eq!(relative(root, real, Path::new("/private/tmp/r/src/a.rs")), Some(p("src/a.rs")));
        assert_eq!(relative(root, real, Path::new("/tmp/r/src/a.rs")), Some(p("src/a.rs")));
        assert_eq!(relative(root, real, Path::new("/private/tmp/r/.git/index")), None);
        assert_eq!(relative(root, real, Path::new("/private/tmp/r/.git")), None);
        assert_eq!(relative(root, real, Path::new("/private/tmp/r/.github/ci.yml")), Some(p(".github/ci.yml")));
        assert_eq!(relative(root, real, Path::new("/elsewhere/a.rs")), None);
    }

    #[test]
    fn ignored_paths_do_not_count() {
        let (_tmp, repo) = repo();
        assert!(!repo.any_unignored(&[p("target/debug/app"), p("target/debug"), p("run.log")]));
        assert!(repo.any_unignored(&[p("target/debug/app"), p("src/main.rs")]));
        // A tracked file still matters even though `*.log` matches it.
        assert!(repo.any_unignored(&[p("tracked.log")]));
        assert!(repo.any_unignored(&[p("")]), "a rescan means anything may have changed");
        assert!(repo.any_unignored(&[]));
    }

    #[test]
    fn reports_working_tree_edits_but_not_git_internals() {
        let (tmp, repo) = repo();
        let (tx, rx) = mpsc::channel();
        let _watcher = WorkTreeWatcher::start(&repo, move |paths| {
            let _ = tx.send(paths);
        })
        .unwrap();
        // Internals first: if these leaked through, they'd arrive before the real edit.
        std::fs::write(tmp.path().join(".git/revu-scratch"), "x").unwrap();
        std::fs::create_dir_all(tmp.path().join("src")).unwrap();
        std::fs::write(tmp.path().join("src/new.rs"), "fn main() {}\n").unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        loop {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            let paths = rx.recv_timeout(left).expect("no event for src/new.rs");
            assert!(paths.iter().all(|p| !p.starts_with(".git")), "leaked {paths:?}");
            if paths.contains(&p("src/new.rs")) {
                break;
            }
        }
    }
}
