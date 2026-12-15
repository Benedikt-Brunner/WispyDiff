//! `.wispy.toml`: settings a repository commits for everyone who reviews it with WispyDiff.
//! Version 1 names other repositories ("context") the assistant gets read-only checkouts of,
//! e.g. the framework a repo's plugins build on:
//!
//! ```toml
//! version = 1
//!
//! [[context]]
//! name = "shopware-6.7"
//! repo = "shopware/shopware"      # GitHub (may be private), or url = "https://…" (public)
//! ref = "6.7.x"                   # branch, tag or full commit SHA; default: the default branch
//! description = "The Shopware platform the plugins run on"
//! paths = ["src/Core"]            # only these folders (default: the whole repo)
//! ```
//!
//! It's read at the head of the PRs in view. Problems never block anything: broken entries are
//! left out and named in [`Config::problems`].

use serde::{Deserialize, Serialize};

use crate::git::Git;

/// Where the file lives in the reviewed repository.
pub const CONFIG_FILE: &str = ".wispy.toml";
/// The layout this build reads.
pub const VERSION: i64 = 1;

/// Where an external repository comes from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Source {
    /// A github.com repository, fetched with the app's GitHub token (so it may be private).
    GitHub { owner: String, repo: String },
    /// A public repository anywhere, fetched anonymously (`https://` only).
    Url(String),
}

impl Source {
    /// "shopware/shopware", or the URL.
    pub fn label(&self) -> String {
        match self {
            Source::GitHub { owner, repo } => format!("{owner}/{repo}"),
            Source::Url(url) => url.clone(),
        }
    }
}

/// One external repository the assistant gets a read-only checkout of.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextEntry {
    /// What the prompt, the panel and `wait_for_context` call it (unique in the file).
    pub name: String,
    pub source: Source,
    /// Branch, tag or full commit SHA; `None`: the repository's default branch.
    pub git_ref: Option<String>,
    pub description: Option<String>,
    /// Only these folders or files are checked out; empty: the whole repository.
    pub paths: Vec<String>,
}

impl ContextEntry {
    /// "shopware/shopware @ 6.7.x" (the default branch: no `@`).
    pub fn label(&self) -> String {
        match &self.git_ref {
            Some(r) => format!("{} @ {r}", self.source.label()),
            None => self.source.label(),
        }
    }
}

/// What a `.wispy.toml` says, as far as it could be read.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    pub contexts: Vec<ContextEntry>,
    /// What's wrong with the file, one sentence each (the entries concerned are left out).
    pub problems: Vec<String>,
}

/// The configuration at `commit` of `git`'s repository; empty when the file isn't there. Err
/// when git can't tell (e.g. offline, its blob not downloaded): see [`read_or_problem`].
pub fn read(git: &Git, commit: &str) -> crate::Result<Config> {
    let listed = git.run(&["ls-tree", "--name-only", commit, "--", CONFIG_FILE])?;
    if listed.is_empty() {
        return Ok(Config::default());
    }
    let bytes = git.run(&["cat-file", "blob", &format!("{commit}:{CONFIG_FILE}")])?;
    Ok(parse(&String::from_utf8_lossy(&bytes)))
}

/// Like [`read`], with a failure to read the file as its only problem.
pub fn read_or_problem(git: &Git, commit: &str) -> Config {
    read(git, commit).unwrap_or_else(|e| problem(format!("{CONFIG_FILE} couldn't be read: {e}")))
}

fn problem(text: String) -> Config {
    Config { contexts: Vec::new(), problems: vec![text] }
}

/// Parses a `.wispy.toml`.
pub fn parse(text: &str) -> Config {
    let table: toml::Table = match text.parse() {
        Ok(table) => table,
        Err(e) => {
            let reason = e.message().trim_end_matches('.').to_string();
            return problem(format!("{CONFIG_FILE} isn't valid TOML: {reason}"));
        }
    };
    match table.get("version") {
        None => return problem(format!("{CONFIG_FILE} has no `version`; version {VERSION} starts with `version = {VERSION}`")),
        Some(toml::Value::Integer(VERSION)) => {}
        Some(toml::Value::Integer(other)) => {
            return problem(format!("{CONFIG_FILE} is version {other}, which this WispyDiff can't read (it reads version {VERSION}); update WispyDiff"));
        }
        Some(_) => return problem(format!("{CONFIG_FILE}'s `version` isn't a number")),
    }
    let mut config = Config::default();
    for key in table.keys().filter(|k| !matches!(k.as_str(), "version" | "context")) {
        config.problems.push(format!("{CONFIG_FILE}: unknown setting `{key}` (ignored)"));
    }
    let entries = match table.get("context") {
        None => return config,
        Some(toml::Value::Array(entries)) => entries,
        Some(_) => {
            config.problems.push(format!("{CONFIG_FILE}: `context` must be a list of `[[context]]` tables"));
            return config;
        }
    };
    for (i, entry) in entries.iter().enumerate() {
        let Some(entry) = entry.as_table() else {
            config.problems.push(format!("{CONFIG_FILE}: context entry {} isn't a table", i + 1));
            continue;
        };
        match context_entry(entry, &mut config.problems) {
            Ok(parsed) if config.contexts.iter().any(|c| c.name == parsed.name) => {
                config.problems.push(format!("{CONFIG_FILE}: context `{}` is named twice (the second is left out)", parsed.name));
            }
            Ok(parsed) => config.contexts.push(parsed),
            Err(why) => config.problems.push(format!("{CONFIG_FILE}: context entry {} left out: {why}", i + 1)),
        }
    }
    config
}

