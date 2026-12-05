//! Source-control reviews. GitHub authentication is owned by `gh`, never stored here.
use crate::{Repo, Side};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Write;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceControl {
    GitHub(PullRequest),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequest {
    pub owner: String,
    pub repo: String,
    pub number: u64,
    pub title: String,
    pub head_sha: String,
    pub base_sha: String,
}

#[derive(Deserialize)]
struct Revision {
    sha: String,
}
#[derive(Deserialize)]
struct Metadata {
    title: String,
    head: Revision,
    base: Revision,
}

impl PullRequest {
    /// Accept a github.com PR URL, or a number resolved in the local repository by gh.
    pub fn load(repo: &Repo, input: &str) -> Result<Self> {
        let mut pr = if input.bytes().all(|b| b.is_ascii_digit()) && !input.is_empty() {
            let out = gh(repo, &["pr", "view", input, "--json", "url"], None)?;
            let value: Value = serde_json::from_str(&out)?;
            Self::parse_url(value["url"].as_str().context("GitHub returned no PR URL")?)?
        } else {
            Self::parse_url(input)?
        };
        let data: Metadata = serde_json::from_str(&gh(repo, &["api", &pr.endpoint()], None)?)?;
        ensure!(
            valid_sha(&data.head.sha) && valid_sha(&data.base.sha),
            "GitHub returned invalid commit IDs"
        );
        pr.title = data.title;
        pr.head_sha = data.head.sha;
        pr.base_sha = data.base.sha;
        Ok(pr)
    }

    fn parse_url(input: &str) -> Result<Self> {
        let parts: Vec<_> = input
            .strip_prefix("https://github.com/")
            .context("expected a PR number or https://github.com/OWNER/REPO/pull/NUMBER")?
            .trim_end_matches('/')
            .split('/')
            .collect();
        ensure!(
            parts.len() == 4 && parts[2] == "pull",
            "expected a GitHub pull request URL"
        );
        let component = |s: &str| {
            !s.is_empty()
                && s != "."
                && s != ".."
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        };
        ensure!(
            component(parts[0]) && component(parts[1]),
            "invalid GitHub repository"
        );
        let number: u64 = parts[3].parse().context("invalid pull request number")?;
        ensure!(number > 0, "invalid pull request number");
        Ok(Self {
            owner: parts[0].into(),
            repo: parts[1].into(),
            number,
            title: String::new(),
            head_sha: String::new(),
            base_sha: String::new(),
        })
    }

    pub fn url(&self) -> String {
        format!(
            "https://github.com/{}/{}/pull/{}",
            self.owner, self.repo, self.number
        )
    }
    fn endpoint(&self) -> String {
        format!("repos/{}/{}/pulls/{}", self.owner, self.repo, self.number)
    }

    /// Fetch exact reviewed commits without touching the index, working tree, or local branches.
    pub fn fetch(&self, repo: &Repo) -> Result<(String, String)> {
        let remote = format!("https://github.com/{}/{}.git", self.owner, self.repo);
        let prefix = format!(
            "refs/revu/github/{}/{}/{}",
            self.owner, self.repo, self.number
        );
        let (base, head) = (format!("{prefix}/base"), format!("{prefix}/head"));
        repo.git([
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            &remote,
            &format!("+{}:{base}", self.base_sha),
            &format!("+{}:{head}", self.head_sha),
        ])
        .context("couldn't fetch PR commits; for private repos run `gh auth setup-git`")?;
        Ok((base, head))
    }

    pub fn comment_payload(
        &self,
        path: &str,
        side: Side,
        start: u32,
        end: u32,
        body: &str,
    ) -> Result<Value> {
        ensure!(!body.trim().is_empty(), "comment is empty");
        ensure!(
            !path.is_empty() && start > 0 && end >= start,
            "invalid comment location"
        );
        let side = match side {
            Side::Old => "LEFT",
            Side::New => "RIGHT",
        };
        let mut payload = json!({ "body": body, "commit_id": self.head_sha, "path": path, "line": end, "side": side });
        if start != end {
            payload["start_line"] = json!(start);
            payload["start_side"] = json!(side);
        }
        Ok(payload)
    }

    pub fn post_comment(&self, repo: &Repo, payload: &Value) -> Result<String> {
        // Reject a stale review before sending line numbers against a newer PR revision.
        let current: Metadata = serde_json::from_str(&gh(repo, &["api", &self.endpoint()], None)?)?;
        ensure!(
            current.head.sha == self.head_sha && current.base.sha == self.base_sha,
            "PR commits changed; reopen this PR before posting"
        );
        let result: Value = serde_json::from_str(&gh(
            repo,
            &[
                "api",
                "--method",
                "POST",
                &format!("{}/comments", self.endpoint()),
                "--input",
                "-",
            ],
            Some(payload),
        )?)?;
        Ok(result["html_url"]
            .as_str()
            .context("GitHub returned no comment URL")?
            .to_string())
    }
}

fn valid_sha(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn gh(repo: &Repo, args: &[&str], input: Option<&Value>) -> Result<String> {
    let mut child = Command::new("gh")
        .current_dir(repo.root())
        .args(args)
        .env("GH_HOST", "github.com")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("couldn't run GitHub CLI; install `gh` and run `gh auth login`")?;
    if let Some(input) = input {
        child
            .stdin
            .take()
            .context("opening gh stdin")?
            .write_all(serde_json::to_string(input)?.as_bytes())?;
    }
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "GitHub request failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    String::from_utf8(out.stdout).context("GitHub returned invalid UTF-8")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_pr_urls() {
        for url in [
            "https://github.com/o/r/pull/1",
            "https://github.com/o/r/pull/1/",
        ] {
            assert_eq!(PullRequest::parse_url(url).unwrap().number, 1);
        }
        for url in [
            "https://evil.test/o/r/pull/1",
            "https://github.com/o/r/issues/1",
            "https://github.com/o/r/pull/0",
            "https://github.com/../r/pull/1",
            "https://github.com/o/r/pull/1/extra",
        ] {
            assert!(PullRequest::parse_url(url).is_err(), "{url}");
        }
    }
    #[test]
    fn comment_sides_and_ranges() {
        let pr = PullRequest::parse_url("https://github.com/o/r/pull/2").unwrap();
        let one = pr
            .comment_payload("a.rs", Side::New, 4, 4, "hello")
            .unwrap();
        assert_eq!(one["side"], "RIGHT");
        assert_eq!(one["line"], 4);
        assert!(one.get("start_line").is_none());
        let many = pr
            .comment_payload("a.rs", Side::Old, 2, 4, "hello")
            .unwrap();
        assert_eq!(many["side"], "LEFT");
        assert_eq!(many["start_side"], "LEFT");
        assert_eq!(many["start_line"], 2);
        assert!(pr.comment_payload("a.rs", Side::New, 0, 1, "hi").is_err());
        assert!(pr.comment_payload("a.rs", Side::New, 1, 1, " ").is_err());
    }
}
