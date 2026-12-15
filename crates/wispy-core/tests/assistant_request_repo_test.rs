//! The assistant asks to read another repository, and the reviewer allows it (or not).
mod support;

use std::path::PathBuf;

use support::{pull_request, OriginRepo};
use wispy_core::assistant::{AssistantEvent, Provider, SeenContext};
use wispy_core::cache::Cache;
use wispy_core::github::GitHubClient;
use wispy_core::highlight::Highlighter;
use wispy_core::repo_store::RepoStore;
use wispy_core::service::{NewThread, PrService};
use wispy_core::stack::Stack;

fn fake(name: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testing/fake-cli").join(name);
    root.canonicalize().unwrap().to_string_lossy().into_owned()
}

fn log_lines(log: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

// The assistant asks to read a repository nobody configured: the reviewer is asked, and once
// allowed it's checked out, remembered for the reviewed repository, and offered to later turns.
#[test]
fn the_assistant_reads_another_repository_once_the_reviewer_allows_it() {
    // SAFETY: the only test of this binary.
    unsafe {
        std::env::set_var("WISPY_CLAUDE_BIN", fake("claude"));
        std::env::set_var("WISPY_CODEX_BIN", fake("codex"));
    }
    let log = tempfile::NamedTempFile::new().unwrap();
    unsafe { std::env::set_var("WISPY_FAKE_LOG", log.path()) };

    let github = tempfile::tempdir().unwrap();
    let framework = OriginRepo::init();
    framework.write("src/core/Kernel.php", "<?php\nclass Kernel {}\n");
    framework.write("docs/README.md", "Docs\n");
    let framework_head = framework.commit("framework");
    std::fs::create_dir_all(github.path().join("acme")).unwrap();
    std::os::unix::fs::symlink(framework.path(), github.path().join("acme/framework.git")).unwrap();

    let origin = OriginRepo::init();
    origin.write("src/Order.php", "<?php\n$state = 'open';\n");
    origin.commit("base");
    origin.checkout_new("feature");
    origin.write("src/Order.php", "<?php\n$state = 'picked';\n");
    origin.commit("pick");
    origin.publish_pr(4, "feature");

    let data = tempfile::tempdir().unwrap();
    let service = PrService::new(
        GitHubClient::new("http://127.0.0.1:9", "t").unwrap(),
        RepoStore::new(data.path().join("repos"), None),
        Cache::open(&data.path().join("cache.sqlite")).unwrap(),
        Highlighter::new(),
    )
    .with_github_base(&format!("file://{}", github.path().display()));
    let snapshot = service.fetch(Stack { prs: vec![pull_request(4, "main", "feature", &origin.url())], focus: 0, forks: Vec::new() }).unwrap();
    assert!(service.context_overview(snapshot.repo_slug()).unwrap().contexts.is_empty());

    // Declined, then allowed.
    let request = |repo: &str| serde_json::json!(["request_repository", {"repo": repo, "ref": "main", "paths": ["src/core"], "reason": "What does Kernel do?"}]);
    let question = format!("tools:{}", serde_json::json!([request("acme/framework"), request("acme/framework")]));
    let mut asked = Vec::new();
    let new = NewThread { provider: Provider::Claude, model: None, effort: None, hidden: vec![] };
    let thread = service
        .ask(&snapshot, (0, 0), None, Some(new), &[], &question, |event| {
            if let AssistantEvent::RepoRequest { request, open } = event {
                if *open {
                    let allow = !asked.is_empty();
                    asked.push(request.clone());
                    assert!(service.answer_repo_request(&request.id, allow));
                }
            }
        })
        .unwrap();
    assert_eq!(asked.len(), 2);
    assert_eq!(asked[0].entry.label(), "acme/framework @ main");
    assert_eq!(asked[0].reason, "What does Kernel do?");
    assert!(!service.answer_repo_request(&asked[1].id, true), "no longer waiting");
    let answer = &thread.messages[1].text;
    assert!(answer.contains("request_repository: error: the reviewer didn't allow reading acme/framework @ main"), "{answer}");
    assert!(answer.contains("request_repository: `framework-main` (acme/framework @ main at commit"), "{answer}");
    let path = PathBuf::from(answer.split("is checked out read-only in `").nth(1).unwrap().split('`').next().unwrap());
    assert_eq!(std::fs::read_to_string(path.join("src/core/Kernel.php")).unwrap(), "<?php\nclass Kernel {}\n");
    assert!(!path.join("docs").exists(), "only the paths asked for");
    assert_eq!(thread.contexts, [SeenContext { name: "framework-main".into(), commit: Some(framework_head) }]);
    let calls: Vec<_> = log_lines(log.path()).into_iter().filter(|c| c.get("prompt").is_some()).collect();
    assert!(calls[0]["prompt"].as_str().unwrap().contains("ask for it with `request_repository`"));

    // Remembered for the repository: listed, readable at once in the next turn, not asked again.
    let overview = service.wait_contexts(snapshot.repo_slug()).unwrap();
    assert_eq!(overview.contexts.iter().map(|c| c.entry.name.as_str()).collect::<Vec<_>>(), ["framework-main"]);
    assert_eq!(overview.contexts[0].ready().map(|(_, p)| p.to_path_buf()), Some(path.clone()));
    let mut asked_again = false;
    let followed = service
        .ask(&snapshot, (0, 0), Some(&thread.id), None, &[], &format!("tools:{}", serde_json::json!([
            request("acme/framework"),
            ["wait_for_context", {"name": "framework-main"}],
            ["wait_for_context", {"name": "nope"}],
        ])), |event| {
            asked_again |= matches!(event, AssistantEvent::RepoRequest { .. });
        })
        .unwrap();
    assert!(!asked_again);
    let answer = &followed.messages.last().unwrap().text;
    assert!(answer.contains("request_repository: `framework-main` (acme/framework @ main at commit"), "{answer}");
    assert!(answer.contains("wait_for_context: `framework-main` (acme/framework @ main at commit"), "{answer}");
    assert!(answer.contains("wait_for_context: error: there's no repository `nope` (there are: framework-main)"), "{answer}");
    let calls: Vec<_> = log_lines(log.path()).into_iter().filter(|c| c.get("prompt").is_some()).collect();
    let args: Vec<&str> = calls[1]["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert!(args.windows(2).any(|w| w == ["--add-dir", path.to_str().unwrap()]), "{args:?}");
    assert!(!calls[1]["prompt"].as_str().unwrap().contains("changed since your last turn"), "{}", calls[1]["prompt"]);

    // Forgotten: no longer offered.
    service.forget_context(snapshot.repo_slug(), "framework-main").unwrap();
    assert!(service.context_overview(snapshot.repo_slug()).unwrap().contexts.is_empty());
}
