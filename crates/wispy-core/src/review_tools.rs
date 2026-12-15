//! The tools the assistant works on the review's drafts with, served to its CLI over MCP during
//! a turn: show a changed file's diff (in the range or any PR of the stack), list what a PR
//! changed, add a draft comment on head lines, list the drafts by ref, edit or delete one.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use serde_json::{json, Value};

use crate::assistant::{draft_label, draft_listing, draft_ref, ChangedFile, CommentAction, CommentOutcome, DraftRef};
use crate::drafts::{DraftKind, DraftStatus};
use crate::github::Side;
use crate::mcp::Tool;
use crate::model::DiffView;
use crate::service::{NewDraft, PrService};
use crate::stack::StackSnapshot;

/// One turn's tools on stack PRs `lo..=hi`. `refs` are the thread's draft refs; `on_outcome`
/// hears of every change as it happens.
pub(crate) struct ReviewTools<'a> {
    service: &'a PrService,
    snapshot: &'a StackSnapshot,
    range: (usize, usize),
    /// The checkout's path with a trailing slash (Codex sometimes names files by absolute path).
    checkout: String,
    view: OnceLock<Arc<DiffView>>,
    /// Single-PR views of the stack's PRs, as the agent asks about them.
    pr_views: Mutex<HashMap<usize, Arc<DiffView>>>,
    state: Mutex<(Vec<DraftRef>, Vec<CommentOutcome>)>,
    on_outcome: &'a (dyn Fn(&CommentOutcome) + Sync),
    /// The other repositories `.wispy.toml` names (`wait_for_context`).
    contexts: Option<Contexts<'a>>,
    /// The turn is over: a wait still running gives up.
    finished: std::sync::atomic::AtomicBool,
}

/// What `wait_for_context` works with.
pub(crate) struct Contexts<'a> {
    pub repos: crate::context_repos::ContextRepos,
    pub entries: Vec<crate::wispy_config::ContextEntry>,
    /// Hears when the assistant starts (`true`) and stops waiting for one.
    pub on_waiting: &'a (dyn Fn(&str, bool) + Sync),
    /// Checkouts it waited for, kept for the rest of the turn.
    pub leases: Mutex<Vec<crate::context_repos::Lease>>,
    /// Those that became available while it waited, by name, with their commit.
    pub waited: Mutex<Vec<(String, String)>>,
}

/// How long `wait_for_context` waits for a download.
const CONTEXT_WAIT: std::time::Duration = std::time::Duration::from_secs(300);

impl<'a> ReviewTools<'a> {
    pub(crate) fn new(
        service: &'a PrService,
        snapshot: &'a StackSnapshot,
        range: (usize, usize),
        checkout: &std::path::Path,
        refs: Vec<DraftRef>,
        on_outcome: &'a (dyn Fn(&CommentOutcome) + Sync),
    ) -> Self {
        let checkout = format!("{}/", checkout.to_string_lossy());
        ReviewTools {
            service,
            snapshot,
            range,
            checkout,
            view: OnceLock::new(),
            pr_views: Mutex::default(),
            state: Mutex::new((refs, Vec::new())),
            on_outcome,
            contexts: None,
            finished: Default::default(),
        }
    }

    /// Offers `wait_for_context` for these other repositories.
    pub(crate) fn with_contexts(mut self, contexts: Contexts<'a>) -> Self {
        self.contexts = (!contexts.entries.is_empty()).then_some(contexts);
        self
    }

