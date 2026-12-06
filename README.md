# revu

Review a branch — especially one an agent wrote — and tell the agent what confused you.

Three layers, one shared core:

| crate | status | what it is |
|---|---|---|
| `revu-core` | done, tested | diff parsing, word-level highlights, line provenance + history, comment store |
| `revu-cli` → `revu` | done | what your **agent** runs to read/answer your comments |
| `revu-app` | working, partly verified | the GPUI viewer (see below) |

## Install

```sh
cargo install --path crates/revu-cli
```

Run `revu` in a Git repository to open the UI, or `revu /path/to/repo` from
anywhere. By default it shows pending changes against `HEAD`: staged changes,
unstaged edits, deletions, and untracked files (excluding Git-ignored files).
This also works before the first commit. The same default applies to `revu diff`
and other CLI commands, so comments and tours refer to the same review.
Use `--base main` for committed branch changes, or `--pr` for a pull request.
`--head WORKTREE --base main` includes pending changes in a branch comparison.
While the viewer shows pending changes it follows the files: edit, stage, or commit
and the diff updates about a quarter-second after things go quiet. Your scroll
position, revealed context, and line selection stay put for files that didn't change,
and an update never lands under a comment you're writing; it waits until you finish.
Git-ignored paths (`target/`, `node_modules/`) are ignored by the watcher too.
The same command provides the agent-facing subcommands below.

## Tell your agent about it

Paste into `AGENTS.md` / `CLAUDE.md`:

```markdown
## Review comments
Before finishing work on a branch, run `revu comments --json`. Each open comment is
something the human found confusing or concerning. Every entry has:
- `anchor.snippet` / `context` — the code they pointed at
- `location.state` — `exact`, `moved`, or `outdated` (code changed since the comment)
- `introduced_by` — which commit(s) wrote those lines

For each: fix the code or answer with `revu comment reply <id> --agent <your-name> -m "…"`.
Don't resolve comments yourself — the human resolves them.
A confusion comment usually means the *code* needs to be clearer, not just the reply.
```

## Commands

```sh
revu files                              # changed files, +/- counts
revu log                                # branch commits: human vs agent, surviving lines each
revu why src/lib.rs:42                  # which commit wrote this line (last)?
revu history src/lib.rs:10-20           # every commit that shaped it, oldest first
revu diff [path]                        # pending changes (use --base main for the branch diff)
revu diff --commit 9c1afa9              # just one commit's changes

revu comment add src/lib.rs:10-14 -m "why clone here?"      # kinds: confusion|question|concern|note
revu comment add src/lib.rs:7 --old -m "why was this removed?"
revu comments [--json] [--status open|resolved|all] [--context N]
revu comment show c3
revu comment reply c3 --agent Claude -m "…"
revu comment resolve c3 [--reopen]
```

`--base` / `--head` pick committed revisions; a plain launch reviews pending files against `HEAD`. The diff is taken
against the **merge base**, like a GitHub PR, so commits landing on `main` later never appear as reverts.

## GitHub pull requests

