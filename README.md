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
brew install masonkmeyer/revu/revu   # macOS, prebuilt binary
```

Newer Homebrew versions ask you to trust third-party taps first: run `brew trust masonkmeyer/revu`
if it refuses to load the formula.

Or build from source:

```sh
./install.sh   # wraps: cargo install --locked --force --path crates/revu-cli
```

Run `revu` in a Git repository to open the UI, or `revu /path/to/repo` from
anywhere. By default it shows pending changes against `HEAD`: staged changes,
unstaged edits, deletions, and untracked files (excluding Git-ignored files).
This also works before the first commit. The same default applies to `revu diff`
and other CLI commands, so comments and tours refer to the same review.
Use `--base main` or `--base parent` for branch changes, or `--base HEAD~1` to review just the last commit. The viewer offers these choices in its Compare menu and opens a picker when the diff is empty.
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
against the **merge base**, so commits landing on `main` later never appear as reverts.

`--base` and `--head` also accept any local Git revision for uncommon comparisons.
`--base parent` finds the nearest local branch that forked from the current branch;
if none is closer than main, it uses main. Use `--head WORKTREE` to include pending files.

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

- **Settings** (⌘, or the header button): theme cards with a live preview, diff layout, code font and size, and **ignored files**.
  Everything saves as you change it to `~/.config/revu/settings.json` (or `$XDG_CONFIG_HOME/revu/`), and a
  missing or broken file just means defaults, with a note in the status bar.
  Ignored files are left out of the diff, the file tree, search, comment counts and the commit chips' line totals,
  and the header says how many are hidden (`3 ignored hidden`; click it to show them, tagged `ignored`, or hide
  them again). If a hidden file holds an open comment, the header says so. Patterns are gitignore-style:
  `*.lock` matches a name at any depth, `dist/` a directory, `docs/gen/*.md` is from the repo root, `**` crosses
  directories. The defaults are lockfiles (`*.lock`, `package-lock.json`, `pnpm-lock.yaml`, `go.sum`) and minified
  `*.min.js` / `*.min.css`; the settings list shows how many files in this diff each pattern matches. The
  patterns are global, not per repository, and apply to the viewer only (the `revu` CLI still lists every file).
- **Font size**: `⌘+` / `⌘−` resize the code in the diff and `⌘0` resets it (also in settings and the ⌘K palette).
  It is saved as `font_size`, 12.5 by default, from 8.5 to 24.5. The rest of the interface keeps its size.
- **Code font**: pick an installed monospace font in settings, or name any family as `font_family` in the settings
  file (Menlo by default, and whenever that family is missing). If a [Nerd Font](https://www.nerdfonts.com) is
  installed, its icon glyphs fill in for ones your font lacks; no need to select it.
- **Provenance gutter**: a colored bar on every added line, one hue per branch commit. Hover a line and the
  status bar names the commit, who/what wrote it, and when.
- **⌘K palette**: one search over everything: **comments** (by text, file, author, kind or status:
  `@confusion`, `@resolved`), **files** (fuzzy, file-name matches rank first), **commits**, and **commands &
  settings** (theme, layout, font size, fold folders, quit). Arrow keys/`↵` to pick, `esc` to close. Prefix to scope:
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
  directories. The **Tree | Flat** switch at the bottom of the sidebar swaps it for a flat list of full file paths.
  **⌘/** hides or shows the whole sidebar (also in the ⌘K palette).
  Logic is `revu_core::tree` (pure, unit-tested).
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
- **Sticky file names**: the header of the file you're scrolling through stays pinned to the top of the diff
  (clickable, with its *Reviewed* box); the next file's header pushes it out as it arrives.
- **Word-level highlights** inside changed lines, layered over the syntax colors.
- **Themes**: Dark, Light, Dracula, Nord, Solarized Dark and Solarized Light, or **Match system** (the default),
  which follows macOS live. Pick one in settings, the ⌘K palette (`Theme: …`), or with `t` (flips Light/Dark;
  choosing the side you're already on keeps your preset). `--theme <id>` pins one for a single
  run without saving it. Every color is a field of a `Palette` in `theme.rs`, so a new preset is one table entry
  plus a variant; a unit test checks each preset's text, diff and syntax colors for contrast.
- **Unified or split (side-by-side)**: toggle in the header, press `s`, or start with `--split`. Both halves scroll sideways together. Removed lines
  pair with their replacements, and a **ribbon** across the center gutter joins each removed block to where it
  landed (red where it leaves, green where it arrives): a 1-line change that became 3 fans out, 3 lines
  collapsed into 1 narrows, a pure addition fans out of a point. Geometry is `funnel.rs` (unit-tested);
  the row/chunk bookkeeping is `Hunk::split_rows` in core. old-side comments attach to the left cell, new-side to the right. Toggling
  keeps you at the same spot in the diff.
- **Comments**: click a line (shift-click extends), then *Comment* or press `c`, or press `⌘↵` at the line cursor. Type, `⌘↵` sends, `esc`
  cancels, `⌘[` / `⌘]` cycle the type (confusion / question / concern / note). Threads show inline with the
  agent's replies and which commit wrote the code. Stored exactly where the CLI reads them, and the
  window re-reads the file every 2s, so an agent's `revu comment reply` appears live.

- **Mark files reviewed**: tick **Reviewed** on a file's header (or press `v` for the file at the top of the
  diff). A reviewed file folds down to its header, and the file tree dims it with a ✓ and counts how many are done.
  Marks are saved per branch under `.git/revu/reviewed/`. Each mark remembers the changes it covered, so if the file
  changes again (a new commit or a working-tree edit), it shows up unreviewed. Untick it, or press `v` again, to
  unfold it.
- **Keyboard scrolling**: `d` returns the keyboard to the diff from wherever focus is (a button, the file tree).
  Then `space` / `shift-space` or `page down` / `page up` scroll a page,
  and `home` / `end` (or `g` / `G`) jump to the top or bottom. `⌘↓` / `⌘↑` jump to the next file's header, or back to
  the start of the file you're in (then the one before). `shift-⌘↓` / `shift-⌘↑` jump to the next or previous change
  (each run of added or removed lines, so two edits in one hunk are two stops), leaving a few lines above it in view.
- **Line cursor**: `↓` / `↑` (or `j` / `k`) move a cursor line by line, shown by a tint and a bold, accented line
  number. The diff scrolls only when the cursor would leave the screen. The first press starts it on the first line
  showing, and so does a press after you've scrolled it away. In split layout it stays on the side it's on when the
  next row has that side. `shift-↓` / `shift-↑` select lines from the cursor, and clicking a line moves the cursor there.
  `⌘↵` comments on the selection, or on the cursor's line if nothing is selected. In the comment box, `⌘↵` sends.
- **What's on screen**: the file tree shades the files the diff is showing. A strong shade means the whole file is
  in view, and a light one means it's cut off at the top or bottom. A folded directory takes the strongest shade
  among the files inside it.
- **Keyboard focus**: `tab` / `shift-tab` walk every control (header, file tree, commit chips, expand arrows,
  thread buttons, dialogs), `↵` or `space` presses the focused one, and a ring shows where focus is. Scrolled
  areas (the diff, file tree, commit strip, tour, settings) follow focus, including paging through a long diff.
  Dialogs and the comment box trap focus until they close, then hand it back. In the ⌘K palette `tab` steps
  through the results. Diff lines aren't tab stops: select them with the mouse.

Not done yet: more languages (Markdown, C/C++, Java, Ruby…), horizontal scrolling for long lines (they're clipped, which bites in split view), and a real text field (the composer handles
typing, backspace, paste and newlines, but has no cursor movement or selection).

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

The **Tour** tab puts the tour inside the diff, like a notebook: the overview opens the
diff, and each stop's text sits directly above the first line it covers, with the covered
lines tinted. Scroll to follow along, or use a cell's Previous/Next buttons, or the outline
in the left pane, which also shows where you are. The **Files** tab is the plain diff again.
Stops appear in code order, whatever order they were written in, so the overview carries
the story that connects them. A stop whose file is hidden by an ignore pattern or folded as
reviewed has no cell; picking it in the outline shows the file again. Each stop has a main
code range and may list "also see" ranges across files. Click one to jump to and
select it, revealing context and ignored files when needed. A tour written for other
commits can't be placed, so its cells are stacked at the top of the diff. Markdown
headings, emphasis, lists, quotes, code blocks, and tables render natively; fenced
`mermaid` blocks render diagrams locally. Invalid diagrams show an error and their
source. HTML is inert, remote images are not fetched, and link destinations display
as text.

### Multiple tours

A branch can have several tours, one per kind. The built-in `overview` tour tells
the story of the change. You can add your own, such as a `security` tour that
focuses on auth, input handling, and secrets. Each kind has a name and its own
instructions:

```sh
revu tour list                                   # configured tours
revu tour prompt --name security                 # that tour's instructions + JSON format
revu tour import --name security tour.json       # save it beside the overview
revu tour show --name security
```

`--name` defaults to `overview`, so the single-tour commands above work unchanged.
Importing a tour replaces only the earlier tour with the same name. When more than
one tour is configured, the **Tour** tab shows a switcher, and a dot marks the
tours that have been written for this review.

In **Settings → Tours**, pick a tour to edit what it should focus on. Type a name and
click **Add** to create a tour, or use **Delete tour** to remove one. Deleting a tour
leaves any already-imported tours on disk, but the viewer stops showing them. revu adds the JSON format
and the right import command to every prompt, so a custom tour needs only its focus,
for example *"Walk through security-relevant changes: authentication, input
validation, secrets, and anything that widens what an attacker can reach."* Enter adds
a line, ⌘backspace clears, and Escape (or Tab) finishes editing. Changes save
immediately to the same settings file the CLI reads. **Reset prompt** restores the
overview's built-in instructions. `revu tour prompt` and `revu tour list` also work outside a Git repository.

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
live under `.git/revu/tours/`, keyed by branch and tour name, and appear in the open viewer within
2 seconds. A commit mismatch displays a warning and disables code jumps. Reopen the
viewer after branch changes and regenerate older tours. Tour files are local review
state and are not committed.

## License

[MIT](LICENSE)
