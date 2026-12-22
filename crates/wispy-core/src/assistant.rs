//! The review assistant: runs the Claude Code or Codex CLI headless, read-only, in a
//! checkout of the range head, and streams its answer back.

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::error::Result;

mod claude_desktop;
mod models;
mod guidance;
pub(crate) use guidance::review_guidance;
pub use models::{claude_models, codex_models, mythos, AssistantModel, ReasoningEffort};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Codex,
}

impl Provider {
    /// Resolve assistant CLIs as the user's terminal does, even if the desktop PATH
    /// already contains an older system installation. Explicit test overrides win. Without a
    /// `claude` there, the Claude desktop app's own copy runs.
    fn command(self) -> Command {
        let binary = self.binary();
        let path = if Path::new(&binary).is_absolute() { None } else { crate::shell_env::interactive_shell_path() };
        let desktop = || {
            let path = path.map(Into::into).or_else(|| std::env::var_os("PATH")).unwrap_or_default();
            if claude_desktop::on_path(&binary, &path) { None } else { claude_desktop::cli() }
        };
        let bundled = if self == Provider::Claude && binary == "claude" { desktop() } else { None };
        let mut cmd = Command::new(bundled.as_deref().unwrap_or(Path::new(&binary)));
        // The app updates its copy itself. Left to it, the CLI would install a second one in `~/.local`.
        if bundled.is_some() { cmd.env("DISABLE_AUTOUPDATER", "1"); }
        if let Some(path) = path { cmd.env("PATH", path); }
        cmd
    }

