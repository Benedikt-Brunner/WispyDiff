//! Read-only checkouts of the other repositories the reviewer let the assistant read.
//!
//! One bare clone per repository and one checkout per entry (repository, ref and paths), shared
//! by every reviewed repository it's allowed for, under the data dir:
//!
//! - `repos/<repo>.git`: depth-1, blobless; only the blobs of the checked-out paths are fetched.
//! - `trees/<entry>/<commit>/`: the checkout. A new commit is checked out next to the old one and
//!   becomes current when complete, so nobody ever reads a half-written tree; old ones are
//!   deleted once no assistant turn uses them ([`ContextRepos::lease`]).
//! - `state/<entry>.json`: which commit is current and when the ref was last checked.
//!
//! Fetches run on their own threads ([`ContextRepos::start`]): nothing waits for them unless it
//! asks to ([`ContextRepos::wait`]).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::drafts::{new_id, now};
use crate::error::{Error, Result};
use crate::git::Git;
use crate::context_entry::{is_commit, ContextEntry, Source};

/// A branch is checked for new commits at most this often.
pub const REFRESH_AFTER: Duration = Duration::from_secs(3600);

/// Where GitHub repositories are cloned from (tests point it at local repositories).
pub const GITHUB_BASE: &str = "https://github.com";

/// The checkouts; cheap to clone (shared).
#[derive(Clone)]
pub struct ContextRepos(Arc<Shared>);

struct Shared {
    root: PathBuf,
    github_token: Option<String>,
    github_base: String,
    /// Fetches running, by entry key.
    running: Mutex<HashMap<String, Arc<Job>>>,
    /// Why the last fetch of an entry failed, until one succeeds.
    errors: Mutex<HashMap<String, String>>,
    /// Held while writing a repository (setup, fetches, checkouts, deleting).
    repo_locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    /// Checkouts assistant turns are using, and by how many.
    leases: Mutex<HashMap<PathBuf, usize>>,
}

/// A running fetch.
pub struct Job {
    done: Mutex<bool>,
    finished: Condvar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RefKind {
    Branch,
    Tag,
    Commit,
    /// The repository's default branch (no `ref`).
    Default,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    url: String,
    git_ref: Option<String>,
    kind: RefKind,
    commit: String,
    /// When the ref was last checked (Unix seconds).
    checked_at: i64,
}

/// How far an entry's checkout is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ContextState {
    /// Checked out at `commit` in `path` (perhaps being refreshed meanwhile).
    Ready { commit: String, path: PathBuf },
    /// The first fetch is running.
    Fetching,
    /// Never fetched (and not being fetched).
    Missing,
    /// The last fetch failed and there's no checkout.
    Failed { error: String },
}

/// An entry and how far its checkout is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextStatus {
    pub entry: ContextEntry,
    pub state: ContextState,
}

impl ContextStatus {
    /// The commit and path, when it's checked out.
    pub fn ready(&self) -> Option<(&str, &Path)> {
        match &self.state {
            ContextState::Ready { commit, path } => Some((commit, path)),
            _ => None,
        }
    }
}

/// Keeps a checkout from being deleted while held (see [`ContextRepos::lease`]).
pub struct Lease {
    shared: Arc<Shared>,
    path: PathBuf,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut leases = lock(&self.shared.leases);
        if let Some(count) = leases.get_mut(&self.path) {
            *count -= 1;
            if *count == 0 {
                leases.remove(&self.path);
            }
        }
    }
}

impl ContextRepos {
    /// Checkouts under `root`; GitHub repositories come from `github_base` (normally
    /// [`GITHUB_BASE`]) with `github_token`.
    pub fn new(root: impl Into<PathBuf>, github_token: Option<String>, github_base: impl Into<String>) -> Self {
        ContextRepos(Arc::new(Shared {
            root: root.into(),
            github_token,
            github_base: github_base.into().trim_end_matches('/').to_string(),
            running: Mutex::default(),
            errors: Mutex::default(),
            repo_locks: Mutex::default(),
            leases: Mutex::default(),
        }))
    }

