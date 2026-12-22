//! Minimal, stateful fake of the GitHub endpoints WispyDiff calls: PRs, stack lookups, review
//! threads (GraphQL), posting reviews, file comments, replies and resolves, merging and marking
//! drafts ready for review.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

use crate::{run_git, Fixture, FixturePr};

#[derive(Default)]
struct State {
    /// PR number → review threads in GitHub's GraphQL shape.
    threads: HashMap<u64, Vec<Value>>,
    /// PR number → review bodies.
    reviews: HashMap<u64, Vec<String>>,
    /// PR number → bodies of every review comment (for reconciliation lookups).
    comments: HashMap<u64, Vec<String>>,
    /// PR number → the user's latest review (`viewerLatestReview`).
    latest_review: HashMap<u64, Value>,
    /// Merges asked for, in order: `{ number, auto, method, title, body, head }` (`GET /__merges`).
    merges: Vec<Value>,
    next_id: u64,
    /// Simulated network outage: every request is dropped without a response.
    offline: bool,
    /// Hidden PRs are served too (`GET /__branch`).
    branch: bool,
    /// PRs someone enabled auto-merge on outside the app (`GET /__auto-merge/N`).
    auto_merge: Vec<u64>,
    /// Draft PRs (`GET /__draft/N`); marking one ready for review takes it out.
    drafts: Vec<u64>,
    /// PRs the app marked ready for review, in order (`GET /__ready`).
    ready: Vec<u64>,
    /// Commit → the PR it closed when merged (`GET /__merged/<sha>/N`): a squash commit.
    merged: HashMap<String, u64>,
}

impl State {
    /// Whether auto-merge is enabled on PR `number` (by the app or, as seeded, elsewhere).
    fn auto_merge(&self, number: u64) -> bool {
        self.auto_merge.contains(&number) || self.merges.iter().any(|m| m["number"] == json!(number) && m["auto"] == json!(true))
    }