fn context_entry(entry: &toml::Table, problems: &mut Vec<String>) -> Result<ContextEntry, String> {
    let string = |key: &str| -> Result<Option<String>, String> {
        match entry.get(key) {
            None => Ok(None),
            Some(toml::Value::String(s)) => Ok(Some(s.trim().to_string())),
            Some(_) => Err(format!("`{key}` must be a string")),
        }
    };
    let name = string("name")?.ok_or("it has no `name`")?;
    let valid_name = !name.is_empty() && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if !valid_name {
        return Err(format!("name `{name}` may only use a–z, 0–9, `.`, `_` and `-`"));
    }
    let source = match (string("repo")?, string("url")?) {
        (Some(_), Some(_)) => return Err(format!("`{name}` has both `repo` and `url`; give one")),
        (None, None) => return Err(format!("`{name}` needs `repo = \"owner/name\"` (GitHub) or `url = \"https://…\"`")),
        (Some(repo), None) => github_source(&repo).ok_or_else(|| format!("`{name}`: repo `{repo}` isn't `owner/name`"))?,
        (None, Some(url)) => url_source(&url).map_err(|why| format!("`{name}`: {why}"))?,
    };
    let git_ref = match string("ref")? {
        Some(r) if !valid_ref(&r) => return Err(format!("`{name}`: `{r}` isn't a branch, tag or commit name")),
        other => other,
    };
    let description = string("description")?.filter(|d| !d.is_empty());
    let paths = match entry.get("paths") {
        None => Vec::new(),
        Some(toml::Value::Array(items)) => {
            let mut paths = Vec::new();
            for item in items {
                let path = item.as_str().map(|p| p.trim().trim_end_matches('/').trim_start_matches("./").to_string());
                match path {
                    Some(p) if valid_path(&p) => paths.push(p),
                    _ => return Err(format!("`{name}`: `paths` must list folders or files inside the repository")),
                }
            }
            paths
        }
        Some(_) => return Err(format!("`{name}`: `paths` must be a list")),
    };
    for key in entry.keys().filter(|k| !matches!(k.as_str(), "name" | "repo" | "url" | "ref" | "description" | "paths")) {
        problems.push(format!("{CONFIG_FILE}: unknown setting `{key}` in context `{name}` (ignored)"));
    }
    Ok(ContextEntry { name, source, git_ref, description, paths })
}

fn github_source(repo: &str) -> Option<Source> {
    let repo = repo.strip_prefix("https://github.com/").unwrap_or(repo).trim_end_matches(".git").trim_end_matches('/');
    let (owner, name) = repo.split_once('/')?;
    let part = |s: &str| !s.is_empty() && !s.starts_with('.') && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    (part(owner) && part(name)).then(|| Source::GitHub { owner: owner.into(), repo: name.into() })
}

fn url_source(url: &str) -> Result<Source, String> {
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(format!("`{url}` isn't an https:// URL"));
    };
    let host = rest.split('/').next().unwrap_or_default();
    if host.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("`{url}` isn't a URL"));
    }
    if host.contains('@') {
        return Err("URLs can't carry credentials; private repositories have to be on GitHub".into());
    }
    // GitHub URLs get the token, like `repo = "owner/name"`.
    if host.eq_ignore_ascii_case("github.com") {
        if let Some(source) = github_source(rest.split_once('/').map_or("", |(_, p)| p)) {
            return Ok(source);
        }
    }
    Ok(Source::Url(url.to_string()))
}

/// A name git takes as a branch, tag or commit (and nothing that reads as an option or refspec).
fn valid_ref(r: &str) -> bool {
    !r.is_empty()
        && !r.starts_with(['-', '/', '.'])
        && !r.ends_with(['/', '.'])
        && !r.ends_with(".lock")
        && !r.contains("..")
        && !r.contains("//")
        && !r.contains("@{")
        && !r.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, ':' | '~' | '^' | '?' | '*' | '[' | '\\'))
}

fn valid_path(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('/') && !p.split('/').any(|part| part.is_empty() || part == "." || part == "..") && !p.starts_with(':')
}

/// A full commit SHA (fetched as such rather than as a branch or tag).
pub fn is_commit(r: &str) -> bool {
    r.len() == 40 && r.chars().all(|c| c.is_ascii_hexdigit())
}