    /// The CLI binary; `WISPY_CLAUDE_BIN` / `WISPY_CODEX_BIN` override it (tests use fakes).
    pub fn binary(self) -> String {
        let (var, default) = match self {
            Provider::Claude => ("WISPY_CLAUDE_BIN", "claude"),
            Provider::Codex => ("WISPY_CODEX_BIN", "codex"),
        };
        std::env::var(var).unwrap_or_else(|_| default.to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ask {
    pub provider: Provider,
    /// `None` = the CLI's configured default.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: String,
    /// Continue this CLI session (follow-up questions).
    pub resume: Option<String>,
    /// The review tools' MCP server for this turn (see [`crate::mcp`]).
    #[serde(skip)]
    pub tools: Option<crate::mcp::Endpoint>,
    /// Checkouts of other repositories it may read too (see [`crate::context_repos`]).
    #[serde(skip)]
    pub add_dirs: Vec<PathBuf>,
}

/// The variable that hands Codex the tools' token (it reads bearer tokens from the environment).
const TOOLS_TOKEN_VAR: &str = "WISPY_MCP_TOKEN";

/// How long one review tool call may take: `wait_for_context` waits up to five minutes for a
/// repository's first download (the CLIs give up on tool calls much sooner by default).
pub const TOOL_TIMEOUT_SECS: u64 = 600;

/// The CLI invocation for `ask`, restricted to reading files (the review tools change only
/// the app's local drafts; the user's own MCP servers stay available). The prompt goes on stdin.
pub fn command(ask: &Ask, cwd: &Path) -> Command {
    let mut cmd = ask.provider.command();
    cmd.current_dir(cwd).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    match ask.provider {
        Provider::Claude => {
            cmd.args(["-p", "--output-format", "stream-json", "--verbose", "--include-partial-messages"]);
            // Read-only files: the only built-in tools are ones that can't change anything. MCP
            // tools (the user's own servers and the app's review tools) run without asking, since
            // nobody can be asked headless. ToolSearch only loads tool definitions: without it the
            // CLI sends every MCP tool's schema up front, which for many connectors fills the context.
            cmd.args(["--tools", "Read,Grep,Glob,ToolSearch", "--permission-mode", "bypassPermissions"]);
            if let Some(tools) = &ask.tools {
                let config = serde_json::json!({ "mcpServers": { crate::mcp::SERVER_NAME: {
                    "type": "http", "url": tools.url, "headers": { "Authorization": format!("Bearer {}", tools.token) },
                } } });
                cmd.args(["--mcp-config", &config.to_string()]).env("MCP_TOOL_TIMEOUT", (TOOL_TIMEOUT_SECS * 1000).to_string());
            }
            for dir in &ask.add_dirs {
                cmd.arg("--add-dir").arg(dir);
            }
            if let Some(model) = &ask.model {
                cmd.args(["--model", model]);
            }
            if let Some(effort) = &ask.effort {
                cmd.args(["--effort", effort]);
            }
            if let Some(session) = &ask.resume {
                cmd.args(["--resume", session]);
            }
        }
        Provider::Codex => {
            cmd.arg("exec");
            if let Some(session) = &ask.resume {
                cmd.args(["resume", session]);
            }
            cmd.args(["--json", "--skip-git-repo-check", "-c", "sandbox_mode=\"read-only\""]);
            if let Some(tools) = &ask.tools {
                // exec never asks for approval, so the tools are approved up front; required: no
                // silent turn without them.
                let server = format!(
                    "mcp_servers.{}={{url=\"{}\", bearer_token_env_var=\"{TOOLS_TOKEN_VAR}\", default_tools_approval_mode=\"approve\", required=true, tool_timeout_sec={TOOL_TIMEOUT_SECS}}}",
                    crate::mcp::SERVER_NAME,
                    tools.url
                );
                cmd.args(["-c", &server]).env(TOOLS_TOKEN_VAR, &tools.token);
            }
            if let Some(model) = &ask.model {
                cmd.args(["-m", model]);
            }
            if let Some(effort) = &ask.effort {
                cmd.args(["-c", &format!("model_reasoning_effort=\"{effort}\"")]);
            }
            cmd.arg("-");
        }
    }
    cmd
}

#[cfg(all(test, unix))]
mod cli_resolution_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    // Re-enter this test with an isolated environment, so concurrent tests and
    // real CLIs are untouched. Both the desktop and shell PATH contain Codex.
    #[test]
    fn shell_codex_wins_over_existing_desktop_installation() {
        if std::env::var_os("WISPY_RESOLUTION_CHILD").is_some() {
            let ask = Ask { provider: Provider::Codex, model: None, effort: None,
                prompt: String::new(), resume: None, tools: None, add_dirs: Vec::new() };
            let cwd = std::env::temp_dir();
            for mut cmd in [command(&ask, &cwd), sign_in_command(Provider::Codex)] {
                let output = cmd.output().unwrap();
                assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), "current");
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        for (name, answer) in [("desktop", "old"), ("terminal", "current")] {
            let bin = dir.path().join(name);
            std::fs::create_dir(&bin).unwrap();
            let script = bin.join("codex");
            std::fs::write(&script, format!("#!/bin/sh\nprintf '{answer}\\n'\n")).unwrap();
            std::fs::set_permissions(script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let shell = dir.path().join("shell");
        let path = dir.path().join("terminal");
        std::fs::write(&shell, format!("#!/bin/sh\nprintf '__WISPY_PATH__{}__WISPY_PATH__'\n", path.display())).unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "assistant::cli_resolution_tests::shell_codex_wins_over_existing_desktop_installation", "--nocapture"])
            .env("WISPY_RESOLUTION_CHILD", "1")
            .env_remove("WISPY_CODEX_BIN")
            .env("SHELL", shell).env("PATH", dir.path().join("desktop"))
            .output().unwrap();
        assert!(output.status.success(), "{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    }

    #[test]
    fn claude_desktop_copy_runs_without_a_claude_in_the_shell() {
        if let Ok(expected) = std::env::var("WISPY_RESOLUTION_CHILD") {
            let ask = Ask { provider: Provider::Claude, model: None, effort: None,
                prompt: String::new(), resume: None, tools: None, add_dirs: Vec::new() };
            for mut cmd in [command(&ask, &std::env::temp_dir()), sign_in_command(Provider::Claude)] {
                let output = cmd.output().unwrap();
                assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
            }
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let script = |path: PathBuf, text: String| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("#!/bin/sh\nprintf \"{text}\"\n")).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let path = dir.path().join("terminal");
        let shell = dir.path().join("shell");
        script(shell.clone(), format!("__WISPY_PATH__{}__WISPY_PATH__", path.display()));
        let run = |expected: &str| {
            let output = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "assistant::cli_resolution_tests::claude_desktop_copy_runs_without_a_claude_in_the_shell", "--nocapture"])
                .env("WISPY_RESOLUTION_CHILD", expected)
                .env_remove("WISPY_CLAUDE_BIN").env_remove("XDG_CONFIG_HOME").env_remove("DISABLE_AUTOUPDATER")
                .env("HOME", dir.path()).env("SHELL", &shell).env("PATH", &path)
                .output().unwrap();
            assert!(output.status.success(), "{expected}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
        };
        let desktop = claude_desktop::folder(dir.path(), None);
        // Versions compare as numbers, and one still being downloaded has nothing to run yet.
        script(desktop.join("2.1.99/claude"), "old".into());
        script(desktop.join("2.1.354/0c55b4b2/claude"), "newest, updates off: $DISABLE_AUTOUPDATER".into());
        std::fs::create_dir_all(desktop.join("2.1.355/77aa")).unwrap();
        std::fs::create_dir_all(desktop.join(".not-empty")).unwrap();
        run("newest, updates off: 1");
        script(desktop.join("2.1.356/claude.app/Contents/MacOS/claude"), "bundle, updates off: $DISABLE_AUTOUPDATER".into());
        run("bundle, updates off: 1");
        script(path.join("claude"), "terminal, updates off: $DISABLE_AUTOUPDATER".into());
        run("terminal, updates off:");
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AssistantEvent {
    /// The CLI session id (for follow-ups).
    Session { id: String },
    /// More answer text (append).
    Delta { text: String },
    /// The complete answer so far (replaces what was streamed).
    Text { text: String },
    Error { message: String },
    /// The assistant added, changed or deleted a draft (or failed to): drafts changed.
    Comment { outcome: CommentOutcome },
    /// The assistant waits for another repository's checkout (`waiting`), or stopped waiting.
    Context { name: String, waiting: bool },
    /// The assistant asks to read another repository (`open`), until the reviewer answers or it
    /// stops waiting for an answer (`open: false`).
    RepoRequest { request: RepoRequest, open: bool },
}

/// Another repository the assistant asks the reviewer's permission to read (`request_repository`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoRequest {
    /// What the reviewer's answer names ([`crate::service::PrService::answer_repo_request`]).
    pub id: String,
    pub entry: crate::context_entry::ContextEntry,
    /// Why it needs it, in its words.
    pub reason: String,
}

/// Events in one line of the CLI's JSON output.
pub fn parse_line(provider: Provider, line: &str) -> Vec<AssistantEvent> {
    let Ok(event) = serde_json::from_str::<serde_json::Value>(line) else { return Vec::new() };
    let text = |v: &serde_json::Value| v.as_str().unwrap_or_default().to_string();
    match provider {
        Provider::Claude => match (event["type"].as_str(), event["subtype"].as_str()) {
            (Some("system"), Some("init")) => vec![AssistantEvent::Session { id: text(&event["session_id"]) }],
            (Some("stream_event"), _) if event["event"]["delta"]["type"] == "text_delta" => {
                vec![AssistantEvent::Delta { text: text(&event["event"]["delta"]["text"]) }]
            }
            (Some("assistant"), _) => {
                let parts: Vec<String> = event["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|c| c["type"] == "text")
                    .map(|c| text(&c["text"]))
                    .collect();
                if parts.is_empty() {
                    Vec::new()
                } else {
                    vec![AssistantEvent::Text { text: parts.join("") }]
                }
            }
            (Some("result"), _) if event["is_error"].as_bool() == Some(true) => {
                vec![AssistantEvent::Error { message: text(&event["result"]) }]
            }
            _ => Vec::new(),
        },
        Provider::Codex => match event["type"].as_str() {
            Some("thread.started") => vec![AssistantEvent::Session { id: text(&event["thread_id"]) }],
            Some("item.completed" | "item.updated") if event["item"]["type"] == "agent_message" => {
                vec![AssistantEvent::Text { text: text(&event["item"]["text"]) }]
            }
            Some("error") => vec![AssistantEvent::Error { message: api_message(&text(&event["message"])) }],
            Some("turn.failed") => vec![AssistantEvent::Error { message: api_message(&text(&event["error"]["message"])) }],
            _ => Vec::new(),
        },
    }
}

/// Codex wraps API errors as a JSON string; show just the human part.
fn api_message(raw: &str) -> String {
    serde_json::from_str::<serde_json::Value>(raw)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .unwrap_or_else(|| raw.to_string())
}

/// Runs the CLI, streaming events to `on_event`, and returns the final answer text.
pub fn run(ask: &Ask, cwd: &Path, mut on_event: impl FnMut(&AssistantEvent)) -> Result<String> {
    use std::io::Write;
    let mut child = command(ask, cwd).spawn().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => {
            let or = if ask.provider == Provider::Claude { ", or is the Claude desktop app set up for Claude Code" } else { "" };
            crate::Error::Assistant(format!("`{}` not found — is it installed and on your shell's PATH{or}?", ask.provider.binary()))
        }
        _ => e.into(),
    })?;
    {
        let mut stdin = child.stdin.take().expect("stdin is piped");
        stdin.write_all(ask.prompt.as_bytes())?;
    }
    let stderr = child.stderr.take().expect("stderr is piped");
    let stderr_reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = std::io::Read::read_to_string(&mut BufReader::new(stderr), &mut text);
        text
    });
    let mut answer = String::new();
    let mut failed = None;
    for line in BufReader::new(child.stdout.take().expect("stdout is piped")).lines() {
        for event in parse_line(ask.provider, &line?) {
            match &event {
                AssistantEvent::Delta { text } => answer.push_str(text),
                AssistantEvent::Text { text } => answer = text.clone(),
                AssistantEvent::Error { message } => failed = Some(message.clone()),
                AssistantEvent::Session { .. } | AssistantEvent::Comment { .. } | AssistantEvent::Context { .. } | AssistantEvent::RepoRequest { .. } => {}
            }
            on_event(&event);
        }
    }
    let status = child.wait()?;
    let stderr = stderr_reader.join().unwrap_or_default();
    if let Some(message) = failed {
        return Err(crate::Error::Assistant(message));
    }
    if !status.success() && answer.is_empty() {
        let detail = stderr.trim().lines().last().unwrap_or("no output").to_string();
        return Err(crate::Error::Assistant(format!("{} exited with {status}: {detail}", ask.provider.binary())));
    }
    Ok(answer)
}

/// Whether a failed turn's `message` means the CLI's sign-in expired or is missing.
pub fn needs_sign_in(provider: Provider, message: &str) -> bool {
    let message = message.to_lowercase();
    let signs: &[&str] = match provider {
        Provider::Claude => &["failed to authenticate", "oauth", "not logged in", "/login", "invalid api key", "authentication_error"],
        Provider::Codex => &["401", "unauthorized", "not logged in", "codex login", "token_expired", "refresh token"],
    };
    signs.iter().any(|sign| message.contains(sign))
}

/// The CLI's sign-in command. Its own browser launch is suppressed (`BROWSER=true`); the app
/// opens the sign-in page itself.
pub fn sign_in_command(provider: Provider) -> Command {
    let mut cmd = provider.command();
    match provider {
        Provider::Claude => cmd.args(["auth", "login"]),
        Provider::Codex => cmd.arg("login"),
    };
    cmd.env("BROWSER", "true").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd
}

/// The sign-in page in a line of the sign-in command's output (the first `https://` link;
/// Codex also prints its `http://localhost` callback, terminals may wrap links in escapes).
pub fn sign_in_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let url: String = line[start..].chars().take_while(|c| !c.is_whitespace() && !c.is_control()).collect();
    Some(url)
}

