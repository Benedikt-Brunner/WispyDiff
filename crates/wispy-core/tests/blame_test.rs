mod support;

use support::OriginRepo;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wispy_core::blame::{blame, parse_porcelain, BlameChunk};
use wispy_core::github::{commit_link, CommitPull, GitHubClient};
use wispy_core::repo_store::RepoStore;

fn missing_blobs(git: &wispy_core::git::Git, commit: &str, path: &str) -> usize {
    let out = git.run_string(&["rev-list", "--objects", "--missing=print", commit, "--", path]).unwrap();
    out.lines().filter(|l| l.starts_with('?')).count()
}

#[test]
fn blames_each_line_on_the_commit_that_last_changed_it_after_downloading_the_history() {
    let origin = OriginRepo::init();
    origin.write("src/Stock.php", "<?php\nclass Stock\n{\n}\n");
    let first = origin.commit("Add stock (#1)");
    origin.write("src/Stock.php", "<?php\nclass Stock\n{\n    public int $qty = 0;\n    public int $min = 0;\n}\n");
    let second = origin.commit("Track quantities (#2)");
    origin.write("README.md", "# Shop\n");
    origin.commit("Docs");
    origin.checkout_new("feature");
    origin.write("src/Stock.php", "<?php\nclass Stock\n{\n    public int $qty = 5;\n    public int $min = 0;\n}\n");
    let third = origin.commit("Start with five");
    origin.publish_pr(7, "feature");
    origin.checkout("main");

    let root = tempfile::tempdir().unwrap();
    let store = RepoStore::new(root.path(), None);
    let git = store.ensure_repo("acme", "shop", &origin.url()).unwrap();
    let head = store.fetch_pr(&git, 7, "main").unwrap().head_sha;
    assert_eq!(missing_blobs(&git, &head, "src/Stock.php"), 3);

    assert_eq!(store.hydrate_history(&git, &head, "src/Stock.php").unwrap(), 3);
    assert_eq!(missing_blobs(&git, &head, "src/Stock.php"), 0);
    // Other files' blobs are left alone.
    assert!(missing_blobs(&git, &head, "README.md") > 0);

    let blamed = blame(&git, &head, "src/Stock.php").unwrap();
    let on = |line: u32| blamed.at(line).map(|(_, c)| c.sha.clone()).unwrap();
    assert_eq!([on(1), on(2), on(3), on(4), on(5), on(6)], [&first, &first, &first, &third, &second, &first].map(String::clone));
    let (chunk, commit) = blamed.at(4).unwrap();
    assert_eq!(*chunk, BlameChunk { start: 4, len: 1, commit: chunk.commit });
    assert_eq!(commit.summary, "Start with five");
    assert_eq!(commit.author, "Test");
    assert!(commit.time > 0);
    // Consecutive lines of one commit are one chunk; every line is covered once.
    assert_eq!(blamed.chunks.iter().map(|c| (c.start, c.len)).collect::<Vec<_>>(), [(1, 3), (4, 1), (5, 1), (6, 1)]);
    assert!(blamed.at(7).is_none());
}

#[test]
fn parses_porcelain_groups_with_a_header_per_line() {
    let out = b"aaaa 1 1 2\nauthor Ann\nauthor-time 100\nsummary First\nfilename f\n\tone\naaaa 2 2\n\ttwo\nbbbb 1 3 1\nauthor Bob\nauthor-time 200\nsummary Second\nprevious aaaa f\nfilename f\n\tthree\naaaa 3 4 1\n\tfour\n";
    let blamed = parse_porcelain(out);
    assert_eq!(blamed.commits.len(), 2);
    assert_eq!((blamed.commits[1].author.as_str(), blamed.commits[1].time, blamed.commits[1].summary.as_str()), ("Bob", 200, "Second"));
    assert_eq!(blamed.chunks.iter().map(|c| (c.start, c.len, c.commit)).collect::<Vec<_>>(), [(1, 2, 0), (3, 1, 1), (4, 1, 0)]);
}

fn pull(number: u64, merged: bool, merge_commit_sha: Option<&str>) -> CommitPull {
    CommitPull { number, html_url: format!("https://github.com/acme/shop/pull/{number}"), merged, merge_commit_sha: merge_commit_sha.map(str::to_string) }
}

#[test]
fn a_commit_that_closed_a_pr_opens_that_pr() {
    let web = "https://github.com/acme/shop";
    // The squash commit of #12 also landed in the still open #13 (rebased onto it).
    let pulls = [pull(13, false, None), pull(9, true, Some("other")), pull(12, true, Some("abc"))];
    assert_eq!(commit_link(web, "abc", &pulls), "https://github.com/acme/shop/pull/12");
    // A commit of a PR merged with a merge commit opens that PR too.
    assert_eq!(commit_link(web, "def", &[pull(9, true, Some("other"))]), "https://github.com/acme/shop/pull/9");
    // Only in open PRs, or in none: the commit itself.
    assert_eq!(commit_link(web, "def", &[pull(13, false, None)]), "https://github.com/acme/shop/commit/def");
    assert_eq!(commit_link(web, "def", &[]), "https://github.com/acme/shop/commit/def");
}

#[tokio::test]
async fn looks_up_the_prs_of_a_commit() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/repos/acme/shop/commits/abc/pulls"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            { "number": 12, "html_url": "https://github.com/acme/shop/pull/12", "merged_at": "2026-12-01T10:00:00Z", "merge_commit_sha": "abc", "state": "closed" },
            { "number": 13, "html_url": "https://github.com/acme/shop/pull/13", "merged_at": null, "merge_commit_sha": null, "state": "open" }
        ])))
        .expect(1)
        .mount(&server)
        .await;

    let client = GitHubClient::new(server.uri(), "t").unwrap();
    let pulls = client.commit_pulls("acme", "shop", "abc").await.unwrap();

    assert_eq!(pulls, [pull(12, true, Some("abc")), pull(13, false, None)]);
}
