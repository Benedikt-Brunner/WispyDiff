mod support;

use serde_json::{json, Value};
use support::{pull_request, OriginRepo};
use wiremock::matchers::{body_partial_json, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wispy_core::assistant::Provider;
use wispy_core::cache::Cache;
use wispy_core::github::GitHubClient;
use wispy_core::highlight::Highlighter;
use wispy_core::repo_store::RepoStore;
use wispy_core::service::{NewThread, PrService};
use wispy_core::stack::Stack;

async fn answer(server: &MockServer, owner: &str, number: u64, private: bool, node: Value) {
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .and(body_partial_json(json!({"variables":{"owner":owner, "number":number}})))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{"repository":{"isPrivate":private, "issueOrPullRequest":node}}})))
        .mount(server)
        .await;
}

fn comment(author: &str, at: &str, body: &str) -> Value {
    json!({"author":{"login":author}, "createdAt":at, "isMinimized":false, "body":body})
}

fn issue(title: &str, total: usize, comments: Vec<Value>) -> Value {
    json!({"__typename":"Issue", "title":title, "body":"A bin never holds more than fits.", "url":"https://github.com/acme/shop/issues/42",
        "createdAt":"2026-12-01T08:00:00Z", "issueState":"OPEN", "author":null, "labels":{"nodes":[{"name":"bug"}]},
        "comments":{"totalCount":total, "nodes":comments}})
}

#[tokio::test]
async fn agents_read_descriptions_and_comments_of_pull_requests_and_issues() {
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/fake-cli");
    let data = tempfile::tempdir().unwrap();
    // SAFETY: this is the only test in this binary, before starting the server.
    unsafe {
        std::env::set_var("WISPY_CLAUDE_BIN", fake.join("claude"));
        std::env::set_var("WISPY_FAKE_LOG", data.path().join("cli.log"));
    }
    let origin = OriginRepo::init();
    origin.write("a.txt", "base\n").commit("base");
    origin.checkout_new("s/1");
    origin.write("a.txt", "fixed\n").commit("change");
    origin.publish_pr(1, "s/1");
    let server = MockServer::start().await;
    let service = PrService::new(
        GitHubClient::new(server.uri(), "t").unwrap(),
        RepoStore::new(data.path().join("repos"), None),
        Cache::open(&data.path().join("cache.sqlite")).unwrap(),
        Highlighter::new(),
    );
    let snapshot = service.fetch(Stack { prs: vec![pull_request(1, "main", "s/1", &origin.url())], focus: 0, forks: vec![] }).unwrap();

    let mut hidden = comment("spam", "2026-12-02T09:30:00Z", "Buy now");
    hidden["isMinimized"] = true.into();
    answer(&server, "acme", 1, false, json!({"__typename":"PullRequest", "title":"Check capacity", "body":"Closes #42", "url":"u", "createdAt":"2026-12-02T08:00:00Z",
        "prState":"OPEN", "isDraft":true, "author":{"login":"mira"}, "labels":{"nodes":[]},
        "closingIssuesReferences":{"nodes":[{"number":42, "title":"Bins overflow", "state":"OPEN", "repository":{"nameWithOwner":"acme/shop"}}]},
        "reviews":{"nodes":[
            {"author":{"login":"jo"}, "submittedAt":"2026-12-02T09:00:00Z", "state":"CHANGES_REQUESTED", "body":"Cover the exact limit."},
            {"author":{"login":"jo"}, "submittedAt":"2026-12-02T09:10:00Z", "state":"COMMENTED", "body":""}]},
        "comments":{"totalCount":2, "nodes":[hidden, comment("mira", "2026-12-02T10:00:00Z", "Covered now.")]}})).await;
    // The newest page of a long discussion, whose texts are too much together.
    let long = |at: &str, letter: &str| comment("kim", at, &letter.repeat(25_000));
    answer(&server, "acme", 42, true, issue("Bins overflow", 7, vec![long("2026-12-03T01:00:00Z", "a"), long("2026-12-03T02:00:00Z", "b"), long("2026-12-03T03:00:00Z", "c")])).await;
    answer(&server, "library", 7, false, issue("Upstream bug", 0, vec![])).await;
    answer(&server, "stranger", 8, true, issue("Internal plans", 0, vec![])).await;
    answer(&server, "acme", 404, false, Value::Null).await;

    let steps = json!([
        ["read_pull_request", {"pr":1}],
        ["read_issue", {"issue":42}],
        ["read_issue", {"issue":7, "repo":"library/core"}],
        ["read_issue", {"issue":8, "repo":"stranger/secret"}],
        ["read_issue", {"issue":404}],
        ["read_issue", {"issue":42, "repo":"../user"}],
        ["read_issue", {}],
    ]);
    let new = NewThread { provider: Provider::Claude, model: None, effort: None, hidden: vec![] };
    let chat = service.ask(&snapshot, (0, 0), None, Some(new), &[], &format!("tools:{steps}"), |_| {}).unwrap();
    let lines: Vec<&str> = chat.messages[1].text.lines().map(|l| l.split_once(": ").unwrap().1).collect();
    assert_eq!(lines.len(), 7, "{lines:?}");

    let pr: Value = serde_json::from_str(lines[0]).unwrap();
    assert_eq!((&pr["kind"], &pr["id"], &pr["state"]), (&json!("pull request"), &json!("acme/shop#1"), &json!("draft")));
    assert_eq!(pr["description"], "Closes #42");
    assert_eq!(pr["closes"], json!([{"id":"acme/shop#42", "title":"Bins overflow", "state":"open"}]));
    assert_eq!(pr["comments"], json!([
        {"author":"jo", "at":"2026-12-02T09:00:00Z", "review":"changes_requested", "body":"Cover the exact limit."},
        {"author":"mira", "at":"2026-12-02T10:00:00Z", "body":"Covered now."},
    ]));
    assert!(pr.get("omitted_older_comments").is_none());

    let issue: Value = serde_json::from_str(lines[1]).unwrap();
    assert_eq!((&issue["kind"], &issue["author"], &issue["labels"]), (&json!("issue"), &json!("ghost"), &json!(["bug"])));
    let kept: Vec<&str> = issue["comments"].as_array().unwrap().iter().map(|c| &c["body"].as_str().unwrap()[..1]).collect();
    assert_eq!(kept, ["b", "c"], "the newest comments stay");
    assert!(issue["comments"][1]["body"].as_str().unwrap().contains("cut here"));
    assert_eq!(issue["omitted_older_comments"], 5);

    assert!(lines[2].contains("Upstream bug"));
    assert!(lines[3].contains("is private") && !lines[3].contains("Internal plans"), "{}", lines[3]);
    assert!(lines[4].contains("acme/shop#404 not found"), "{}", lines[4]);
    assert!(lines[5].contains("isn't a GitHub"), "{}", lines[5]);
    assert!(lines[6].contains("`issue` is missing"), "{}", lines[6]);
    let asked = server.received_requests().await.unwrap();
    assert_eq!(asked.len(), 5, "nothing is asked of GitHub for a bad reference");
}