    fn draft(&self, number: u64) -> bool {
        self.drafts.contains(&number)
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn comment(&mut self, pr: u64, author: &str, body: &str) -> Value {
        let id = self.id();
        self.comments.entry(pr).or_default().push(body.to_string());
        json!({
            "id": format!("PRRC_{id}"), "databaseId": id, "body": body, "bodyHTML": body_html(body), "isMinimized": false, "createdAt": "2026-09-30T10:00:00Z",
            "url": format!("https://github.com/wispy/fixture/pull/{pr}#discussion_r{id}"), "author": { "login": author }
        })
    }

    fn thread(&mut self, pr: u64, path: &str, line: Option<u64>, start: Option<u64>, side: &str, file_level: bool, first: Value) {
        let id = self.id();
        self.threads.entry(pr).or_default().push(json!({
            "id": format!("PRRT_{id}"), "isResolved": false, "isOutdated": false, "path": path,
            "line": line, "startLine": start, "originalLine": line, "diffSide": side,
            "subjectType": if file_level { "FILE" } else { "LINE" },
            "comments": { "nodes": [first] }
        }));
    }
}

/// A stand-in for GitHub's Markdown rendering: paragraphs of escaped text, HTML comments dropped,
/// `**bold**` as `<strong>`.
fn body_html(body: &str) -> String {
    let mut text = body.to_string();
    while let Some(start) = text.find("<!--") {
        let end = text[start..].find("-->").map_or(text.len(), |e| start + e + 3);
        text.replace_range(start..end, "");
    }
    let escaped = text.trim().replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    let bold = escaped.split("**").enumerate().map(|(i, part)| if i % 2 == 1 { format!("<strong>{part}</strong>") } else { part.to_string() });
    let html: String = bold.collect();
    html.split("\n\n").map(|p| format!("<p>{}</p>", p.replace('\n', "<br>\n"))).collect()
}

pub fn serve(fixture: Fixture, port: u16) {
    let listener = TcpListener::bind(("127.0.0.1", port)).unwrap_or_else(|e| panic!("bind 127.0.0.1:{port}: {e}"));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(port);
    eprintln!("fake GitHub API for {}/{} on http://127.0.0.1:{port}", fixture.owner, fixture.repo);
    // `--port 0` picks a free port; callers read it from this line (the server is listening by now).
    {
        use std::io::Write;
        let mut out = std::io::stdout();
        let _ = writeln!(out, "port {port}");
        let _ = out.flush();
    }
    let state = Arc::new(Mutex::new(seed(&fixture)));
    let fixture = Arc::new(fixture);
    for stream in listener.incoming().flatten() {
        let (fixture, state) = (fixture.clone(), state.clone());
        std::thread::spawn(move || handle(stream, &fixture, &state));
    }
}

/// A teammate's open thread on the first line PR 2 adds, so there's something to reply to.
fn seed(fixture: &Fixture) -> State {
    let mut state = State::default();
    let Some(pr) = fixture.prs.iter().find(|p| p.number == 2) else { return state };
    let diff = run_git(&fixture.origin, &["diff", "-U0", &pr.base_ref, &pr.head_ref, "--", "src/Module0/Service0.php"]);
    let line = diff
        .lines()
        .find_map(|l| l.strip_prefix("@@ ")?.split(" +").nth(1)?.split([',', ' ']).next()?.parse::<u64>().ok());
    if let Some(line) = line {
        let first = state.comment(2, "teammate", "Is this **threshold** right?");
        state.thread(2, "src/Module0/Service0.php", Some(line), None, "RIGHT", false, first);
    }
    state
}

fn handle(mut stream: TcpStream, fixture: &Fixture, state: &Mutex<State>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).is_err() {
        return;
    }
    let mut length = 0usize;
    let mut header = String::new();
    while reader.read_line(&mut header).map(|n| n > 0).unwrap_or(false) && header != "\r\n" {
        if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap_or(0);
        }
        header.clear();
    }
    let mut body = vec![0u8; length];
    if length > 0 && reader.read_exact(&mut body).is_err() {
        return;
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);

    let mut parts = request_line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
    {
        let mut state = state.lock().unwrap();
        if target == "/__merges" || target == "/__ready" {
            let response = if target == "/__ready" { json!(state.ready).to_string() } else { Value::Array(state.merges.clone()).to_string() };
            let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}", response.len());
            return;
        }
        match target {
            "/__branch" => state.branch = true,
            "/__offline" => state.offline = true,
            "/__online" => state.offline = false,
            _ if target.starts_with("/__merged/") => {
                if let Some((sha, number)) = target["/__merged/".len()..].split_once('/') {
                    state.merged.insert(sha.to_string(), number.parse().unwrap_or(0));
                }
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                return;
            }
            // `/__reviewed/<number>/<oid>`: the user's latest review is on that commit (`head`:
            // the PR's current head), submitted from another client.
            _ if target.starts_with("/__reviewed/") => {
                if let Some((number, oid)) = target["/__reviewed/".len()..].split_once('/') {
                    let number: u64 = number.parse().unwrap_or(0);
                    let oid = if oid == "head" { run_git(&fixture.origin, &["rev-parse", &format!("refs/pull/{number}/head")]) } else { oid.to_string() };
                    state.latest_review.insert(number, json!({ "state": "APPROVED", "submittedAt": "2026-09-29T10:00:00Z", "commit": { "oid": oid } }));
                }
            }
            _ if target.starts_with("/__draft/") => {
                if let Ok(number) = target["/__draft/".len()..].parse() {
                    state.drafts.push(number);
                }
            }
            _ if target.starts_with("/__auto-merge/") => {
                if let Ok(number) = target["/__auto-merge/".len()..].parse() {
                    state.auto_merge.push(number);
                }
            }
            _ if state.offline => return, // drop the connection, like a dead network
            _ => {}
        }
    }
    let (status, response) = route(method, target, &body, fixture, &mut state.lock().unwrap());
    let response = response.to_string();
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
        response.len()
    );
}

