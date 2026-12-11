//! `revu` — the agent-facing half of the review tool.
//!
//! You leave comments in the viewer (or here); your agent reads them with
//! `revu comments --json` to find out what confused you and which of its
//! commits to revisit.

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use revu_core::comments::now;
use revu_core::review::human;
use revu_core::*;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "revu", version, about = "Review a branch: comments, provenance, and agent hand-off")]
struct Cli {
    /// Run as if started in this directory.
    #[arg(short = 'C', long, global = true, default_value = ".")]
    dir: PathBuf,
    /// Branch to compare against (use main or parent for local branches).
    #[arg(long, global = true)]
    base: Option<String>,
    /// Branch or commit under review (default: WORKTREE; with --base: HEAD).
    #[arg(long, global = true)]
    head: Option<String>,
    /// Open the viewer in this folder (default: current directory).
    #[arg(value_name = "FOLDER", conflicts_with = "dir")]
    folder: Option<PathBuf>,
    /// Start the viewer in split layout.
    #[arg(long)]
    split: bool,
    /// Viewer theme, e.g. dracula or nord.
    #[arg(long)]
    theme: Option<String>,
    /// Open the viewer's saved tours.
    #[arg(long = "tour")]
    open_tour: bool,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Read the generation prompt, import an agent-authored tour, or export it.
    Tour {
        #[command(subcommand)]
        cmd: TourCmd,
    },
    /// List changed files with line counts.
    Files {
        #[arg(long)]
        json: bool,
    },
    /// List commits on the branch, who/what wrote them, and lines contributed.
    Log {
        #[arg(long)]
        json: bool,
    },
    /// Show the diff. Added lines carry a gutter naming the commit that wrote
    /// them (`H`uman / `A`gent); changed words are highlighted on a terminal.
    Diff {
        /// Only this file.
        path: Option<String>,
        /// Show just one branch commit's changes (sha prefix).
        #[arg(long)]
        commit: Option<String>,
        #[arg(long, default_value_t = 3)]
        context: u32,
        #[arg(long)]
        json: bool,
    },
    /// Every commit that shaped a line range, oldest first: `revu history src/lib.rs:10-20`.
    /// (`why` says who wrote a line last; `history` says how it got that way.)
    History {
        /// `path:line` or `path:start-end`
        location: String,
        #[arg(long)]
        json: bool,
    },
    /// Explain where one line came from: `revu why src/lib.rs:42`.
    Why {
        /// `path:line`
        location: String,
        #[arg(long)]
        json: bool,
    },
    /// Review comments. With no subcommand, lists open comments.
    #[command(alias = "comments")]
    Comment(CommentArgs),
}

#[derive(Subcommand)]
enum TourCmd {
    /// List the configured tours (works outside a repository).
    List,
    /// Print a tour's prompt (works outside a repository).
    Prompt {
        #[command(flatten)]
        name: TourName,
    },
    /// Validate and replace this branch's tour. Use - to read JSON from stdin.
    Import {
        file: PathBuf,
        #[command(flatten)]
        name: TourName,
    },
    /// Print this branch's tour as JSON.
    Show {
        #[command(flatten)]
        name: TourName,
    },
}

#[derive(clap::Args)]
struct TourName {
    /// Which tour, e.g. overview or security. Add more in the viewer's settings.
    #[arg(long, short = 'n', default_value = tour::DEFAULT_TOUR)]
    name: String,
}

#[derive(clap::Args)]
struct CommentArgs {
    #[command(subcommand)]
    cmd: Option<CommentCmd>,
    /// Flags for the default `list` action, so `revu comments --json` just works.
    #[command(flatten)]
    list: ListArgs,
}

#[derive(clap::Args, Clone)]
struct ListArgs {
    #[arg(long, value_enum, default_value = "open")]
    status: StatusArg,
    /// Lines of surrounding code to include.
    #[arg(long, default_value_t = 3)]
    context: u32,
    #[arg(long)]
    json: bool,
}

