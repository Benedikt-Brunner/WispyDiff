mod support;

use std::time::Duration;

use support::OriginRepo;
use wispy_core::context_repos::{ContextRepos, ContextState};
use wispy_core::wispy_config::{ContextEntry, Source};

fn entry(name: &str, origin: &OriginRepo, git_ref: Option<&str>, paths: &[&str]) -> ContextEntry {
    ContextEntry {
        name: name.into(),
        source: Source::Url(origin.url()),
        git_ref: git_ref.map(str::to_string),
        description: None,
        paths: paths.iter().map(|p| p.to_string()).collect(),
    }
}

fn platform() -> OriginRepo {
    let origin = OriginRepo::init();
    origin.write("src/core/Kernel.php", "<?php\nclass Kernel {}\n");
    origin.write("src/Storefront/Theme.php", "<?php\nclass Theme {}\n");
    origin.write("README.md", "# Platform\n");
    origin.commit("one");
    origin
}

fn repos(data: &tempfile::TempDir) -> ContextRepos {
    ContextRepos::new(data.path().join("context"), None, "https://github.invalid")
}

fn ready(repos: &ContextRepos, entry: &ContextEntry) -> (String, std::path::PathBuf) {
    match repos.status(entry).state {
        ContextState::Ready { commit, path } => (commit, path),
        other => panic!("{} isn't checked out: {other:?}", entry.name),
    }
}

#[test]
fn checks_out_a_branch_once_for_everyone_who_names_it() {
    let origin = platform();
    let data = tempfile::tempdir().unwrap();
    let repos = repos(&data);
    let main = entry("platform", &origin, Some("main"), &[]);
    assert_eq!(repos.status(&main).state, ContextState::Missing);

    repos.ensure(&main, Duration::from_secs(3600)).unwrap();
    let (commit, path) = ready(&repos, &main);
    assert_eq!(commit, origin.git(&["rev-parse", "HEAD"]));
    assert!(path.starts_with(data.path().join("context/trees")));
    assert_eq!(std::fs::read_to_string(path.join("src/core/Kernel.php")).unwrap(), "<?php\nclass Kernel {}\n");
    assert!(path.join("README.md").exists() && !path.join(".git").exists(), "a plain read-only tree");

    // Another project naming the same repository and ref (under another name) shares it.
    let same = entry("shop-platform", &origin, Some("main"), &[]);
    assert_eq!(ready(&repos, &same), (commit, path));
    let clones = std::fs::read_dir(data.path().join("context/repos")).unwrap().count();
    assert_eq!(clones, 1);
}

#[test]
fn checks_out_only_the_paths_asked_for() {
    let origin = platform();
    let data = tempfile::tempdir().unwrap();
    let repos = repos(&data);
    let core = entry("core", &origin, Some("main"), &["src/core"]);
    repos.ensure(&core, Duration::ZERO).unwrap();
    let (_, path) = ready(&repos, &core);
    assert!(path.join("src/core/Kernel.php").exists());
    assert!(!path.join("src/Storefront").exists() && !path.join("README.md").exists());

    let missing = entry("missing", &origin, Some("main"), &["src/Nope"]);
    let error = repos.ensure(&missing, Duration::ZERO).unwrap_err().to_string();
    assert!(error.contains("`paths` names something the repository doesn't have"), "{error}");
}

#[test]
fn checks_out_tags_commits_and_the_default_branch() {
    let origin = platform();
    let first = origin.git(&["rev-parse", "HEAD"]);
    origin.git(&["tag", "-a", "v1.0", "-m", "one"]);
    origin.write("src/core/Kernel.php", "<?php\nclass Kernel { /* two */ }\n");
    let second = origin.commit("two");
    let data = tempfile::tempdir().unwrap();
    let repos = repos(&data);

    let tag = entry("tag", &origin, Some("v1.0"), &[]);
    repos.ensure(&tag, Duration::ZERO).unwrap();
    assert_eq!(ready(&repos, &tag).0, first);
    let pinned = entry("pinned", &origin, Some(&first), &[]);
    repos.ensure(&pinned, Duration::ZERO).unwrap();
    assert_eq!(ready(&repos, &pinned).0, first);
    let default = entry("default", &origin, None, &[]);
    repos.ensure(&default, Duration::ZERO).unwrap();
    let (commit, path) = ready(&repos, &default);
    assert_eq!(commit, second);
    assert!(std::fs::read_to_string(path.join("src/core/Kernel.php")).unwrap().contains("two"));

    // A tag or commit never moves: it isn't checked again.
    origin.git(&["tag", "-f", "-a", "v1.0", "-m", "moved"]);
    repos.ensure(&tag, Duration::ZERO).unwrap();
    assert_eq!(ready(&repos, &tag).0, first);
}