fn route(method: &str, target: &str, body: &Value, fixture: &Fixture, state: &mut State) -> (&'static str, Value) {
    // Hidden PRs don't exist until turned on.
    let shown;
    let fixture = if fixture.prs.iter().any(|pr| pr.hidden && !state.branch) {
        shown = Fixture {
            owner: fixture.owner.clone(),
            repo: fixture.repo.clone(),
            origin: fixture.origin.clone(),
            prs: fixture.prs.iter().filter(|pr| !pr.hidden).map(FixturePr::clone).collect(),
        };
        &shown
    } else {
        fixture
    };
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let param = |key: &str| query.split('&').find_map(|pair| pair.strip_prefix(key)?.strip_prefix('=')).map(decode);
    let pulls = format!("/repos/{}/{}/pulls", fixture.owner, fixture.repo);
    let not_found = ("404 Not Found", json!({ "message": "Not Found" }));

    if path == "/user" {
        return ("200 OK", json!({ "login": "you" }));
    }
    if path == "/graphql" {
        return graphql(body, fixture, state);
    }
    if path == format!("/repos/{}/{}", fixture.owner, fixture.repo) {
        return ("200 OK", json!({ "id": 4242, "full_name": format!("{}/{}", fixture.owner, fixture.repo) }));
    }
    if (method, path) == ("POST", "/user-attachments/assets") {
        if param("repository_id").as_deref() != Some("4242") || !param("content_type").is_some_and(|t| t.starts_with("image/")) {
            return ("422 Unprocessable Entity", json!({ "message": "Bad upload" }));
        }
        let id = state.id();
        return ("201 Created", json!({ "url": format!("https://github.com/user-attachments/assets/fixture-{id}") }));
    }
    if path == pulls {
        let owner_prefix = format!("{}:", fixture.owner);
        let head = param("head").map(|h| h.strip_prefix(&owner_prefix).map(str::to_string).unwrap_or(h));
        let base = param("base");
        let matching: Vec<Value> = fixture
            .prs
            .iter()
            .filter(|pr| head.as_ref().is_none_or(|h| &pr.head_ref == h))
            .filter(|pr| base.as_ref().is_none_or(|b| &pr.base_ref == b))
            .map(|pr| pull_json(pr, fixture, state))
            .collect();
        return ("200 OK", Value::Array(matching));
    }
    if let Some(sha) = path.strip_prefix(&format!("/repos/{}/{}/commits/", fixture.owner, fixture.repo)).and_then(|r| r.strip_suffix("/pulls")) {
        return ("200 OK", commit_pulls(sha, fixture, state));
    }
    let Some(rest) = path.strip_prefix(&format!("{pulls}/")) else { return not_found };
    let mut segments = rest.split('/');
    let Some(number) = segments.next().and_then(|n| n.parse::<u64>().ok()) else { return not_found };
    let Some(pr) = fixture.prs.iter().find(|pr| pr.number == number) else { return not_found };
    let text = |key: &str| body[key].as_str().unwrap_or_default().to_string();

    match (method, segments.next(), segments.next(), segments.next()) {
        ("GET", None, _, _) => ("200 OK", pull_json(pr, fixture, state)),
        ("GET", Some("reviews"), None, _) => {
            let reviews: Vec<Value> = state.reviews.get(&number).into_iter().flatten().enumerate().map(|(i, b)| json!({ "id": i + 1, "body": b })).collect();
            ("200 OK", Value::Array(reviews))
        }
        ("GET", Some("comments"), None, _) => {
            let comments: Vec<Value> = state.comments.get(&number).into_iter().flatten().map(|b| json!({ "body": b })).collect();
            ("200 OK", Value::Array(comments))
        }
        ("POST", Some("reviews"), None, _) => {
            if text("event").is_empty() || (body["comments"].as_array().is_none_or(Vec::is_empty) && text("body").trim().is_empty() && text("event") == "COMMENT") {
                return ("422 Unprocessable Entity", json!({ "message": "Review cannot be empty" }));
            }
            for c in body["comments"].as_array().into_iter().flatten() {
                let first = state.comment(number, "you", c["body"].as_str().unwrap_or_default());
                let side = c["side"].as_str().unwrap_or("RIGHT").to_string();
                state.thread(number, c["path"].as_str().unwrap_or_default(), c["line"].as_u64(), c["start_line"].as_u64(), &side, false, first);
            }
            state.reviews.entry(number).or_default().push(text("body"));
            let review_state = match text("event").as_str() {
                "APPROVE" => "APPROVED",
                "REQUEST_CHANGES" => "CHANGES_REQUESTED",
                _ => "COMMENTED",
            };
            state.latest_review.insert(
                number,
                json!({ "state": review_state, "submittedAt": "2026-09-30T10:00:00Z", "commit": { "oid": text("commit_id") } }),
            );
            let id = state.id();
            ("200 OK", json!({ "id": id, "state": text("event") }))
        }
        ("POST", Some("comments"), None, _) => {
            let first = state.comment(number, "you", &text("body"));
            let id = first["databaseId"].clone();
            state.thread(number, &text("path"), None, None, "RIGHT", true, first);
            ("201 Created", json!({ "id": id }))
        }
        ("POST", Some("comments"), Some(comment), Some("replies")) => {
            let Ok(parent) = comment.parse::<u64>() else { return not_found };
            let reply = state.comment(number, "you", &text("body"));
            let id = reply["databaseId"].clone();
            let thread = state.threads.get_mut(&number).into_iter().flatten().find(|t| {
                t["comments"]["nodes"].as_array().is_some_and(|c| c.iter().any(|c| c["databaseId"].as_u64() == Some(parent)))
            });
            match thread {
                Some(thread) => {
                    thread["comments"]["nodes"].as_array_mut().unwrap().push(reply);
                    ("201 Created", json!({ "id": id }))
                }
                None => not_found,
            }
        }
        _ => not_found,
    }
}

