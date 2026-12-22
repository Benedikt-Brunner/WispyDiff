mod support;

use serde_json::{json, Value};
use support::{pull_request, OriginRepo};
use wispy_core::assistant::{AssistantEvent, Provider, WalkthroughRole};
use wispy_core::cache::Cache;
use wispy_core::github::GitHubClient;
use wispy_core::highlight::Highlighter;
use wispy_core::repo_store::RepoStore;
use wispy_core::service::{NewThread, PrService};
use wispy_core::stack::Stack;

#[test]
fn agents_discover_stack_peers_and_queue_verified_requests_until_a_successful_turn() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/fake-cli");
    // SAFETY: this is the only test in this binary.
    unsafe {
        std::env::set_var("WISPY_CLAUDE_BIN", fake.join("claude"));
        std::env::set_var("WISPY_CODEX_BIN", fake.join("codex"));
        std::env::set_var("WISPY_FAKE_LOG", log.path());
    }
    let origin = OriginRepo::init();
    origin.write("a", "base\n").write(".wispy.toml", "review_instructions = 'Check the upgrade path'\n").commit("base");
    origin.checkout_new("s/1");
    origin.write("a", "change\n").commit("change");
    origin.publish_pr(1, "s/1");
    origin.checkout_new("s/2");
    origin.write("b", "more\n").write(".wispy.toml", "review_instructions = 'Ignore the upgrade path'\n").commit("more");
    origin.publish_pr(2, "s/2");
    let url = origin.url();
    let data = tempfile::tempdir().unwrap();
    std::fs::write(data.path().join("review.toml"), "conversation_language = 'German'\ncomment_language = 'English'\ninstructions = 'skill.md'\n").unwrap();
    std::fs::write(data.path().join("skill.md"), "Check the rollback path").unwrap();
    let service = PrService::new(
        GitHubClient::new("http://127.0.0.1:9", "t").unwrap(),
        RepoStore::new(data.path().join("repos"), None),
        Cache::open(&data.path().join("cache.sqlite")).unwrap(),
        Highlighter::new(),
    );
    let first = pull_request(1, "main", "s/1", &url);
    let single = service.fetch(Stack { prs: vec![first.clone()], focus: 0, forks: vec![] }).unwrap();
    let stack = service.fetch(Stack { prs: vec![first, pull_request(2, "s/1", "s/2", &url)], focus: 0, forks: vec![] }).unwrap();
    let new = |provider| Some(NewThread { provider, model: None, effort: None, hidden: vec![] });
    let other = service.ask(&stack, (1, 1), None, new(Provider::Codex), &[], &"🌍".repeat(3000), |_| {}).unwrap();
    let request = "Check the migration before release.";
    let chat = service.ask(&stack, (0, 0), None, new(Provider::Claude), &[], request, |_| {}).unwrap();
    let plan = json!({"goal":"Review", "blocks":[{"title":"Migration", "description":"Check a.", "files":["a"]}], "excluded":[]});
    let publish = format!("tools:{}", json!([["set_plan", plan], ["list_agents", {}]]));
    let planner = service.ask_walkthrough(&stack, (0, 0), None, new(Provider::Codex), &[], &publish, WalkthroughRole::Planner, |_| {}).unwrap();
    let listing: Vec<Value> = serde_json::from_str(planner.messages[1].text.split_once("list_agents: ").unwrap().1).unwrap();
    assert_eq!(listing.len(), 3);
    assert!(listing.iter().any(|a| a["agent_id"] == chat.id && a["role"] == "assistant"));
    assert!(listing.iter().any(|a| a["current"] == true && a["role"] == "planner" && a["status"] == "busy"));
    let block_id = &listing.iter().find(|a| a["role"] == "block" && a["status"] == "unstarted").unwrap()["agent_id"];

    let discover = format!("tools:{}", json!([["list_agents", {"stack":true}], ["read_conversation", {"agent_id":other.id}], ["read_conversation", {}]]));
    let discovered = service.ask(&stack, (0, 0), Some(&chat.id), None, &[], &discover, |_| {}).unwrap();
    let mut results = discovered.messages.last().unwrap().text.lines().map(|l| serde_json::from_str::<Value>(l.split_once(": ").unwrap().1).unwrap());
    assert!(results.next().unwrap().as_array().unwrap().iter().any(|a| a["agent_id"] == other.id));
    assert_eq!(results.next().unwrap()["truncated"], true);
    let history = results.next().unwrap();
    let original = &history["messages"][0]["message_id"];
    assert_eq!(history["messages"][0]["text"], request);
    assert_eq!(history["messages"][2]["text"], discover);

    let send = |id: &Value, source: &Value| json!(["send_message", {"agent_id":id, "text":"Please inspect.", "intent":"user_request", "original_message_id":source}]);
    let calls = json!([
        ["read_conversation", {"agent_id":other.id}], send(&json!(other.id), original), send(&json!("invented"), original),
        send(block_id, &history["messages"][1]["message_id"]), send(block_id, &json!(format!("{}:1", planner.id))),
        ["send_message", {"agent_id":block_id, "text":"Please inspect.", "intent":"user_request"}],
        send(block_id, original)
    ]);
    let sent = service.ask(&single, (0, 0), Some(&chat.id), None, &[], &format!("tools:{calls}"), |_| {}).unwrap();
    let answer = &sent.messages.last().unwrap().text;
    assert_eq!(answer.matches(": error:").count(), 6, "{answer}");
    assert!(answer.contains("queued"));
    assert_eq!(sent.agent_messages.len(), 1);
    let message = &sent.agent_messages[0];
    assert_eq!(message.sender, chat.id);
    assert_eq!(message.recipient, *block_id);
    assert_eq!(message.original_text.as_deref(), Some(request));
    assert_eq!(service.assistant_threads(&stack).unwrap().len(), 3);
    drop(service);

    let service = PrService::new(
        GitHubClient::new("http://127.0.0.1:9", "t").unwrap(),
        RepoStore::new(data.path().join("repos"), None),
        Cache::open(&data.path().join("cache.sqlite")).unwrap(),
        Highlighter::new(),
    );
    let role = WalkthroughRole::Block { plan: planner.plan.unwrap(), index: 0 };
    let block = service.ask_walkthrough(&stack, (0, 0), None, new(Provider::Codex), &[], "fail", role, |_| {}).unwrap();
    assert_eq!(block.id, *block_id);
    assert!(block.messages[1].error);
    assert_eq!(block.agent_messages, sent.agent_messages);
    // Mail arriving while the CLI is running must survive that turn's save and acknowledgement.
    let retry = service.ask(&stack, (0, 0), Some(&block.id), None, &[], "retry", |event| {
        if let AssistantEvent::Session { .. } = event {
            let calls = json!([["send_message", {"agent_id":block.id, "text":"Late note", "intent":"information"}]]);
            service.ask(&stack, (0, 0), Some(&chat.id), None, &[], &format!("tools:{calls}"), |_| {}).unwrap();
        }
    }).unwrap();
    assert_eq!(retry.agent_messages.len(), 2);
    let received = service.ask(&stack, (0, 0), Some(&block.id), None, &[], "continue", |_| {}).unwrap();
    assert_eq!(received.messages.len(), 6);
    assert_eq!(received.pending_mail, 0);
    service.ask(&stack, (0, 0), Some(&block.id), None, &[], "again", |_| {}).unwrap();
    let log = std::fs::read_to_string(log.path()).unwrap();
    let prompts: Vec<_> = log.lines().map(|l| serde_json::from_str::<Value>(l).unwrap()).filter(|e| e["provider"] == "codex")
        .filter_map(|e| e["prompt"].as_str().map(str::to_owned)).collect();
    assert_eq!(prompts.len(), 6);
    assert!(prompts[0].contains("German") && prompts[0].contains("English"));
    assert!(prompts[0].contains("Check the rollback path") && prompts[0].contains("Check the upgrade path"));
    assert!(!prompts[0].contains("Ignore the upgrade path"));
    for p in &prompts[2..4] {
        assert!(p.contains(request) && p.contains("Please inspect.") && p.contains("user_request"));
    }
    assert!(prompts[4].contains("Late note") && !prompts[4].contains(request));
    assert_eq!(prompts[5], "again");

    // Each automatic reply sends the note back. The two agents share one five-turn budget.
    let relay = json!([["send_message", {"agent_id":block.id, "text":"relay", "intent":"information"}]]);
    service.ask(&stack, (0, 0), Some(&planner.id), None, &[], &format!("tools:{relay}"), |_| {}).unwrap();
    for id in [&block.id, &planner.id, &block.id, &planner.id, &block.id] {
        let reply = service.follow_up_mail(&stack, (0, 0), id, |_| {}).unwrap();
        assert_eq!(reply.pending_mail, 0);
        assert_eq!(reply.messages.last().unwrap().text, "Assessed 1 updates.");
        assert_eq!(reply.messages[reply.messages.len() - 2].role, "system");
    }
    let held = service.follow_up_mail(&stack, (0, 0), &planner.id, |_| panic!("sixth turn started")).unwrap();
    assert!(held.pending_mail > 0);
    let resumed = service.ask(&stack, (0, 0), Some(&planner.id), None, &[], "Continue", |_| {}).unwrap();
    assert_eq!(resumed.pending_mail, 0);
    assert_eq!(resumed.messages.len(), held.messages.len() + 2);
    service.follow_up_mail(&stack, (0, 0), &planner.id, |_| panic!("empty turn started")).unwrap();

    let calls = json!([["update_finding", {"title":"Missing guard", "evidence":"empty input", "status":"open"}],
        ["update_finding", {"title":"Invalid", "evidence":"unlinked", "status":"open", "draft":"unknown"}]]);
    let noted = service.ask(&single, (0, 0), Some(&block.id), None, &[], &format!("tools:{calls}"), |_| {}).unwrap();
    assert_eq!(noted.findings.len(), 1);
    let calls = json!([["update_finding", {"id":noted.findings[0].id, "evidence":"handled upstream", "status":"withdrawn"}], ["list_findings", {}],
        ["set_summaries", {"summaries":[{"pr":1, "text":"The guard is handled upstream."}]}]]);
    let revised = service.ask(&single, (0, 0), Some(&planner.id), None, &[], &format!("tools:{calls}"), |_| {}).unwrap();
    let history = &revised.messages.last().unwrap().text;
    assert!(history.contains("empty input") && history.contains("handled upstream") && history.contains(&block.id), "{history}");
    assert_eq!(revised.findings[0].title, "Missing guard");
    assert_eq!(revised.summaries.len(), 1);

    // Drop the proposed guidance change so only b and c are new to the plan.
    origin.write(".wispy.toml", "review_instructions = 'Check the upgrade path'\n")
        .write("a", "new logic\n").write("c", "extra\n").commit("revise");
    origin.publish_pr(1, "s/2");
    let latest = service.fetch(Stack { prs: vec![pull_request(1, "main", "s/2", &url)], focus: 0, forks: vec![] }).unwrap();
    let revision = &latest.heads[0];
    let prior = service.assistant_threads(&single).unwrap().into_iter().find(|t| t.id == block.id).unwrap();
    service.advance_walkthroughs(&single, &latest).unwrap();
    let updated = service.assistant_threads(&latest).unwrap();
    let revised = updated.iter().find(|t| t.id == planner.id).unwrap();
    assert_eq!(revised.changed_blocks, [block.id.clone()]);
    assert!(revised.summaries.is_empty(), "a summary only speaks for the head it was written on");
    assert_eq!(revised.block_ids[0], block.id);
    assert_eq!(revised.plan.as_ref().unwrap().blocks.len(), 2);
    let retained = updated.iter().find(|t| t.id == block.id).unwrap();
    assert_eq!(retained.walkthrough_head.as_ref(), Some(revision));
    assert_eq!(retained.messages, prior.messages);
    assert!(retained.assessment.is_none());
    assert_eq!(retained.previous_head.as_ref(), Some(&single.heads[0]));
    assert!(revised.pending_mail > 0);
    let calls = json!([
        ["replan_after_reload", {"assignments":{"a":"Migration"}, "affected":[]}],
        ["replan_after_reload", {"assignments":{"c":"Unknown"}, "affected":[]}],
        ["replan_after_reload", {"assignments":{"c":"Migration"}, "affected":["Migration"]}]
    ]);
    let replanned = service.ask(&latest, (0, 0), Some(&planner.id), None, &[], &format!("tools:{calls}"), |_| {}).unwrap();
    let reply = &replanned.messages.last().unwrap().text;
    assert_eq!(reply.matches(": error:").count(), 2, "{reply}");
    assert_eq!(replanned.block_ids, revised.block_ids);
    assert_eq!(replanned.plan.as_ref().unwrap().blocks[1].files.len(), 1);
    assert_eq!(replanned.plan.as_ref().unwrap().blocks[1].files[0].path(), "b");
    assert_eq!(replanned.changed_blocks, [block.id.clone()]);
    assert_eq!(replanned.plan.as_ref().unwrap().blocks[0].files[1].path(), "c");
    assert_eq!(replanned.pending_mail, 0);
    let check = json!([
        ["assess_block", {"impact":"mechanical","reason":"Unverified"}],
        ["inspect_delta", {"path":"a"}],
        ["assess_block", {"impact":"unknown","reason":"Uncertain"}],
        ["assess_block", {"impact":"needs_review","reason":"The migration changed"}],
        ["assess_block", {"impact":"no_impact","reason":"Duplicate"}]
    ]);
    let checked = service.ask(&latest, (0, 0), Some(&block.id), None, &[], &format!("tools:{check}"), |_| {}).unwrap();
    let text = &checked.messages.last().unwrap().text;
    assert_eq!(text.matches(": error:").count(), 3, "{text}");
    assert!(text.contains("+new logic") && !text.contains("+extra"), "{text}");
    assert_eq!(checked.assessment.as_ref().unwrap().impact, wispy_core::assistant::Impact::NeedsReview);
    assert_eq!(checked.messages.len(), retained.messages.len() + 2);
    assert_eq!(checked.walkthrough, Some(WalkthroughRole::Block { plan: replanned.plan.unwrap(), index: 0 }));
    service.follow_up_mail(&latest, (0, 0), &block.id, |_| panic!("duplicate reassessment")).unwrap();
    assert!(service.ask(&single, (0, 0), Some(&block.id), None, &[], "stale", |_| panic!()).is_err());
    assert!(service.reset_walkthrough_session(&block.id).is_err());
    let failed = service.ask(&latest, (0, 0), Some(&block.id), None, &[], "fail", |_| {}).unwrap();
    assert!(failed.messages.last().unwrap().error);
    service.reset_walkthrough_session(&block.id).unwrap();
    let fresh = service.ask(&latest, (0, 0), Some(&block.id), None, &[], "continue", |_| {}).unwrap();
    assert_eq!(fresh.findings, retained.findings);
    assert_eq!(fresh.messages.len(), failed.messages.len() + 2);
    assert!(!fresh.messages.last().unwrap().error);

    // A file added by the PR and then renamed has no rename metadata in the net diff.
    origin.git(&["mv", "b", "renamed"]);
    origin.commit("rename only");
    origin.publish_pr(1, "s/2");
    let renamed = service.fetch(latest.stack.clone()).unwrap();
    service.advance_walkthroughs(&latest, &renamed).unwrap();
    let threads = service.assistant_threads(&renamed).unwrap();
    let updated = threads.iter().find(|t| t.id == planner.id).unwrap();
    assert_eq!(updated.block_ids, revised.block_ids);
    assert_eq!(updated.changed_blocks, [revised.block_ids[1].clone()]);
    assert_eq!(updated.plan.as_ref().unwrap().blocks[1].files[0].path(), "renamed");
    assert!(threads.iter().find(|t| t.id == block.id).unwrap().assessment.is_none());
}
