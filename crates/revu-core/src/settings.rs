//! User settings: what the viewer remembers between runs.
//!
//! Lives in core (not the app) so the file format and the ignore-pattern matcher
//! are plain, testable code with no GUI in sight.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LayoutPref {
    Unified,
    Split,
}

/// Files that are noise in a review: generated, machine-written, or minified.
pub const DEFAULT_IGNORE: &[&str] = &["*.lock", "package-lock.json", "pnpm-lock.yaml", "go.sum", "*.min.js", "*.min.css"];

/// The `theme` value meaning "follow the operating system".
pub const THEME_SYSTEM: &str = "system";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// `"system"`, or a theme preset's id. Unknown ids fall back to `"system"` in the app,
    /// so a settings file written by a newer version still loads.
    pub theme: String,
    pub layout: LayoutPref,
    /// Gitignore-style patterns for files to hide from the diff. See [`is_ignored`].
    pub ignore: Vec<String>,
    /// Draw ignored files anyway (tagged, so you can tell).
    pub show_ignored: bool,
    /// Instructions an agent retrieves with `revu tour prompt`.
    pub tour_prompt: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: THEME_SYSTEM.into(),
            layout: LayoutPref::Unified,
            ignore: DEFAULT_IGNORE.iter().map(|s| s.to_string()).collect(),
            show_ignored: false,
            tour_prompt: crate::tour::DEFAULT_PROMPT.into(),
        }
    }
}

impl Settings {
    /// `$XDG_CONFIG_HOME/revu/settings.json`, else `~/.config/revu/settings.json`.
    pub fn default_path() -> Option<PathBuf> {
        let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => PathBuf::from(std::env::var_os("HOME").filter(|v| !v.is_empty())?).join(".config"),
        };
        Some(base.join("revu").join("settings.json"))
    }

    /// Read settings, never failing: a missing file is the defaults, and an unreadable one is
    /// the defaults plus a message to show (the broken file is left alone until the next save).
    pub fn load(path: &Path) -> (Self, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str(&text) {
                Ok(s) => (s, None),
                Err(e) => (Self::default(), Some(format!("{} isn't valid settings ({e}); using defaults", path.display()))),
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Self::default(), None),
            Err(e) => (Self::default(), Some(format!("couldn't read {}: {e}; using defaults", path.display()))),
        }
    }

    /// Write via a temp file and rename, so a crash can't leave half a file.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_string_pretty(self)? + "\n").with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, path).with_context(|| format!("replacing {}", path.display()))
    }

    pub fn is_ignored(&self, path: &str) -> bool {
        is_ignored(&self.ignore, path)
    }

    /// Add a pattern. False if it's blank or already there.
    pub fn add_ignore(&mut self, pattern: &str) -> bool {
        let p = pattern.trim();
        if p.is_empty() || self.ignore.iter().any(|x| x == p) {
            return false;
        }
        self.ignore.push(p.to_string());
        true
    }
}

/// Whether any pattern hides `path`.
///
/// Patterns follow `.gitignore` conventions, minus negation:
/// - no slash (`*.lock`, `Cargo.lock`): matches a name at any depth
/// - a slash in the middle or a leading one (`docs/gen/*.md`, `/vendor`): anchored at the repo root
/// - a trailing slash (`dist/`): a directory, and so everything under it
/// - `*` matches within one path segment, `?` one character, `**` across segments
///
/// A pattern that matches a directory hides everything beneath it.
pub fn is_ignored(patterns: &[String], path: &str) -> bool {
    patterns.iter().any(|p| matches_pattern(p, path))
}