fn search_nodes(fixture: &Fixture, state: &State, numbers: &[u64]) -> Vec<Value> {
    fixture
        .prs
        .iter()
        .enumerate()
        .filter(|(_, pr)| numbers.contains(&pr.number))
        .map(|(i, pr)| {
            json!({
                "number": pr.number, "title": pr.title, "isDraft": state.draft(pr.number),
                "url": format!("https://github.com/{}/{}/pull/{}", fixture.owner, fixture.repo, pr.number),
                "updatedAt": format!("2026-09-{:02}T10:00:00Z", 10 + i),
                "headRefName": pr.head_ref, "baseRefName": pr.base_ref,
                "headRefOid": run_git(&fixture.origin, &["rev-parse", &format!("refs/pull/{}/head", pr.number)]),
                "author": { "login": if pr.number == 1 { "you" } else { "fixture-bot" } },
                "repository": { "nameWithOwner": format!("{}/{}", fixture.owner, fixture.repo) },
                "viewerLatestReview": state.latest_review.get(&pr.number).cloned().unwrap_or(Value::Null),
                "bodyHTML": body_html(&description(pr.number)),
                "autoMergeRequest": if state.auto_merge(pr.number) { json!({ "enabledAt": "2026-09-30T10:00:00Z" }) } else { Value::Null },
                // A made-up size: GitHub's count, which the app shows as it is.
                "additions": 120 * pr.number + 7, "deletions": 30 * pr.number + 2, "changedFiles": 10 + pr.number,
            })
        })
        .collect()
}