Install [GitHub CLI](https://cli.github.com/), then run `gh auth login`.
For private repositories, run `gh auth setup-git` so Git can fetch using that login.
Credentials stay with GitHub CLI; revu does not store tokens.

Click **Open PR** in the viewer, paste a `https://github.com/OWNER/REPO/pull/NUMBER`
URL (or a PR number for the current repository), then choose **Open diff** or **Open tour**.
You can also launch directly:

```sh
revu /path/to/repo --pr https://github.com/owner/repo/pull/123
revu /path/to/repo --pr 123 --tour
revu --pr 123 diff
revu --pr 123 files --json
revu --pr 123 tour import tour.json
revu --pr 123 tour show
revu --pr 123 comment add src/lib.rs:10-14 --github -m "Why clone here?"
```

PR commits are fetched into dedicated `refs/revu/github/…` refs. Your checked-out
branch, index, and working files stay in place, including for fork PRs. `--pr`
replaces `--base`/`--head`. Comments and tours are stored separately for each PR.
Tours use the existing agent-authored JSON workflow; opening a tour displays the
saved tour or instructions to create one.

In a PR review, the composer defaults to **Post to GitHub**. Click **GitHub / Local**
to change the destination. GitHub posts create published inline review comments,
including old-side and multiline comments, and keep a local copy with a **View on
GitHub** link. The draft stays open on a rejected post. Posts require endpoints in
the PR diff; use local comments for extra revealed context. If the PR commits have
changed, reopen it before posting. Resolving, replying to, or deleting a local copy
only changes local state. Existing GitHub discussions are not imported.

CLI comments stay local unless `--github` is passed with `--pr`. GitHub.com is the
first supported provider; enterprise hosts are not supported yet.

## How "where did this come from" works

`git blame --line-porcelain HEAD ^<merge-base> -- file`: lines whose blame lands on a *boundary*
commit predate the branch; every other line maps to the exact branch commit that last touched it.
Commits are tagged `agent` when they carry a `Co-Authored-By:` trailer (or author/email) matching a
known agent (Claude, Codex, Copilot, Cursor, Aider, …) or a `[bot]` identity.

## Where state lives

Pending reviews use an isolated temporary Git index and immutable local snapshot
objects, so syntax, comments, and tours see the same file contents. This does not
stage files, create a branch commit, or modify the working tree. The open viewer
watches the working tree and takes a fresh snapshot a moment after files change
(see below); CLI commands snapshot once per invocation. Pending review comments and
tours are stored separately from committed branch reviews.

`.git/revu/comments/<branch>.json` — inside `.git`, so it never shows in `git status` and can't be
committed by accident. Each comment stores the anchored text, so if the branch moves the comment is
re-found (`moved`) or flagged `outdated` instead of silently pointing at the wrong line.

## The viewer

```sh
revu [/path/to/repo] [--base main] [--head my-branch] [--split] [--theme dracula]
```

- **Settings** (⌘, or the header button): theme cards with a live preview, diff layout, and **ignored files**.
  Everything saves as you change it to `~/.config/revu/settings.json` (or `$XDG_CONFIG_HOME/revu/`), and a
  missing or broken file just means defaults, with a note in the status bar.
  Ignored files are left out of the diff, the file tree, search, comment counts and the commit chips' line totals,
  and the header says how many are hidden (`3 ignored hidden`; click it to show them, tagged `ignored`, or hide
  them again). If a hidden file holds an open comment, the header says so. Patterns are gitignore-style:
  `*.lock` matches a name at any depth, `dist/` a directory, `docs/gen/*.md` is from the repo root, `**` crosses
  directories. The defaults are lockfiles (`*.lock`, `package-lock.json`, `pnpm-lock.yaml`, `go.sum`) and minified
  `*.min.js` / `*.min.css`; the settings list shows how many files in this diff each pattern matches. The
  patterns are global, not per repository, and apply to the viewer only (the `revu` CLI still lists every file).
- **Provenance gutter**: a colored bar on every added line, one hue per branch commit. Hover a line and the
  status bar names the commit, who/what wrote it, and when.
- **⌘K palette**: one search over everything: **comments** (by text, file, author, kind or status:
  `@confusion`, `@resolved`), **files** (fuzzy, file-name matches rank first), **commits**, and **commands &
  settings** (theme, layout, fold folders, quit). Arrow keys/`↵` to pick, `esc` to close. Prefix to scope:
  `>` commands, `/` files, `@` comments, `#` commits. Jumping to a file or comment from inside a single-commit
  view returns to the whole branch; a comment's card flashes so you can see where you landed. Matching is
  `revu_core::search` (best-alignment fuzzy match, unit-tested); `app::tests` drives the palette end-to-end
  with simulated keystrokes.
- **Find in diff**: press **⌘F** or use the header button to search the displayed diff lines. Matches are
  highlighted in the code and listed in a side panel; click a match or use Enter / Shift-Enter to jump.
  The **Regex** toggle (⌘R while the search field is focused) treats the query as a regular expression.
  Invalid patterns show an error in the panel. Escape closes search and clears its highlights.
- **File tree**: the sidebar shows the full directory structure of the changed files, expanded by default and
  in the same order as the diff pane. Click a directory to fold it (folded ones show how many files they hide),
  click a file to jump to it, or use *Collapse all / Expand all*. Open comments roll up into their parent
  directories. Logic is `revu_core::tree` (pure, unit-tested).
- **Commit strip**: one chip per branch commit (you vs. agent, lines contributed). Click to see *just that
  commit's* diff; click again (or "All changes") to go back.
- **Syntax highlighting** (tree-sitter): Rust, TypeScript/TSX, JavaScript/JSX, Python, Go, JSON, TOML, YAML,
  Bash, CSS, HTML. Each file is parsed whole (base and head), so block comments and multi-line strings color
  correctly even when the diff shows only part of them. Colors live in `theme::syntax` (`crates/revu-app/src/theme.rs`);
  add a language in `crates/revu-core/src/syntax.rs`. Unknown or huge files (>400KB) just draw plain.
- **Reveal more context**: every gap between hunks has a bar with **↑ / ↓** arrows that show 20 more lines above the
  next change or below the previous one (a gap of 20 or fewer opens in one click, and the end of the file gets a
  "N more lines" bar). **Click a file's header** to see the whole file with the changes inline; click it again to go
  back to just the changes. Revealed lines are ordinary lines: syntax-colored, selectable, and commentable. It works
  in the commit view too, and in split layout. Revealed context belongs to the view it was revealed in, so switching
  commits starts fresh. The logic is `FileDiff::reveal` / `reveal_all` in core (fuzz-tested against `git`-style diffs).
- **Word-level highlights** inside changed lines, layered over the syntax colors.
- **Themes**: Dark, Light, Dracula, Nord, Solarized Dark and Solarized Light, or **Match system** (the default),
  which follows macOS live. Pick one in settings, the ⌘K palette (`Theme: …`), or with the **Light | Dark** switch
  in the header (or `t`; choosing the side you're already on keeps your preset). `--theme <id>` pins one for a single
  run without saving it. Every color is a field of a `Palette` in `theme.rs`, so a new preset is one table entry
  plus a variant; a unit test checks each preset's text, diff and syntax colors for contrast.
- **Unified or split (side-by-side)**: toggle in the header, press `s`, or start with `--split`. Removed lines
  pair with their replacements, and a **ribbon** across the center gutter joins each removed block to where it
  landed (red where it leaves, green where it arrives): a 1-line change that became 3 fans out, 3 lines
  collapsed into 1 narrows, a pure addition fans out of a point. Geometry is `funnel.rs` (unit-tested);
  the row/chunk bookkeeping is `Hunk::split_rows` in core. old-side comments attach to the left cell, new-side to the right. Toggling
  keeps you at the same spot in the diff.
- **Comments**: click a line (shift-click extends), then *Comment* or press `c`. Type, `⌘↵` sends, `esc`
  cancels, `⌘[` / `⌘]` cycle the type (confusion / question / concern / note). Threads show inline with the
  agent's replies and which commit wrote the code. Stored exactly where the CLI reads them, and the
  window re-reads the file every 2s, so an agent's `revu comment reply` appears live.

- **Keyboard focus**: `tab` / `shift-tab` walk every control (header, file tree, commit chips, expand arrows,
  thread buttons, dialogs), `↵` or `space` presses the focused one, and a ring shows where focus is. Scrolled
  areas (the diff, file tree, commit strip, tour, settings) follow focus, including paging through a long diff.
  Dialogs and the comment box trap focus until they close, then hand it back. In the ⌘K palette `tab` steps
  through the results. Diff lines aren't tab stops: select them with the mouse.

Not done yet: more languages (Markdown, C/C++, Java, Ruby…), horizontal scrolling for long lines (they're clipped, which bites in split view), a real text field (the composer handles
typing, backspace, paste and newlines, but has no cursor movement or selection), and keyboard navigation.

### Build notes (macOS)

GPUI needs full **Xcode.app**. `revu-app` enables GPUI's `runtime_shaders` feature, so Metal shaders are
compiled when the app launches instead of at build time. That means the build works even without
Xcode's separate *Metal Toolchain* component (`xcodebuild -downloadComponent MetalToolchain`), at the
cost of a slightly slower start. Until Xcode's license is accepted (`sudo xcodebuild -license accept`)
every `cargo build` fails at link time with an `xcrun` error.

## Agent-authored change tours

Ask your agent to run `revu tour prompt`, follow the instructions, and import the
result with `revu tour import tour.json` (or `revu tour import -` for stdin).
Use the same `-C`, `--base`, and `--head` options as the review. Generation happens
in your agent; revu needs no model credentials. `revu tour show` exports the saved JSON.

The viewer's **Files** and **Tour** tabs switch the navigation pane beside the diff.
The tour has an overview and ordered stops grouped by why related code changed.
Previous/next or the overview's stop list navigates the tour. Each stop has a main
code range and may link to more ranges across files. Click a range to jump to and
select it, revealing context and ignored files when needed. Markdown
headings, emphasis, lists, quotes, code blocks, and tables render natively; fenced
`mermaid` blocks render diagrams locally. Invalid diagrams show an error and their
source. HTML is inert, remote images are not fetched, and link destinations display
as text.

In **Settings → Tour prompt**, click the prompt to edit or paste a replacement.
Enter adds a line, ⌘backspace clears, and Escape (or Tab) finishes editing. Changes save
immediately to the same settings file the CLI reads. **Reset prompt** restores the
built-in instructions. `revu tour prompt` also works outside a Git repository.

Tours use this JSON format (paths and line numbers must exist in the reviewed diff):

````json
{
  "title": "Make sign-in explicit",
  "body": "## Overview\nSeparate validation from session creation.\n\n```mermaid\nflowchart LR\n Input --> Validate --> Session\n```",
  "stops": [
    {
      "title": "Validate before creating a session",
      "body": "Explain **why** the behavior changed and what to review.",
      "path": "src/auth.rs",
      "side": "new",
      "start_line": 10,
      "end_line": 20,
      "related": [
        {"path": "src/session.rs", "side": "new", "start_line": 3, "end_line": 12}
      ]
    }
  ]
}
````

Use `side: "old"` for merge-base lines, including removed code; `"new"` uses head
lines. For renames, use the path on that side. `related` is optional, so older tours
still load. Imports validate every anchor before
replacing the previous tour and stamp the head and merge-base commits. Stored tours
live under `.git/revu/tours/`, keyed by branch, and appear in the open viewer within
2 seconds. A commit mismatch displays a warning and disables code jumps. Reopen the
viewer after branch changes and regenerate older tours. Tour files are local review
state and are not committed.
