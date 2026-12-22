use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use rusqlite::{params, Connection, OptionalExtension};

use crate::assistant::AgentMessage;
use crate::drafts::{Draft, DraftAction, DraftKind, DraftStatus};
use crate::error::{Error, Result};
use crate::github::ReviewThread;
use crate::highlight::Seg;
use crate::highlight_cache::{key_prefix, BlobStore, Lines};
use crate::images::Image;
use crate::model::DiffView;
use crate::pr_ref::PrRef;
use crate::progress::Checkpoint;
use crate::range::RangeSpec;
use crate::stack::StackSnapshot;

/// How long a connection waits for SQLite's own file locks before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Idle read connections kept open for reuse.
const IDLE_READERS: usize = 4;

/// Local SQLite store for stack snapshots and precomputed diff views.
///
/// Writes go through one connection; reads use their own connections (WAL lets them run
/// alongside a write), so opening a cached view never queues behind a background task
/// storing a multi-megabyte view or a batch of highlighted files.
pub struct Cache {
    writer: Mutex<Connection>,
    /// `None` for an in-memory cache, whose data only its one connection can see.
    readers: Option<Readers>,
}

struct Readers {
    path: PathBuf,
    idle: Mutex<Vec<Connection>>,
}

impl Cache {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let readers = Readers { path: path.to_path_buf(), idle: Mutex::new(Vec::new()) };
        Self::init(Connection::open(path)?, Some(readers))
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?, None)
    }

    fn init(conn: Connection, readers: Option<Readers>) -> Result<Self> {
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             DROP TABLE IF EXISTS pr_snapshots;
             CREATE TABLE IF NOT EXISTS stack_snapshots (
                 pr TEXT PRIMARY KEY,
                 data TEXT NOT NULL,
                 updated_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS highlighted_blobs (
                 key TEXT PRIMARY KEY,
                 data BLOB NOT NULL
             );
             CREATE TABLE IF NOT EXISTS drafts (
                 id TEXT PRIMARY KEY,
                 repo TEXT NOT NULL,
                 pr INTEGER NOT NULL,
                 data TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS drafts_by_pr ON drafts (repo, pr);
             CREATE TABLE IF NOT EXISTS threads (
                 repo TEXT NOT NULL,
                 pr INTEGER NOT NULL,
                 data TEXT NOT NULL,
                 fetched_at INTEGER NOT NULL DEFAULT (unixepoch()),
                 PRIMARY KEY (repo, pr)
             );
             CREATE TABLE IF NOT EXISTS viewed (
                 repo TEXT NOT NULL,
                 key TEXT NOT NULL,
                 created_at INTEGER NOT NULL DEFAULT (unixepoch()),
                 PRIMARY KEY (repo, key)
             );
             CREATE TABLE IF NOT EXISTS checkpoints (
                 id TEXT PRIMARY KEY,
                 repo TEXT NOT NULL,
                 created_at INTEGER NOT NULL,
                 data TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS assistant_threads (
                 id TEXT PRIMARY KEY,
                 repo TEXT NOT NULL,
                 data TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS agent_messages (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 sender TEXT NOT NULL,
                 recipient TEXT NOT NULL,
                 delivered INTEGER NOT NULL DEFAULT 0,
                 data TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS messages_from ON agent_messages(sender);
             CREATE INDEX IF NOT EXISTS messages_to ON agent_messages(recipient);
             CREATE TABLE IF NOT EXISTS proposal_decisions (
                 seq INTEGER PRIMARY KEY AUTOINCREMENT,
                 recipient TEXT NOT NULL,
                 feedback TEXT NOT NULL
             );
             CREATE INDEX IF NOT EXISTS decisions_to ON proposal_decisions(recipient);
             CREATE TABLE IF NOT EXISTS agent_turns (
                 chain TEXT PRIMARY KEY,
                 turns INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS app_state (
                 key TEXT PRIMARY KEY,
                 data TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS repo_settings (
                 repo TEXT PRIMARY KEY,
                 data TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS images (
                 id TEXT PRIMARY KEY,
                 content_type TEXT NOT NULL,
                 data BLOB NOT NULL,
                 created_at INTEGER NOT NULL DEFAULT (unixepoch())
             );
             CREATE TABLE IF NOT EXISTS image_uploads (
                 id TEXT NOT NULL,
                 repo TEXT NOT NULL,
                 url TEXT NOT NULL,
                 PRIMARY KEY (id, repo)
             );
             CREATE TABLE IF NOT EXISTS blames (
                 repo TEXT NOT NULL,
                 commit_sha TEXT NOT NULL,
                 path TEXT NOT NULL,
                 data TEXT NOT NULL,
                 PRIMARY KEY (repo, commit_sha, path)
             );
             CREATE TABLE IF NOT EXISTS diff_views (
                 key TEXT PRIMARY KEY,
                 data BLOB NOT NULL,
                 created_at INTEGER NOT NULL DEFAULT (unixepoch())
             );",
        )?;
        // Files highlighted by an older highlighter are never read again. A range on the key
        // (rather than NOT LIKE) uses the primary key, so it costs nothing once they're gone.
        let prefix = key_prefix();
        let after_prefix = format!("{}{}", &prefix[..prefix.len() - 1], (b':' + 1) as char);
        conn.execute("DELETE FROM highlighted_blobs WHERE key < ?1 OR key >= ?2", params![prefix, after_prefix])?;
        Ok(Cache { writer: Mutex::new(conn), readers })
    }

    /// Stores the snapshot under every PR of the stack, so opening any of them is cached.
    /// Records `snapshot` as the stack each of its PRs was last seen in.
    pub fn put_stack(&self, snapshot: &StackSnapshot) -> Result<()> {
        let numbers: Vec<u64> = snapshot.stack.prs.iter().map(|p| p.number).collect();
        self.put_stack_for(snapshot, &numbers)
    }

    /// Records `snapshot` as the stack of its PRs `numbers` only (a PR can be in several
    /// stacks where PRs branch off; the others keep theirs).
    pub fn put_stack_for(&self, snapshot: &StackSnapshot, numbers: &[u64]) -> Result<()> {
        let data = serde_json::to_string(snapshot).map_err(Error::codec)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for index in (0..snapshot.len()).filter(|&i| numbers.contains(&snapshot.stack.prs[i].number)) {
            tx.execute(
                "INSERT INTO stack_snapshots (pr, data) VALUES (?1, ?2)
                 ON CONFLICT(pr) DO UPDATE SET data = excluded.data, updated_at = unixepoch()",
                params![snapshot.pr_ref(index).to_string(), data],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// The stack `pr` was last seen in, with `focus` pointing at `pr`.
    pub fn stack(&self, pr: &PrRef) -> Result<Option<StackSnapshot>> {
        let conn = self.reader()?;
        Self::read_stack(&conn, pr)
    }

    fn read_stack(conn: &Connection, pr: &PrRef) -> Result<Option<StackSnapshot>> {
        let data: Option<String> = conn
            .query_row("SELECT data FROM stack_snapshots WHERE pr = ?1", [pr.to_string()], |row| row.get(0))
            .optional()?;
        let Some(mut snapshot) = data.map(|d| serde_json::from_str::<StackSnapshot>(&d).map_err(Error::codec)).transpose()? else {
            return Ok(None);
        };
        match snapshot.stack.prs.iter().position(|p| p.number == pr.number) {
            Some(focus) => {
                snapshot.stack.focus = focus;
                Ok(Some(snapshot))
            }
            None => Ok(None),
        }
    }

    pub fn put_diff_view(&self, repo_slug: &str, spec: &RangeSpec, view: &DiffView) -> Result<()> {
        let data = rmp_serde::to_vec(view).map_err(Error::codec)?;
        self.conn().execute(
            "INSERT OR REPLACE INTO diff_views (key, data) VALUES (?1, ?2)",
            params![spec.cache_key(repo_slug), data],
        )?;
        Ok(())
    }

    pub fn diff_view(&self, repo_slug: &str, spec: &RangeSpec) -> Result<Option<DiffView>> {
        let data: Option<Vec<u8>> = self
            .reader()?
            .query_row("SELECT data FROM diff_views WHERE key = ?1", [spec.cache_key(repo_slug)], |row| row.get(0))
            .optional()?;
        data.map(|d| rmp_serde::from_slice(&d).map_err(Error::codec)).transpose()
    }

    pub fn has_diff_view(&self, repo_slug: &str, spec: &RangeSpec) -> Result<bool> {
        let found: Option<i64> = self
            .reader()?
            .query_row("SELECT 1 FROM diff_views WHERE key = ?1", [spec.cache_key(repo_slug)], |row| row.get(0))
            .optional()?;
        Ok(found.is_some())
    }

    pub fn put_draft(&self, draft: &Draft) -> Result<()> {
        Self::write_draft(&self.conn(), draft)
    }

    fn write_draft(conn: &Connection, draft: &Draft) -> Result<()> {
        let data = serde_json::to_string(draft).map_err(Error::codec)?;
        conn.execute(
            "INSERT OR REPLACE INTO drafts (id, repo, pr, data) VALUES (?1, ?2, ?3, ?4)",
            params![draft.id, draft.repo, draft.pr as i64, data],
        )?;
        Ok(())
    }

    fn duplicate(conn: &Connection, draft: &Draft) -> Result<Option<Draft>> {
        let mut stmt = conn.prepare("SELECT data FROM drafts WHERE repo = ?1 AND pr = ?2 AND id != ?3")?;
        let rows = stmt.query_map(params![draft.repo, draft.pr as i64, draft.id], |row| row.get::<_, String>(0))?;
        for row in rows {
            // As in drafts(), leave entries from newer builds alone.
            let Ok(existing) = serde_json::from_str::<Draft>(&row?) else { continue };
            if existing.status != DraftStatus::Posted && existing.same_comment(draft) {
                return Ok(Some(existing));
            }
        }
        Ok(None)
    }

    /// Reserve the writer before checking: two simultaneous submissions share one ID and owner.
    pub(crate) fn add_unique_draft(&self, draft: Draft, seen: Option<&ReviewThread>) -> Result<(Draft, bool)> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if let Some(thread) = seen {
            Self::check_resolution(&tx, &draft, Some(thread))?;
        }
        if let Some(existing) = Self::duplicate(&tx, &draft)? {
            return Ok((existing, false));
        }
        Self::write_draft(&tx, &draft)?;
        tx.commit()?;
        Ok((draft, true))
    }

    fn check_resolution(conn: &Connection, draft: &Draft, seen: Option<&ReviewThread>) -> Result<()> {
        let pr = PrRef::parse(&format!("{}#{}", draft.repo, draft.pr))?;
        if Self::read_stack(conn, &pr)?.is_none_or(|s| s.heads[s.stack.focus] != draft.commit) {
            return Err(Error::Assistant("review revision changed; reload before resolving".into()));
        }
        let threads = Self::read_threads(conn, &draft.repo, draft.pr)?.unwrap_or_default();
        let thread = threads.iter().find(|t| Some(&t.id) == draft.thread_id.as_ref())
            .ok_or_else(|| Error::Assistant("review thread no longer available".into()))?;
        if thread.resolved {
            return Err(Error::Assistant("thread already resolved".into()));
        }
        if seen.is_some_and(|old| old != thread) {
            return Err(Error::Assistant("review thread changed; call list_review_threads again".into()));
        }
        Ok(())
    }

    /// Read and change a single draft under the same writer lock, including ownership checks.
    /// A change returning None deletes it. A missing draft is never recreated.
    pub(crate) fn change_draft(&self, id: &str, action: DraftAction, change: impl FnOnce(Option<Draft>) -> Result<Option<Draft>>) -> Result<Option<Draft>> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let data: Option<String> = tx.query_row("SELECT data FROM drafts WHERE id = ?1", [id], |row| row.get(0)).optional()?;
        let current: Option<Draft> = data.map(|d| serde_json::from_str(&d).map_err(Error::codec)).transpose()?;
        if let Some(d) = current.as_ref().filter(|d| d.kind == DraftKind::Resolve && d.status == DraftStatus::Suggested && matches!(action, DraftAction::Update)) {
            Self::check_resolution(&tx, d, None)?;
            if Self::duplicate(&tx, d)?.is_some() {
                return Err(Error::Assistant("resolution already queued".into()));
            }
        }
        // Roll back the feedback too if the change fails its version or ownership check.
        if let Some((recipient, feedback)) = current.as_ref().and_then(|d| d.decision(action)) {
            tx.execute("INSERT INTO proposal_decisions (recipient, feedback) VALUES (?1, ?2)", params![recipient, feedback])?;
        }
        let changed = change(current)?;
        if let Some(draft) = &changed {
            if draft.auto_owner.is_some() && Self::duplicate(&tx, draft)?.is_some() {
                return Err(Error::Assistant("an identical comment already exists here".into()));
            }
            Self::write_draft(&tx, draft)?;
        } else {
            tx.execute("DELETE FROM drafts WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(changed)
    }

    pub fn delete_draft(&self, id: &str) -> Result<()> {
        self.change_draft(id, DraftAction::Delete, |_| Ok(None))?;
        Ok(())
    }

    pub fn draft(&self, id: &str) -> Result<Option<Draft>> {
        let data: Option<String> =
            self.reader()?.query_row("SELECT data FROM drafts WHERE id = ?1", [id], |row| row.get(0)).optional()?;
        data.map(|d| serde_json::from_str(&d).map_err(Error::codec)).transpose()
    }

    /// Drafts of the given PRs of `repo`, oldest first. A draft this build can't read (one a
    /// newer build saved in the same data dir, with a status it doesn't know) is left out and
    /// kept in the cache, so it can't take the inbox or the PR's other drafts down with it.
    pub fn drafts(&self, repo: &str, prs: &[u64]) -> Result<Vec<Draft>> {
        let conn = self.reader()?;
        let mut statement = conn.prepare("SELECT id, data FROM drafts WHERE repo = ?1 AND pr = ?2")?;
        let mut drafts = Vec::new();
        for pr in prs {
            let rows = statement.query_map(params![repo, *pr as i64], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
            for row in rows {
                let (id, data) = row?;
                match serde_json::from_str::<Draft>(&data) {
                    Ok(draft) => drafts.push(draft),
                    Err(err) => eprintln!("skipping draft {id} of {repo}#{pr}: {err}"),
                }
            }
        }
        drafts.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(drafts)
    }

    /// Whether any PR of `repo` in `prs` has something not yet posted.
    pub fn has_pending_drafts(&self, repo: &str, prs: &[u64]) -> Result<bool> {
        Ok(self.drafts(repo, prs)?.iter().any(Draft::is_pending))
    }

    pub fn put_image(&self, image: &Image) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO images (id, content_type, data) VALUES (?1, ?2, ?3)",
            params![image.id, image.content_type, image.data],
        )?;
        Ok(())
    }

    pub fn image(&self, id: &str) -> Result<Option<Image>> {
        let found = self
            .reader()?
            .query_row("SELECT content_type, data FROM images WHERE id = ?1", [id], |row| Ok((row.get(0)?, row.get(1)?)))
            .optional()?;
        Ok(found.map(|(content_type, data)| Image { id: id.to_string(), content_type, data }))
    }

    /// Where the image was uploaded for `repo` (GitHub's attachments belong to a repository).
    pub fn image_url(&self, id: &str, repo: &str) -> Result<Option<String>> {
        let url = self
            .reader()?
            .query_row("SELECT url FROM image_uploads WHERE id = ?1 AND repo = ?2", [id, repo], |row| row.get(0))
            .optional()?;
        Ok(url)
    }

    pub fn put_image_url(&self, id: &str, repo: &str, url: &str) -> Result<()> {
        self.conn().execute("INSERT OR REPLACE INTO image_uploads (id, repo, url) VALUES (?1, ?2, ?3)", [id, repo, url])?;
        Ok(())
    }

    pub fn put_threads(&self, repo: &str, pr: u64, threads: &[ReviewThread]) -> Result<()> {
        let data = serde_json::to_string(threads).map_err(Error::codec)?;
        self.conn().execute(
            "INSERT OR REPLACE INTO threads (repo, pr, data) VALUES (?1, ?2, ?3)",
            params![repo, pr as i64, data],
        )?;
        Ok(())
    }

    pub fn threads(&self, repo: &str, pr: u64) -> Result<Option<Vec<ReviewThread>>> {
        let conn = self.reader()?;
        Self::read_threads(&conn, repo, pr)
    }

    fn read_threads(conn: &Connection, repo: &str, pr: u64) -> Result<Option<Vec<ReviewThread>>> {
        let data: Option<String> = conn
            .query_row("SELECT data FROM threads WHERE repo = ?1 AND pr = ?2", params![repo, pr as i64], |row| row.get(0))
            .optional()?;
        data.map(|d| serde_json::from_str(&d).map_err(Error::codec)).transpose()
    }

    pub fn viewed_keys(&self, repo: &str) -> Result<Vec<String>> {
        let conn = self.reader()?;
        let mut statement = conn.prepare("SELECT key FROM viewed WHERE repo = ?1")?;
        let rows = statement.query_map([repo], |row| row.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn set_viewed(&self, repo: &str, key: &str, viewed: bool) -> Result<()> {
        if viewed {
            self.conn().execute("INSERT OR IGNORE INTO viewed (repo, key) VALUES (?1, ?2)", params![repo, key])?;
        } else {
            self.conn().execute("DELETE FROM viewed WHERE repo = ?1 AND key = ?2", params![repo, key])?;
        }
        Ok(())
    }

    pub fn put_checkpoint(&self, checkpoint: &Checkpoint) -> Result<()> {
        let data = serde_json::to_string(checkpoint).map_err(Error::codec)?;
        self.conn().execute(
            "INSERT OR REPLACE INTO checkpoints (id, repo, created_at, data) VALUES (?1, ?2, ?3, ?4)",
            params![checkpoint.id, checkpoint.repo, checkpoint.created_at, data],
        )?;
        Ok(())
    }

    /// All checkpoints of a repo, newest first.
    pub fn checkpoints(&self, repo: &str) -> Result<Vec<Checkpoint>> {
        let conn = self.reader()?;
        let mut statement = conn.prepare("SELECT data FROM checkpoints WHERE repo = ?1 ORDER BY created_at DESC, id DESC")?;
        let rows = statement.query_map([repo], |row| row.get::<_, String>(0))?;
        let mut checkpoints = Vec::new();
        for data in rows {
            checkpoints.push(serde_json::from_str(&data?).map_err(Error::codec)?);
        }
        Ok(checkpoints)
    }

    pub(crate) fn enqueue(&self, message: &AgentMessage) -> Result<()> {
        Self::insert_mail(&self.conn(), message)
    }

    fn insert_mail(conn: &rusqlite::Connection, message: &AgentMessage) -> Result<()> {
        let data = serde_json::to_string(message).map_err(Error::codec)?;
        conn.execute(
            "INSERT INTO agent_messages (sender, recipient, data) SELECT ?1, ?2, ?3
             WHERE NOT ?4 OR NOT EXISTS (SELECT 1 FROM agent_messages WHERE sender = ?1 AND recipient = ?2)",
            params![message.sender, message.recipient, data, message.sender.starts_with("revision:") || message.sender.starts_with("github:")],
        )?;
        Ok(())
    }

    pub(crate) fn pending_messages(&self, id: &str) -> Result<(i64, Vec<AgentMessage>)> {
        let conn = self.reader()?;
        let mut stmt = conn.prepare("SELECT seq, data FROM agent_messages WHERE recipient = ?1 AND delivered = 0 ORDER BY seq")?;
        let mut rows = stmt.query([id])?;
        let mut through = 0;
        let mut messages = Vec::new();
        while let Some(row) = rows.next()? {
            through = row.get(0)?;
            messages.push(serde_json::from_str(&row.get::<_, String>(1)?).map_err(Error::codec)?);
        }
        Ok((through, messages))
    }

    /// Count branches of the same conversation together, even if two recipients wake at once.
    pub(crate) fn reserve_followup(&self, chains: &[String]) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for chain in chains {
            if tx.execute("INSERT INTO agent_turns (chain, turns) VALUES (?1, 1)
                ON CONFLICT(chain) DO UPDATE SET turns = turns + 1 WHERE turns < 5", [chain])? == 0 {
                return Ok(false);
            }
        }
        tx.commit()?;
        Ok(true)
    }

    pub(crate) fn load_mail(&self, thread: &mut crate::assistant::Thread) -> Result<()> {
        let conn = self.reader()?;
        let mut stmt = conn.prepare("SELECT seq, delivered, data FROM agent_messages WHERE sender = ?1 OR recipient = ?1 ORDER BY seq")?;
        let mut rows = stmt.query([&thread.id])?;
        thread.agent_messages.clear();
        thread.pending_mail = 0;
        while let Some(row) = rows.next()? {
            let mut message: AgentMessage = serde_json::from_str(&row.get::<_, String>(2)?).map_err(Error::codec)?;
            message.seq = row.get(0)?;
            if message.recipient == thread.id && !row.get::<_, bool>(1)? { thread.pending_mail = row.get(0)?; }
            thread.agent_messages.push(message);
        }
        Ok(())
    }

    pub fn put_assistant_thread(&self, thread: &crate::assistant::Thread) -> Result<()> {
        self.save_turn(thread, 0, 0, &[])
    }

    pub(crate) fn archive_walkthrough(&self, threads: &[crate::assistant::Thread]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        for t in threads {
            let data = serde_json::to_string(t).map_err(Error::codec)?;
            tx.execute("UPDATE assistant_threads SET data = ?2 WHERE id = ?1", params![t.id, data])?;
            for id in std::iter::once(&t.id).chain(&t.block_ids) {
                tx.execute("UPDATE agent_messages SET delivered = 1 WHERE recipient = ?1 OR sender = ?1", [id])?;
                tx.execute("DELETE FROM proposal_decisions WHERE recipient = ?1", [id])?;
            }
        }
        // A turn interrupted before its transcript was saved may still have written proposals.
        if let Some(first) = threads.first() {
            let archived: std::collections::HashSet<_> = threads.iter().map(|t| &t.id).collect();
            let mut stmt = tx.prepare("SELECT data FROM drafts WHERE repo = ?1")?;
            let rows = stmt.query_map([&first.repo], |r| r.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            for data in rows {
                let mut draft: Draft = serde_json::from_str(&data).map_err(Error::codec)?;
                if draft.status == DraftStatus::Suggested && draft.auto_owner.as_ref().is_some_and(|id| archived.contains(id)) {
                    tx.execute("DELETE FROM drafts WHERE id = ?1", [&draft.id])?;
                } else if draft.change.as_ref().is_some_and(|c| archived.contains(&c.author)) {
                    draft.change = None;
                    Self::write_draft(&tx, &draft)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub(crate) fn advance_walkthroughs(&self, threads: &[crate::assistant::Thread], notices: &[AgentMessage]) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        for thread in threads {
            let data = serde_json::to_string(thread).map_err(Error::codec)?;
            tx.execute("UPDATE assistant_threads SET data = ?2 WHERE id = ?1", params![thread.id, data])?;
            for id in std::iter::once(&thread.id).chain(&thread.block_ids) {
                tx.execute("DELETE FROM agent_messages WHERE recipient = ?1 AND (sender LIKE 'revision:%' OR (sender LIKE 'loaded:%' AND delivered = 0))", [id])?;
            }
        }
        for notice in notices { Self::insert_mail(&tx, notice)?; }
        tx.commit()?;
        Ok(())
    }

    /// Kept separate from the mailbox: a reviewer decision never schedules a turn.
    pub(crate) fn pending_decisions(&self, id: &str) -> Result<(i64, String)> {
        let conn = self.reader()?;
        let mut stmt = conn.prepare("SELECT seq, feedback FROM proposal_decisions WHERE recipient = ?1 ORDER BY seq")?;
        let mut rows = stmt.query([id])?;
        let mut through = 0;
        let mut feedback = String::new();
        while let Some(row) = rows.next()? {
            through = row.get(0)?;
            feedback.push_str(&row.get::<_, String>(1)?);
            feedback.push('\n');
        }
        Ok((through, feedback))
    }

    /// Acknowledge only the batch this turn saw, atomically with its answer.
    pub(crate) fn save_turn(&self, thread: &crate::assistant::Thread, through: i64, decisions_through: i64, notices: &[AgentMessage]) -> Result<()> {
        let data = serde_json::to_string(thread).map_err(Error::codec)?;
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO assistant_threads (id, repo, data) VALUES (?1, ?2, ?3)",
            params![thread.id, thread.repo, data],
        )?;
        if through > 0 {
            tx.execute("UPDATE agent_messages SET delivered = 1 WHERE recipient = ?1 AND seq <= ?2", params![thread.id, through])?;
        }
        if decisions_through > 0 {
            tx.execute("DELETE FROM proposal_decisions WHERE recipient = ?1 AND seq <= ?2", params![thread.id, decisions_through])?;
        }
        for notice in notices { Self::insert_mail(&tx, notice)?; }
        tx.commit()?;
        Ok(())
    }

    pub fn assistant_thread(&self, id: &str) -> Result<Option<crate::assistant::Thread>> {
        let data: Option<String> =
            self.reader()?.query_row("SELECT data FROM assistant_threads WHERE id = ?1", [id], |row| row.get(0)).optional()?;
        data.map(|d| serde_json::from_str(&d).map_err(Error::codec)).transpose()
    }

    /// A repo's assistant threads, oldest first.
    pub fn assistant_threads(&self, repo: &str) -> Result<Vec<crate::assistant::Thread>> {
        let conn = self.reader()?;
        let mut statement = conn.prepare("SELECT data FROM assistant_threads WHERE repo = ?1")?;
        let rows = statement.query_map([repo], |row| row.get::<_, String>(0))?;
        let mut threads: Vec<crate::assistant::Thread> = Vec::new();
        for data in rows {
            threads.push(serde_json::from_str(&data?).map_err(Error::codec)?);
        }
        threads.sort_by(|a, b| (a.created_at, &a.id).cmp(&(b.created_at, &b.id)));
        Ok(threads)
    }

    pub fn delete_assistant_thread(&self, id: &str) -> Result<()> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM assistant_threads WHERE id = ?1", [id])?;
        tx.execute("DELETE FROM agent_messages WHERE sender = ?1 OR recipient = ?1", [id])?;
        tx.execute("DELETE FROM proposal_decisions WHERE recipient = ?1", [id])?;
        tx.commit()?;
        Ok(())
    }

    /// A small app-wide JSON value (e.g. the last inbox), `None` if never stored.
    pub fn app_value(&self, key: &str) -> Result<Option<serde_json::Value>> {
        let data: Option<String> =
            self.reader()?.query_row("SELECT data FROM app_state WHERE key = ?1", [key], |row| row.get(0)).optional()?;
        data.map(|d| serde_json::from_str(&d).map_err(Error::codec)).transpose()
    }

    pub fn put_app_value(&self, key: &str, value: &serde_json::Value) -> Result<()> {
        self.conn().execute("INSERT OR REPLACE INTO app_state (key, data) VALUES (?1, ?2)", params![key, value.to_string()])?;
        Ok(())
    }

    /// The blame of `path` at `commit`, if computed before (it never changes).
    pub fn blame(&self, repo: &str, commit: &str, path: &str) -> Result<Option<crate::blame::Blame>> {
        let data: Option<String> = self
            .reader()?
            .query_row("SELECT data FROM blames WHERE repo = ?1 AND commit_sha = ?2 AND path = ?3", params![repo, commit, path], |row| row.get(0))
            .optional()?;
        data.map(|d| serde_json::from_str(&d).map_err(Error::codec)).transpose()
    }

    pub fn put_blame(&self, repo: &str, commit: &str, path: &str, blame: &crate::blame::Blame) -> Result<()> {
        let data = serde_json::to_string(blame).map_err(Error::codec)?;
        self.conn().execute(
            "INSERT OR REPLACE INTO blames (repo, commit_sha, path, data) VALUES (?1, ?2, ?3, ?4)",
            params![repo, commit, path, data],
        )?;
        Ok(())
    }

    /// PRs (`owner/repo#N`) with a cached stack snapshot.
    pub fn cached_prs(&self) -> Result<Vec<String>> {
        let conn = self.reader()?;
        let mut statement = conn.prepare("SELECT pr FROM stack_snapshots")?;
        let rows = statement.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<std::result::Result<Vec<_>, _>>().map_err(Into::into)
    }

    /// Forgets a PR's cached stack, threads, and every diff view computed from `heads`.
    pub fn evict(&self, pr: &PrRef, heads: &[String]) -> Result<()> {
        let conn = self.conn();
        conn.execute("DELETE FROM stack_snapshots WHERE pr = ?1", [pr.to_string()])?;
        conn.execute("DELETE FROM threads WHERE repo = ?1 AND pr = ?2", params![pr.repo_slug(), pr.number as i64])?;
        for head in heads {
            conn.execute("DELETE FROM diff_views WHERE key LIKE ?1", [format!("%{head}%")])?;
        }
        Ok(())
    }

    /// Per-repo settings (a JSON value); `None` if never set.
    pub fn repo_settings(&self, repo_slug: &str) -> Result<Option<serde_json::Value>> {
        let data: Option<String> = self
            .reader()?
            .query_row("SELECT data FROM repo_settings WHERE repo = ?1", [repo_slug], |row| row.get(0))
            .optional()?;
        data.map(|d| serde_json::from_str(&d).map_err(Error::codec)).transpose()
    }

    pub fn put_repo_settings(&self, repo_slug: &str, settings: &serde_json::Value) -> Result<()> {
        self.conn().execute(
            "INSERT OR REPLACE INTO repo_settings (repo, data) VALUES (?1, ?2)",
            params![repo_slug, settings.to_string()],
        )?;
        Ok(())
    }

    fn conn(&self) -> MutexGuard<'_, Connection> {
        self.writer.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A connection for reading: an idle one, or a new one if all are in use.
    fn reader(&self) -> Result<Reader<'_>> {
        let Some(readers) = &self.readers else { return Ok(Reader::Writer(self.conn())) };
        let idle = readers.idle.lock().unwrap_or_else(|p| p.into_inner()).pop();
        let conn = match idle {
            Some(conn) => conn,
            None => {
                let conn = Connection::open(&readers.path)?;
                conn.busy_timeout(BUSY_TIMEOUT)?;
                conn.pragma_update(None, "query_only", true)?;
                conn
            }
        };
        Ok(Reader::Pooled(Some(conn), readers))
    }
}

enum Reader<'a> {
    Pooled(Option<Connection>, &'a Readers),
    Writer(MutexGuard<'a, Connection>),
}

impl std::ops::Deref for Reader<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        match self {
            Reader::Pooled(conn, _) => conn.as_ref().expect("only taken on drop"),
            Reader::Writer(conn) => conn,
        }
    }
}

impl Drop for Reader<'_> {
    fn drop(&mut self) {
        if let Reader::Pooled(conn, readers) = self {
            let mut idle = readers.idle.lock().unwrap_or_else(|p| p.into_inner());
            if idle.len() < IDLE_READERS {
                idle.extend(conn.take());
            }
        }
    }
}

impl BlobStore for Cache {
    fn get(&self, key: &str) -> Option<Vec<Vec<Seg>>> {
        let data: Vec<u8> = self
            .reader().ok()?
            .query_row("SELECT data FROM highlighted_blobs WHERE key = ?1", [key], |row| row.get(0))
            .optional()
            .ok()??;
        rmp_serde::from_slice(&data).ok()
    }

    fn put_many(&self, items: &[(String, Lines)]) {
        let encoded: Vec<(&String, Vec<u8>)> = items
            .iter()
            .filter_map(|(key, lines)| Some((key, rmp_serde::to_vec(lines.as_ref()).ok()?)))
            .collect();
        let mut conn = self.conn();
        let Ok(tx) = conn.transaction() else { return };
        for (key, data) in &encoded {
            let _ = tx.execute("INSERT OR IGNORE INTO highlighted_blobs (key, data) VALUES (?1, ?2)", params![key, data]);
        }
        let _ = tx.commit();
    }
}