/// Runs the CLI's sign-in in the background: `on_url` gets the sign-in page as soon as the CLI
/// prints it, then this waits until the user has finished signing in (the CLI exits). Blocking.
pub fn sign_in(provider: Provider, on_url: impl FnOnce(&str)) -> Result<()> {
    let mut child = sign_in_command(provider).spawn()?;
    // Held open until the CLI exits: it offers to read a pasted code from stdin.
    let _stdin = child.stdin.take();
    let (lines, received) = std::sync::mpsc::channel::<String>();
    let readers: Vec<_> = [
        Box::new(child.stdout.take().expect("stdout is piped")) as Box<dyn std::io::Read + Send>,
        Box::new(child.stderr.take().expect("stderr is piped")),
    ]
    .into_iter()
    .map(|pipe| {
        let lines = lines.clone();
        std::thread::spawn(move || {
            for line in BufReader::new(pipe).lines().map_while(std::result::Result::ok) {
                let _ = lines.send(line);
            }
        })
    })
    .collect();
    drop(lines);
    let mut on_url = Some(on_url);
    let mut last = String::new();
    for line in received {
        if let Some(url) = sign_in_url(&line) {
            if let Some(on_url) = on_url.take() {
                on_url(&url);
            }
        }
        if !line.trim().is_empty() {
            last = line;
        }
    }
    readers.into_iter().for_each(|r| drop(r.join()));
    let status = child.wait()?;
    if !status.success() {
        return Err(crate::Error::Assistant(format!("{} sign-in failed: {}", provider.binary(), last.trim())));
    }
    Ok(())
}

