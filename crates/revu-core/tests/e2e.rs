use revu_core::*;
use std::path::Path;
use std::process::Command;

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "Mason")
        .env("GIT_AUTHOR_EMAIL", "mason@example.com")
        .env("GIT_COMMITTER_NAME", "Mason")
        .env("GIT_COMMITTER_EMAIL", "mason@example.com")
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn write(dir: &Path, name: &str, text: &str) {
    std::fs::write(dir.join(name), text).unwrap();
}

/// main:  lib.rs = [a, b, c]
/// feat:  c1 (human)  inserts `human_line` after a
///        c2 (agent)  appends `agent_line`, rewrites b -> B
struct Fixture {
    _tmp: tempfile::TempDir,
    repo: Repo,
}

fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    git(d, &["init", "-q", "-b", "main"]);
    write(d, "lib.rs", "a\nb\nc\n");
    git(d, &["add", "."]);
    git(d, &["commit", "-qm", "base"]);

    git(d, &["checkout", "-qb", "feat"]);
    write(d, "lib.rs", "a\nhuman_line\nb\nc\n");
    git(d, &["commit", "-qam", "human change"]);

    write(d, "lib.rs", "a\nhuman_line\nB\nc\nagent_line\n");
    write(d, "new.rs", "fn new() {}\n");
    git(d, &["add", "."]);
    git(d, &["commit", "-qm", "agent change\n\nCo-Authored-By: Claude <noreply@anthropic.com>"]);

    let repo = Repo::discover(d).unwrap();
    Fixture { _tmp: tmp, repo }
}

#[test]
fn parent_prefers_the_nearest_local_branch() {
    let f = fixture();
    let d = f.repo.root();
    assert_eq!(f.repo.parent_base().unwrap(), None);
    git(d, &["checkout", "-qb", "child"]);
    write(d, "child.rs", "child\n");
    git(d, &["add", "."]);
    git(d, &["commit", "-qm", "child change"]);
    assert_eq!(f.repo.parent_base().unwrap().as_deref(), Some("feat"));
    assert_eq!(
        f.repo.resolve_range(Some("parent"), None).unwrap().base_ref,
        "feat"
    );
    git(d, &["checkout", "-q", "main"]);
    assert_eq!(f.repo.parent_base().unwrap(), None);
}

#[test]
fn diff_is_against_merge_base_even_if_main_moves() {
    let f = fixture();
    // main advances after the fork; that must NOT appear as a revert in the diff.
    git(f.repo.root(), &["checkout", "-q", "main"]);
    write(f.repo.root(), "other.rs", "x\n");
    git(f.repo.root(), &["add", "."]);
    git(f.repo.root(), &["commit", "-qm", "main moves on"]);
    git(f.repo.root(), &["checkout", "-q", "feat"]);

    let r = Review::load(f.repo.clone(), None, None, 3).unwrap();
    let paths: Vec<_> = r.files.iter().map(|f| f.path()).collect();
    assert_eq!(paths, ["lib.rs", "new.rs"]);
    assert_eq!(r.provenance.commits.len(), 2);
    assert_eq!(r.provenance.commits[1].origin, Origin::Agent { name: "Claude".into() });
    assert_eq!(r.provenance.commits[0].origin, Origin::Human);
}

#[test]
fn provenance_attributes_each_line_to_its_commit() {
    let f = fixture();
    let r = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let sha = |i: usize| r.provenance.commits[i].sha.clone();

    let o = r.origins("lib.rs").unwrap();
    assert_eq!(o.len(), 5);
    assert!(matches!(o[0], LineSource::PreExisting { .. }), "a predates the branch");
    assert_eq!(o[1], LineSource::Branch { sha: sha(0) }, "human_line -> commit 1");
    assert_eq!(o[2], LineSource::Branch { sha: sha(1) }, "B rewrote b -> commit 2");
    assert!(matches!(o[3], LineSource::PreExisting { .. }), "c predates the branch");
    assert_eq!(o[4], LineSource::Branch { sha: sha(1) });

    let e = r.explain("lib.rs", 3).unwrap();
    assert!(e.changed_in_branch);
    assert_eq!(e.commit.unwrap().summary, "agent change");
    assert!(!r.explain("lib.rs", 1).unwrap().changed_in_branch);

    let by = r.lines_by_commit().unwrap();
    // c1: human_line (1). c2: B, agent_line, + new.rs's line (3).
    assert_eq!(by.iter().map(|(_, n)| *n).collect::<Vec<_>>(), [1, 3]);
}

