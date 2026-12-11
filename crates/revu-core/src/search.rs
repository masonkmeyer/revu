//! Fuzzy matching for the command palette.
//!
//! The query matches when its characters appear in order in the text
//! (`usr` → `crates/api/src/routes/users.rs`), case-insensitively. Among
//! matches, better ones are tight and start on word boundaries: typing `ur`
//! should prefer `users.rs` over a match scattered across a long path.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub score: i32,
    /// Char (not byte) indices into the text that the query matched.
    pub positions: Vec<usize>,
}

const BASE: i32 = 10;
/// Bonus for a char directly after the previous match, growing with the run:
/// one lucky adjacent pair (`cr` in `scrap`) is worth little, a typed word (`user`) a lot.
const RUN_BASE: i32 = 6;
const RUN_STEP: i32 = 2;
const BOUNDARY: i32 = 9; // right after `/ _ - . : space`, or a camelCase hump
const FIRST_CHAR: i32 = 7;
const GAP: i32 = 1; // per skipped char between matches (capped)
const MAX_GAP_PENALTY: i32 = 6;

fn is_separator(c: char) -> bool {
    matches!(c, '/' | '\\' | '_' | '-' | '.' | ':' | ' ')
}

#[derive(Clone, Copy)]
struct Cell {
    score: i32,
    /// Length of the consecutive run ending here, beyond its first char.
    run: i32,
    /// Text index of the previous query char's match (`usize::MAX` for the first).
    prev: usize,
}

/// Match `query` against `text`. An empty query matches everything with score 0.
///
/// Finds the *best-scoring* alignment, not just the first: in `cache_reader`,
/// `cr` should match the word starts (`c`ache, `r`eader), not the nearest `c`.
/// `dp[i][j]` is the best score with query char `i` matched at text char `j`.
pub fn fuzzy(query: &str, text: &str) -> Option<Match> {
    let q: Vec<char> = query.chars().flat_map(char::to_lowercase).filter(|c| !c.is_whitespace()).collect();
    if q.is_empty() {
        return Some(Match { score: 0, positions: Vec::new() });
    }
    let t: Vec<char> = text.chars().collect();
    let lower: Vec<char> = t.iter().map(|c| c.to_lowercase().next().unwrap_or(*c)).collect();
    let (m, n) = (q.len(), t.len());
    if m > n {
        return None;
    }

    // What matching at text index `j` is worth by itself: start of text, or a word start.
    let position_bonus = |j: usize| -> i32 {
        let prev = j.checked_sub(1).map(|i| t[i]);
        if j == 0 {
            FIRST_CHAR
        } else if prev.is_some_and(is_separator) || (prev.is_some_and(char::is_lowercase) && t[j].is_uppercase()) {
            BOUNDARY
        } else {
            0
        }
    };

    // A gap of `MAX_GAP_PENALTY` or more all costs the same, so "far" predecessors
    // need only a running best; only the few "near" ones are scanned per cell.
    let far = MAX_GAP_PENALTY as usize / GAP as usize;
    let mut dp: Vec<Vec<Option<Cell>>> = vec![vec![None; n]; m];
    for j in 0..n {
        if lower[j] == q[0] {
            dp[0][j] = Some(Cell { score: BASE + position_bonus(j), run: 0, prev: usize::MAX });
        }
    }
    for i in 1..m {
        let mut far_best: Option<(i32, usize)> = None;
        for j in 0..n {
            if let Some(k) = j.checked_sub(far + 1)
                && let Some(c) = dp[i - 1][k]
                && far_best.is_none_or(|(s, _)| c.score > s)
            {
                far_best = Some((c.score, k));
            }
            if lower[j] != q[i] {
                continue;
            }
            let here = BASE + position_bonus(j);
            let mut best: Option<Cell> = None;
            let mut consider = |c: Cell| {
                if best.is_none_or(|b| c.score > b.score) {
                    best = Some(c);
                }
            };
            if j >= 1
                && let Some(c) = dp[i - 1][j - 1]
            {
                let run = c.run + 1;
                consider(Cell { score: c.score + here + RUN_BASE + RUN_STEP * run, run, prev: j - 1 });
            }
            let near = j.saturating_sub(far)..j.saturating_sub(1);
            for (k, cell) in dp[i - 1].iter().enumerate().take(near.end).skip(near.start) {
                if let Some(c) = cell {
                    let gap = (j - k - 1) as i32 * GAP;
                    consider(Cell { score: c.score + here - gap, run: 0, prev: k });
                }
            }
            if let Some((s, k)) = far_best {
                consider(Cell { score: s + here - MAX_GAP_PENALTY, run: 0, prev: k });
            }
            dp[i][j] = best;
        }
    }

    let (mut j, last) = (0..n).filter_map(|j| dp[m - 1][j].map(|c| (j, c))).max_by_key(|(_, c)| c.score)?;
    // Shorter texts win ties: `users.rs` over `users_controller_helpers.rs`.
    let score = last.score - (n as i32 - m as i32).min(40) / 8;

    let mut positions = vec![0; m];
    for i in (0..m).rev() {
        positions[i] = j;
        if i > 0 {
            j = dp[i][j].expect("on the best path").prev;
        }
    }
    Some(Match { score, positions })
}

