#![cfg(unix)]
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_AUTHOR_NAME", "Reviewer")
        .env("GIT_AUTHOR_EMAIL", "review@example.com")
        .env("GIT_COMMITTER_NAME", "Reviewer")
        .env("GIT_COMMITTER_EMAIL", "review@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap().trim().into()
}

#[test]
fn pr_diff_tour_and_comments_without_checkout_or_network() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let remote = root.join("remote");
    let local = root.join("local");
    let bin = root.join("bin");
    for dir in [&remote, &local, &bin] {
        fs::create_dir(dir).unwrap();
    }
    git(&remote, &["init", "-q", "-b", "main"]);
    fs::write(remote.join("file.rs"), "one\ntwo\nthree\n").unwrap();
    git(&remote, &["add", "."]);
    git(&remote, &["commit", "-qm", "base"]);
    let base = git(&remote, &["rev-parse", "HEAD"]);
    git(&remote, &["checkout", "-qb", "feature"]);
    fs::write(remote.join("file.rs"), "one\nTWO\nthree\nfour\n").unwrap();
    git(&remote, &["commit", "-qam", "change"]);
    let head = git(&remote, &["rev-parse", "HEAD"]);
    git(&local, &["init", "-q", "-b", "unrelated"]);
    fs::write(local.join("untouched"), "local work\n").unwrap();
    git(&local, &["add", "."]);
    git(&local, &["commit", "-qm", "local"]);
    fs::write(local.join("untouched"), "unsaved work\n").unwrap();
    let local_head = git(&local, &["rev-parse", "HEAD"]);
    git(
        &local,
        &[
            "config",
            &format!("url.{}.insteadOf", remote.display()),
            "https://github.com/o/r.git",
        ],
    );
    let metadata = root.join("metadata.json");
    fs::write(
        &metadata,
        json!({"title":"Test PR", "base":{"sha":base}, "head":{"sha":head}}).to_string(),
    )
    .unwrap();
    let posted = root.join("posted.json");
    let gh = bin.join("gh");
    fs::write(
        &gh,
        r#"#!/bin/sh
if [ "$1" = pr ]; then
  echo '{"url":"https://github.com/o/r/pull/7"}'
elif [ "$2" = --method ]; then
  cat > "$POSTED"
  if [ "$FAIL_POST" = 1 ]; then echo 'permission denied' >&2; exit 1; fi
  echo '{"html_url":"https://github.com/o/r/pull/7#discussion_r1"}'
else
  if [ -f "$STALE_METADATA" ]; then
    if [ -f "$CALL_COUNT" ]; then cat "$STALE_METADATA"; else touch "$CALL_COUNT"; cat "$METADATA"; fi
  else cat "$METADATA"; fi
fi
"#,
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o755)).unwrap();
    let run = |args: &[&str], fail: bool| -> Output {
        Command::new(env!("CARGO_BIN_EXE_revu"))
            .arg("-C")
            .arg(&local)
            .args(["--pr", "7"])
            .args(args)
            .env(
                "PATH",
                format!("{}:{}", bin.display(), std::env::var("PATH").unwrap()),
            )
            .env("METADATA", &metadata)
            .env("STALE_METADATA", root.join("stale.json"))
            .env("CALL_COUNT", root.join("calls"))
            .env("POSTED", &posted)
            .env("FAIL_POST", if fail { "1" } else { "0" })
            .output()
            .unwrap()
    };
    let success = |out: Output| -> String {
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    };
    let files: Value = serde_json::from_str(&success(run(&["files", "--json"], false))).unwrap();
    assert_eq!(files[0]["new_path"], "file.rs");
    assert!(success(run(&["diff"], false)).contains("TWO"));
    let tour_file = root.join("tour.json");
    fs::write(&tour_file, json!({"title":"PR tour", "body":"Overview", "stops":[{"title":"Change", "body":"Why", "path":"file.rs", "side":"new", "start_line":2, "end_line":2}]}).to_string()).unwrap();
    success(run(&["tour", "import", tour_file.to_str().unwrap()], false));
    let tour: Value = serde_json::from_str(&success(run(&["tour", "show"], false))).unwrap();
    assert_eq!(tour["head_sha"], head);
    success(run(
        &[
            "comment",
            "add",
            "file.rs:2-3",
            "--old",
            "--github",
            "-m",
            "Why remove this?",
        ],
        false,
    ));
    let payload: Value = serde_json::from_str(&fs::read_to_string(&posted).unwrap()).unwrap();
    assert_eq!(payload["side"], "LEFT");
    assert_eq!(payload["start_line"], 2);
    assert_eq!(payload["line"], 3);
    assert_eq!(payload["commit_id"], head);
    let list: Value = serde_json::from_str(&success(run(&["comments", "--json"], false))).unwrap();
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(
        list[0]["remote_url"]
            .as_str()
            .unwrap()
            .contains("discussion_r1")
    );
    let out = run(
        &["comment", "add", "file.rs:2", "--github", "-m", "Denied"],
        true,
    );
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("permission denied"));
    let list: Value = serde_json::from_str(&success(run(&["comments", "--json"], false))).unwrap();
    assert_eq!(
        list.as_array().unwrap().len(),
        1,
        "failed posts aren't recorded as sent"
    );
    fs::remove_file(&posted).unwrap();
    fs::write(
        root.join("stale.json"),
        json!({"title":"Updated", "base":{"sha":base}, "head":{"sha":"f".repeat(40)}}).to_string(),
    )
    .unwrap();
    let stale = run(
        &["comment", "add", "file.rs:2", "--github", "-m", "Stale"],
        false,
    );
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("PR commits changed"));
    assert!(!posted.exists(), "stale review must not send a POST");
    assert_eq!(git(&local, &["rev-parse", "HEAD"]), local_head);
    assert_eq!(git(&local, &["branch", "--show-current"]), "unrelated");
    assert_eq!(
        fs::read_to_string(local.join("untouched")).unwrap(),
        "unsaved work\n"
    );
}