#[derive(Subcommand)]
enum CommentCmd {
    /// Add a comment: `revu comment add src/lib.rs:10-14 -m "why clone here?"`.
    Add {
        /// `path:line` or `path:start-end`
        location: String,
        #[arg(short, long)]
        message: String,
        #[arg(long, value_enum, default_value = "confusion")]
        kind: KindArg,
        /// Comment on the old (removed) side of the diff.
        #[arg(long)]
        old: bool,
        /// Author as an agent with this name instead of as you.
        #[arg(long)]
        agent: Option<String>,
    },
    /// List comments (default: open ones).
    List(ListArgs),
    /// Show one comment in full.
    Show {
        id: String,
        #[arg(long, default_value_t = 5)]
        context: u32,
        #[arg(long)]
        json: bool,
    },
    /// Reply to a comment.
    Reply {
        id: String,
        #[arg(short, long)]
        message: String,
        #[arg(long)]
        agent: Option<String>,
    },
    /// Mark resolved (or `--reopen`).
    Resolve {
        id: String,
        #[arg(long)]
        reopen: bool,
    },
    /// Delete a comment.
    Delete { id: String },
}

#[derive(Clone, Copy, ValueEnum)]
enum KindArg {
    Confusion,
    Question,
    Concern,
    Note,
}

#[derive(Clone, Copy, ValueEnum)]
enum StatusArg {
    Open,
    Resolved,
    All,
}