/// Match a file path. A query that lands entirely inside the file name
/// (`user` → `.../users.rs`) beats one that merely threads through the
/// directories, since the name is what people type.
pub fn fuzzy_path(query: &str, path: &str) -> Option<Match> {
    let mut m = fuzzy(query, path)?;
    if !query.trim().is_empty() {
        let name_start = path.rfind('/').map_or(0, |i| path[..=i].chars().count());
        if m.positions.iter().all(|&p| p >= name_start) {
            m.score += 20;
        }
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn score(q: &str, t: &str) -> i32 {
        fuzzy(q, t).unwrap_or_else(|| panic!("`{q}` should match `{t}`")).score
    }

    #[test]
    fn subsequence_matching_is_case_insensitive_and_ordered() {
        assert!(fuzzy("usr", "crates/api/src/routes/users.rs").is_some());
        assert!(fuzzy("USR", "users.rs").is_some());
        assert!(fuzzy("sru", "users.rs").is_none(), "order matters");
        assert!(fuzzy("xyz", "users.rs").is_none());
        assert_eq!(fuzzy("", "anything").unwrap().score, 0, "empty query matches all");
    }

    #[test]
    fn reports_which_characters_matched() {
        assert_eq!(fuzzy("use", "users.rs").unwrap().positions, [0, 1, 2]);
        // Char indices, not bytes: `é` is two bytes.
        assert_eq!(fuzzy("cf", "café").unwrap().positions, [0, 2]);
    }

    #[test]
    fn tight_and_boundary_matches_rank_higher() {
        assert!(score("user", "users.rs") > score("user", "u_s_e_r.rs"), "consecutive beats scattered");
        assert!(score("cr", "cache_reader") > score("cr", "scrap"), "word starts beat mid-word");
        assert!(score("cr", "CacheReader") > score("cr", "scrap"), "camelCase humps count as boundaries");
        assert!(score("users", "users.rs") > score("users", "users_controller_helpers.rs"), "shorter wins ties");
    }

    #[test]
    fn match_hugs_the_end_rather_than_sprawling() {
        // `ab` could match a…b across the whole string; the tight match is the trailing `ab`.
        assert_eq!(fuzzy("ab", "a_____ab").unwrap().positions, [6, 7]);
    }

    #[test]
    fn file_name_matches_beat_directory_matches() {
        let in_name = fuzzy_path("user", "crates/core/src/model/user.rs").unwrap().score;
        let in_dirs = fuzzy_path("user", "users/api/src/routes/health.rs").unwrap().score;
        assert!(in_name > in_dirs, "{in_name} vs {in_dirs}");
    }
}