fn graphql(body: &Value, fixture: &Fixture, state: &mut State) -> (&'static str, Value) {
    let query = body["query"].as_str().unwrap_or_default();
    let variables = &body["variables"];
    if query.contains("resolveReviewThread") {
        let id = variables["id"].as_str().unwrap_or_default();
        for thread in state.threads.values_mut().flatten() {
            if thread["id"].as_str() == Some(id) {
                thread["isResolved"] = json!(true);
            }
        }
        return ("200 OK", json!({ "data": { "resolveReviewThread": { "thread": { "id": id, "isResolved": true } } } }));
    }
    if query.contains("issueOrPullRequest") {
        let number = variables["number"].as_u64().unwrap_or_default();
        let url = format!("https://github.com/{}/{}/issues/{number}", fixture.owner, fixture.repo);
        let comments = json!({ "totalCount": 1, "nodes": [
            { "body": "Reserved stock counts too.", "createdAt": "2026-09-29T10:00:00Z", "isMinimized": false, "author": { "login": "teammate" } }
        ] });
        let node = if let Some(pr) = fixture.prs.iter().find(|p| p.number == number) {
            json!({
                "__typename": "PullRequest", "title": pr.title, "body": description(number), "url": url, "createdAt": "2026-09-28T10:00:00Z",
                "prState": "OPEN", "isDraft": state.draft(number), "author": { "login": "teammate" }, "labels": { "nodes": [] }, "comments": comments,
                "closingIssuesReferences": { "nodes": [{ "number": 42, "title": "Check bin capacity", "state": "OPEN", "repository": { "nameWithOwner": format!("{}/{}", fixture.owner, fixture.repo) } }] },
                "reviews": { "nodes": [] }
            })
        } else if number == 42 {
            json!({
                "__typename": "Issue", "title": "Check bin capacity", "body": "A bin must never hold more than its capacity.", "url": url,
                "createdAt": "2026-09-27T10:00:00Z", "issueState": "OPEN", "author": { "login": "teammate" }, "labels": { "nodes": [{ "name": "bug" }] }, "comments": comments
            })
        } else {
            Value::Null
        };
        return ("200 OK", json!({ "data": { "repository": { "isPrivate": false, "issueOrPullRequest": node } } }));
    }
    if query.contains("viewerDefaultMergeMethod") {
        // #1 (yours, onto main) is green; the PRs above wait for checks.
        let number = variables["number"].as_u64().unwrap_or_default();
        let Some(pr) = fixture.prs.iter().find(|p| p.number == number) else {
            return ("200 OK", json!({ "data": { "repository": { "pullRequest": null } } }));
        };
        let green = number == 1;
        let auto = state.auto_merge(number);
        return (
            "200 OK",
            json!({ "data": { "repository": {
                "squashMergeAllowed": true, "mergeCommitAllowed": true, "rebaseMergeAllowed": false, "autoMergeAllowed": true, "viewerDefaultMergeMethod": "SQUASH",
                "defaultBranchRef": { "name": "main" },
                "pullRequest": {
                    "id": format!("PR_{number}"), "number": number, "title": pr.title, "state": "OPEN", "isDraft": state.draft(number),
                    "body": description(number),
                    "baseRefName": pr.base_ref, "mergeStateStatus": if state.draft(number) { "DRAFT" } else if green { "CLEAN" } else { "BLOCKED" },
                    "autoMergeRequest": if auto { json!({ "enabledAt": "2026-09-30T10:00:00Z" }) } else { Value::Null },
                    "commits": { "nodes": [{ "commit": { "statusCheckRollup": { "state": if green { "SUCCESS" } else { "PENDING" } } } }] }
                }
            } } }),
        );
    }
    if query.contains("markPullRequestReadyForReview(") {
        let number = variables["id"].as_str().and_then(|id| id.strip_prefix("PR_")).and_then(|n| n.parse::<u64>().ok()).unwrap_or_default();
        state.drafts.retain(|n| *n != number);
        state.ready.push(number);
        return ("200 OK", json!({ "data": { "markPullRequestReadyForReview": { "pullRequest": { "isDraft": false } } } }));
    }
    for (mutation, auto) in [("mergePullRequest(", false), ("enablePullRequestAutoMerge(", true)] {
        if query.contains(mutation) {
            let number = variables["id"].as_str().and_then(|id| id.strip_prefix("PR_")).and_then(|n| n.parse::<u64>().ok()).unwrap_or_default();
            state.merges.push(json!({
                "number": number, "auto": auto, "method": variables["method"], "title": variables["title"], "body": variables["body"], "head": variables["head"]
            }));
            return ("200 OK", json!({ "data": {} }));
        }
    }
    if query.contains("search(") {
        // Review requested on the stack's upper PRs and the solo PR; the bottom PR is "mine".
        let q = variables["q"].as_str().unwrap_or_default();
        let found: Vec<u64>;
        let numbers: &[u64] = if q.contains("review-requested:@me") {
            // As on GitHub, a review settles the request.
            let requested: &[u64] = if state.branch { &[2, 3, 4, 5, 6] } else { &[2, 3, 4, 5] };
            found = requested.iter().copied().filter(|n| !state.latest_review.contains_key(n)).collect();
            &found
        } else if q.contains("reviewed-by:@me") {
            found = state.latest_review.keys().copied().filter(|&n| n != 1).collect();
            &found
        } else if q.contains("author:@me") {
            &[1]
        } else {
            // Any other search (palette suggestions): every word that isn't a qualifier must be
            // in the title, or be the number.
            let words: Vec<String> = q.split_whitespace().filter(|w| !w.contains(':')).map(str::to_lowercase).collect();
            found = fixture
                .prs
                .iter()
                .filter(|pr| words.iter().all(|w| pr.title.to_lowercase().contains(w.as_str()) || pr.number.to_string() == *w))
                .map(|pr| pr.number)
                .collect();
            &found
        };
        let nodes = search_nodes(fixture, state, numbers);
        return ("200 OK", json!({ "data": { "search": { "nodes": nodes } } }));
    }
    if query.contains("reviewThreads") {
        let number = variables["number"].as_u64().unwrap_or_default();
        let nodes = state.threads.get(&number).cloned().unwrap_or_default();
        return (
            "200 OK",
            json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
                "pageInfo": { "hasNextPage": false, "endCursor": null }, "nodes": nodes
            } } } } }),
        );
    }
    ("200 OK", json!({ "errors": [{ "message": "unsupported query" }] }))
}

