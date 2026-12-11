---
name: revu-review
description: Review code with the revu CLI, leave anchored feedback, and respond to review comments on a branch or pull request.
---

# Review with revu

Use `revu` in a Git repository when asked to review changes or address feedback left in the revu viewer. If the command is missing, install this repository's CLI with `cargo install --path crates/revu-cli` or ask the user how they want it installed.

## Select the review

Run commands from the repository being reviewed. Without a review selector, revu compares pending changes with `HEAD`. For committed branch changes, pass `--base <branch>` to every relevant command. For a GitHub pull request, pass `--pr <number-or-url>` instead; it requires `gh` authentication. Keep the same review selection when reading, adding, replying to, or resolving comments, because revu stores those reviews separately.

```sh
revu files --json
revu diff
revu --base main files --json
revu --base main diff
revu --pr 123 diff
```

## Review code

Read the diff and the surrounding code before judging a change. Use `revu log`, `revu why path:line`, or `revu history path:start-end` when its origin matters. Check relevant behavior with the project's normal tests. Report findings with file and line references, impact, and a concrete fix. If asked to leave feedback in revu, anchor each actionable finding to the relevant line:

```sh
revu --base main comment add src/lib.rs:42 --agent Codex --kind concern -m "This returns success after the write fails; propagate the error."
revu --base main comment add src/lib.rs:10-12 --agent Codex --kind question -m "Is this branch reachable for an empty input?"
```

Comments are local to revu by default. For a PR, `--github` on `comment add` publishes the inline comment to GitHub; use it only when the user asks to post there. A local revu comment is not a GitHub review thread.

## Address comments

Before finishing work on a branch, read open comments for the same review:

```sh
revu --base main comments --json
revu --base main comment show c3
```

Use each comment's anchored snippet and context to find the issue. `location.state` can be `exact`, `moved`, or `outdated`; inspect the current code before acting on an outdated anchor. Fix valid issues, run focused checks, and reply with what changed or a concise reason for keeping the code. A confusion comment often calls for clearer code or naming as well as an answer.

```sh
revu --base main comment reply c3 --agent Codex -m "Handled the write error and added a focused test."
```

Leave comments open for the human to verify. If the user specifically asks you to mark a local revu comment resolved after addressing it, run `revu --base main comment resolve c3`, then check `revu --base main comments --status all`. `--reopen` reverses a local resolution. Resolving or replying to a local copy of a PR comment does not resolve or reply to its GitHub discussion; use the appropriate GitHub workflow if that is what the user requested.

## Create a code tour

When asked for a guided walkthrough, run `revu tour prompt` to get the current tour instructions and JSON format. The user may have configured other kinds of tour, such as `security`. `revu tour list` names them. When asked for one, pass `--name <name>` to `tour prompt`, `tour import`, and `tour show`. Read `revu files --json`, `revu diff`, and the relevant code using the same review selection. Write a JSON file with a short `title`, a Markdown `body` explaining the change, and `stops`. The viewer shows the tour inside the diff, in code order, with each stop's text directly above the first line of its range, so tell the overall story in `body` and make every stop read on its own. Each stop needs a `title`, Markdown `body`, changed-file `path`, `side` (`new` or `old`), and valid 1-based inclusive `start_line` and `end_line` in that side's diff. Explain behavior and review risks from evidence; do not claim tests ran unless they did.

```sh
revu --base main files --json
revu --base main diff
revu --base main tour import tour.json
revu --base main tour show
```

Importing replaces the saved tour with the same name for that review. Regenerate it if the reviewed commits change. For a PR, use `--pr <number-or-url>` in place of `--base main` throughout.

Finish by summarizing findings, fixes, checks, and any comments still open.