#[test]
fn comments_persist_relocate_and_export_with_provenance() {
    let f = fixture();
    let r = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();

    let mut store = r.store().unwrap();
    store
        .add(&r.repo, &r.range, "lib.rs", Side::New, 3, 3, Kind::Confusion, "why capital B?".into(), review::human(&r.repo))
        .unwrap();
    assert!(store.add(&r.repo, &r.range, "lib.rs", Side::New, 99, 99, Kind::Note, "x".into(), review::human(&r.repo)).is_err());
    store.reply("c1", Author::Agent { name: "Claude".into() }, "it's a constant".into()).unwrap();
    store.save().unwrap();

    // Reload from disk: state survived, and git status stays clean (stored under .git).
    let store = r.store().unwrap();
    assert_eq!(store.comments.len(), 1);
    assert_eq!(store.comments[0].replies.len(), 1);
    let status = f.repo.git(["status", "--porcelain"]).unwrap();
    assert!(status.trim().is_empty(), "review state leaked into worktree: {status}");

    let ex = r.export_comments(&store, Some(Status::Open), 1);
    assert_eq!(ex.len(), 1);
    assert_eq!(ex[0].location, Location::Exact { start_line: 3, end_line: 3 });
    assert_eq!(ex[0].introduced_by.len(), 1);
    assert_eq!(ex[0].introduced_by[0].summary, "agent change");
    assert_eq!(ex[0].context.iter().map(|c| c.line).collect::<Vec<_>>(), [2, 3, 4]);
    assert_eq!(ex[0].context.iter().filter(|c| c.in_range).count(), 1);

    // Branch moves: a new commit prepends a line, shifting everything down.
    write(f.repo.root(), "lib.rs", "TOP\na\nhuman_line\nB\nc\nagent_line\n");
    git(f.repo.root(), &["commit", "-qam", "prepend"]);
    let r2 = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let store = r2.store().unwrap();
    assert_eq!(store.locate(&r2.repo, &r2.range, &store.comments[0]), Location::Moved { start_line: 4, end_line: 4 });

    // Code rewritten entirely: outdated, and the agent export says so.
    write(f.repo.root(), "lib.rs", "TOP\na\nhuman_line\nrewritten\nc\nagent_line\n");
    git(f.repo.root(), &["commit", "-qam", "rewrite"]);
    let r3 = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let store = r3.store().unwrap();
    assert_eq!(store.locate(&r3.repo, &r3.range, &store.comments[0]), Location::Outdated);
}

#[test]
fn history_commit_diff_and_word_highlights() {
    let f = fixture();
    let d = f.repo.root();
    // Two more commits keep editing the same line: human_line -> human_line(1, 2) -> human_line(1, 3)
    write(d, "lib.rs", "a\nhuman_line(1, 2)\nB\nc\nagent_line\n");
    git(d, &["commit", "-qam", "give it args"]);
    write(d, "lib.rs", "a\nhuman_line(1, 3)\nB\nc\nagent_line\n");
    git(d, &["commit", "-qam", "fix arg"]);

    let r = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let summaries = |v: Vec<CommitInfo>| v.into_iter().map(|c| c.summary).collect::<Vec<_>>();

    // Blame only knows the last toucher; history knows the whole story, oldest first.
    assert_eq!(r.explain("lib.rs", 2).unwrap().commit.unwrap().summary, "fix arg");
    assert_eq!(summaries(r.history("lib.rs", 2, 2).unwrap()), ["human change", "give it args", "fix arg"]);
    // `B` was only ever touched by the agent commit (the line merely *moved* in c1).
    assert_eq!(summaries(r.history("lib.rs", 3, 3).unwrap()), ["agent change"]);
    assert!(r.history("lib.rs", 1, 99).is_err());

    // A single commit's diff, addressed by sha prefix.
    let last = &r.provenance.commits.last().unwrap().sha;
    let (c, files) = r.commit_diff(&last[..8], 3).unwrap();
    assert_eq!(c.summary, "fix arg");
    assert_eq!(files.len(), 1);
    let lines = &files[0].hunks[0].lines;
    let rem = lines.iter().find(|l| l.kind == LineKind::Removed).unwrap();
    let add = lines.iter().find(|l| l.kind == LineKind::Added).unwrap();
    let cut = |l: &DiffLine| l.highlights.iter().map(|&(a, b)| l.text[a as usize..b as usize].to_string()).collect::<Vec<_>>();
    assert_eq!(cut(rem), ["2"]);
    assert_eq!(cut(add), ["3"]);
    assert!(r.commit_diff("zzzz", 3).is_err());
    assert!(r.commit_diff("ab", 3).is_err());

    // The full-branch diff has no removed twin for human_line, so no highlight noise.
    let lib = r.file("lib.rs").unwrap();
    assert!(lib.hunks.iter().flat_map(|h| &h.lines).filter(|l| l.kind == LineKind::Added).all(|l| l.highlights.is_empty()));
}

