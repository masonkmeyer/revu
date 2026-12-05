//! A directory tree over changed files, flattened into rows.
//!
//! Input is expected in git's order (sorted by full path), which makes every
//! directory's files contiguous. The tree then reads in exactly the same order
//! as the diff itself, so clicking down the sidebar always scrolls forward.
//! Directory chains (`a/b/c`) are deliberately *not* compressed into one row:
//! the full structure is the point.

use std::collections::HashSet;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TreeRow {
    Dir {
        /// Full path from the repo root, e.g. `crates/revu-app/src`.
        path: String,
        /// Last component, e.g. `src`.
        name: String,
        depth: usize,
        /// Changed files anywhere beneath this directory.
        files: usize,
        expanded: bool,
    },
    File {
        /// Index into the input slice.
        index: usize,
        name: String,
        depth: usize,
    },
}

/// Flatten `paths` into visible rows. Directories listed in `collapsed`
/// hide everything beneath them (but still report how many files that is).
pub fn flatten(paths: &[&str], collapsed: &HashSet<String>) -> Vec<TreeRow> {
    // Files beneath each directory prefix, for the "N files" count on collapsed rows.
    let mut counts = std::collections::HashMap::<String, usize>::new();
    for p in paths {
        let comps: Vec<&str> = p.split('/').collect();
        for i in 1..comps.len() {
            *counts.entry(comps[..i].join("/")).or_default() += 1;
        }
    }

    let mut rows = Vec::new();
    let mut open_dirs: Vec<&str> = Vec::new(); // directories we've already emitted rows for
    for (index, path) in paths.iter().enumerate() {
        let comps: Vec<&str> = path.split('/').collect();
        let (name, dirs) = comps.split_last().expect("split always yields one item");

        // Keep the shared ancestry, start new rows where this file diverges.
        let shared = open_dirs.iter().zip(dirs).take_while(|(a, b)| a == b).count();
        open_dirs.truncate(shared);

        let mut hidden = false;
        for depth in 0..dirs.len() {
            let dir_path = dirs[..=depth].join("/");
            let is_collapsed = collapsed.contains(&dir_path);
            if depth >= shared {
                if !hidden {
                    rows.push(TreeRow::Dir {
                        name: dirs[depth].to_string(),
                        depth,
                        files: counts.get(&dir_path).copied().unwrap_or(0),
                        expanded: !is_collapsed,
                        path: dir_path,
                    });
                }
                open_dirs.push(dirs[depth]);
            }
            hidden |= is_collapsed;
        }
        if !hidden {
            rows.push(TreeRow::File { index, name: (*name).to_string(), depth: dirs.len() });
        }
    }
    rows
}

/// Every directory path that contains a changed file (for "collapse all").
pub fn all_dirs(paths: &[&str]) -> HashSet<String> {
    let mut out = HashSet::new();
    for p in paths {
        let comps: Vec<&str> = p.split('/').collect();
        for i in 1..comps.len() {
            out.insert(comps[..i].join("/"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATHS: &[&str] = &["README.md", "src/a.rs", "src/sub/deep/b.rs", "src/z.rs", "tests/t.rs"];

    fn shape(rows: &[TreeRow]) -> Vec<String> {
        rows.iter()
            .map(|r| match r {
                TreeRow::Dir { name, depth, expanded, files, .. } => {
                    format!("{}{}{} ({files})", "  ".repeat(*depth), if *expanded { "v " } else { "> " }, name)
                }
                TreeRow::File { name, depth, .. } => format!("{}{}", "  ".repeat(*depth), name),
            })
            .collect()
    }

    #[test]
    fn expanded_tree_shows_full_structure_in_diff_order() {
        let rows = flatten(PATHS, &HashSet::new());
        assert_eq!(
            shape(&rows),
            [
                "README.md",
                "v src (3)",
                "  a.rs",
                "  v sub (1)",
                "    v deep (1)",
                "      b.rs",
                "  z.rs",
                "v tests (1)",
                "  t.rs",
            ]
        );
        // Files keep their input index, so a click can jump to the right diff.
        let order: Vec<usize> = rows.iter().filter_map(|r| if let TreeRow::File { index, .. } = r { Some(*index) } else { None }).collect();
        assert_eq!(order, [0, 1, 2, 3, 4]);
    }

    #[test]
    fn collapsing_hides_descendants_but_not_siblings() {
        let c: HashSet<String> = ["src/sub".to_string()].into();
        let rows = shape(&flatten(PATHS, &c));
        assert_eq!(rows, ["README.md", "v src (3)", "  a.rs", "  > sub (1)", "  z.rs", "v tests (1)", "  t.rs"]);

        // Collapsing a parent hides everything under it, even an also-collapsed child.
        let c: HashSet<String> = ["src".to_string(), "src/sub".to_string()].into();
        assert_eq!(shape(&flatten(PATHS, &c)), ["README.md", "> src (3)", "v tests (1)", "  t.rs"]);
    }

    #[test]
    fn all_dirs_lists_every_ancestor() {
        let mut d: Vec<_> = all_dirs(PATHS).into_iter().collect();
        d.sort();
        assert_eq!(d, ["src", "src/sub", "src/sub/deep", "tests"]);
    }
}
