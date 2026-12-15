//! Another repository the assistant reads, read-only, besides the reviewed one: one it asked for
//! (`request_repository`) and the reviewer allowed, e.g. the framework a repo's plugins build on.

use serde::{Deserialize, Serialize};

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
    /// "acme/framework", or the URL.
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
    /// What the prompt, the panel and `wait_for_context` call it (unique per reviewed repository).
    pub name: String,
    pub source: Source,
    /// Branch, tag or full commit SHA; `None`: the repository's default branch.
    pub git_ref: Option<String>,
    /// Only these folders or files are checked out; empty: the whole repository.
    pub paths: Vec<String>,
}

impl ContextEntry {
    /// "acme/framework @ 2.x" (the default branch: no `@`).
    pub fn label(&self) -> String {
        match &self.git_ref {
            Some(r) => format!("{} @ {r}", self.source.label()),
            None => self.source.label(),
        }
    }

    /// Whether both read the same checkout (repository, ref and paths), whatever they're named.
    pub fn same_checkout(&self, other: &ContextEntry) -> bool {
        self.source == other.source && self.git_ref == other.git_ref && self.paths == other.paths
    }
}

/// The entry for a repository the assistant asks to read (`request_repository`): `repo` is a
/// GitHub `owner/name` or an `https://` URL, checked so git can't read it as an option or a path outside the repository. It's named after
/// the repository (and ref), unlike every name in `taken`.
pub fn requested_entry(repo: &str, git_ref: Option<&str>, paths: &[String], taken: &[&str]) -> Result<ContextEntry, String> {
    let repo = repo.trim();
    let source = match repo.starts_with("https://") {
        true => url_source(repo)?,
        false => github_source(repo).ok_or_else(|| format!("`{repo}` isn't a GitHub `owner/name` or an https:// URL"))?,
    };
    let git_ref = match git_ref.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) if !valid_ref(r) => return Err(format!("`{r}` isn't a branch, tag or commit name")),
        other => other.map(str::to_string),
    };
    let mut clean = Vec::new();
    for path in paths {
        let path = path.trim().trim_end_matches('/').trim_start_matches("./").to_string();
        if !valid_path(&path) {
            return Err(format!("`{path}` isn't a folder or file inside the repository"));
        }
        if !clean.contains(&path) {
            clean.push(path);
        }
    }
    let entry = ContextEntry { name: String::new(), source, git_ref, paths: clean };
    Ok(ContextEntry { name: unique_name(&default_name(&entry), taken), ..entry })
}

/// "framework" or "framework-2.x": the repository's name and ref, as entry names are written.
fn default_name(entry: &ContextEntry) -> String {
    let label = entry.source.label();
    let repo = label.trim_end_matches('/').trim_end_matches(".git").rsplit('/').next().unwrap_or("repo").to_string();
    let raw = match &entry.git_ref {
        Some(r) if is_commit(r) => format!("{repo}-{}", &r[..7]),
        Some(r) => format!("{repo}-{r}"),
        None => repo,
    };
    let name: String = raw.to_ascii_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
    let name = name.trim_matches(['-', '.']).to_string();
    if name.is_empty() { "repo".into() } else { name }
}

/// `name`, or `name-2`, `name-3`, … when it's taken.
pub fn unique_name(name: &str, taken: &[&str]) -> String {
    if !taken.contains(&name) {
        return name.to_string();
    }
    (2..).map(|n| format!("{name}-{n}")).find(|n| !taken.contains(&n.as_str())).unwrap_or_default()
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