#[test]
fn moves_on_with_the_branch_but_keeps_checkouts_in_use() {
    let origin = platform();
    let data = tempfile::tempdir().unwrap();
    let repos = repos(&data);
    let main = entry("platform", &origin, Some("main"), &[]);
    repos.ensure(&main, Duration::ZERO).unwrap();
    let (old_commit, old) = ready(&repos, &main);
    let lease = repos.lease(&old);

    origin.write("src/core/Kernel.php", "<?php\nclass Kernel { /* new */ }\n");
    let new_commit = origin.commit("two");
    // Checked within the hour: left as it is.
    repos.ensure(&main, Duration::from_secs(3600)).unwrap();
    assert_eq!(ready(&repos, &main).0, old_commit);
    // Due: the new commit is checked out next to the one a turn still reads.
    repos.ensure(&main, Duration::ZERO).unwrap();
    let (commit, path) = ready(&repos, &main);
    assert_eq!(commit, new_commit);
    assert!(path.join("src/core/Kernel.php").exists() && old.join("src/core/Kernel.php").exists());

    drop(lease);
    repos.ensure(&main, Duration::ZERO).unwrap();
    assert!(!old.exists(), "deleted once nobody reads it");
    assert!(path.exists());
}

#[test]
fn fetches_in_the_background_and_says_why_one_failed() {
    let origin = platform();
    let data = tempfile::tempdir().unwrap();
    let repos = repos(&data);
    let main = entry("platform", &origin, Some("main"), &[]);
    let status = repos.wait(&main, Duration::from_secs(60), &|| false);
    assert!(status.ready().is_some(), "{status:?}");

    let nope = entry("nope", &origin, Some("nope"), &[]);
    match repos.wait(&nope, Duration::from_secs(60), &|| false).state {
        ContextState::Failed { error } => assert!(error.contains("has no branch or tag `nope`"), "{error}"),
        other => panic!("{other:?}"),
    }
    // Once a fetch is running, waiting can be cut short.
    let other = platform();
    let late = entry("late", &other, Some("main"), &[]);
    let job = repos.start(&late, Duration::ZERO);
    let status = repos.wait(&late, Duration::from_secs(60), &|| true);
    assert!(matches!(status.state, ContextState::Fetching | ContextState::Ready { .. }), "{status:?}");
    drop(job);
    let status = repos.wait(&late, Duration::from_secs(60), &|| false);
    assert!(status.ready().is_some(), "{status:?}");
}

#[test]
fn clones_github_repositories_from_the_github_base() {
    let origin = platform();
    let base = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(base.path().join("acme")).unwrap();
    std::os::unix::fs::symlink(origin.path(), base.path().join("acme/platform.git")).unwrap();
    let data = tempfile::tempdir().unwrap();
    let repos = ContextRepos::new(data.path().join("context"), Some("t0ken".into()), format!("file://{}", base.path().display()));
    let github = ContextEntry { name: "platform".into(), source: Source::GitHub { owner: "acme".into(), repo: "platform".into() }, git_ref: None, description: None, paths: vec![] };
    assert_eq!(repos.url(&github.source), format!("file://{}/acme/platform.git", base.path().display()));
    repos.ensure(&github, Duration::ZERO).unwrap();
    assert!(ready(&repos, &github).1.join("README.md").exists());
    assert_eq!(ContextRepos::new("/x", None, wispy_core::context_repos::GITHUB_BASE).url(&github.source), "https://github.com/acme/platform.git");
}

#[test]
fn deletes_the_checkouts_no_config_names_any_more() {
    let (one, two) = (platform(), platform());
    let data = tempfile::tempdir().unwrap();
    let repos = repos(&data);
    let (kept, dropped, leased) = (entry("one", &one, Some("main"), &[]), entry("two", &two, Some("main"), &[]), entry("core", &one, Some("main"), &["src/core"]));
    for e in [&kept, &dropped, &leased] {
        repos.ensure(e, Duration::ZERO).unwrap();
    }
    let (_, dropped_path) = ready(&repos, &dropped);
    let (_, leased_path) = ready(&repos, &leased);
    let lease = repos.lease(&leased_path);

    assert_eq!(repos.retain(std::slice::from_ref(&kept)).unwrap(), 1);
    assert!(ready(&repos, &kept).1.exists());
    assert!(!dropped_path.exists());
    assert_eq!(repos.status(&dropped).state, ContextState::Missing);
    assert!(leased_path.exists(), "a turn still reads it");
    let clones = std::fs::read_dir(data.path().join("context/repos")).unwrap().count();
    assert_eq!(clones, 1, "the clone nobody names any more is gone too");

    drop(lease);
    assert_eq!(repos.retain(&[]).unwrap(), 2);
    assert_eq!(std::fs::read_dir(data.path().join("context/repos")).unwrap().count(), 0);
}