/// What the assistant is asked about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Context {
    /// e.g. "acme/shop #12–#14".
    pub range_label: String,
    /// PR titles of the range, bottom first, with their author ("#12 Add orders — by @alice").
    pub titles: Vec<String>,
    /// The signed-in user's GitHub login, when known.
    #[serde(default)]
    pub reviewer: Option<String>,
    /// The logins of the stack's PR authors, each once.
    #[serde(default)]
    pub authors: Vec<String>,
    /// The stack's other PRs, bottom first, e.g. "#11 Add orders (below; its changes are in the checkout)".
    #[serde(default)]
    pub others: Vec<String>,
    /// The range's changed files, without their diffs (the CLI asks for those with `file_diff`).
    #[serde(default)]
    pub files: Vec<ChangedFile>,
    /// Paths hidden by the reviewer's file filter (left out of `files`).
    #[serde(default)]
    pub hidden: Vec<String>,
    /// Other repositories the reviewer let it read, and how far their checkouts are.
    #[serde(default)]
    pub contexts: Vec<crate::context_repos::ContextStatus>,
}

/// A changed file as the first prompt lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangedFile {
    pub path: String,
    pub old_path: Option<String>,
    pub status: crate::diff::FileStatus,
    pub additions: u32,
    pub deletions: u32,
    pub binary: bool,
    /// Why the reviewer's view collapses it ("lockfile", "generated", ...), if it does.
    pub noise: Option<String>,
    /// The PRs of the range that changed it ("#12"), when the range has several.
    pub prs: Vec<String>,
}

impl Thread {
    /// The lines asked about in it (gutter markers).
    pub fn asked_lines(&self) -> impl Iterator<Item = &ThreadAnchor> {
        self.selection.iter().chain(self.anchors.iter())
    }
}

impl ChangedFile {
    /// `prs`: how to name the PRs that changed it (none to leave them out).
    pub(crate) fn new(file: &crate::model::FileSummary, prs: Vec<String>) -> Self {
        ChangedFile {
            path: file.path.clone(),
            old_path: file.old_path.clone(),
            status: file.status,
            additions: file.additions,
            deletions: file.deletions,
            binary: file.binary,
            noise: file.noise.clone(),
            prs,
        }
    }

