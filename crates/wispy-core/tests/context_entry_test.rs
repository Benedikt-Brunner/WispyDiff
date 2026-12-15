//! The repositories the assistant asks to read (`request_repository`): checked and named.
use wispy_core::context_entry::{requested_entry, unique_name, Source};

#[test]
fn refuses_what_git_could_misread_or_that_leaves_the_repository() {
    let error = |repo: &str, git_ref: Option<&str>, paths: &[&str]| {
        let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        requested_entry(repo, git_ref, &paths, &[]).unwrap_err()
    };
    assert!(error("acme", None, &[]).contains("isn't a GitHub `owner/name`"));
    assert!(error("acme/.hidden", None, &[]).contains("isn't a GitHub `owner/name`"));
    assert!(error("http://example.com/x.git", None, &[]).contains("isn't a GitHub `owner/name` or an https:// URL"));
    assert!(error("https://user:token@example.com/x.git", None, &[]).contains("URLs can't carry credentials"));
    assert!(error("acme/x", Some("--upload-pack=evil"), &[]).contains("isn't a branch, tag or commit name"));
    assert!(error("acme/x", Some("main:refs/heads/x"), &[]).contains("isn't a branch, tag or commit name"));
    for path in ["../outside", "/etc", "a/../../b", ":(top)x"] {
        assert!(error("acme/x", None, &[path]).contains("isn't a folder or file inside the repository"), "{path}");
    }
    // A blank ref is the default branch.
    assert_eq!(requested_entry("acme/x", Some(" "), &[], &[]).unwrap().git_ref, None);
}

#[test]
fn names_never_clash() {
    assert_eq!(unique_name("lib", &[]), "lib");
    assert_eq!(unique_name("lib", &["lib", "lib-2"]), "lib-3");
    let sha = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(requested_entry("Acme/My_Lib", Some(sha), &[], &[]).unwrap().name, "my_lib-0123456");
    assert_eq!(requested_entry("acme/lib", Some("feature/X"), &[], &[]).unwrap().name, "lib-feature-x");
}

#[test]
fn names_a_requested_repository_after_it_and_checks_it() {
    let entry = requested_entry("shopware/shopware", Some("v6.6.10.0"), &["src/Core/".into(), "./src/Core".into()], &[]).unwrap();
    assert_eq!(entry.name, "shopware-v6.6.10.0");
    assert_eq!(entry.source, Source::GitHub { owner: "shopware".into(), repo: "shopware".into() });
    assert_eq!(entry.paths, ["src/Core"]);
    assert_eq!(requested_entry("https://github.com/symfony/symfony.git", None, &[], &["symfony"]).unwrap().name, "symfony-2");
    assert_eq!(requested_entry("https://example.org/lib.git", None, &[], &[]).unwrap().source, Source::Url("https://example.org/lib.git".into()));
    assert!(requested_entry("not a repo", None, &[], &[]).is_err());
    assert!(requested_entry("acme/lib", Some("--upload-pack=x"), &[], &[]).is_err());
    assert!(requested_entry("acme/lib", None, &["../etc".into()], &[]).is_err());
}