    /// The URL `source` is fetched from.
    pub fn url(&self, source: &Source) -> String {
        match source {
            Source::GitHub { owner, repo } => format!("{}/{owner}/{repo}.git", self.0.github_base),
            Source::Url(url) => url.clone(),
        }
    }

    /// How far `entry`'s checkout is (no network).
    pub fn status(&self, entry: &ContextEntry) -> ContextStatus {
        let key = self.key(entry);
        let state = match self.state(&key).map(|s| (self.tree(&key, &s.commit), s.commit)) {
            Some((path, commit)) if path.is_dir() => ContextState::Ready { commit, path },
            _ if lock(&self.0.running).contains_key(&key) => ContextState::Fetching,
            _ => match lock(&self.0.errors).get(&key) {
                Some(error) => ContextState::Failed { error: error.clone() },
                None => ContextState::Missing,
            },
        };
        ContextStatus { entry: entry.clone(), state }
    }

    /// Fetches `entry` in the background unless it's checked out and was checked within
    /// `max_age` (a tag or commit: ever). A fetch already running is joined.
    pub fn start(&self, entry: &ContextEntry, max_age: Duration) -> Arc<Job> {
        let key = self.key(entry);
        let mut running = lock(&self.0.running);
        if let Some(job) = running.get(&key) {
            return job.clone();
        }
        let job = Arc::new(Job { done: Mutex::new(false), finished: Condvar::new() });
        running.insert(key.clone(), job.clone());
        drop(running);
        let (this, entry, started) = (self.clone(), entry.clone(), job.clone());
        std::thread::spawn(move || {
            if let Err(e) = this.ensure(&entry, max_age) {
                eprintln!("context {}: {e}", entry.name);
            }
            lock(&this.0.running).remove(&key);
            *lock(&started.done) = true;
            started.finished.notify_all();
        });
        job
    }