/// Context revealed on top of what `git diff` really emits still lines up with both
/// versions of the file, for edits at the very start, middle and end.
#[test]
fn revealed_context_matches_both_versions_of_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let numbered = |f: &dyn Fn(u32) -> String| (1..=60).map(|i| format!("{}\n", f(i))).collect::<String>();
    git(d, &["init", "-q", "-b", "main"]);
    write(d, "big.txt", &numbered(&|i| format!("line {i}")));
    git(d, &["add", "."]);
    git(d, &["commit", "-qm", "base"]);

    git(d, &["checkout", "-qb", "feat"]);
    // Edit line 1, drop line 30, and append past line 60: three separate hunks.
    let edited = numbered(&|i| format!("line {i}"))
        .replacen("line 1\n", "FIRST\n", 1)
        .replacen("line 30\n", "", 1)
        + "tail\n";
    write(d, "big.txt", &edited);
    git(d, &["commit", "-qam", "edits"]);

    let repo = Repo::discover(d).unwrap();
    let review = Review::load(repo.clone(), Some("main"), None, 3).unwrap();
    let old = repo.file_lines_at(&review.range.merge_base, "big.txt").unwrap();
    let new = repo.file_lines_at(&review.range.head_sha, "big.txt").unwrap();
    let mut f = review.file("big.txt").unwrap().clone();
    let total = new.len() as u32;
    assert_eq!(f.hunks.len(), 3);
    assert!(f.hidden_total(total) > 0);

    // One step into the first gap, then everything.
    f.reveal(1, Grow::Up, 5, &new);
    let first = &f.hunks[1].lines[0];
    assert_eq!(first.new_lineno.map(|n| new[n as usize - 1].clone()), Some(first.text.clone()));
    f.reveal_all(&new);

    assert_eq!((f.hunks.len(), f.hidden_total(total)), (1, 0));
    let h = &f.hunks[0];
    let side = |keep: LineKind| h.lines.iter().filter(|l| l.kind != keep).map(|l| l.text.clone()).collect::<Vec<_>>();
    assert_eq!(side(LineKind::Added), old, "old side is the whole base file");
    assert_eq!(side(LineKind::Removed), new, "new side is the whole head file");
    // Numbers are exact on both sides even after the deleted line shifted everything below it.
    let past_deletion = h.lines.iter().find(|l| l.new_lineno == Some(40)).unwrap();
    assert_eq!((past_deletion.old_lineno, past_deletion.text.as_str()), (Some(41), "line 41"));
}

