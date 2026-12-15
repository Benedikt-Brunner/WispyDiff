use wispy_core::wispy_config::{parse, ContextEntry, Source};

fn github(owner: &str, repo: &str) -> Source {
    Source::GitHub { owner: owner.into(), repo: repo.into() }
}

#[test]
fn reads_version_one_contexts() {
    let config = parse(
        r#"
        version = 1

        [[context]]
        name = "shopware-6.7"
        repo = "shopware/shopware"
        ref = "6.7.x"
        description = "The platform"
        paths = ["src/Core/", "./src/Administration"]

        [[context]]
        name = "lib"
        url = "https://gitlab.com/acme/lib.git"

        [[context]]
        name = "gh-url"
        url = "https://github.com/acme/tools.git"
        ref = "0123456789abcdef0123456789abcdef01234567"
        "#,
    );
    assert_eq!(config.problems, Vec::<String>::new());
    assert_eq!(
        config.contexts,
        [
            ContextEntry {
                name: "shopware-6.7".into(),
                source: github("shopware", "shopware"),
                git_ref: Some("6.7.x".into()),
                description: Some("The platform".into()),
                paths: vec!["src/Core".into(), "src/Administration".into()],
            },
            ContextEntry { name: "lib".into(), source: Source::Url("https://gitlab.com/acme/lib.git".into()), git_ref: None, description: None, paths: vec![] },
            ContextEntry {
                name: "gh-url".into(),
                source: github("acme", "tools"),
                git_ref: Some("0123456789abcdef0123456789abcdef01234567".into()),
                description: None,
                paths: vec![],
            },
        ]
    );
    assert_eq!(config.contexts[0].label(), "shopware/shopware @ 6.7.x");
    assert_eq!(config.contexts[1].label(), "https://gitlab.com/acme/lib.git");
}

#[test]
fn reads_nothing_it_cannot_trust_the_layout_of() {
    let only = |text: &str| {
        let config = parse(text);
        assert!(config.contexts.is_empty(), "{text}: {:?}", config.contexts);
        assert_eq!(config.problems.len(), 1, "{text}: {:?}", config.problems);
        config.problems[0].clone()
    };
    assert!(only("[[context]]\nname = \"a\"\nrepo = \"a/b\"\n").contains("has no `version`"));
    assert!(only("version = 2\n[[context]]\nname = \"a\"\nrepo = \"a/b\"\n").contains("is version 2, which this WispyDiff can't read"));
    assert!(only("version = \"1\"\n").contains("`version` isn't a number"));
    assert!(only("version = 1\n[[context]\n").contains("isn't valid TOML"));
    assert!(only("version = 1\ncontext = \"x\"\n").contains("must be a list"));
}

#[test]
fn leaves_out_broken_entries_and_says_why() {
    let config = parse(
        r#"
        version = 1
        colour = "blue"

        [[context]]
        name = "good"
        repo = "acme/good"
        extra = true

        [[context]]
        name = "Bad Name"
        repo = "acme/x"

        [[context]]
        name = "both"
        repo = "acme/x"
        url = "https://example.com/x.git"

        [[context]]
        name = "neither"

        [[context]]
        name = "plain-http"
        url = "http://example.com/x.git"

        [[context]]
        name = "secret"
        url = "https://user:token@example.com/x.git"

        [[context]]
        name = "option"
        repo = "acme/x"
        ref = "--upload-pack=evil"

        [[context]]
        name = "escape"
        repo = "acme/x"
        paths = ["../outside"]

        [[context]]
        name = "good"
        repo = "acme/other"

        [[context]]
        repo = "acme/x"
        "#,
    );
    assert_eq!(config.contexts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["good"]);
    let problems = config.problems.join("\n");
    for expected in [
        "unknown setting `colour` (ignored)",
        "unknown setting `extra` in context `good` (ignored)",
        "name `Bad Name` may only use",
        "`both` has both `repo` and `url`",
        "`neither` needs `repo",
        "isn't an https:// URL",
        "URLs can't carry credentials",
        "`--upload-pack=evil` isn't a branch, tag or commit name",
        "`escape`: `paths` must list folders or files inside the repository",
        "context `good` is named twice",
        "it has no `name`",
    ] {
        assert!(problems.contains(expected), "{expected}:\n{problems}");
    }
}

#[test]
fn a_file_without_contexts_is_fine() {
    assert_eq!(parse("version = 1\n"), Default::default());
}