    /// The turn is over (a `wait_for_context` still waiting returns).
    pub(crate) fn finish_turn(&self) {
        self.finished.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// The other repositories that became available while the assistant waited for them.
    pub(crate) fn waited(&self) -> Vec<(String, String)> {
        self.contexts.as_ref().map(|c| c.waited.lock().unwrap_or_else(|p| p.into_inner()).clone()).unwrap_or_default()
    }

    /// The thread's refs and what the turn did.
    pub(crate) fn finish(self) -> (Vec<DraftRef>, Vec<CommentOutcome>) {
        self.state.into_inner().unwrap_or_else(|p| p.into_inner())
    }

    /// Waits until another repository is checked out, and says where.
    fn wait_for_context(&self, args: &Value) -> Result<String, String> {
        let contexts = self.contexts.as_ref().ok_or("no other repositories are configured")?;
        let name = string(args, "name")?;
        let entry = contexts.entries.iter().find(|e| e.name == name).ok_or_else(|| {
            let names: Vec<&str> = contexts.entries.iter().map(|e| e.name.as_str()).collect();
            format!("there's no repository `{name}` (there are: {})", names.join(", "))
        })?;
        let waits = contexts.repos.status(entry).ready().is_none();
        if waits {
            (contexts.on_waiting)(&name, true);
        }
        let cancelled = || self.finished.load(std::sync::atomic::Ordering::SeqCst);
        let status = contexts.repos.wait(entry, CONTEXT_WAIT, &cancelled);
        if waits {
            (contexts.on_waiting)(&name, false);
        }
        use crate::context_repos::ContextState;
        match &status.state {
            ContextState::Ready { commit, path } => {
                contexts.leases.lock().unwrap_or_else(|p| p.into_inner()).push(contexts.repos.lease(path));
                let mut waited = contexts.waited.lock().unwrap_or_else(|p| p.into_inner());
                if !waited.iter().any(|(n, _)| *n == name) {
                    waited.push((name.clone(), commit.clone()));
                }
                Ok(format!(
                    "`{name}` ({} at commit {}) is checked out read-only in `{}`.",
                    entry.label(),
                    &commit[..commit.len().min(12)],
                    path.display()
                ))
            }
            ContextState::Failed { error } => Err(format!("`{name}` couldn't be downloaded ({error}); go on without it")),
            ContextState::Fetching | ContextState::Missing => {
                Err(format!("`{name}` is still downloading after {} minutes; go on without it", CONTEXT_WAIT.as_secs() / 60))
            }
        }
    }

    /// A file's diff across the range, or in one PR of the stack (`pr`).
    fn diff(&self, args: &Value) -> Result<String, String> {
        let path = self.relative(string(args, "path")?);
        let (lo, hi) = self.range;
        let pr = args["pr"].as_u64();
        let index = pr.map(|number| self.pr_index(number)).transpose()?;
        let (from, to, view) = match index {
            None => (lo, hi, self.view()?),
            Some(i) if (lo..=hi).contains(&i) => (i, i, self.view()?),
            Some(i) => (i, i, self.pr_view(i)?),
        };
        let file = view.summary.files.iter().find(|f| f.path == path || f.old_path.as_deref() == Some(&path));
        let file = file.ok_or_else(|| match pr {
            Some(number) if index.is_some_and(|i| !(lo..=hi).contains(&i)) => format!("#{number} doesn't change {path}"),
            _ => format!("{path} isn't changed in this range"),
        })?;
        // Every name the file has in the view, so renames show as such in any one PR too.
        let mut paths: Vec<&str> = vec![&file.path];
        paths.extend(file.old_path.as_deref());
        paths.extend(file.pr_paths.iter().map(|(_, p)| p.as_str()));
        paths.dedup();
        let diff = self.service.file_diff(self.snapshot, from, to, &paths).map_err(|e| e.to_string())?;
        match pr {
            Some(number) if diff.is_empty() => Err(format!("#{number} doesn't change {path}")),
            _ => Ok(diff),
        }
    }

    /// The files one PR of the stack changed, as the first prompt lists the range's.
    fn pr_files(&self, args: &Value) -> Result<String, String> {
        let number = args["pr"].as_u64().ok_or("`pr` is missing")?;
        let index = self.pr_index(number)?;
        let view = self.pr_view(index)?;
        let pr = &self.snapshot.stack.prs[index];
        let (lo, hi) = self.range;
        let place = match index {
            i if i < lo => "below the PRs in view; its changes are in the checkout",
            i if i > hi => "above the PRs in view; its changes aren't in the checkout",
            _ => "in view",
        };
        let mut text = format!("#{number} {} ({place}) changes:\n", pr.title);
        if view.summary.files.is_empty() {
            text.push_str("(no files)\n");
        }
        for file in &view.summary.files {
            text.push_str(&ChangedFile::new(file, Vec::new()).line());
        }
        Ok(text)
    }

    fn pr_index(&self, number: u64) -> Result<usize, String> {
        let index = self.snapshot.stack.prs.iter().position(|p| p.number == number);
        index.ok_or_else(|| format!("#{number} isn't in this stack"))
    }

    fn pr_view(&self, index: usize) -> Result<Arc<DiffView>, String> {
        if let Some(view) = self.pr_views.lock().unwrap_or_else(|p| p.into_inner()).get(&index) {
            return Ok(view.clone());
        }
        let view = self.service.range(self.snapshot, index, index).map_err(|e| e.to_string())?;
        self.pr_views.lock().unwrap_or_else(|p| p.into_inner()).insert(index, view.clone());
        Ok(view)
    }

    fn add(&self, args: &Value) -> Result<String, String> {
        let path = self.relative(string(args, "path")?);
        let body = string(args, "body")?;
        let line = |key| args[key].as_u64().map(|n| n as u32);
        let lines = match (line("start_line"), line("end_line")) {
            (Some(start), Some(end)) => Some((start, end)),
            (Some(line), None) | (None, Some(line)) => Some((line, line)),
            (None, None) => None,
        };
        let pr = args["pr"].as_u64();
        // Lines of another PR's head aren't the checkout's, so the card doesn't link them.
        let shown = if pr.is_some() { None } else { lines };
        let mut outcome = CommentOutcome { action: CommentAction::Add, path: Some(path.clone()), lines: shown, target: None, label: None, body: Some(body.clone()), draft: None, error: None };
        let placed = match (lines, pr) {
            (Some((start, end)), _) if start == 0 || start > end => Err(format!("{start}–{end} isn't a line range")),
            (_, None) => self.view().and_then(|view| crate::anchors::head_target(&view, &path, lines)),
            (_, Some(number)) => self.pr_index(number).and_then(|index| {
                let view = self.pr_view(index)?;
                let changed = view.summary.files.iter().any(|f| f.path == path);
                if !changed {
                    return Err(format!("#{number} doesn't change {path}"));
                }
                crate::anchors::head_target(&view, &path, lines).map_err(|why| why.replace(" at the head", &format!(" at #{number}'s head")))
            }),
        };
        let draft = placed.and_then(|target| {
            let new = NewDraft {
                pr_index: target.pr as usize,
                kind: if target.line.is_some() { DraftKind::Line } else { DraftKind::File },
                path: Some(target.path),
                side: target.line.map(|_| Side::Right),
                line: target.line,
                start_line: target.start_line,
                body: body.clone(),
                thread_id: None,
                reply_to: None,
                assistant: true,
            };
            self.service.create_draft(self.snapshot, new).map_err(|e| e.to_string())
        });
        let result = match draft {
            Ok(draft) => {
                let mut state = self.lock();
                let name = draft_ref(&mut state.0, &draft.id, &body);
                let label = draft_label(draft.kind, draft.path.as_deref(), draft.line.map(|end| (draft.start_line.unwrap_or(end), end)), draft.pr);
                let text = format!("Added draft {name} on {label}.");
                (outcome.target, outcome.label, outcome.draft) = (Some(name), Some(label), Some(draft.id));
                Ok(text)
            }
            Err(why) => {
                outcome.error = Some(why.clone());
                Err(why)
            }
        };
        self.record(outcome);
        result
    }

    /// The whole stack's drafts: the assistant may comment on any of its PRs.
    fn list(&self) -> Result<String, String> {
        let drafts = self.service.listed_drafts(self.snapshot).map_err(|e| e.to_string())?;
        Ok(draft_listing(&mut self.lock().0, &drafts))
    }

    /// Edits (`body`) or deletes the draft the assistant knows as `name`, unless the reviewer
    /// changed it since the assistant last saw it.
    fn change(&self, action: CommentAction, args: &Value) -> Result<String, String> {
        let name = string(args, "ref")?;
        let body = match action {
            CommentAction::Edit => Some(string(args, "body")?),
            _ => None,
        };
        let mut outcome = CommentOutcome { action, path: None, lines: None, target: Some(name.clone()), label: None, body: body.clone(), draft: None, error: None };
        let result = self.apply_change(&name, body, &mut outcome);
        self.record(CommentOutcome { error: result.as_ref().err().map(|(why, _)| why.clone()), ..outcome });
        // The agent also hears how to go on.
        result.map_err(|(why, hint)| format!("{why}{hint}"))
    }

    /// Err: why (for the reviewer too) and a hint for the agent.
    fn apply_change(&self, name: &str, body: Option<String>, outcome: &mut CommentOutcome) -> Result<String, (String, &'static str)> {
        let mut state = self.lock();
        let Some(known) = state.0.iter_mut().find(|r| r.name == name) else {
            return Err((format!("there's no draft {name}"), " (list_drafts shows the drafts by ref)"));
        };
        let draft = self.service.draft(&known.draft).map_err(|e| (e.to_string(), ""))?;
        let Some(draft) = draft.filter(|d| matches!(d.status, DraftStatus::Draft | DraftStatus::Failed)) else {
            return Err((format!("{name} is no longer a draft"), ""));
        };
        outcome.label = Some(draft_label(draft.kind, draft.path.as_deref(), draft.line.map(|end| (draft.start_line.unwrap_or(end), end)), draft.pr));
        if known.seen.as_deref() != Some(draft.body.as_str()) {
            return Err((format!("the reviewer changed {name} since you last saw it"), " (list_drafts shows its text now)"));
        }
        let done = match body {
            Some(body) => {
                self.service.update_draft(&draft.id, Some(body.clone()), None).map_err(|e| (e.to_string(), ""))?;
                known.seen = Some(body);
                format!("Updated {name}.")
            }
            None => {
                self.service.delete_draft(&draft.id).map_err(|e| (e.to_string(), ""))?;
                known.seen = None;
                format!("Deleted {name}.")
            }
        };
        outcome.draft = Some(draft.id);
        Ok(done)
    }

    /// `path` relative to the checkout.
    fn relative(&self, path: String) -> String {
        path.strip_prefix(&self.checkout).unwrap_or(&path).trim_start_matches("./").to_string()
    }

    fn view(&self) -> Result<Arc<DiffView>, String> {
        if let Some(view) = self.view.get() {
            return Ok(view.clone());
        }
        let (lo, hi) = self.range;
        let view = self.service.range(self.snapshot, lo, hi).map_err(|e| e.to_string())?;
        Ok(self.view.get_or_init(|| view).clone())
    }

    fn record(&self, outcome: CommentOutcome) {
        (self.on_outcome)(&outcome);
        self.lock().1.push(outcome);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (Vec<DraftRef>, Vec<CommentOutcome>)> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl crate::mcp::Tools for ReviewTools<'_> {
    fn list(&self) -> Vec<Tool> {
        let mut tools = vec![
            Tool {
                name: "file_diff",
                description: "Shows the diff of a file changed in the PRs in view: across the whole range by default, \
                    or only the changes one PR made to it, which may be any PR of the stack (also one below or above \
                    the range). Call it before calling any code in a changed file new, changed, removed or existing: the \
                    checkout alone can't tell.",
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Repo-relative path, as the list of changed files names it." },
                        "pr": { "type": "integer", "description": "A PR number of the stack, for only that PR's changes to the file." },
                    },
                    "required": ["path"],
                }),
            },
            Tool {
                name: "pr_files",
                description: "Lists the files one PR of the stack changed (status, rename source, +/− counts), without their \
                    diffs. Use it to explore the stack's other PRs: what a lower PR set up, what a higher one changes, \
                    fixes or builds on; `file_diff` with the same PR number shows a file's diff in it.",
                input_schema: json!({
                    "type": "object",
                    "properties": { "pr": { "type": "integer", "description": "A PR number of the stack." } },
                    "required": ["pr"],
                }),
            },
            Tool {
                name: "add_draft_comment",
                description: "Adds a draft review comment on lines of the checkout (the head of the PRs in view), \
                    or on a whole file. It goes to the PR that changed those lines, like the reviewer's own comments. \
                    Only files changed in the PRs in view can be commented on, and only lines that exist at the \
                    head (not removed ones). With `pr`, it goes to that PR of the stack instead, in view or not, on a \
                    file it changed, and the lines are lines at that PR's head, numbered as `file_diff` with that PR \
                    shows them: use it to put a comment on the PR it's really about, such as the lower PR that \
                    introduced the code. Returns the new draft's ref.",
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "path": { "type": "string", "description": "Repo-relative path." },
                        "start_line": { "type": "integer", "minimum": 1, "description": "First commented line in the checkout (or at `pr`'s head); leave out start_line and end_line to comment on the whole file." },
                        "end_line": { "type": "integer", "minimum": 1, "description": "Last commented line (defaults to start_line)." },
                        "pr": { "type": "integer", "description": "A PR number of the stack, to comment on lines of that PR's head instead of the checkout's." },
                        "body": { "type": "string", "description": "The comment, GitHub Markdown. A ```suggestion block replaces exactly the commented lines." },
                    },
                    "required": ["path", "body"],
                }),
            },
            Tool {
                name: "list_drafts",
                description: "Lists the pending draft comments on the stack's PRs (the reviewer's and yours) by ref, with \
                    where they are and their text. List them before changing drafts you didn't just write.",
                input_schema: json!({ "type": "object", "properties": {} }),
            },
            Tool {
                name: "edit_draft",
                description: "Replaces the text of a draft comment, by ref. Refused if the reviewer changed it since you last saw it.",
                input_schema: json!({
                    "type": "object",
                    "properties": {
                        "ref": { "type": "string", "description": "e.g. \"d3\"" },
                        "body": { "type": "string", "description": "The complete new text, GitHub Markdown." },
                    },
                    "required": ["ref", "body"],
                }),
            },
            Tool {
                name: "delete_draft",
                description: "Deletes a draft comment, by ref. Refused if the reviewer changed it since you last saw it.",
                input_schema: json!({
                    "type": "object",
                    "properties": { "ref": { "type": "string", "description": "e.g. \"d3\"" } },
                    "required": ["ref"],
                }),
            },
        ];
        if self.contexts.is_some() {
            tools.push(Tool {
                name: "wait_for_context",
                description: "Waits until one of the other repositories you were told about is checked out (its first \
                    download can take a minute or two) and returns where. Call it only when you need that repository's \
                    code; it returns at once when it's already there.",
                input_schema: json!({
                    "type": "object",
                    "properties": { "name": { "type": "string", "description": "The repository's name, as the prompt lists it." } },
                    "required": ["name"],
                }),
            });
        }
        tools
    }

    fn call(&self, name: &str, args: &Value) -> Result<String, String> {
        match name {
            "file_diff" => self.diff(args),
            "pr_files" => self.pr_files(args),
            "add_draft_comment" => self.add(args),
            "list_drafts" => self.list(),
            "edit_draft" => self.change(CommentAction::Edit, args),
            "delete_draft" => self.change(CommentAction::Delete, args),
            "wait_for_context" => self.wait_for_context(args),
            _ => Err(format!("there's no tool {name}")),
        }
    }
}

fn string(args: &Value, key: &str) -> Result<String, String> {
    args[key].as_str().map(str::to_string).ok_or_else(|| format!("`{key}` is missing"))
}