#[test]
fn tour_round_trip_validation_and_staleness() {
    let f = fixture();
    let review = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let mut tour: Tour = serde_json::from_str(r###"{
        "title":"How this branch works", "body":"## Overview\nA small change.",
        "stops":[{"title":"The new behavior", "body":"**Why** it changed.",
        "path":"lib.rs", "side":"new", "start_line":2, "end_line":3}]
    }"###).unwrap();
    assert_eq!(Tour::load(&review.repo, &review.range, "overview").unwrap(), None);
    tour.save(&review, "overview").unwrap();
    assert_eq!(Tour::load(&review.repo, &review.range, "overview").unwrap(), Some(tour.clone()));
    assert!(!tour.is_stale(&review.range));
    // Each named tour is stored on its own: a security tour neither replaces nor shows as the overview.
    let mut security = tour.clone();
    security.title = "Security review".into();
    assert_eq!(Tour::load(&review.repo, &review.range, "security").unwrap(), None);
    security.save(&review, "security").unwrap();
    assert_eq!(Tour::load(&review.repo, &review.range, "security").unwrap().unwrap().title, "Security review");
    assert_eq!(Tour::load(&review.repo, &review.range, "overview").unwrap(), Some(tour.clone()));
    assert!(security.save(&review, "../escape").is_err() && Tour::load(&review.repo, &review.range, "Bad").is_err());
    let original = tour.clone();
    tour.stops[0].related.push(revu_core::tour::TourLocation {
        path: "missing.rs".into(), side: Side::New, start_line: 1, end_line: 1,
    });
    assert!(tour.save(&review, "overview").is_err());
    assert_eq!(Tour::load(&review.repo, &review.range, "overview").unwrap(), Some(original.clone()));
    tour = original.clone();
    for (path, start, end) in [("../outside", 1, 1), ("lib.rs", 0, 1), ("lib.rs", 3, 2), ("lib.rs", 1, 999)] {
        tour.stops[0].path = path.into();
        tour.stops[0].start_line = start;
        tour.stops[0].end_line = end;
        assert!(tour.save(&review, "overview").is_err());
        assert_eq!(Tour::load(&review.repo, &review.range, "overview").unwrap(), Some(original.clone()), "failed imports preserve the previous tour");
    }
    tour = original.clone();
    tour.stops[0].side = Side::Old;
    tour.stops[0].start_line = 2;
    tour.stops[0].end_line = 3;
    tour.save(&review, "overview").unwrap();
    write(f.repo.root(), "lib.rs", "a\nchanged again\n");
    git(f.repo.root(), &["commit", "-qam", "later"]);
    let later = f.repo.resolve_range(Some("main"), None).unwrap();
    assert!(tour.is_stale(&later));
    let later_review = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    assert!(tour.save(&later_review, "overview").is_err(), "cannot relabel an older tour");
    assert_ne!(Tour::path(&f.repo, &later, "overview").unwrap(), {
        let mut range = later.clone(); range.head_ref = "feat/other".into(); Tour::path(&f.repo, &range, "overview").unwrap()
    });
}

#[test]
fn pending_review_includes_staged_unstaged_and_untracked_without_changing_git_state() {
    let f = fixture();
    let d = f.repo.root();
    write(d, "lib.rs", "a\nhuman_line\nPENDING\nc\nagent_line\n");
    write(d, "staged.rs", "staged\n");
    git(d, &["add", "staged.rs"]);
    write(d, "untracked.rs", "untracked\n");
    write(d, ".gitignore", "ignored.rs\n");
    write(d, "ignored.rs", "do not review\n");
    std::fs::remove_file(d.join("new.rs")).unwrap();
    let index_path = f.repo.git(["rev-parse", "--path-format=absolute", "--git-path", "index"]).unwrap();
    let index_before = std::fs::read(index_path.trim()).unwrap();
    let head_before = f.repo.git(["rev-parse", "HEAD"]).unwrap();
    let refs_before = f.repo.git(["show-ref"]).unwrap();
    let review = Review::load_source(f.repo.clone(), None, None, 3).unwrap();
    assert_eq!(review.range.head_ref, "WORKTREE");
    assert_eq!(review.range.merge_base, head_before.trim());
    let paths: Vec<_> = review.files.iter().map(FileDiff::path).collect();
    assert_eq!(paths, [".gitignore", "lib.rs", "new.rs", "staged.rs", "untracked.rs"]);
    assert_eq!(review.file("new.rs").unwrap().status, FileStatus::Deleted);
    assert!(review.provenance.commits.is_empty(), "no synthetic commit in the UI");
    assert_eq!(review.explain("lib.rs", 3).unwrap().source, LineSource::Uncommitted);
    assert_eq!(review.explain("untracked.rs", 1).unwrap().source, LineSource::Uncommitted);
    assert!(review.text_at(&review.range.head_sha, "lib.rs").unwrap().contains("PENDING"));
    assert!(review.syntax_at(&review.range.head_sha, "lib.rs").is_some());
    let fresh = Review::load_source(f.repo.clone(), None, None, 3).unwrap();
    assert_eq!(
        review.range, fresh.range,
        "unchanged files produce stable snapshots"
    );
    let mut store = review.store().unwrap();
    store.add(&review.repo, &review.range, "untracked.rs", Side::New, 1, 1, Kind::Question, "why?".into(), Author::Human { name: "me".into() }).unwrap();
    store.save().unwrap();
    assert_eq!(fresh.store().unwrap().comments.len(), 1);
    let mut tour = Tour { title: "Pending tour".into(), body: "Overview".into(),
        stops: vec![TourStop { title: "New file".into(), body: "Why".into(), path: "untracked.rs".into(), side: Side::New, start_line: 1, end_line: 1,
            related: vec![revu_core::tour::TourLocation { path: "staged.rs".into(), side: Side::New, start_line: 1, end_line: 1 }] }],
        head_sha: String::new(), merge_base: String::new() };
    tour.save(&review, "overview").unwrap();
    assert!(
        !Tour::load(&fresh.repo, &fresh.range, "overview")
            .unwrap()
            .unwrap()
            .is_stale(&fresh.range)
    );
    let committed = Review::load_source(f.repo.clone(), Some("main"), None, 3).unwrap();
    assert!(
        committed.file("untracked.rs").is_none(),
        "explicit branch reviews still use committed files"
    );
    assert!(
        committed.store().unwrap().comments.is_empty(),
        "pending comments have their own store"
    );
    assert_eq!(std::fs::read(index_path.trim()).unwrap(), index_before);
    assert_eq!(f.repo.git(["rev-parse", "HEAD"]).unwrap(), head_before);
    assert_eq!(f.repo.git(["show-ref"]).unwrap(), refs_before);
    assert_eq!(std::fs::read_to_string(d.join("untracked.rs")).unwrap(), "untracked\n");
}