impl From<KindArg> for Kind {
    fn from(k: KindArg) -> Self {
        match k {
            KindArg::Confusion => Kind::Confusion,
            KindArg::Question => Kind::Question,
            KindArg::Concern => Kind::Concern,
            KindArg::Note => Kind::Note,
        }
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("revu: {e:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = Cli::parse();
    let Some(cmd) = cli.cmd else {
        return revu_app::run(revu_app::Options {
            dir: cli.folder.unwrap_or(cli.dir),
            base: cli.base,
            head: cli.head,
            split: cli.split,
            theme: cli.theme,
            tour: cli.open_tour,
        });
    };
    anyhow::ensure!(cli.folder.is_none() && !cli.split && cli.theme.is_none() && !cli.open_tour,
        "FOLDER, --split, --theme and --tour open the viewer; use them without a subcommand");
    if let Cmd::Tour { cmd: TourCmd::List | TourCmd::Prompt { .. } } = &cmd {
        let (settings, warning) = Settings::default_path().as_deref().map_or((Settings::default(), None), Settings::load);
        if let Some(warning) = warning { eprintln!("revu: {warning}"); }
        match &cmd {
            Cmd::Tour { cmd: TourCmd::Prompt { name } } => print!("{}", settings.tour_prompt(&name.name)?),
            _ => settings.tours.iter().for_each(|t| println!("{}", t.name)),
        }
        return Ok(());
    }
    let repo = Repo::discover(&cli.dir)?;
    let (base, head) = (cli.base.as_deref(), cli.head.as_deref());

    match cmd {
        Cmd::Tour { cmd } => match cmd {
            TourCmd::List | TourCmd::Prompt { .. } => unreachable!(),
            TourCmd::Show { name: TourName { name } } => {
                let review = Review::load_source(repo.clone(), base, head, 0)?;
                let range = review.range;
                let tour = Tour::load(&repo, &range, &name)?
                    .with_context(|| format!("no {name} tour yet; run `revu tour prompt --name {name}` to get started"))?;
                if tour.is_stale(&range) {
                    eprintln!("revu: tour is stale; the reviewed commits changed");
                }
                print_json(&tour)?;
            }
            TourCmd::Import { file, name: TourName { name } } => {
                let text = if file.as_os_str() == "-" {
                    std::io::read_to_string(std::io::stdin())?
                } else {
                    std::fs::read_to_string(&file)
                        .with_context(|| format!("reading {}", file.display()))?
                };
                let mut tour: Tour = serde_json::from_str(&text).context("invalid tour JSON")?;
                let review = Review::load_source(repo, base, head, 3)?;
                tour.save(&review, &name)?;
                println!("Saved {name} tour: {} ({} stops)", tour.title, tour.stops.len());
            }
        }
        Cmd::Files { json } => {
            let r = Review::load_source(repo, base, head, 0)?;
            if json {
                return print_json(&r.files);
            }
            header(&r.range);
            for f in &r.files {
                let tag = match f.status {
                    FileStatus::Added => "A",
                    FileStatus::Modified => "M",
                    FileStatus::Deleted => "D",
                    FileStatus::Renamed => "R",
                };
                let rename = match (&f.old_path, f.status) {
                    (Some(o), FileStatus::Renamed) => format!("  (from {o})"),
                    _ => String::new(),
                };
                println!("{tag}  {:<48} +{:<5} -{:<5}{rename}", f.path(), f.additions(), f.deletions());
            }
        }
        Cmd::Log { json } => {
            let r = Review::load_source(repo, base, head, 0)?;
            let rows = r.lines_by_commit()?;
            if json {
                let v: Vec<_> = rows
                    .iter()
                    .map(|(c, n)| serde_json::json!({ "commit": c, "lines_added_surviving": n }))
                    .collect();
                return print_json(&v);
            }
            header(&r.range);
            for (c, n) in rows {
                println!("{}  {:<14} {:>4} lines  {}", c.short, c.origin.label(), n, c.summary);
            }
        }
        Cmd::Diff {
            path,
            commit,
            context,
            json,
        } => {
            let r = Review::load_source(repo, base, head, 0)?;
            let (title, files, gutter) = match &commit {
                Some(prefix) => {
                    let (c, files) = r.commit_diff(prefix, context)?;
                    (format!("{} {} ({})", c.short, c.summary, c.origin.label()), files, false)
                }
                None => {
                    let files = revu_core::diff::load(&r.repo, &r.range, context)?;
                    (format!("{} ← {}", r.range.head_ref, r.range.base_ref), files, true)
                }
            };
            let files: Vec<_> = files.into_iter().filter(|f| path.as_deref().is_none_or(|p| f.path() == p)).collect();
            if json {
                return print_json(&files);
            }
            println!("{title}\n");
            let color = std::io::IsTerminal::is_terminal(&std::io::stdout());
            for f in &files {
                print_file_diff(&r, f, gutter, color)?;
            }
        }
        Cmd::History { location, json } => {
            let (path, s, e) = parse_location(&location)?;
            let r = Review::load_source(repo, base, head, 0)?;
            let commits = r.history(&path, s, e)?;
            if json {
                return print_json(&commits);
            }
            if commits.is_empty() {
                println!("{path}:{s}-{e} predates this branch (no branch commit touched it)");
            }
            for c in commits {
                println!("{}  {:<14} {}", c.short, c.origin.label(), c.summary);
            }
        }
        Cmd::Why { location, json } => {
            let (path, start, _) = parse_location(&location)?;
            let r = Review::load_source(repo, base, head, 0)?;
            let e = r.explain(&path, start)?;
            if json {
                return print_json(&e);
            }
            println!("{}:{}  {}", e.path, e.line, e.text.trim());
            match (&e.source, &e.commit) {
                (LineSource::Uncommitted, _) => println!("  uncommitted change"),
                (LineSource::Branch { .. }, Some(c)) => {
                    println!("  written by {} — {} ({}, {})", c.short, c.summary, c.origin.label(), ago(c.time));
                }
                (LineSource::PreExisting { from_path, from_line }, _) if e.changed_in_branch => {
                    println!("  moved/copied from {from_path}:{from_line} (existed before this branch)");
                }
                _ => println!("  unchanged: existed before this branch"),
            }
        }
        Cmd::Comment(c) => comment(repo, base, head, c.cmd.unwrap_or(CommentCmd::List(c.list)))?,
    }
    Ok(())
}

fn comment(repo: Repo, base: Option<&str>, head: Option<&str>, cmd: CommentCmd) -> Result<()> {
    let review = Review::load_source(repo.clone(), base, head, 3)?;
    let range = review.range.clone();
    let mut store = Store::open(&repo, &range)?;
    let author_of = |agent: Option<String>| match agent {
        Some(name) => Author::Agent { name },
        None => human(&repo),
    };

    match cmd {
        CommentCmd::Add {
            location,
            message,
            kind,
            old,
            agent,
        } => {
            let (path, s, e) = parse_location(&location)?;
            let side = if old { Side::Old } else { Side::New };
            let author = author_of(agent);
            let id = store
                .add(
                    &repo,
                    &range,
                    &path,
                    side,
                    s,
                    e,
                    kind.into(),
                    message,
                    author,
                )?
                .id
                .clone();
            store.save()?;
            println!("{id}");
        }
        CommentCmd::List(ListArgs { status, context, json }) => {
            let r = &review;
            let filter = match status {
                StatusArg::Open => Some(Status::Open),
                StatusArg::Resolved => Some(Status::Resolved),
                StatusArg::All => None,
            };
            let list = r.export_comments(&store, filter, context);
            if json {
                return print_json(&list);
            }
            if list.is_empty() {
                println!("no {} comments", match status { StatusArg::Open => "open", StatusArg::Resolved => "resolved", StatusArg::All => "" });
            }
            for c in &list {
                print_comment(c);
            }
        }
        CommentCmd::Show { id, context, json } => {
            let r = &review;
            let c = r.export_comment(&store, &id, context)?;
            if json { return print_json(&c); }
            print_comment(&c);
        }
        CommentCmd::Reply { id, message, agent } => {
            store.reply(&id, author_of(agent), message)?;
            store.save()?;
        }
        CommentCmd::Resolve { id, reopen } => {
            store.set_status(&id, if reopen { Status::Open } else { Status::Resolved })?;
            store.save()?;
        }
        CommentCmd::Delete { id } => {
            store.delete(&id)?;
            store.save()?;
        }
    }
    Ok(())
}

fn print_comment(c: &AgentComment) {
    let k = &c.comment;
    let place = match c.location {
        Location::Outdated => format!("{}:{}-{}  [OUTDATED: code changed]", k.anchor.path, k.anchor.start_line, k.anchor.end_line),
        Location::Moved { start_line, end_line } => format!("{}:{start_line}-{end_line}  [moved from line {}]", k.anchor.path, k.anchor.start_line),
        Location::Exact { start_line, end_line } if start_line == end_line => format!("{}:{start_line}", k.anchor.path),
        Location::Exact { start_line, end_line } => format!("{}:{start_line}-{end_line}", k.anchor.path),
    };
    let side = if k.anchor.side == Side::Old { " (old side)" } else { "" };
    println!("{} [{:?}] {:?} — {place}{side}", k.id, k.kind, k.status);
    println!("  {} ({}): {}", k.author.label(), ago(k.created_at), k.body);
    for r in &k.replies {
        println!("    ↳ {} ({}): {}", r.author.label(), ago(r.created_at), r.body);
    }
    for ci in &c.introduced_by {
        println!("  introduced by {} — {} ({})", ci.short, ci.summary, ci.origin.label());
    }
    let src: &[String] = &k.anchor.snippet;
    if c.context.is_empty() {
        for l in src {
            println!("  | (was) {l}");
        }
    }
    for l in &c.context {
        println!("  |{} {:>4}  {}", if l.in_range { ">" } else { " " }, l.line, l.text);
    }
    println!();
}

fn print_file_diff(r: &Review, f: &FileDiff, gutter: bool, color: bool) -> Result<()> {
    let tag = match f.status {
        FileStatus::Renamed => format!("{} → {}", f.old_path.as_deref().unwrap_or("?"), f.path()),
        _ => f.path().to_string(),
    };
    println!("── {tag}  +{} -{}{}", f.additions(), f.deletions(), if f.binary { "  (binary)" } else { "" });
    // Blame once per file, only when we'll show the gutter.
    let origins = if gutter && f.new_path.is_some() && !f.binary { r.origins(f.path())? } else { Vec::new() };
    for h in &f.hunks {
        println!("{:>22}@@ -{},{} +{},{} @@ {}", "", h.old_start, h.old_len, h.new_start, h.new_len, h.section);
        for l in &h.lines {
            let (sign, paint) = match l.kind {
                LineKind::Added => ('+', "32"),
                LineKind::Removed => ('-', "31"),
                LineKind::Context => (' ', ""),
            };
            let who = match (l.kind, l.new_lineno.and_then(|n| origins.get(n as usize - 1))) {
                (LineKind::Added, Some(LineSource::Branch { sha })) => {
                    let o = r.provenance.get(sha).map_or('?', |c| if matches!(c.origin, Origin::Agent { .. }) { 'A' } else { 'H' });
                    format!("{} {o}", &sha[..7])
                }
                (LineKind::Added, Some(LineSource::Uncommitted)) => "pending ".into(),
                (LineKind::Added, Some(LineSource::PreExisting { .. })) => "moved   ".into(),
                _ => String::new(),
            };
            let num = |n: Option<u32>| n.map_or("    ".into(), |n| format!("{n:>4}"));
            let text = paint_text(&l.text, &l.highlights, paint, color);
            if color && !paint.is_empty() {
                println!("\x1b[2m{who:<9}│{} {}\x1b[0m \x1b[{paint}m{sign}\x1b[0m{text}", num(l.old_lineno), num(l.new_lineno));
            } else {
                println!("{who:<9}│{} {} {sign}{text}", num(l.old_lineno), num(l.new_lineno));
            }
        }
    }
    println!();
    Ok(())
}

/// Color the line and invert the highlighted byte ranges.
fn paint_text(text: &str, hl: &[(u32, u32)], paint: &str, color: bool) -> String {
    if !color || paint.is_empty() {
        return text.to_string();
    }
    let (on, reset) = (format!("\x1b[{paint}m"), "\x1b[0m");
    let mut out = on.clone();
    let mut at = 0;
    for &(a, b) in hl {
        out += &format!("{}\x1b[7m{}\x1b[27m", &text[at..a as usize], &text[a as usize..b as usize]);
        at = b as usize;
    }
    out + &text[at..] + reset
}

fn header(r: &Range) {
    println!("{} ← {}  (merge-base {})\n", r.head_ref, r.base_ref, &r.merge_base[..7]);
}

fn print_json<T: serde::Serialize>(v: &T) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(v)?);
    Ok(())
}

