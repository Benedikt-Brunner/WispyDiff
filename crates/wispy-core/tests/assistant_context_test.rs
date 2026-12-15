//! The assistant and the other repositories a `.wispy.toml` names.
mod support;

use std::path::PathBuf;

use support::{pull_request, OriginRepo};
use wispy_core::assistant::{context_block, context_changes, seen_contexts, AssistantEvent, Provider, SeenContext};
use wispy_core::cache::Cache;
use wispy_core::context_repos::{ContextState, ContextStatus};
use wispy_core::github::GitHubClient;
use wispy_core::highlight::Highlighter;
use wispy_core::repo_store::RepoStore;
use wispy_core::service::{NewThread, PrService};
use wispy_core::stack::Stack;
use wispy_core::wispy_config::{ContextEntry, Source};

fn fake(name: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../testing/fake-cli").join(name);
    root.canonicalize().unwrap().to_string_lossy().into_owned()
}

fn log_lines(log: &std::path::Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(log).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn the_assistant_reads_the_other_repositories_and_can_wait_for_them() {
    // SAFETY: the only test of this binary that runs the fake CLIs.
    unsafe {
        std::env::set_var("WISPY_CLAUDE_BIN", fake("claude"));
        std::env::set_var("WISPY_CODEX_BIN", fake("codex"));
    }
    let log = tempfile::NamedTempFile::new().unwrap();
    unsafe { std::env::set_var("WISPY_FAKE_LOG", log.path()) };

    // The framework, on "GitHub".
    let platform = OriginRepo::init();
    platform.write("src/core/Kernel.php", "<?php\nclass Kernel {}\n");
    let platform_head = platform.commit("platform");
    // Not there yet when the question is asked.
    let github = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(github.path().join("acme")).unwrap();

    // The reviewed repository names it.
    let origin = OriginRepo::init();
    origin.write("src/Order.php", "<?php\n$state = 'open';\n");
    origin.commit("base");
    origin.checkout_new("feature");
    origin.write("src/Order.php", "<?php\n$state = 'picked';\n");
    origin.write(
        ".wispy.toml",
        "version = 1\n\n[[context]]\nname = \"platform\"\nrepo = \"acme/platform\"\nref = \"main\"\ndescription = \"The framework.\"\n\n[[context]]\nname = \"gone\"\nrepo = \"acme/gone\"\n",
    );
    origin.commit("pick");
    origin.publish_pr(3, "feature");

    let data = tempfile::tempdir().unwrap();
    let service = PrService::new(
        GitHubClient::new("http://127.0.0.1:9", "t").unwrap(),
        RepoStore::new(data.path().join("repos"), None),
        Cache::open(&data.path().join("cache.sqlite")).unwrap(),
        Highlighter::new(),
    )
    .with_github_base(&format!("file://{}", github.path().display()));
    let snapshot = service.fetch(Stack { prs: vec![pull_request(3, "main", "feature", &origin.url())], focus: 0, forks: Vec::new() }).unwrap();

    // The first question: the assistant waits for the download it needs, which becomes possible
    // while it's answering.
    let mut waits = Vec::new();
    let new = NewThread { provider: Provider::Claude, model: None, effort: None, hidden: vec![] };
    let question = r#"tools:[["wait"], ["wait_for_context", {"name": "platform"}], ["wait_for_context", {"name": "nope"}]]"#;
    let thread = std::thread::scope(|scope| {
        let asked = scope.spawn(|| {
            service.ask(&snapshot, (0, 0), None, Some(new), &[], question, |event| {
                if let AssistantEvent::Context { name, waiting } = event {
                    waits.push((name.clone(), *waiting));
                }
            })
        });
        while log_lines(log.path()).is_empty() {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        std::os::unix::fs::symlink(platform.path(), github.path().join("acme/platform.git")).unwrap();
        std::fs::write(format!("{}.go", log.path().display()), "").unwrap();
        asked.join().unwrap()
    })
    .unwrap();
    let answer = &thread.messages[1].text;
    assert!(answer.contains("wait_for_context: `platform` (acme/platform @ main at commit"), "{answer}");
    assert!(answer.contains("wait_for_context: error: there's no repository `nope` (there are: platform, gone)"), "{answer}");
    let path = answer.split("is checked out read-only in `").nth(1).unwrap().split('`').next().unwrap();
    assert_eq!(std::fs::read_to_string(PathBuf::from(path).join("src/core/Kernel.php")).unwrap(), "<?php\nclass Kernel {}\n");
    assert_eq!(waits, [("platform".to_string(), true), ("platform".to_string(), false)]);
    assert_eq!(thread.contexts[0], SeenContext { name: "platform".into(), commit: Some(platform_head.clone()) });

    let calls: Vec<_> = log_lines(log.path()).into_iter().filter(|c| c.get("prompt").is_some()).collect();
    let prompt = calls[0]["prompt"].as_str().unwrap();
    assert!(prompt.contains("Other repositories this one builds on are checked out read-only for you."), "{prompt}");
    assert!(prompt.contains("- `platform`: acme/platform @ main, still being downloaded. If you need it, call `wait_for_context`") || prompt.contains("- `platform`: acme/platform @ main, unavailable"), "{prompt}");
    assert!(prompt.contains("The framework."), "{prompt}");

    // The overview the panel shows: one checked out, one that can't be.
    let overview = service.wait_contexts(&snapshot, 0).unwrap();
    assert_eq!(overview.contexts.len(), 2);
    assert!(matches!(&overview.contexts[0].state, ContextState::Ready { commit, .. } if *commit == platform_head));
    assert!(matches!(&overview.contexts[1].state, ContextState::Failed { .. }), "{:?}", overview.contexts[1]);

    // A follow-up reads the checkout directly; nothing changed, so nothing more is said.
    let followed = service.ask(&snapshot, (0, 0), Some(&thread.id), None, &[], "And now?", |_| {}).unwrap();
    assert!(!followed.messages.last().unwrap().error);
    let calls: Vec<_> = log_lines(log.path()).into_iter().filter(|c| c.get("prompt").is_some()).collect();
    let args: Vec<&str> = calls[1]["args"].as_array().unwrap().iter().map(|a| a.as_str().unwrap()).collect();
    assert!(args.windows(2).any(|w| w == ["--add-dir", path]), "{args:?}");
    assert_eq!(calls[1]["prompt"].as_str().unwrap(), "And now?");
}

fn status(name: &str, state: ContextState) -> ContextStatus {
    let entry = ContextEntry {
        name: name.into(),
        source: Source::GitHub { owner: "acme".into(), repo: name.into() },
        git_ref: Some("main".into()),
        description: None,
        paths: vec!["src".into()],
    };
    ContextStatus { entry, state }
}

#[test]
fn tells_the_assistant_where_each_repository_is_and_what_changed() {
    let ready = status("lib", ContextState::Ready { commit: "0123456789abcdef0123".into(), path: "/data/trees/lib/0123".into() });
    let downloading = status("big", ContextState::Fetching);
    let failed = status("private", ContextState::Failed { error: "Repository not found.".into() });
    let block = context_block(&[ready.clone(), downloading.clone(), failed.clone()]);
    assert!(block.contains("- `lib`: acme/lib @ main at commit 0123456789ab (only src), in `/data/trees/lib/0123`.\n"), "{block}");
    assert!(block.contains("- `big`: acme/big @ main (only src), still being downloaded. If you need it, call `wait_for_context` with name `big` first"), "{block}");
    assert!(block.contains("- `private`: acme/private @ main, unavailable (Repository not found.).\n"), "{block}");

    let seen = seen_contexts(&[ready.clone(), downloading.clone()]);
    assert_eq!(context_changes(&seen, &[ready.clone(), downloading.clone()]), None);
    let done = status("big", ContextState::Ready { commit: "fedcba".into(), path: "/data/trees/big/fedcba".into() });
    let note = context_changes(&seen, &[ready.clone(), done]).unwrap();
    assert!(note.starts_with("(The other repositories changed since your last turn; they're now:\n") && note.contains("in `/data/trees/big/fedcba`"), "{note}");
    assert!(context_changes(&seen, &[]).unwrap().contains("aren't available any more"));
    assert_eq!(context_changes(&[], &[]), None);
}
