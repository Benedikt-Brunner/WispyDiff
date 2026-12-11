//! `git blame` of one file at one commit: which commit last changed each line, grouped into
//! chunks of consecutive lines from the same commit.

use serde::{Deserialize, Serialize};

use crate::error::Result;
use crate::git::Git;

/// A commit lines are blamed on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlameCommit {
    pub sha: String,
    pub author: String,
    /// Author time, seconds since the epoch.
    pub time: i64,
    pub summary: String,
}

/// Lines `start..start + len` (1-based, of the blamed version) last changed in `commits[commit]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlameChunk {
    pub start: u32,
    pub len: u32,
    pub commit: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blame {
    pub commits: Vec<BlameCommit>,
    /// In line order, covering every line once.
    pub chunks: Vec<BlameChunk>,
}

impl Blame {
    /// The chunk holding `line` (1-based) and its commit.
    pub fn at(&self, line: u32) -> Option<(&BlameChunk, &BlameCommit)> {
        let i = self.chunks.partition_point(|c| c.start + c.len <= line);
        let chunk = self.chunks.get(i).filter(|c| c.start <= line)?;
        Some((chunk, &self.commits[chunk.commit as usize]))
    }
}

/// Blames `path` as it is at `commit`. The history's blobs must be downloaded first (see
/// [`crate::repo_store::RepoStore::hydrate_history`]), or git fetches them one by one.
pub fn blame(git: &Git, commit: &str, path: &str) -> Result<Blame> {
    let out = git.run(&["blame", "--porcelain", commit, "--", path])?;
    Ok(parse_porcelain(&out))
}

/// Parses `git blame --porcelain`: per line a `<sha> <orig> <final>[ <group size>]` header, the
/// commit's details the first time it appears, then the line's `\t<content>`.
pub fn parse_porcelain(out: &[u8]) -> Blame {
    let mut blame = Blame::default();
    let mut index: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    let mut current: Option<u32> = None;
    let mut expect_header = true;
    for line in out.split(|b| *b == b'\n') {
        if line.first() == Some(&b'\t') {
            expect_header = true;
            continue;
        }
        let text = String::from_utf8_lossy(line);
        if expect_header {
            let mut parts = text.split(' ');
            let (Some(sha), Some(_orig), Some(fin)) = (parts.next(), parts.next(), parts.next()) else { continue };
            let Ok(fin) = fin.parse::<u32>() else { continue };
            // Every line has a header (only a group's first one carries the group's size).
            let next = blame.commits.len() as u32;
            let commit = *index.entry(sha.to_string()).or_insert_with(|| {
                blame.commits.push(BlameCommit { sha: sha.to_string(), author: String::new(), time: 0, summary: String::new() });
                next
            });
            current = Some(commit);
            expect_header = false;
            match blame.chunks.last_mut() {
                Some(last) if last.commit == commit && last.start + last.len == fin => last.len += 1,
                _ => blame.chunks.push(BlameChunk { start: fin, len: 1, commit }),
            }
            continue;
        }
        let Some(commit) = current else { continue };
        let entry = &mut blame.commits[commit as usize];
        if let Some(author) = text.strip_prefix("author ") {
            entry.author = author.to_string();
        } else if let Some(time) = text.strip_prefix("author-time ") {
            entry.time = time.parse().unwrap_or(0);
        } else if let Some(summary) = text.strip_prefix("summary ") {
            entry.summary = summary.to_string();
        }
    }
    blame
}
