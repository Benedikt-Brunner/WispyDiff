mod support;

use serde_json::{json, Value};
use support::{pull_request, OriginRepo};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wispy_core::assistant::{AssistantEvent, CommentAction, Provider, WalkthroughRole};
use wispy_core::cache::Cache;
use wispy_core::drafts::{DraftKind, DraftStatus};
use wispy_core::github::{GitHubClient, ReviewThread, Side, ThreadComment, Verdict};
use wispy_core::highlight::Highlighter;
use wispy_core::repo_store::RepoStore;
use wispy_core::service::{NewThread, PrService};
use wispy_core::stack::Stack;

fn thread(id: &str) -> ReviewThread {
    let comment = |author: &str, body: &str| ThreadComment {
        id: format!("{id}-{author}"), database_id: 1, author: author.into(), body: body.into(),
        body_html: String::new(), minimized: false, created_at: String::new(), url: String::new(),
    };
    ReviewThread {
        id: id.into(), path: "a.txt".into(), line: Some(1), start_line: None, original_line: Some(1), side: Side::Right,
        file_level: false, resolved: false, outdated: false,
        comments: vec![comment("reader", "Handle empty input"), comment("author", "Added a guard")],
    }
}

#[tokio::test]
async fn only_current_in_range_threads_can_be_queued_and_only_submit_resolves_them() {
    let data = tempfile::tempdir().unwrap();
    let db = data.path().join("cache.sqlite");
    let log = data.path().join("cli.log");
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/fake-cli");
    // SAFETY: this is the only test in this binary, before starting the server.
    unsafe {
        std::env::set_var("WISPY_CLAUDE_BIN", fake.join("claude"));
        std::env::set_var("WISPY_CODEX_BIN", fake.join("codex"));
        std::env::set_var("WISPY_FAKE_LOG", &log);
    }
    let origin = OriginRepo::init();
    origin.write("a.txt", "base\n").commit("base");
    origin.checkout_new("s/1");
    origin.write("a.txt", "fixed\n").commit("change");
    origin.publish_pr(1, "s/1");
    origin.checkout_new("s/2");
    origin.write("a.txt", "more\n").commit("another change");
    origin.publish_pr(2, "s/2");
    let url = origin.url();
    let server = MockServer::start().await;
    let service = PrService::new(
        GitHubClient::new(server.uri(), "t").unwrap(),
        RepoStore::new(data.path().join("repos"), None),
        Cache::open(&db).unwrap(),
        Highlighter::new(),
    );
    let snapshot = service.fetch(Stack { prs: vec![pull_request(1, "main", "s/1", &url), pull_request(2, "s/1", "s/2", &url)], focus: 0, forks: vec![] }).unwrap();
    let cache = Cache::open(&db).unwrap();
    let mut threads = vec![thread("fixed"), thread("uncertain"), thread("dismiss"), thread("open"), ReviewThread { resolved: true, ..thread("closed") }];
    cache.put_threads("acme/shop", 1, &threads).unwrap();
    cache.put_threads("acme/shop", 2, &[thread("outside")]).unwrap();
    let new = |provider| Some(NewThread { provider, model: None, effort: None, hidden: vec![] });
    let reason = "The guard looks right but the production default is unknown.";
    let steps = json!([
        ["resolve_thread", {"thread_id":"fixed"}],
        ["list_review_threads", {}],
        ["resolve_thread", {"thread_id":"fixed"}],
        ["resolve_thread", {"thread_id":"open"}],
        ["resolve_thread", {"thread_id":"outside"}],
        ["resolve_thread", {"thread_id":"closed"}],
        ["suggest_resolution", {"thread_id":"uncertain", "reason":" "}],
        ["suggest_resolution", {"thread_id":"uncertain", "reason":reason}],
    ]);
    let chat = service.ask(&snapshot, (0, 0), None, new(Provider::Claude), &[], &format!("tools:{steps}"), |event| {
        // A reply arrives between the listing and the next action on this thread.
        if matches!(event, AssistantEvent::Comment { outcome } if outcome.draft.is_some() && outcome.action == CommentAction::Resolve) {
            threads[3].comments[1].body = "Actually the guard is still missing".into();
            cache.put_threads("acme/shop", 1, &threads).unwrap();
        }
    }).unwrap();
    let message = &chat.messages[1];
    assert!(message.text.contains("Added a guard") && !message.text.contains("outside"), "{}", message.text);
    let actions = &message.comments;
    assert_eq!(actions.len(), 7);
    assert!(actions[0].error.is_some());
    assert_eq!(actions[1].label.as_deref(), Some("a.txt L1 in #1"));
    assert!(actions[2].error.as_ref().unwrap().contains("changed"));
    assert!(actions[3..6].iter().all(|a| a.error.is_some()));
    assert_eq!(actions[6].action, CommentAction::SuggestResolve);
    assert!(actions.iter().all(|a| a.body.is_none()));
    let id = actions[6].draft.as_deref().unwrap();
    let proposed = cache.draft(id).unwrap().unwrap();
    assert_eq!(proposed.body, reason);
    assert_eq!(proposed.status, DraftStatus::Suggested);
    assert_eq!(proposed.auto_owner.as_ref(), Some(&chat.id));
    assert_eq!(service.plan(&snapshot, 0).unwrap().len(), 1);

    // Both agents see the same local state. Retrying cannot bypass the reviewer's decision.
    let steps = json!([
        ["list_review_threads", {}],
        ["resolve_thread", {"thread_id":"uncertain"}],
        ["resolve_thread", {"thread_id":"fixed"}],
        ["suggest_resolution", {"thread_id":"dismiss", "reason":reason}],
        ["set_plan", {"goal":"Check the guard", "blocks":[{"title":"Guard", "description":"Check inputs", "files":["a.txt"]}], "excluded":[]}],
    ]);
    let planner = service.ask_walkthrough(&snapshot, (0, 0), None, new(Provider::Codex), &[], &format!("tools:{steps}"), WalkthroughRole::Planner, |_| {}).unwrap();
    let answer = &planner.messages[1];
    assert!(answer.text.contains("\"local_resolution\":\"suggested\""));
    assert_eq!(answer.comments[0].action, CommentAction::SuggestResolve);
    assert_eq!(answer.comments[0].draft, actions[6].draft);
    assert_eq!(answer.comments[1].draft, actions[1].draft);
    assert_eq!(cache.draft(id).unwrap().unwrap(), proposed);
    let dismiss = answer.comments[2].draft.as_deref().unwrap();
    threads[2].resolved = true;
    cache.put_threads("acme/shop", 1, &threads).unwrap();
    assert!(service.update_draft(dismiss, Some(String::new()), None).is_err());
    service.delete_draft(dismiss).unwrap();
    let mut newer = snapshot.clone();
    newer.heads[0] = snapshot.heads[1].clone();
    cache.put_stack(&newer).unwrap();
    assert!(service.update_draft(id, Some(String::new()), None).is_err());
    assert_eq!(cache.draft(id).unwrap().unwrap(), proposed);
    cache.put_stack(&snapshot).unwrap();
    let accepted = service.update_draft(id, Some(String::new()), None).unwrap().unwrap();
    assert_eq!(accepted.status, DraftStatus::Draft);
    assert!(accepted.auto_owner.is_none());
    let plan = service.plan(&snapshot, 0).unwrap();
    assert_eq!(plan.len(), 2);
    assert!(plan.iter().all(|p| p.draft.kind == DraftKind::Resolve && p.draft.assistant));
    assert!(service.plan(&snapshot, 1).unwrap().is_empty());
    assert!(server.received_requests().await.unwrap().is_empty());

    Mock::given(method("POST")).and(path("/graphql")).respond_with(ResponseTemplate::new(200).set_body_json(json!({"data":{}}))).mount(&server).await;
    assert_eq!(service.submit(&snapshot, 0, Verdict::Comment, None).await.unwrap().posted, 2);
    let mut resolved = Vec::new();
    for request in server.received_requests().await.unwrap() {
        let body = request.body_json::<Value>().unwrap();
        assert!(!body.to_string().contains(reason));
        if body["query"].as_str().unwrap().contains("resolveReviewThread") {
            resolved.push(body["variables"]["id"].as_str().unwrap().to_owned());
        }
    }
    resolved.sort();
    assert_eq!(resolved, ["fixed", "uncertain"]);
    let prompts = std::fs::read_to_string(log).unwrap();
    assert_eq!(prompts.matches("Leave unaddressed or partially addressed threads alone").count(), 2);
}
