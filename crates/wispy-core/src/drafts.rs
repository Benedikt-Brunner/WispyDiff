//! Locally stored review comments and queued thread actions.

use serde::{Deserialize, Serialize};

use crate::github::Side;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftKind {
    /// On one line or a range of lines.
    Line,
    /// On a whole file.
    File,
    /// The PR-level review body (at most one per PR).
    Summary,
    /// A reply to an existing thread.
    Reply,
    /// Resolving an existing thread.
    Resolve,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DraftStatus {
    /// A local proposal, not a draft until the reviewer accepts it.
    Suggested,
    Draft,
    /// Sent, outcome unknown (network failed mid-request); reconciled before the next submit.
    Posting,
    Posted,
    /// GitHub rejected it; `error` says why. Stays local until fixed or deleted.
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DraftChange {
    pub id: String,
    pub author: String,
    pub reason: String,
    /// None means remove this draft.
    pub body: Option<String>,
}

/// Distinguish reviewer decisions from an agent revising its own suggestion.
pub(crate) enum DraftAction {
    Agent,
    Update,
    Delete,
    DecideChange { apply: bool },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    pub id: String,
    /// `owner/repo`.
    pub repo: String,
    pub pr: u64,
    pub kind: DraftKind,
    pub path: Option<String>,
    pub side: Option<Side>,
    /// Last line of the commented range, in the PR's own diff at `commit` (RIGHT) or `base` (LEFT).
    pub line: Option<u32>,
    /// First line of a multi-line range.
    pub start_line: Option<u32>,
    /// The PR head the anchor refers to (what was reviewed).
    pub commit: String,
    /// The start of the PR's diff when written (LEFT-side lines refer to it).
    pub base: String,
    pub body: String,
    /// For replies and resolves.
    pub thread_id: Option<String>,
    pub reply_to: Option<u64>,
    /// The user chose to post this (outdated) line comment as a file comment.
    #[serde(default)]
    pub as_file: bool,
    /// Written by the assistant (shown as such until posted).
    #[serde(default)]
    pub assistant: bool,
    /// Only an untouched automatic draft or pending suggestion grants its creator write access.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<DraftChange>,
    pub status: DraftStatus,
    pub error: Option<String>,
    /// Marker embedded in what was sent, to recognise it if the outcome was unknown.
    pub token: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl Draft {
    /// Recipient and feedback for a proposal closed by this action.
    pub(crate) fn decision(&self, action: DraftAction) -> Option<(&str, String)> {
        if self.status == DraftStatus::Suggested {
            let verb = match action {
                DraftAction::Update => "accepted",
                DraftAction::Delete => "dismissed",
                _ => return None,
            };
            return Some((self.auto_owner.as_deref()?, format!("Reviewer {verb} suggestion {}.", self.id)));
        }
        let change = self.change.as_ref()?;
        let verb = match action {
            DraftAction::DecideChange { apply: true } => "Reviewer applied",
            DraftAction::DecideChange { apply: false } => "Reviewer dismissed",
            _ => "Draft changed or removed, invalidating",
        };
        Some((&change.author, format!("{verb} proposed change {}.", change.id)))
    }

    pub fn is_pending(&self) -> bool {
        matches!(self.status, DraftStatus::Draft | DraftStatus::Posting | DraftStatus::Failed)
    }

    pub(crate) fn same_comment(&self, other: &Self) -> bool {
        if self.kind == DraftKind::Resolve {
            return self.repo == other.repo && self.pr == other.pr && self.kind == other.kind && self.thread_id == other.thread_id;
        }
        self.repo == other.repo && self.pr == other.pr && self.kind == other.kind && self.path == other.path
            && self.side == other.side && self.line == other.line && self.start_line == other.start_line
            && self.as_file == other.as_file && (self.line.is_none() || self.commit == other.commit) && self.body == other.body
    }
}

/// Fresh, practically unique ids without a UUID dependency.
pub fn new_id() -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or_default();
    format!("{nanos:x}{:04x}{:04x}", std::process::id() & 0xffff, COUNTER.fetch_add(1, Ordering::Relaxed) & 0xffff)
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or_default()
}