/// `path:12` or `path:12-18`. Splits on the *last* colon so odd paths work.
fn parse_location(s: &str) -> Result<(String, u32, u32)> {
    let (path, span) = s.rsplit_once(':').context("expected `path:line` or `path:start-end`")?;
    let (a, b) = match span.split_once('-') {
        Some((a, b)) => (a, b),
        None => (span, span),
    };
    let a: u32 = a.parse().with_context(|| format!("bad line number `{a}`"))?;
    let b: u32 = b.parse().with_context(|| format!("bad line number `{b}`"))?;
    if a == 0 || b < a {
        bail!("invalid line range {a}-{b}");
    }
    Ok((path.to_string(), a, b))
}

fn ago(ts: i64) -> String {
    let d = (now() - ts).max(0);
    match d {
        0..=59 => "just now".into(),
        60..=3599 => format!("{}m ago", d / 60),
        3600..=86399 => format!("{}h ago", d / 3600),
        _ => format!("{}d ago", d / 86400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewer_is_the_default_and_accepts_a_folder_and_options() {
        let cli = Cli::try_parse_from(["revu"]).unwrap();
        assert!(cli.cmd.is_none());
        assert!(cli.folder.is_none());
        assert_eq!(cli.dir, PathBuf::from("."));
        let cli = Cli::try_parse_from([
            "revu",
            "/tmp/repository",
            "--base",
            "parent",
            "--tour",
            "--split",
            "--theme",
            "dracula",
        ])
        .unwrap();
        assert!(cli.cmd.is_none());
        assert_eq!(cli.folder, Some(PathBuf::from("/tmp/repository")));
        assert_eq!(cli.base.as_deref(), Some("parent"));
        assert!(cli.open_tour && cli.split);
        assert_eq!(cli.theme.as_deref(), Some("dracula"));
        let cli = Cli::try_parse_from(["revu", "-C", "/tmp/repository", "--base", "main"]).unwrap();
        assert_eq!(cli.dir, PathBuf::from("/tmp/repository"));
        assert!(cli.cmd.is_none());
    }

    #[test]
    fn existing_agent_subcommands_are_still_recognized() {
        let cli = Cli::try_parse_from(["revu", "--base", "parent", "diff", "src/lib.rs"]).unwrap();
        assert!(
            matches!(cli.cmd, Some(Cmd::Diff { path: Some(path), .. }) if path == "src/lib.rs")
        );
        let cli = Cli::try_parse_from(["revu", "comments", "--json"]).unwrap();
        assert!(matches!(cli.cmd, Some(Cmd::Comment(_))));
        let cli = Cli::try_parse_from(["revu", "tour", "prompt"]).unwrap();
        assert!(matches!(cli.cmd, Some(Cmd::Tour { cmd: TourCmd::Prompt { name } }) if name.name == "overview"));
        let cli = Cli::try_parse_from(["revu", "tour", "import", "--name", "security", "t.json"]).unwrap();
        assert!(matches!(cli.cmd, Some(Cmd::Tour { cmd: TourCmd::Import { name, .. } }) if name.name == "security"));
        assert!(Cli::try_parse_from(["revu", "folder", "-C", "other"]).is_err());
    }
}
