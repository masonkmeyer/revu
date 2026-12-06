//! `revu-core`: everything about reviewing a branch except drawing it.
//!
//! Both the `revu` CLI (for agents) and the GPUI app (for you) are thin
//! frontends over this crate, so they can never disagree about the data.

pub mod comments;
pub mod diff;
pub mod git;
pub mod intraline;
pub mod provenance;
pub mod review;
pub mod search;
pub mod settings;
pub mod sourcecontrol;
pub mod syntax;
pub mod tree;
pub mod tour;
pub mod watch;

pub use comments::{Author, Comment, Kind, Location, Side, Status, Store};
pub use diff::{DiffLine, FileDiff, FileStatus, Funnel, Grow, Hunk, LineKind, SplitRow};
pub use git::{Range, Repo};
pub use provenance::{CommitInfo, LineSource, Origin, Provenance};
pub use review::{AgentComment, Explanation, Review};
pub use settings::{LayoutPref, Settings};
pub use sourcecontrol::{PullRequest, SourceControl};
pub use syntax::{Span as SyntaxSpan, Token};
pub use tour::{Tour, TourStop};
pub use watch::WorkTreeWatcher;