    /// e.g. "- src/app.ts (renamed from src/old.ts, +3 −1, in #12 #13)".
    pub(crate) fn line(&self) -> String {
        use crate::diff::FileStatus;
        let mut facts = vec![match (self.status, &self.old_path) {
            (FileStatus::Renamed, Some(old)) => format!("renamed from {old}"),
            (FileStatus::Copied, Some(old)) => format!("copied from {old}"),
            (FileStatus::Added, _) => "added".into(),
            (FileStatus::Deleted, _) => "deleted".into(),
            _ => "modified".into(),
        }];
        facts.push(if self.binary { "binary".into() } else { format!("+{} −{}", self.additions, self.deletions) });
        facts.extend(self.noise.clone());
        if !self.prs.is_empty() {
            facts.push(format!("in {}", self.prs.join(" ")));
        }
        format!("- {} ({})\n", self.path, facts.join(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selection {
    pub path: String,
    /// e.g. "#13".
    pub pr_label: String,
    pub start_line: u32,
    pub end_line: u32,
    /// The selected code as shown (diff markers included when selected in the unified view).
    pub text: String,
    /// The selected lines' numbers at the range head (the checkout), when they have any there.
    #[serde(default)]
    pub head_start: Option<u32>,
    #[serde(default)]
    pub head_end: Option<u32>,
}

/// Lines the reviewer attached to a question: what they selected, and where it is in its PR's diff
/// (for the gutter markers).
pub type AskedLines = (Selection, Option<ThreadAnchor>);

/// A question with the lines attached to it (just the question when none are).
pub fn question_prompt(lines: &[Selection], question: &str) -> String {
    if lines.is_empty() {
        return question.to_string();
    }
    let mut prompt = String::new();
    for (i, selection) in lines.iter().enumerate() {
        // In a range, a higher PR may have moved the lines; the checkout's numbers are what to cite.
        let head = match (selection.head_start, selection.head_end) {
            (Some(start), Some(end)) if (start, end) != (selection.start_line, selection.end_line) => {
                format!("; lines {start}–{end} in the checkout")
            }
            _ => String::new(),
        };
        prompt.push_str(&format!(
            "{} these lines of {} (in {}, lines {}–{}{head}):\n```\n{}\n```\n",
            if i == 0 { "The question is about" } else { "And" },
            selection.path,
            selection.pr_label,
            selection.start_line,
            selection.end_line,
            selection.text
        ));
    }
    prompt.push_str(&format!("\nQuestion: {question}\n"));
    prompt
}

/// The first prompt of a thread: the review context, then the question (with the lines attached
/// to it). Follow-ups resume the CLI session and send just the question, with its lines.
pub fn first_prompt(context: &Context, lines: &[Selection], question: &str) -> String {
    let mut prompt = String::from(
        "You are helping review a GitHub pull request stack. The reviewer is looking at some of its PRs, but the \
         whole stack is yours to explore: they're reviewed together. The current directory is a read-only \
         checkout of the head of the PRs in view; read any file you need, but don't try to change anything. \
         When you mention code, write its repo-relative path and line numbers in that checkout in inline code, \
         like `src/app.ts:42` or `src/app.ts:42-50`: the reviewer clicks them to jump there in the diff.\n\n\
         The review's draft comments live in the reviewer's app, and its `wispy` tools work on them: \
         `add_draft_comment` adds one on lines of the checkout or of any PR of the stack. `list_drafts` shows pending drafts by ref. \
         Use `edit_draft` and `delete_draft` with a reason only on your own untouched automatic drafts or pending suggestions. Use `propose_draft_change` for protected file or line drafts. For verified defects and comments the reviewer \
         requests or agrees to, add each one with `add_draft_comment` immediately. For uncertain feedback, improvements \
         and questions for the author, use `suggest_draft_comment` for the reviewer to accept or dismiss. Investigate \
         the reviewer's questions; they aren't consent to comment. Put each comment on the PR where it fits best: \
         the one that introduced the code, even outside the PRs in view. Nothing reaches GitHub until the reviewer submits the review.\n\n\
         Learn what a PR is meant to do from its description and comments with `read_pull_request`, and from the issues it closes or \
         mentions with `read_issue`, whenever the intent matters to your answer.\n\n\
         Use `list_review_threads` to check existing GitHub feedback relevant to your review. Read the replies and verify the current code. \
         If the entire concern is fixed, queue `resolve_thread`. If it looks fixed but you can't confirm it, use `suggest_resolution` \
         with one sentence explaining what remains uncertain. Leave unaddressed or partially addressed threads alone. An outdated anchor alone is not evidence of a fix.\n\n\
         When the code can settle a question, settle it yourself before you answer, whatever you were asked (a \
         walkthrough and an explanation too, not only a review): read the function, trace where a value or mode \
         is decided, look at the other PRs. Don't hand the reviewer \"points worth checking\", \"worth confirming \
         in X\" or \"assuming Y behaves like…\"; say what you found and where, and whether it's a real problem. \
         Leave something open only when the checkout and the stack can't answer it (production data, runtime \
         behaviour, the author's intent), and say why. When the answer depends on code from another repository \
         that you don't have (a framework or library this code calls into), ask for it with `request_repository` \
         (its GitHub `owner/name`, the branch, tag or commit this code uses, the folders you need, and why) rather \
         than guessing: the reviewer is asked to allow it, and you get a read-only checkout.\n\n",
    );
    prompt.push_str(&people(context));
    prompt.push_str(&format!("In view: {}\n", context.range_label));
    for title in &context.titles {
        prompt.push_str(&format!("- {title}\n"));
    }
    if !context.others.is_empty() {
        // Only a line each: the agent asks for what it needs of them.
        prompt.push_str(
            "\nThe stack's other PRs are part of the same review. Look at them whenever it helps: what a lower PR \
             set up, whether a higher one changes, fixes or builds on what you see. `pr_files` lists the files one \
             of them changed and `file_diff` with its number shows a file's diff in it:\n",
        );
        for other in &context.others {
            prompt.push_str(&format!("- {other}\n"));
        }
    }
    if !context.hidden.is_empty() {
        prompt.push_str(
            "\nThe reviewer hid these changed files from their view; look at them only if the question needs them:\n",
        );
        for path in &context.hidden {
            prompt.push_str(&format!("- {path}\n"));
        }
    }
    if !context.contexts.is_empty() {
        prompt.push('\n');
        prompt.push_str(&context_block(&context.contexts));
    }
    // Only the list: the CLI looks at the diffs the question needs, so the rest don't crowd its context.
    prompt.push_str(
        "\nThe files changed in the range are listed below, without their changes; files not listed are unchanged. \
         The checkout shows code only as it is at the head, not what the PRs did to it. So before you call any code \
         in a listed file new, added, changed, removed, moved or existing, look at that file's diff with `file_diff` \
         (across the range, or in one of its PRs) first. Read the checkout for \
         the surrounding code.\n",
    );
    for file in &context.files {
        prompt.push_str(&file.line());
    }
    prompt.push('\n');
    if lines.is_empty() {
        prompt.push_str(&format!("Question: {question}\n"));
    } else {
        prompt.push_str(&question_prompt(lines, question));
    }
    prompt
}

/// The other repositories the reviewer let the assistant read, as the prompt lists them: where each is checked out, or
/// how to wait for it.
pub fn context_block(contexts: &[crate::context_repos::ContextStatus]) -> String {
    let mut text = String::from(
        "Other repositories the reviewer let you read are checked out read-only for you. They aren't part of the review: read \
         them when a question depends on how their code behaves (what a framework method this code calls does, how a \
         base class or event works), instead of guessing, and leave them alone otherwise. Cite their files by absolute path.\n",
    );
    for status in contexts {
        text.push_str(&context_line(status));
    }
    text
}

fn context_line(status: &crate::context_repos::ContextStatus) -> String {
    use crate::context_repos::ContextState;
    let entry = &status.entry;
    let paths = match entry.paths.is_empty() {
        true => String::new(),
        false => format!(" (only {})", entry.paths.join(", ")),
    };
    match &status.state {
        ContextState::Ready { commit, path } => format!(
            "- `{}`: {} at commit {}{paths}, in `{}`.\n",
            entry.name,
            entry.label(),
            &commit[..commit.len().min(12)],
            path.display()
        ),
        ContextState::Fetching | ContextState::Missing => format!(
            "- `{}`: {}{paths}, still being downloaded. If you need it, call `wait_for_context` with name `{}` first: it \
             returns its path once it's there.\n",
            entry.name,
            entry.label(),
            entry.name
        ),
        ContextState::Failed { error } => format!("- `{}`: {}, unavailable ({error}).\n", entry.name, entry.label()),
    }
}

/// What a conversation's assistant was last told about one other repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeenContext {
    pub name: String,
    /// The commit it was told of; `None`: not available then.
    pub commit: Option<String>,
}

/// What the assistant knows of `contexts` once told of them.
pub fn seen_contexts(contexts: &[crate::context_repos::ContextStatus]) -> Vec<SeenContext> {
    contexts.iter().map(|s| SeenContext { name: s.entry.name.clone(), commit: s.ready().map(|(c, _)| c.to_string()) }).collect()
}

/// A note for a follow-up when the other repositories changed since the assistant was last told
/// of them (a checkout moved on, a download finished, the reviewer allowed or forgot one).
pub fn context_changes(seen: &[SeenContext], contexts: &[crate::context_repos::ContextStatus]) -> Option<String> {
    if seen_contexts(contexts) == seen {
        return None;
    }
    if contexts.is_empty() {
        return Some("(The other repositories you were told about aren't available any more.)\n\n".into());
    }
    let mut text = String::from("(The other repositories changed since your last turn; they're now:\n");
    for status in contexts {
        text.push_str(&context_line(status));
    }
    text.push_str(")\n\n");
    Some(text)
}

/// Who wrote a PR, as the prompt's PR lines say it.
pub fn byline(author: &str, reviewer: Option<&str>) -> String {
    if reviewer.is_some_and(|r| r.eq_ignore_ascii_case(author)) { "by the reviewer".into() } else { format!("by @{author}") }
}

/// Who reviews and who wrote the PRs: the reviewer often reviews their own (agent-written) PRs,
/// where there's no one else to ask.
fn people(context: &Context) -> String {
    let Some(reviewer) = context.reviewer.as_deref() else {
        return String::new();
    };
    let own = |a: &String| a.eq_ignore_ascii_case(reviewer);
    let own_work = "they wrote them (often through their own coding agents), so there's no other author to ask: don't \
                    suggest asking the author or waiting for their answer; find it out from the code, or say what's \
                    unclear and how to check it. Their review comments there are notes for themselves and the agents \
                    that write their code";
    if !context.authors.is_empty() && context.authors.iter().all(own) {
        format!("The reviewer is @{reviewer}, and every PR of the stack is theirs: {own_work}.\n\n")
    } else if context.authors.iter().any(own) {
        format!(
            "The reviewer is @{reviewer}. Each PR below names its author. The ones \"by the reviewer\" are their own: \
             {own_work}. Questions for the other PRs' authors go into review comments.\n\n"
        )
    } else {
        format!(
            "The reviewer is @{reviewer}; the PRs are someone else's (each PR below names its author). Questions for \
             an author go into review comments.\n\n"
        )
    }
}

/// A pending draft as the assistant is shown it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedDraft {
    pub id: String,
    /// Where it is, e.g. "src/app.ts L42–45 in #12".
    pub label: String,
    pub body: String,
    pub by_assistant: bool,
    pub other_agent: bool,
}

/// The review's drafts by the refs a thread's assistant knows them by ("d1", ...).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftRef {
    pub name: String,
    pub draft: String,
    /// Its text as the assistant last saw it (listed or written); `None` when the last listing
    /// didn't have it.
    pub seen: Option<String>,
}

/// The `list_drafts` answer; records what the assistant is shown (each draft gets a ref the
/// first time it's listed, and keeps it for the thread).
pub fn draft_listing(refs: &mut Vec<DraftRef>, drafts: &[ListedDraft]) -> String {
    refs.iter_mut().for_each(|r| r.seen = None);
    if drafts.is_empty() {
        return "The review has no draft comments.\n".into();
    }
    let mut text = String::from("The review's draft comments (not posted yet), by ref:\n");
    for draft in drafts {
        let name = draft_ref(refs, &draft.id, &draft.body);
        let author = if draft.by_assistant { "you" } else if draft.other_agent { "another agent" } else { "the reviewer" };
        text.push_str(&format!("\n[{name}] {} — by {author}:\n", draft.label));
        for line in draft.body.lines() {
            text.push_str(&format!("> {line}\n"));
        }
    }
    text
}

/// The ref of `draft` (a new one if it has none yet), noting that the assistant has seen `body`.
pub fn draft_ref(refs: &mut Vec<DraftRef>, draft: &str, body: &str) -> String {
    match refs.iter_mut().find(|r| r.draft == draft) {
        Some(known) => {
            known.seen = Some(body.to_string());
            known.name.clone()
        }
        None => {
            let name = format!("d{}", refs.len() + 1);
            refs.push(DraftRef { name: name.clone(), draft: draft.to_string(), seen: Some(body.to_string()) });
            name
        }
    }
}

/// Where a draft is, for the assistant and the reviewer: "src/app.ts L42–45 in #12".
pub fn draft_label(kind: crate::drafts::DraftKind, path: Option<&str>, lines: Option<(u32, u32)>, pr: u64) -> String {
    use crate::drafts::DraftKind;
    let path = path.unwrap_or("?");
    match (kind, lines) {
        (DraftKind::Summary, _) => format!("the review summary of #{pr}"),
        (DraftKind::Reply, _) => format!("a reply in a thread on {path} in #{pr}"),
        (DraftKind::File, _) => format!("{path} (whole file) in #{pr}"),
        (_, Some((start, end))) if start < end => format!("{path} L{start}–{end} in #{pr}"),
        (_, Some((_, end))) => format!("{path} L{end} in #{pr}"),
        (_, None) => format!("{path} (outdated lines) in #{pr}"),
    }
}

/// The diff of `paths` (all the names of one file) between two commits, cut at `limit` bytes.
pub fn diff_text(git: &crate::git::Git, from: &str, to: &str, paths: &[&str], limit: usize) -> Result<String> {
    let specs: Vec<String> = paths.iter().map(|p| format!(":(literal){p}")).collect();
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "-M", from, to, "--"];
    args.extend(specs.iter().map(String::as_str));
    let out = git.run(&args)?;
    let mut text = String::from_utf8_lossy(&out).into_owned();
    if text.len() > limit {
        let cut = (0..=limit).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
        text.truncate(cut);
        text.push_str("\n… (diff cut here; read the file in the checkout for the rest)");
    }
    Ok(text)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CommentAction {
    #[default]
    Add,
    Suggest,
    Resolve,
    SuggestResolve,
    Propose,
    Edit,
    Delete,
}

/// A review tool call that changed (or failed to change) a draft, as the reviewer is shown it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CommentOutcome {
    #[serde(default)]
    pub action: CommentAction,
    /// A new comment's place, as the assistant asked for it.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub lines: Option<(u32, u32)>,
    /// The draft's ref ("d3"), and where the draft is.
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    /// The text added or written (not for deletes).
    #[serde(default)]
    pub body: Option<String>,
    /// Local draft or proposal ID, unchanged on acceptance.
    pub draft: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Message {
    /// "user" or "assistant".
    pub role: String,
    pub text: String,
    pub at: i64,
    /// Set on a failed assistant turn.
    #[serde(default)]
    pub error: bool,
    /// Set on a failed turn caused by the CLI's sign-in (offers to sign in again).
    #[serde(default)]
    pub sign_in: bool,
    /// What the assistant did to the review's drafts during the turn, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub comments: Vec<CommentOutcome>,
    /// The lines the reviewer attached to a question.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lines: Vec<Selection>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum WalkthroughRole {
    Planner,
    /// Zero-based index into the plan in reading order.
    Block { plan: WalkthroughPlan, index: usize },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WalkthroughPlan {
    pub goal: String,
    pub blocks: Vec<WalkthroughBlock>,
    pub excluded: Vec<String>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub exclusion_reasons: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PlanChange {
    pub id: String,
    pub reason: String,
    pub plan: WalkthroughPlan,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WalkthroughBlock {
    pub title: String,
    pub description: String,
    pub files: Vec<WalkthroughLocation>,
}

/// One non-local fact can matter at several places in the diff.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReadingNote {
    pub title: String,
    pub context: String,
    pub locations: Vec<WalkthroughLocation>,
}

/// Plain paths keep existing whole-file plans readable.
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WalkthroughLocation {
    File(String),
    Lines { path: String, side: crate::github::Side, start_line: u32, end_line: u32 },
}

impl WalkthroughLocation {
    pub(crate) fn covers(&self, stop: &Self) -> bool {
        self.path() == stop.path() && match (self, stop) {
            (Self::File(_), _) => true,
            (Self::Lines { side, start_line, end_line, .. }, Self::Lines { side: s, start_line: a, end_line: b, .. }) => {
                side == s && start_line <= a && b <= end_line
            }
            _ => false,
        }
    }

    pub fn path(&self) -> &str {
        match self {
            Self::File(path) | Self::Lines { path, .. } => path,
        }
    }
}

impl Thread {
    pub(crate) fn block_id(&self, index: usize) -> String {
        // Planners cached before block IDs existed have an immutable address per slot until revised.
        self.block_ids.get(index).cloned().unwrap_or_else(|| format!("{}:{index}", self.id))
    }
}

impl WalkthroughRole {
    pub(crate) fn instructions(&self) -> crate::Result<String> {
        match self {
            Self::Planner => Ok("You are the review walkthrough planner. Read every PR in view with `read_pull_request`, and the issues it closes or mentions with `read_issue`. Identify the intended behavior from them. \
                Cite sources (link the issue if known), flag missing evidence and prefer the reviewer's latest analysis to bot triage. \
                Check existing drafts and inspect the full net diff, including deletions, tests and leftover code, regardless of commits or filters. \
                Use the fewest independently reviewable blocks. One block is enough for one behavior. Keep related methods, callers and their tests together. \
                Never split a method or function across blocks, even when separate hunks or both sides of the diff change it. Merge blocks that need the same method. \
                Call `set_plan` with the goal, uniquely titled blocks in reading order, one or two sentences of scope per block, and ordered locations. \
                Assign whole files by path, production before tests. Only use ranges from `file_diff` when a file contains independent changes. Include each affected method in full. \
                List any excluded path once in excluded with its reason in exclusion_reasons. Correct any validation errors. \
                Stop at the overview; don't review the blocks yet. For revisions use `propose_plan_change` unless the reviewer explicitly instructed that exact change. \
                For an explicit instruction, call `set_plan` with the current reviewer message ID from read_conversation or the delegated original_message_id after checking original_text. Questions are not instructions.".into()),
            Self::Block { plan, index } => {
                let block = plan.blocks.get(*index).ok_or_else(|| crate::Error::Assistant("no such walkthrough block".into()))?;
                Ok(format!("You are reviewing walkthrough block {}: {}. Whole plan in reading order: {}\n\
                    Review the full assignment with `file_diff`. Trace real callers, downstream consumers, tests and constraints beyond the diff. Use `set_locations` for the few facts a reader cannot see in the code itself. \
                    Check `list_findings` and existing drafts before commenting. Record new evidence with `update_finding`, linking the comment ref or proposal ID. Do not repeat dismissed feedback without new evidence. \
                    In chat, lead with why the change matters to those callers or which constraint explains the design. Skip code narration. Cite evidence and distinguish inferred intent from documented reasons. Follow with numbered findings and recommendations if any. \
                    Verify against primary sources and reachable paths. Distinguish introduced problems, widened exposure, pre-existing issues, mitigations and cleared suspicions.",
                    index + 1, block.title, serde_json::to_string(plan).expect("serializable walkthrough plan")))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentMessage {
    #[serde(skip)]
    pub seq: i64,
    #[serde(default)]
    pub(crate) chains: Vec<String>,
    pub sender: String,
    pub recipient: String,
    pub text: String,
    pub intent: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_text: Option<String>,
}

/// A conversation, stored locally per repo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    pub repo: String,
    /// PR numbers of the range it was started on.
    pub prs: Vec<u64>,
    pub provider: Provider,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walkthrough: Option<WalkthroughRole>,
    /// Head of the range when this walkthrough thread started, even after follow-ups.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub walkthrough_head: Option<String>,
    #[serde(default)]
    pub previous_head: Option<String>,
    #[serde(default)]
    pub assessment: Option<BlockAssessment>,
    #[serde(default)]
    pub revised: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    /// Block IDs whose assignments need another look on this head.
    #[serde(default)]
    pub changed_blocks: Vec<String>,
    /// Newly added paths the planner may distribute without regrouping existing work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reload_scope: Option<Vec<String>>,
    /// Pre-note walkthroughs can still resume at the saved anchor until notes are generated.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<WalkthroughLocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reading_notes: Option<Vec<ReadingNote>>,
    /// Latest validated plan published by this planner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<WalkthroughPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_change: Option<PlanChange>,
    /// Review summaries this planner wrote for the loaded head, by PR number.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub summaries: std::collections::BTreeMap<u64, String>,
    /// Reserved thread IDs for the planner's blocks, in plan order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub block_ids: Vec<String>,
    /// The lines of its first question, in conversations from before lines were attached to any
    /// question (see `anchors`).
    pub selection: Option<ThreadAnchor>,
    /// The lines attached to its questions, for the gutter markers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<ThreadAnchor>,
    pub messages: Vec<Message>,
    /// Both directions, in send order. Hydrated from the mailbox, not written back with turns.
    #[serde(skip)]
    pub agent_messages: Vec<AgentMessage>,
    /// Last undelivered mailbox sequence, or zero. Read alongside agent_messages.
    #[serde(skip)]
    pub pending_mail: i64,
    pub created_at: i64,
    /// The review context while no turn has succeeded yet, so asking again still sends it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsent_context: Option<Context>,
    /// The drafts the assistant was shown, by ref (it edits and deletes them by ref).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub draft_refs: Vec<DraftRef>,
    /// What its assistant was last told about the other repositories.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contexts: Vec<SeenContext>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct BlockAssessment {
    pub impact: Impact,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Impact {
    FeedbackApplied,
    Mechanical,
    NoImpact,
    NeedsReview,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub id: String,
    pub title: String,
    pub evidence: String,
    pub status: String,
    pub draft: Option<String>,
    pub at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadAnchor {
    pub path: String,
    /// Stack index of the PR the lines belong to, and the lines in that PR's diff.
    pub pr_index: usize,
    pub side: crate::github::Side,
    pub start_line: u32,
    pub end_line: u32,
    /// Head lines in the view it was asked from (for gutter markers).
    pub head_start: Option<u32>,
    pub head_end: Option<u32>,
}

/// A read-only checkout of `commit` for the assistant, reused per commit. The clone's blobs for
/// that tree are fetched first (`hydrate`), so checking out doesn't fetch file by file.
pub fn worktree(git: &crate::git::Git, root: &Path, commit: &str) -> Result<PathBuf> {
    let dir = root.join(&commit[..commit.len().min(16)]);
    if dir.join(".git").exists() {
        return Ok(dir);
    }
    std::fs::create_dir_all(root)?;
    git.run(&["worktree", "prune"])?;
    git.run(&["worktree", "add", "--detach", "--force", &dir.to_string_lossy(), commit])?;
    Ok(dir)
}
