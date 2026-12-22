//! An issue or pull request as people discuss it on GitHub: its description and comments.
use serde::Serialize;
use serde_json::Value;

use crate::error::{Error, Result};
use crate::github::GitHubClient;
use crate::pr_ref::PrRef;

/// Both kinds share their numbers, so one query answers for either. The states are aliased:
/// GraphQL refuses one name for fields of different types.
const QUERY: &str = "query($owner: String!, $repo: String!, $number: Int!) {
  repository(owner: $owner, name: $repo) {
    isPrivate
    issueOrPullRequest(number: $number) {
      __typename
      ... on Issue {
        title body url createdAt issueState: state author { login }
        labels(first: 20) { nodes { name } }
        comments(last: 100) { totalCount nodes { body createdAt isMinimized author { login } } }
      }
      ... on PullRequest {
        title body url createdAt prState: state isDraft author { login }
        labels(first: 20) { nodes { name } }
        closingIssuesReferences(first: 20) { nodes { number title state repository { nameWithOwner } } }
        reviews(last: 100) { nodes { body state submittedAt author { login } } }
        comments(last: 100) { totalCount nodes { body createdAt isMinimized author { login } } }
      }
    }
  }
}";

/// Longer texts are cut, and the oldest comments left out, so one discussion can't fill an
/// agent's context (in characters).
const TEXT_LIMIT: usize = 20_000;
const TOTAL_LIMIT: usize = 60_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Discussion {
    /// "issue" or "pull request".
    pub kind: &'static str,
    /// "acme/shop#42".
    pub id: String,
    pub title: String,
    pub state: String,
    pub author: String,
    pub created_at: String,
    pub url: String,
    pub labels: Vec<String>,
    pub description: String,
    /// The issues merging this PR closes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub closes: Vec<LinkedIssue>,
    /// Oldest first, with the summaries of a PR's reviews among them. Comments hidden on GitHub are left out.
    pub comments: Vec<DiscussionComment>,
    /// Older comments not in `comments`.
    #[serde(skip_serializing_if = "is_zero")]
    pub omitted_older_comments: usize,
    #[serde(skip)]
    pub private: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LinkedIssue {
    pub id: String,
    pub title: String,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscussionComment {
    pub author: String,
    pub at: String,
    /// The verdict, on a review's summary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review: Option<String>,
    pub body: String,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

impl GitHubClient {
    /// The issue or PR `id` with its newest comments.
    pub async fn discussion(&self, id: &PrRef) -> Result<Discussion> {
        let data = self.graphql(QUERY, serde_json::json!({ "owner": id.owner, "repo": id.repo, "number": id.number })).await?;
        let repository = &data["repository"];
        let node = &repository["issueOrPullRequest"];
        if node.is_null() {
            return Err(Error::GitHub(format!("{id} not found")));
        }
        Ok(parse(id, repository["isPrivate"].as_bool().unwrap_or(true), node))
    }
}

fn parse(id: &PrRef, private: bool, node: &Value) -> Discussion {
    let is_pr = node["__typename"] == "PullRequest";
    let mut comments: Vec<DiscussionComment> = nodes(&node["comments"])
        .filter(|c| c["isMinimized"] != true)
        .map(|c| DiscussionComment { author: author(c), at: text(&c["createdAt"]), review: None, body: cut(&c["body"]) })
        .collect();
    // A review without a summary only has line comments, which `list_review_threads` shows.
    comments.extend(nodes(&node["reviews"]).filter(|r| r["state"] != "PENDING" && !text(&r["body"]).trim().is_empty()).map(|r| {
        DiscussionComment { author: author(r), at: text(&r["submittedAt"]), review: Some(text(&r["state"]).to_lowercase()), body: cut(&r["body"]) }
    }));
    comments.sort_by(|a, b| a.at.cmp(&b.at));
    let description = cut(&node["body"]);
    let mut left = TOTAL_LIMIT.saturating_sub(description.chars().count());
    let kept = comments.iter().rev().take_while(|c| {
        let size = c.body.chars().count();
        let fits = size <= left;
        left = left.saturating_sub(size);
        fits
    }).count();
    let dropped = comments.len() - kept;
    comments.drain(..dropped);
    let unfetched = node["comments"]["totalCount"].as_u64().unwrap_or_default() as usize;
    let unfetched = unfetched.saturating_sub(nodes(&node["comments"]).count());
    Discussion {
        kind: if is_pr { "pull request" } else { "issue" },
        id: id.to_string(),
        title: text(&node["title"]),
        state: match text(&node[if is_pr { "prState" } else { "issueState" }]).to_lowercase() {
            open if open == "open" && node["isDraft"] == true => "draft".into(),
            state => state,
        },
        author: author(node),
        created_at: text(&node["createdAt"]),
        url: text(&node["url"]),
        labels: nodes(&node["labels"]).map(|l| text(&l["name"])).collect(),
        description,
        closes: nodes(&node["closingIssuesReferences"])
            .map(|i| LinkedIssue {
                id: format!("{}#{}", text(&i["repository"]["nameWithOwner"]), i["number"]),
                title: text(&i["title"]),
                state: text(&i["state"]).to_lowercase(),
            })
            .collect(),
        comments,
        omitted_older_comments: unfetched + dropped,
        private,
    }
}

fn nodes(connection: &Value) -> impl Iterator<Item = &Value> {
    connection["nodes"].as_array().into_iter().flatten()
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_string()
}

fn author(node: &Value) -> String {
    node["author"]["login"].as_str().unwrap_or("ghost").to_string()
}

fn cut(value: &Value) -> String {
    let text = value.as_str().unwrap_or_default();
    match text.char_indices().nth(TEXT_LIMIT) {
        Some((end, _)) => format!("{}\n… (cut here; the rest is on GitHub)", &text[..end]),
        None => text.to_string(),
    }
}