#[test]
fn pending_review_works_before_the_first_commit_and_when_clean() {
    let temp = tempfile::tempdir().unwrap();
    git(temp.path(), &["init", "-q", "-b", "main"]);
    write(temp.path(), "first.rs", "first line\n");
    let repo = Repo::discover(temp.path()).unwrap();
    let review = Review::load_source(repo.clone(), None, None, 3).unwrap();
    assert_eq!(review.files.len(), 1);
    assert_eq!(review.files[0].status, FileStatus::Added);
    assert_eq!(review.explain("first.rs", 1).unwrap().source, LineSource::Uncommitted);
    assert!(repo.git(["rev-parse", "--verify", "HEAD"]).is_err());
    assert!(!temp.path().join(".git/index").exists(), "snapshot doesn't create a real index");
    git(temp.path(), &["add", "."]);
    git(temp.path(), &["commit", "-qm", "first"]);
    let clean = Review::load_source(repo, None, None, 3).unwrap();
    assert!(clean.files.is_empty());
    assert_eq!(clean.range.head_sha, clean.range.base_sha);
}

#[test]
fn pending_review_refreshes_only_when_the_files_change() {
    let f = fixture();
    let (repo, dir) = (f.repo.clone(), f.repo.root().to_path_buf());
    let review = Review::load(repo.clone(), Some("HEAD"), Some("WORKTREE"), 3).unwrap();
    assert!(review.files.is_empty());
    // Nothing moved: not even a redundant diff gets loaded.
    assert!(Review::refreshed(&repo, &review.range, 3).unwrap().is_none());

    write(&dir, "lib.rs", "a\nhuman_line\nB\nc\nagent_line\nedited\n");
    let second = Review::refreshed(&repo, &review.range, 3).unwrap().expect("edit should refresh");
    assert_eq!(second.files.iter().map(|f| f.path()).collect::<Vec<_>>(), ["lib.rs"]);
    assert_ne!(second.range.head_sha, review.range.head_sha);
    assert_eq!(second.range.merge_base, review.range.merge_base);
    assert!(Review::refreshed(&repo, &second.range, 3).unwrap().is_none());

    // Reverting lands back on HEAD's own tree, so the diff empties out again.
    write(&dir, "lib.rs", "a\nhuman_line\nB\nc\nagent_line\n");
    let third = Review::refreshed(&repo, &second.range, 3).unwrap().expect("revert should refresh");
    assert!(third.files.is_empty());
    assert_eq!(third.range, review.range);
}

