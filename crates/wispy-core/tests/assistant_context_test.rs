//! How the assistant is told about the other repositories it may read.

use wispy_core::assistant::{context_block, context_changes, seen_contexts};
use wispy_core::context_entry::{ContextEntry, Source};
use wispy_core::context_repos::{ContextState, ContextStatus};

fn status(name: &str, state: ContextState) -> ContextStatus {
    let entry = ContextEntry {
        name: name.into(),
        source: Source::GitHub { owner: "acme".into(), repo: name.into() },
        git_ref: Some("main".into()),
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
