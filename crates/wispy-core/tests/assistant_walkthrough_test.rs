mod support;

use serde_json::{json, Value};
use support::{pull_request, OriginRepo};
use wispy_core::assistant::{Provider, WalkthroughPlan, WalkthroughRole};
use wispy_core::cache::Cache;
use wispy_core::github::GitHubClient;
use wispy_core::highlight::Highlighter;
use wispy_core::repo_store::RepoStore;
use wispy_core::service::{NewThread, PrService};
use wispy_core::stack::Stack;

#[test]
fn planner_covers_the_full_range_and_blocks_review_the_saved_plan() {
    let log = tempfile::NamedTempFile::new().unwrap();
    let fake = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../testing/fake-cli");
    // SAFETY: this is the only test in this binary.
    unsafe {
        std::env::set_var("WISPY_CLAUDE_BIN", fake.join("claude"));
        std::env::set_var("WISPY_CODEX_BIN", fake.join("codex"));
        std::env::set_var("WISPY_FAKE_LOG", log.path());
    }
    let origin = OriginRepo::init();
    let source = "<?php\nclass Example {\n    function check() {\n        $n = 1;\n        return $n;\n    }\n    function clear() {}\n}\n";
    origin.write("old.php", "old\n").write("new.php", source).write(".wispy.toml", "review_instructions = 'Check the upgrade path'\n").commit("base");
    origin.checkout_new("s/1");
    origin.remove("old.php").write("new.php", &source.replace("$n = 1;", "$n = 2;\n        $n++;").replace("clear() {}", "clear() { reset(); }")).commit("replace");
    origin.publish_pr(1, "s/1");
    origin.checkout_new("s/2");
    origin.write("README.md", "docs\n").commit("document");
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
    let snapshot = service.fetch(Stack { prs: vec![pull_request(1, "main", "s/1", &url), pull_request(2, "s/1", "s/2", &url)], focus: 0, forks: Vec::new() }).unwrap();
    let new = |provider| Some(NewThread { provider, model: None, effort: None, hidden: vec!["old.php".into()] });
    let lines = |side: &str, start: u32, end: u32| json!({"path":"new.php", "side":side, "start_line":start, "end_line":end});
    let replacement = json!({"title":"Replacement", "description":"Read the new code.", "files":[lines("RIGHT", 3, 7)]});
    let removal = |side: &str, start: u32, end: u32| json!({"title":"Removal", "description":"Compare what disappeared.", "files":[
        {"path":"old.php", "side":side, "start_line":start, "end_line":end}, lines("RIGHT", 8, 8)
    ]});
    let publish = |blocks: Value, excluded: Value| json!(["set_plan", {"goal":"Replace old code", "blocks":blocks, "excluded":excluded, "exclusion_reasons":{"README.md":"Generated reference"}}]);
    let invalid = [removal("RIGHT", 1, 1), removal("LEFT", 0, 1), removal("LEFT", 2, 1), removal("LEFT", 1, 2)];
    let removal = removal("LEFT", 1, 1);
    let valid = publish(json!([replacement, removal]), json!(["README.md"]));
    let plan: WalkthroughPlan = serde_json::from_value(valid[1].clone()).unwrap();
    let missing = publish(json!([replacement]), json!(["README.md"]));
    let mut steps = json!([
        missing,
        publish(json!([]), json!([])),
        publish(json!([replacement, replacement]), json!([])),
        publish(json!([{"title":"Duplicate", "description":"Wrong", "files":["new.php","new.php","old.php"]}]), json!(["README.md"])),
        publish(json!([replacement, removal]), json!(["README.md", "README.md"])),
        publish(json!([replacement, removal]), json!(["README.md", "new.php"])),
        publish(json!([replacement, removal]), json!(["README.md", "other.php"])),
    ]);
    for block in invalid {
        steps.as_array_mut().unwrap().push(publish(json!([replacement, block]), json!(["README.md"])));
    }
    // Distinct lines of check() belong together, including the old implementation.
    for first in [lines("RIGHT", 4, 4), lines("LEFT", 4, 4), json!("new.php")] {
        let mut split = valid.clone();
        split[1]["blocks"][0]["files"][0] = first;
        split[1]["blocks"][1]["files"][1] = lines("RIGHT", 6, 6);
        steps.as_array_mut().unwrap().push(split);
    }
    steps.as_array_mut().unwrap().push(valid.clone());
    let question = format!("tools:{steps}");
    let planner = service.ask_walkthrough(&snapshot, (0, 1), None, new(Provider::Claude), &[], &question, WalkthroughRole::Planner, |_| {}).unwrap();
    assert_eq!(planner.messages[0].text, question);
    let answer = &planner.messages[1].text;
    assert_eq!(answer.matches("keep `new.php").count(), 3, "{answer}");
    assert_eq!(answer.matches("set_plan: error:").count(), 14, "{answer}");
    assert_eq!(answer.matches("invalid range").count(), 4, "{answer}");
    assert!(answer.contains("assign or exclude: old.php"));
    assert_eq!(planner.plan.as_ref(), Some(&plan));
    assert_eq!(planner.walkthrough_head.as_ref(), Some(&snapshot.heads[1]));

    // A failed revision via ordinary ask retains both the planner's permissions and the previous plan.
    let follow_up = format!("tools:{}", json!([missing]));
    let continued = service.ask(&snapshot, (0, 1), Some(&planner.id), None, &[], &follow_up, |_| {}).unwrap();
    assert!(continued.messages.last().unwrap().text.contains("assign or exclude: old.php"));
    assert_eq!(continued.walkthrough, Some(WalkthroughRole::Planner));
    assert_eq!(continued.plan, planner.plan);
    assert_eq!(continued.walkthrough_head, planner.walkthrough_head);

    let role = WalkthroughRole::Block { plan, index: 1 };
    let question = format!("tools:{}", json!([valid]));
    let block = service.ask_walkthrough(&snapshot, (0, 1), None, new(Provider::Codex), &[], &question, role.clone(), |_| {}).unwrap();
    assert_eq!(block.walkthrough, Some(role));
    assert_eq!(block.messages[0].text, question);
    let regular = service.ask(&snapshot, (0, 1), None, new(Provider::Claude), &[], &question, |_| {}).unwrap();
    assert!(regular.walkthrough.is_none() && regular.walkthrough_head.is_none());
    for thread in [&regular, &block] {
        assert!(thread.messages[1].text.contains("only the walkthrough planner"));
        assert!(thread.plan.is_none());
    }
    let saved = service.assistant_threads(&snapshot).unwrap();
    assert!(saved.contains(&continued) && saved.contains(&block) && saved.contains(&regular));
    let entries = std::fs::read_to_string(log.path()).unwrap();
    let prompts: Vec<_> = entries.lines().filter_map(|l| serde_json::from_str::<Value>(l).unwrap()["prompt"].as_str().map(str::to_owned)).collect();
    assert!(prompts[0].contains("walkthrough planner") && !prompts[0].contains("reviewer hid"));
    for prompt in [&prompts[0], &prompts[2]] {
        assert!(prompt.contains("German") && prompt.contains("English"));
        assert!(prompt.contains("Check the rollback path") && prompt.contains("Check the upgrade path"));
    }
    assert_eq!(prompts[1], follow_up);
    assert!(prompts[2].contains("block 2: Removal") && prompts[2].contains("Replacement") && prompts[2].contains("Replace old code"));

    let mut reordered = valid[1].clone();
    reordered["blocks"].as_array_mut().unwrap().reverse();
    reordered["reason"] = json!("Read removal before replacement.");
    let request = format!("tools:{}", json!([["set_plan", reordered], ["propose_plan_change", reordered]]));
    let proposed = service.ask(&snapshot, (0, 1), Some(&planner.id), None, &[], &request, |_| {}).unwrap();
    assert!(proposed.messages.last().unwrap().text.contains("set_plan: error:"));
    assert_eq!(proposed.plan, planner.plan);
    let change = proposed.plan_change.unwrap();
    let applied = service.decide_plan_change(&planner.id, &change.id, true).unwrap();
    assert_eq!(applied.plan, Some(change.plan));
    assert_eq!(applied.block_ids[0], block.id);
    assert!(service.decide_plan_change(&planner.id, &change.id, true).is_err());

    // A relayed instruction is valid only for the planner that received it, and only once.
    let instruction = service.ask(&snapshot, (0, 1), Some(&block.id), None, &[], "Put replacement first again.", |_| {}).unwrap();
    let original = format!("{}:{}", block.id, instruction.messages.len() - 1);
    let relay = json!([["send_message", {"agent_id": planner.id, "intent": "user_request", "text": "Restore order", "original_message_id": original}]]);
    service.ask(&snapshot, (0, 1), Some(&block.id), None, &[], &format!("tools:{relay}"), |_| {}).unwrap();
    let mut restore = valid[1].clone();
    restore["original_message_id"] = json!(original);
    let request = format!("tools:{}", json!([["set_plan", restore]]));
    let restored = service.ask(&snapshot, (0, 1), Some(&planner.id), None, &[], &request, |_| {}).unwrap();
    assert_eq!(restored.plan, planner.plan);
    assert_eq!(restored.block_ids, planner.block_ids);
    reordered["original_message_id"] = json!(original);
    let replay = format!("tools:{}", json!([["set_plan", reordered]]));
    let unchanged = service.ask(&snapshot, (0, 1), Some(&planner.id), None, &[], &replay, |_| {}).unwrap();
    assert_eq!(unchanged.plan, planner.plan);
    assert!(unchanged.messages.last().unwrap().text.contains("set_plan: error:"));

    // Only the planner summarizes, once per PR of its range. A rejected call keeps the last text.
    let summaries = |entries: Value| json!(["set_summaries", {"summaries":entries}]);
    let good = summaries(json!([{"pr":1, "text":" Check the upgrade. "}, {"pr":2, "text":"Docs match."}]));
    let calls = json!([good, summaries(json!([])), summaries(json!([{"pr":3, "text":"Elsewhere"}])), summaries(json!([{"pr":1, "text":" "}])),
        summaries(json!([{"pr":1, "text":"x".repeat(2001)}])), summaries(json!([{"pr":1, "text":"a"}, {"pr":1, "text":"b"}]))]);
    let summarized = service.ask(&snapshot, (0, 1), Some(&planner.id), None, &[], &format!("tools:{calls}"), |_| {}).unwrap();
    assert_eq!(summarized.messages.last().unwrap().text.matches("set_summaries: error:").count(), 5);
    let expected = [(1, "Check the upgrade.".to_string()), (2, "Docs match.".to_string())].into();
    assert_eq!(summarized.summaries, expected);
    let saved = service.assistant_threads(&snapshot).unwrap();
    assert_eq!(saved.iter().find(|t| t.id == planner.id).unwrap().summaries, expected);
    let refused = service.ask(&snapshot, (0, 1), Some(&block.id), None, &[], &format!("tools:{}", json!([good])), |_| {}).unwrap();
    assert!(refused.messages.last().unwrap().text.contains("only the walkthrough planner"));
    assert!(refused.summaries.is_empty());
}