fn matches_pattern(pattern: &str, path: &str) -> bool {
    let p = pattern.trim();
    let (p, dir_only) = p.strip_suffix('/').map_or((p, false), |s| (s, true));
    let (p, anchored) = match p.strip_prefix('/') {
        Some(s) => (s, true),
        None => (p, p.contains('/')),
    };
    if p.is_empty() {
        return false;
    }
    let tokens = tokenize(p);
    let parts: Vec<&str> = path.split('/').collect();
    // Test the path and each directory above it: ignoring a directory ignores its contents.
    (1..=parts.len()).any(|end| {
        let is_file = end == parts.len();
        if dir_only && is_file {
            return false;
        }
        let candidate = if anchored { parts[..end].join("/") } else { parts[end - 1].to_string() };
        glob(&tokens, &candidate)
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Tok {
    Lit(char),
    One,
    Star,
    /// `**`: anything, slashes included.
    Deep,
    /// `**/`: any number of whole directories, including none.
    DeepSlash,
}

fn tokenize(p: &str) -> Vec<Tok> {
    let cs: Vec<char> = p.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < cs.len() {
        match cs[i] {
            '*' if cs.get(i + 1) == Some(&'*') => {
                if cs.get(i + 2) == Some(&'/') {
                    out.push(Tok::DeepSlash);
                    i += 3;
                } else {
                    out.push(Tok::Deep);
                    i += 2;
                }
            }
            '*' => {
                out.push(Tok::Star);
                i += 1;
            }
            '?' => {
                out.push(Tok::One);
                i += 1;
            }
            c => {
                out.push(Tok::Lit(c));
                i += 1;
            }
        }
    }
    out
}

/// Linear-time matching (a row of reachable positions per token), so no pattern
/// can make a long path take exponential time.
fn glob(tokens: &[Tok], text: &str) -> bool {
    let t: Vec<char> = text.chars().collect();
    let n = t.len();
    let mut cur = vec![false; n + 1];
    cur[0] = true;
    for &tok in tokens {
        let mut next = vec![false; n + 1];
        match tok {
            Tok::Lit(c) => (0..n).for_each(|j| next[j + 1] = cur[j] && t[j] == c),
            Tok::One => (0..n).for_each(|j| next[j + 1] = cur[j] && t[j] != '/'),
            Tok::Star => (0..=n).for_each(|j| next[j] = cur[j] || (j > 0 && next[j - 1] && t[j - 1] != '/')),
            Tok::Deep => (0..=n).for_each(|j| next[j] = cur[j] || (j > 0 && next[j - 1])),
            Tok::DeepSlash => {
                let mut reachable_before = false;
                for j in 0..=n {
                    next[j] = cur[j] || (j > 0 && t[j - 1] == '/' && reachable_before);
                    reachable_before |= cur[j];
                }
            }
        }
        cur = next;
    }
    cur[n]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hides(pattern: &str, path: &str) -> bool {
        is_ignored(&[pattern.to_string()], path)
    }

    #[test]
    fn bare_names_match_at_any_depth() {
        assert!(hides("*.lock", "Cargo.lock"));
        assert!(hides("*.lock", "deep/er/yarn.lock"));
        assert!(!hides("*.lock", "src/lockfile.rs"));
        assert!(hides("go.sum", "services/api/go.sum"));
        assert!(!hides("go.sum", "go.summary"));
        assert!(hides("*.min.js", "static/app.min.js"));
        assert!(!hides("*.min.js", "static/app.js"));
    }

    #[test]
    fn slashes_anchor_a_pattern_to_the_repo_root() {
        assert!(hides("docs/gen/*.md", "docs/gen/api.md"));
        assert!(!hides("docs/gen/*.md", "x/docs/gen/api.md"));
        assert!(!hides("docs/gen/*.md", "docs/gen/sub/api.md"), "`*` stays inside one segment");
        assert!(hides("/vendor", "vendor/lib.rs"));
        assert!(!hides("/vendor", "src/vendor/lib.rs"));
        assert!(hides("**/gen/*.md", "a/b/gen/x.md"));
        assert!(hides("**/gen/*.md", "gen/x.md"), "`**/` may match no directories at all");
        assert!(hides("src/**", "src/a/b/c.rs"));
        assert!(hides("src/**/mod.rs", "src/mod.rs"));
        assert!(hides("src/**/mod.rs", "src/a/b/mod.rs"));
        assert!(!hides("src/**/mod.rs", "lib/a/mod.rs"));
    }

    #[test]
    fn a_directory_pattern_takes_everything_beneath_it() {
        assert!(hides("dist/", "dist/bundle.js"));
        assert!(hides("dist/", "packages/web/dist/bundle.js"));
        assert!(!hides("dist/", "dist"), "a trailing slash only names directories");
        assert!(hides("node_modules", "a/node_modules/x/index.js"), "without a slash it also hides a directory's contents");
        assert!(!hides("dist/", "distance.rs"));
    }

    #[test]
    fn question_mark_is_one_non_slash_character() {
        assert!(hides("v?.txt", "v1.txt"));
        assert!(!hides("v?.txt", "v10.txt"));
        assert!(!hides("a?b", "a/b"));
    }

    #[test]
    fn blank_patterns_and_slashes_alone_hide_nothing() {
        for p in ["", "   ", "/", "//"] {
            assert!(!hides(p, "src/lib.rs"), "{p:?}");
        }
    }

    #[test]
    fn pathological_patterns_stay_fast() {
        // Exponential for a backtracking matcher; instant for a row-by-row one.
        let path = "a".repeat(200);
        assert!(!hides("*a*a*a*a*a*a*a*a*a*a*a*a*b", &path));
    }

    #[test]
    fn defaults_hide_lockfiles_and_nothing_else_you_would_review() {
        let s = Settings::default();
        for hidden in ["Cargo.lock", "web/package-lock.json", "pnpm-lock.yaml", "go.sum", "a/b/c.min.css", "Gemfile.lock"] {
            assert!(s.is_ignored(hidden), "{hidden}");
        }
        for shown in ["src/lib.rs", "Cargo.toml", "package.json", "README.md", "src/clock.rs"] {
            assert!(!s.is_ignored(shown), "{shown}");
        }
    }

    #[test]
    fn add_ignore_trims_and_refuses_duplicates() {
        let mut s = Settings::default();
        let n = s.ignore.len();
        assert!(s.add_ignore("  *.snap  "));
        assert_eq!(s.ignore.last().unwrap(), "*.snap");
        assert!(!s.add_ignore("*.snap") && !s.add_ignore("   ") && !s.add_ignore("*.lock"));
        assert_eq!(s.ignore.len(), n + 1);
    }

    #[test]
    fn round_trips_through_a_file_and_creates_missing_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("deep/er/settings.json");
        let (fresh, warning) = Settings::load(&path);
        assert_eq!((fresh, warning), (Settings::default(), None), "no file yet is not an error");

        let s = Settings { theme: "nord".into(), layout: LayoutPref::Split, ignore: vec!["*.snap".into()], show_ignored: true, tour_prompt: "Custom tour instructions".into() };
        s.save(&path).unwrap();
        assert_eq!(Settings::load(&path), (s, None));
        assert!(!path.with_extension("json.tmp").exists(), "temp file is renamed away");
    }

    #[test]
    fn partial_and_future_files_still_load() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.json");
        // Only one key, plus one this version has never heard of.
        std::fs::write(&path, r#"{ "show_ignored": true, "font_size": 14 }"#).unwrap();
        let (s, warning) = Settings::load(&path);
        assert!(warning.is_none());
        assert!(s.show_ignored);
        assert_eq!(s.ignore, Settings::default().ignore, "missing keys take their defaults");
        // An explicitly empty list means "ignore nothing", not "use the defaults".
        std::fs::write(&path, r#"{ "ignore": [] }"#).unwrap();
        assert!(Settings::load(&path).0.ignore.is_empty());
    }

    #[test]
    fn a_broken_file_gives_defaults_and_a_warning_without_being_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s.json");
        std::fs::write(&path, "{ not json").unwrap();
        let (s, warning) = Settings::load(&path);
        assert_eq!(s, Settings::default());
        assert!(warning.unwrap().contains("isn't valid settings"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json", "loading never rewrites the file");
    }
}
