mod support;

use std::path::Path;

use serde_json::json;
use support::{pull_request, OriginRepo};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wispy_core::assistant::{CommentAction, Provider};
use wispy_core::cache::Cache;
use wispy_core::drafts::DraftStatus;
use wispy_core::github::{GitHubClient, Verdict};
use wispy_core::highlight::Highlighter;
use wispy_core::repo_store::RepoStore;
use wispy_core::service::{NewThread, PrService};
use wispy_core::stack::Stack;

#[tokio::test]
async fn only_accepted_suggestions_become_drafts_and_surviving_proposals_stay_local() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("cache.sqlite");
    // SAFETY: this test has its own binary and sets these before starting the server.
    unsafe {
        std::env::set_var("WISPY_CLAUDE_BIN", Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/fake-cli/claude"));
        std::env::set_var("WISPY_FAKE_LOG", data.path().join("cli.log"));
    }
    let origin = OriginRepo::init();
    origin.write("a.txt", "before\n");
    origin.commit("base");
    origin.checkout_new("s/1");
    origin.write("a.txt", "after\n");
    origin.commit("change");
    origin.publish_pr(1, "s/1");
    let server = MockServer::start().await;
    let service = PrService::new(
        GitHubClient::new(server.uri(), "t").unwrap(),
        RepoStore::new(data.path().join("repos"), None),
        Cache::open(&db).unwrap(),
        Highlighter::new(),
    );
    let snapshot = service.fetch(Stack { prs: vec![pull_request(1, "main", "s/1", &origin.url())], focus: 0, forks: Vec::new() }).unwrap();
    let steps = json!([
        ["suggest_draft_comment", {"path":"a.txt", "start_line":1, "body":"accept me"}],
        ["suggest_draft_comment", {"path":"a.txt", "body":"dismiss me"}],
        ["suggest_draft_comment", {"path":"a.txt", "pr":1, "start_line":1, "body":"still deciding"}],
        ["list_drafts", {}],
    ]);
    let new = NewThread { provider: Provider::Claude, model: None, effort: None, hidden: vec![] };
    let thread = service.ask(&snapshot, (0, 0), None, Some(new), &[], &format!("tools:{steps}"), |_| {}).unwrap();
    let message = thread.messages.last().unwrap();
    assert!(message.text.contains("list_drafts: The review has no draft comments."), "{}", message.text);
    assert!(thread.draft_refs.is_empty());
    assert_eq!(message.comments.len(), 3);
    let shown = service.shown_drafts(&snapshot).unwrap();
    assert_eq!(shown.len(), 3);
    for (outcome, item) in message.comments.iter().zip(&shown) {
        assert_eq!(outcome.action, CommentAction::Suggest);
        assert_eq!(outcome.draft.as_ref(), Some(&item.draft.id));
        assert_eq!(item.draft.status, DraftStatus::Suggested);
        assert!(!item.draft.is_pending());
    }
    assert_eq!(message.comments[2].label.as_deref(), Some("a.txt L1 in #1"));
    assert!(service.plan(&snapshot, 0).unwrap().is_empty());
    assert!(!Cache::open(&db).unwrap().has_pending_drafts("acme/shop", &[1]).unwrap());

    let accept = &shown[0].draft.id;
    let dismiss = &shown[1].draft.id;
    let undecided = &shown[2].draft.id;
    let steps = json!([["edit_draft", {"ref":undecided, "body":"changed"}], ["delete_draft", {"ref":undecided}]]);
    let turn = service.ask(&snapshot, (0, 0), Some(&thread.id), None, &[], &format!("tools:{steps}"), |_| {}).unwrap();
    let attempts = &turn.messages.last().unwrap().comments;
    assert_eq!(attempts.len(), 2);
    assert!(attempts.iter().all(|c| c.error.is_some()));

    service.delete_draft(dismiss).unwrap();
    for _ in 0..2 {
        service.update_draft(accept, Some("edited".into()), None).unwrap();
    }
    let cache = Cache::open(&db).unwrap();
    assert!(cache.draft(dismiss).unwrap().is_none());
    assert_eq!(cache.draft(accept).unwrap().unwrap().status, DraftStatus::Draft);
    assert_eq!(service.plan(&snapshot, 0).unwrap().len(), 1);

    // Repeating a proposal as an automatic draft cannot bypass acceptance. The agent that
    // proposed an accepted comment cannot claim it back, even with a fresh ref.
    let steps = json!([
        ["add_draft_comment", {"path":"a.txt", "start_line":1, "body":"still deciding"}],
        ["suggest_draft_comment", {"path":"a.txt", "start_line":1, "body":"edited"}],
        ["list_drafts", {}],
        ["edit_draft", {"ref":"d1", "body":"change it"}],
        ["delete_draft", {"ref":"d1"}]
    ]);
    let checked = service.ask(&snapshot, (0, 0), Some(&thread.id), None, &[], &format!("tools:{steps}"), |_| {}).unwrap();
    let answer = checked.messages.last().unwrap();
    assert_eq!(answer.comments[0].draft.as_ref(), Some(undecided));
    assert_eq!(answer.comments[1].draft.as_ref(), Some(accept));
    assert_eq!(answer.comments[1].target.as_deref(), Some("d1"));
    assert_eq!(answer.text.matches("is protected").count(), 2);
    assert_eq!(service.shown_drafts(&snapshot).unwrap().len(), 2);

    Mock::given(method("POST"))
        .and(path("/repos/acme/shop/pulls/1/reviews"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id":1})))
        .expect(1)
        .mount(&server)
        .await;
    let result = service.submit(&snapshot, 0, Verdict::Comment, None).await.unwrap();
    assert_eq!(result.posted, 1);
    let requests = server.received_requests().await.unwrap();
    let review = requests[0].body_json::<serde_json::Value>().unwrap();
    assert_eq!(review["comments"], json!([{"path":"a.txt", "line":1, "side":"RIGHT", "body":"edited"}]));
    assert_eq!(cache.draft(undecided).unwrap().as_ref(), Some(&shown[2].draft));
    assert!(!cache.has_pending_drafts("acme/shop", &[1]).unwrap());
}