fn pull_json(pr: &FixturePr, fixture: &Fixture, state: &State) -> Value {
    let repo = json!({
        "clone_url": format!("file://{}", fixture.origin.display()),
        "full_name": format!("{}/{}", fixture.owner, fixture.repo),
        "default_branch": "main",
    });
    let base_sha = run_git(&fixture.origin, &["rev-parse", &pr.base_ref]);
    // Live, so tests can push to the fixture origin while the app runs.
    let head_sha = run_git(&fixture.origin, &["rev-parse", &format!("refs/pull/{}/head", pr.number)]);
    json!({
        "number": pr.number,
        "title": pr.title,
        "state": "open",
        "draft": state.draft(pr.number),
        "merged_at": null,
        "html_url": format!("https://github.com/{}/{}/pull/{}", fixture.owner, fixture.repo, pr.number),
        // As in the inbox search: #1 is yours.
        "user": { "login": if pr.number == 1 { "you" } else { "fixture-bot" } },
        "base": { "ref": pr.base_ref, "sha": base_sha, "repo": repo },
        "head": { "ref": pr.head_ref, "sha": head_sha, "repo": repo },
        "body": description(pr.number),
        "body_html": body_html(&description(pr.number)),
        "auto_merge": if state.auto_merge(pr.number) { json!({ "merge_method": "squash" }) } else { Value::Null },
    })
}

/// Every fixture PR's description (Markdown).
fn description(number: u64) -> String {
    format!(
        "Part **{number}** of the fixture stack.\n\nFixes #{}\n- Related to #7\n\nChanges:\n- Adds the module's services\n- Wires them into the container\n- Updates the templates\n- Adjusts the styles\n- Covers it with unit tests\n- Covers it with integration tests\n\nNo migration needed.",
        100 + number
    )
}

/// Minimal percent-decoding for branch names in query strings (`stack%2F1` → `stack/1`).
fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The PRs of a commit, as GitHub lists them: the one it closed (marked with `/__merged`), and
/// the open PRs that brought it in (on their branch, not on their base's).
fn commit_pulls(sha: &str, fixture: &Fixture, state: &State) -> Value {
    let html = |number: u64| format!("https://github.com/{}/{}/pull/{number}", fixture.owner, fixture.repo);
    let mut pulls = Vec::new();
    if let Some(&number) = state.merged.get(sha) {
        pulls.push(json!({ "number": number, "html_url": html(number), "state": "closed", "merged_at": "2026-09-01T10:00:00Z", "merge_commit_sha": sha }));
    }
    let contains = |r: &str| {
        std::process::Command::new("git")
            .current_dir(&fixture.origin)
            .args(["merge-base", "--is-ancestor", sha, r])
            .status()
            .is_ok_and(|s| s.success())
    };
    for pr in &fixture.prs {
        if contains(&pr.head_ref) && !contains(&pr.base_ref) {
            pulls.push(json!({ "number": pr.number, "html_url": html(pr.number), "state": "open", "merged_at": null, "merge_commit_sha": null }));
        }
    }
    Value::Array(pulls)
}