    /// Waits up to `timeout` for `entry` to be checked out (starting its fetch if needed), or
    /// until `cancelled` says to stop; returns how far it got.
    pub fn wait(&self, entry: &ContextEntry, timeout: Duration, cancelled: &dyn Fn() -> bool) -> ContextStatus {
        let status = self.status(entry);
        if status.ready().is_some() {
            return status;
        }
        let job = self.start(entry, REFRESH_AFTER);
        let deadline = Instant::now() + timeout;
        let mut done = lock(&job.done);
        while !*done && !cancelled() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            done = job.finished.wait_timeout(done, left.min(Duration::from_millis(250))).unwrap_or_else(|p| p.into_inner()).0;
        }
        drop(done);
        self.status(entry)
    }

    /// Keeps the checkout at `path` from being deleted until the lease is dropped (an assistant
    /// turn reads it).
    pub fn lease(&self, path: &Path) -> Lease {
        *lock(&self.0.leases).entry(path.to_path_buf()).or_default() += 1;
        Lease { shared: self.0.clone(), path: path.to_path_buf() }
    }

    /// Fetches and checks out `entry` now unless it's checked out and was checked within
    /// `max_age`. Blocking.
    pub fn ensure(&self, entry: &ContextEntry, max_age: Duration) -> Result<()> {
        let key = self.key(entry);
        let result = self.update(entry, &key, max_age);
        match &result {
            Ok(()) => drop(lock(&self.0.errors).remove(&key)),
            Err(e) => drop(lock(&self.0.errors).insert(key, short_error(e))),
        }
        result
    }

    fn update(&self, entry: &ContextEntry, key: &str, max_age: Duration) -> Result<()> {
        let url = self.url(&entry.source);
        let repo_key = repo_key(&url);
        let repo_lock = self.repo_lock(&repo_key);
        let _writing = lock(&repo_lock);
        let state = self.state(key).filter(|s| self.tree(key, &s.commit).is_dir());
        if let Some(state) = &state {
            let fresh = matches!(state.kind, RefKind::Tag | RefKind::Commit) || now() - state.checked_at < max_age.as_secs() as i64;
            if fresh {
                return Ok(());
            }
        }
        let git = self.repo(&repo_key, &url)?;
        let local = format!("refs/wispy/context/{key}");
        let (kind, source, tip) = match entry.git_ref.as_deref() {
            Some(sha) if is_commit(sha) => (RefKind::Commit, sha.to_string(), None),
            None => {
                let listing = git.run_string(&["ls-remote", "origin", "HEAD"])?;
                let tip = listing.lines().find_map(|l| l.split_once('\t').filter(|(_, r)| *r == "HEAD").map(|(s, _)| s.to_string()));
                (RefKind::Default, "HEAD".to_string(), tip)
            }
            Some(name) => {
                let (kind, full, tip) = remote_ref(&git, name, &entry.source.label())?;
                (kind, full, Some(tip))
            }
        };
        // Unchanged: no fetch.
        if let Some(state) = state.as_ref().filter(|s| tip.as_deref() == Some(s.commit.as_str())) {
            self.write_state(key, &State { checked_at: now(), kind, ..state.clone() })?;
            self.remove_old_trees(key, Some(&state.commit));
            return Ok(());
        }
        git.run(&[
            "-c", "uploadpack.allowAnySHA1InWant=true",
            "-c", "http.lowSpeedLimit=1000",
            "-c", "http.lowSpeedTime=60",
            "fetch", "--quiet", "--no-tags", "--no-write-fetch-head", "--depth", "1", "--filter=blob:none",
            "origin", &format!("+{source}:{local}"),
        ])?;
        let commit = git.run_string(&["rev-parse", &format!("{local}^{{commit}}")])?;
        let tree = self.tree(key, &commit);
        if !tree.is_dir() {
            self.check_out(&git, key, &commit, &entry.paths)?;
        }
        self.write_state(key, &State { url, git_ref: entry.git_ref.clone(), kind, commit: commit.clone(), checked_at: now() })?;
        self.remove_old_trees(key, Some(&commit));
        Ok(())
    }

    /// The bare clone of `url`, created if needed.
    fn repo(&self, repo_key: &str, url: &str) -> Result<Git> {
        let dir = self.0.root.join("repos").join(format!("{repo_key}.git"));
        let git = Git::new(&dir, self.0.github_token.clone());
        if !dir.join("HEAD").exists() {
            std::fs::create_dir_all(&dir)?;
            git.run(&["init", "--bare", "--quiet"])?;
            git.run(&["config", "core.repositoryformatversion", "1"])?;
            git.run(&["config", "extensions.partialclone", "origin"])?;
            git.run(&["config", "remote.origin.promisor", "true"])?;
            git.run(&["config", "remote.origin.partialclonefilter", "blob:none"])?;
            git.run(&["config", "gc.auto", "0"])?;
        }
        let (_, current) = git.run_status(&["config", "--get", "remote.origin.url"])?;
        if String::from_utf8_lossy(&current).trim() != url {
            git.run(&["config", "remote.origin.url", url])?;
        }
        Ok(git)
    }

    /// Checks `commit` (only `paths`, if any) out into its tree dir: downloads the missing blobs
    /// in one batch, writes into a temporary dir and renames it into place when complete.
    fn check_out(&self, git: &Git, key: &str, commit: &str, paths: &[String]) -> Result<()> {
        let listing = git.run_string(&["rev-list", "--objects", "--missing=print", "--no-walk", commit])?;
        let mut missing: Vec<String> = listing.lines().filter_map(|l| l.strip_prefix('?')).map(str::to_string).collect();
        if !paths.is_empty() && !missing.is_empty() {
            let mut args = vec!["ls-tree", "-r", "-z", "--object-only", commit, "--"];
            args.extend(paths.iter().map(String::as_str));
            let wanted: std::collections::HashSet<String> =
                git.run(&args)?.split(|b| *b == 0).map(|oid| String::from_utf8_lossy(oid).into_owned()).collect();
            missing.retain(|oid| wanted.contains(oid));
        }
        if !missing.is_empty() {
            let mut input = missing.join("\n");
            input.push('\n');
            git.run_with_stdin(
                &[
                    "-c", "fetch.negotiationAlgorithm=noop",
                    "-c", "uploadpack.allowAnySHA1InWant=true",
                    "fetch", "--quiet", "origin", "--no-tags", "--no-write-fetch-head", "--recurse-submodules=no",
                    "--filter=blob:none", "--stdin",
                ],
                input.as_bytes(),
            )?;
        }
        let parent = self.0.root.join("trees").join(key);
        std::fs::create_dir_all(&parent)?;
        let id = new_id();
        let scratch = parent.join(format!(".tmp-{id}"));
        let index = parent.join(format!(".index-{id}"));
        std::fs::create_dir_all(&scratch)?;
        let pathspecs: Vec<String> = match paths.is_empty() {
            true => vec![":(top)".into()],
            false => paths.iter().map(|p| format!(":(top,literal){p}")).collect(),
        };
        let work_tree = scratch.to_string_lossy().into_owned();
        let mut args = vec!["--work-tree", &work_tree, "checkout", "--quiet", commit, "--"];
        args.extend(pathspecs.iter().map(String::as_str));
        let checked_out = git.run_in(&scratch, &args, &[("GIT_INDEX_FILE", index.as_os_str())]);
        let _ = std::fs::remove_file(&index);
        if let Err(e) = checked_out {
            let _ = std::fs::remove_dir_all(&scratch);
            return Err(match e {
                Error::Git { stderr, .. } if stderr.contains("did not match") => {
                    Error::Git { command: "checkout".into(), stderr: format!("`paths` names something the repository doesn't have: {stderr}") }
                }
                other => other,
            });
        }
        std::fs::rename(&scratch, self.tree(key, commit))?;
        Ok(())
    }

    /// Deletes an entry's checkouts other than `keep`, unless a turn uses them.
    fn remove_old_trees(&self, key: &str, keep: Option<&str>) {
        let parent = self.0.root.join("trees").join(key);
        let Ok(dirs) = std::fs::read_dir(&parent) else { return };
        let leases = lock(&self.0.leases);
        for dir in dirs.flatten() {
            let name = dir.file_name().to_string_lossy().into_owned();
            if Some(name.as_str()) == keep || leases.contains_key(&dir.path()) {
                continue;
            }
            let _ = std::fs::remove_dir_all(dir.path());
        }
    }

    /// Deletes the checkouts (and clones) of every entry but `keep`'s, except what's being
    /// fetched or read. Returns how many checkouts were deleted.
    pub fn retain(&self, keep: &[ContextEntry]) -> Result<usize> {
        let keys: std::collections::HashSet<String> = keep.iter().map(|e| self.key(e)).collect();
        let repos: std::collections::HashSet<String> = keep.iter().map(|e| repo_key(&self.url(&e.source))).collect();
        let mut removed = 0;
        if let Ok(states) = std::fs::read_dir(self.0.root.join("state")) {
            for file in states.flatten() {
                let name = file.file_name().to_string_lossy().into_owned();
                let Some(key) = name.strip_suffix(".json") else { continue };
                if keys.contains(key) || lock(&self.0.running).contains_key(key) {
                    continue;
                }
                let Some(state) = self.state(key) else { continue };
                let repo_lock = self.repo_lock(&repo_key(&state.url));
                let _writing = lock(&repo_lock);
                self.remove_old_trees(key, None);
                let trees = self.0.root.join("trees").join(key);
                if std::fs::read_dir(&trees).map(|mut d| d.next().is_none()).unwrap_or(true) {
                    let _ = std::fs::remove_dir_all(&trees);
                    std::fs::remove_file(file.path())?;
                    removed += 1;
                }
            }
        }
        if let Ok(clones) = std::fs::read_dir(self.0.root.join("repos")) {
            for clone in clones.flatten() {
                let name = clone.file_name().to_string_lossy().into_owned();
                let Some(repo) = name.strip_suffix(".git") else { continue };
                let used = repos.contains(repo) || self.states().iter().any(|s| repo_key(&s.url) == repo);
                if !used {
                    let repo_lock = self.repo_lock(repo);
                    let _writing = lock(&repo_lock);
                    let _ = std::fs::remove_dir_all(clone.path());
                }
            }
        }
        Ok(removed)
    }

    /// The checkouts' entries are named by `url`, ref and paths: the same repository allowed for
    /// two reviewed repositories shares one checkout.
    fn key(&self, entry: &ContextEntry) -> String {
        let url = self.url(&entry.source);
        let identity = format!("{url}\n{}\n{}", entry.git_ref.as_deref().unwrap_or(""), entry.paths.join("\n"));
        let name = url.trim_end_matches('/').trim_end_matches(".git").rsplit('/').next().unwrap_or("repo").to_string();
        let readable = format!("{name}-{}", entry.git_ref.as_deref().unwrap_or("default"));
        format!("{}-{:012x}", slug(&readable), fnv(&identity) & 0xffff_ffff_ffff)
    }

    fn tree(&self, key: &str, commit: &str) -> PathBuf {
        self.0.root.join("trees").join(key).join(commit)
    }

    fn state(&self, key: &str) -> Option<State> {
        let bytes = std::fs::read(self.0.root.join("state").join(format!("{key}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }

    fn states(&self) -> Vec<State> {
        let Ok(files) = std::fs::read_dir(self.0.root.join("state")) else { return Vec::new() };
        files.flatten().filter_map(|f| serde_json::from_slice(&std::fs::read(f.path()).ok()?).ok()).collect()
    }

    fn write_state(&self, key: &str, state: &State) -> Result<()> {
        let dir = self.0.root.join("state");
        std::fs::create_dir_all(&dir)?;
        let scratch = dir.join(format!(".{key}.{}", new_id()));
        std::fs::write(&scratch, serde_json::to_vec_pretty(state).map_err(Error::codec)?)?;
        std::fs::rename(scratch, dir.join(format!("{key}.json")))?;
        Ok(())
    }

    fn repo_lock(&self, repo_key: &str) -> Arc<Mutex<()>> {
        lock(&self.0.repo_locks).entry(repo_key.to_string()).or_default().clone()
    }
}

/// The remote branch or tag `name`: its kind, full ref name and commit.
fn remote_ref(git: &Git, name: &str, label: &str) -> Result<(RefKind, String, String)> {
    let (branch, tag) = (format!("refs/heads/{name}"), format!("refs/tags/{name}"));
    let peeled = format!("{tag}^{{}}");
    let listing = git.run_string(&["ls-remote", "origin", &branch, &tag, &peeled])?;
    let sha = |full: &str| listing.lines().find_map(|l| l.split_once('\t').filter(|(_, r)| *r == full).map(|(s, _)| s.to_string()));
    if let Some(tip) = sha(&branch) {
        return Ok((RefKind::Branch, branch, tip));
    }
    if let Some(tip) = sha(&peeled).or_else(|| sha(&tag)) {
        return Ok((RefKind::Tag, tag, tip));
    }
    Err(Error::Git { command: "ls-remote".into(), stderr: format!("{label} has no branch or tag `{name}`") })
}

/// A repository's clone dir name.
fn repo_key(url: &str) -> String {
    let trimmed = url.trim_end_matches('/').trim_end_matches(".git");
    let mut parts = trimmed.rsplit('/');
    let name = parts.next().unwrap_or("repo");
    let owner = parts.next().unwrap_or("");
    format!("{}-{:012x}", slug(&format!("{owner}-{name}")), fnv(url) & 0xffff_ffff_ffff)
}

fn slug(text: &str) -> String {
    let slug: String = text.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    slug.trim_matches(['-', '.']).chars().take(48).collect()
}

/// FNV-1a: stable across runs and builds (std's hasher isn't).
fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, b| (hash ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// The part of a git failure worth showing: its last line of stderr.
fn short_error(e: &Error) -> String {
    match e {
        Error::Git { stderr, .. } => {
            let line = stderr.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("git failed").trim();
            line.strip_prefix("fatal: ").unwrap_or(line).to_string()
        }
        other => other.to_string(),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}