#[test]
fn reviewed_marks_persist_until_the_file_changes_again() {
    let f = fixture();
    let review = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let file = |r: &Review, p: &str| r.files.iter().find(|x| x.path() == p).unwrap().clone();
    let mut reviewed = Reviewed::open(&f.repo, &review.range).unwrap();
    assert!(!reviewed.is_reviewed(&file(&review, "lib.rs")));
    reviewed.set(&file(&review, "lib.rs"), true).unwrap();
    reviewed.set(&file(&review, "new.rs"), true).unwrap();
    reviewed.set(&file(&review, "new.rs"), false).unwrap();
    // Saved for this branch, and other context sizes see the same changes.
    let wide = Review::load(f.repo.clone(), Some("main"), None, 10).unwrap();
    let again = Reviewed::open(&f.repo, &wide.range).unwrap();
    assert!(again.is_reviewed(&file(&wide, "lib.rs")));
    assert!(!again.is_reviewed(&file(&wide, "new.rs")));
    // A new change to the file means it needs review again; untouched files keep their mark.
    write(f.repo.root(), "lib.rs", "a\nhuman_line\nB\nc\nagent_line\nmore\n");
    git(f.repo.root(), &["commit", "-qam", "more"]);
    let later = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let mut again = Reviewed::open(&f.repo, &later.range).unwrap();
    assert!(!again.is_reviewed(&file(&later, "lib.rs")));
    again.set(&file(&later, "new.rs"), true).unwrap();
    write(f.repo.root(), "other.rs", "x\n");
    git(f.repo.root(), &["add", "."]);
    git(f.repo.root(), &["commit", "-qm", "unrelated"]);
    let last = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    assert!(Reviewed::open(&f.repo, &last.range).unwrap().is_reviewed(&file(&last, "new.rs")));
}

#[test]
fn comments_resolve_when_their_code_changes_and_tours_follow_the_changeset() {
    let f = fixture();
    let d = f.repo.root();
    let whole = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    let mut store = whole.store().unwrap();
    for (line, body) in [(3, "on B"), (5, "on agent_line")] {
        store.add(&whole.repo, &whole.range, "lib.rs", Side::New, line, line, Kind::Note, body.into(), review::human(&whole.repo)).unwrap();
    }
    store.save().unwrap();
    let mut tour: Tour = serde_json::from_str(r#"{"title":"T","body":"b","stops":[{"title":"s","body":"b","path":"lib.rs","side":"new","start_line":2,"end_line":3}]}"#).unwrap();
    tour.save(&whole, "overview").unwrap();
    let open = |r: &Review| -> Vec<String> {
        r.store().unwrap().comments.iter().filter(|c| c.status == Status::Open).map(|c| c.body.clone()).collect()
    };

    // Unrelated edits, even ones that shift the line, leave the comments open.
    write(d, "lib.rs", "TOP\na\nhuman_line\nB\nc\nagent_line\n");
    git(d, &["commit", "-qam", "prepend"]);
    let moved = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    assert_eq!(open(&moved), ["on B", "on agent_line"]);
    assert!(Tour::load(&moved.repo, &moved.range, "overview").unwrap().is_some(), "same changeset, same tour");

    // Rewriting a commented line resolves just that comment, and the resolve is saved with the next write.
    write(d, "lib.rs", "TOP\na\nhuman_line\nrewritten\nc\nagent_line\n");
    git(d, &["commit", "-qam", "rewrite"]);
    let rewritten = Review::load(f.repo.clone(), Some("main"), None, 3).unwrap();
    assert_eq!(open(&rewritten), ["on agent_line"]);
    let store = rewritten.store().unwrap();
    assert_eq!(store.comments.len(), 2, "resolved, not deleted");
    store.save().unwrap();
    assert_eq!(open(&rewritten), ["on agent_line"]);

    // Another base is another changeset: the tour written for the first isn't shown.
    let last_commit = Review::load(f.repo.clone(), Some("HEAD~1"), None, 3).unwrap();
    assert_eq!(Tour::load(&last_commit.repo, &last_commit.range, "overview").unwrap(), None);

    // Pending changes: editing files stays one review; committing ends it, and comments on lines
    // that are gone resolve along with it.
    git(d, &["checkout", "-q", "main"]);
    write(d, "scratch.rs", "one\n");
    let first = Review::load_source(f.repo.clone(), None, None, 3).unwrap();
    let mut store = first.store().unwrap();
    store.add(&first.repo, &first.range, "scratch.rs", Side::New, 1, 1, Kind::Note, "first batch".into(), review::human(&first.repo)).unwrap();
    store.save().unwrap();
    write(d, "scratch.rs", "one\ntwo\n");
    assert_eq!(open(&Review::load_source(f.repo.clone(), None, None, 3).unwrap()), ["first batch"]);
    git(d, &["add", "."]);
    git(d, &["commit", "-qm", "scratch"]);
    write(d, "scratch.rs", "changed\n");
    assert!(open(&Review::load_source(f.repo.clone(), None, None, 3).unwrap()).is_empty());
}
