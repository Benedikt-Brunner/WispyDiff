//! Which inbox tab a group goes in. A group sits in exactly one: Waiting while the user marked
//! it so (until its PRs move), New changes when a PR moved since the user reviewed or marked it,
//! Reviewed when every PR is reviewed at its current head, otherwise Open.
//!
//! What decides is the group's PRs by others; a group of only the user's own PRs is Reviewed
//! while each is marked at its current head, otherwise Open (or Waiting). Waiting is kept as `owner/repo#N@head` marks: the group stays waiting while every
//! deciding PR is still at the head it was marked at (the user's own: still there at all), so a
//! push from the author brings it back.

use std::collections::HashSet;

use wispy_core::inbox::InboxPr;
use wispy_core::service::{InboxEntry, PrProgress};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
    Open,
    Reviewed,
    NewChanges,
    Waiting,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Open, Tab::Reviewed, Tab::NewChanges, Tab::Waiting];

    pub fn label(self) -> &'static str {
        match self {
            Tab::Open => "Open",
            Tab::Reviewed => "Reviewed",
            Tab::NewChanges => "New changes",
            Tab::Waiting => "Waiting",
        }
    }

    /// How it's remembered.
    pub fn id(self) -> &'static str {
        match self {
            Tab::Open => "open",
            Tab::Reviewed => "reviewed",
            Tab::NewChanges => "changes",
            Tab::Waiting => "waiting",
        }
    }

    pub fn from_id(id: &str) -> Tab {
        Tab::ALL.into_iter().find(|t| t.id() == id).unwrap_or(Tab::Open)
    }

    /// The next (or previous) tab, wrapping.
    pub fn step(self, forward: bool) -> Tab {
        let i = Tab::ALL.iter().position(|t| *t == self).unwrap_or(0);
        let n = Tab::ALL.len();
        Tab::ALL[if forward { (i + 1) % n } else { (i + n - 1) % n }]
    }
}

/// The two halves of the Open tab.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    /// Has PRs by others (where the user's review is requested, or that they reviewed before).
    Requested,
    /// Only the user's own PRs.
    Yours,
}

impl Section {
    pub fn label(self) -> &'static str {
        match self {
            Section::Requested => "Review requested",
            Section::Yours => "Your PRs",
        }
    }
}

pub fn section(entry: &InboxEntry) -> Section {
    if entry.group.prs.iter().all(|p| p.authored) {
        Section::Yours
    } else {
        Section::Requested
    }
}

pub fn label(pr: &InboxPr) -> String {
    format!("{}#{}", pr.repo, pr.number)
}

/// Reviewed or marked at the PR's current head.
pub fn up_to_date(p: &PrProgress) -> bool {
    (p.review.is_some() && !p.changed_since_review) || (p.marked && !p.changed_since_marked)
}

/// Reviewed or marked, and the head moved since.
pub fn changed_since(p: &PrProgress) -> bool {
    (p.review.is_some() || p.marked) && !up_to_date(p)
}

/// Done with at its current head. GitHub drops a review request once the review is in, so a
/// request beside a review at the same head means the author asked again: not done.
fn done(pr: &InboxPr, p: &PrProgress) -> bool {
    (p.marked && !p.changed_since_marked) || (p.review.is_some() && !p.changed_since_review && !pr.requested)
}

/// The PRs that decide the group's tab: those by others, or every PR of a group of one's own.
fn deciding(entry: &InboxEntry) -> Vec<usize> {
    let prs = &entry.group.prs;
    let others: Vec<usize> = (0..prs.len()).filter(|&i| !prs[i].authored).collect();
    if others.is_empty() {
        (0..prs.len()).collect()
    } else {
        others
    }
}

fn mark(pr: &InboxPr) -> String {
    format!("{}@{}", label(pr), pr.head_sha)
}

/// Whether the user marked the group as waiting and its deciding PRs haven't moved since.
pub fn waiting(entry: &InboxEntry, marks: &HashSet<String>) -> bool {
    let prs = &entry.group.prs;
    deciding(entry).iter().all(|&i| {
        let pr = &prs[i];
        if pr.authored {
            let prefix = format!("{}@", label(pr));
            marks.iter().any(|m| m.starts_with(&prefix))
        } else {
            marks.contains(&mark(pr))
        }
    })
}

/// The marks after `w` on the group: waiting while it was not, or not any more. Marks of PRs no
/// longer in `entries` are dropped.
pub fn toggle_waiting(entries: &[InboxEntry], index: usize, marks: &HashSet<String>) -> HashSet<String> {
    let listed: HashSet<String> = entries.iter().flat_map(|e| e.group.prs.iter().map(label)).collect();
    let group: HashSet<String> = entries[index].group.prs.iter().map(label).collect();
    let pr_of = |m: &String| m.rsplit_once('@').map(|(l, _)| l.to_string()).unwrap_or_default();
    let was = waiting(&entries[index], marks);
    let mut next: HashSet<String> = marks.iter().filter(|m| listed.contains(&pr_of(m)) && !group.contains(&pr_of(m))).cloned().collect();
    if !was {
        next.extend(entries[index].group.prs.iter().map(mark));
    }
    next
}

pub fn tab(entry: &InboxEntry, marks: &HashSet<String>) -> Tab {
    if waiting(entry, marks) {
        return Tab::Waiting;
    }
    let prs = &entry.group.prs;
    if prs.iter().all(|p| p.authored) {
        // Your own PRs: only your `M` mark counts (your comments on them aren't a review), and
        // your own pushes just bring the group back to Open.
        let marked = (0..prs.len()).all(|i| entry.progress.get(i).is_some_and(|p| p.marked && !p.changed_since_marked));
        return if marked { Tab::Reviewed } else { Tab::Open };
    }
    let deciding = deciding(entry);
    let progress = |i: usize| entry.progress.get(i);
    if deciding.iter().any(|&i| progress(i).is_some_and(changed_since)) {
        Tab::NewChanges
    } else if deciding.iter().all(|&i| progress(i).is_some_and(|p| done(&prs[i], p))) {
        Tab::Reviewed
    } else {
        Tab::Open
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wispy_core::inbox::InboxGroup;

    fn pr(number: u64, head: &str, requested: bool, authored: bool) -> InboxPr {
        InboxPr {
            repo: "acme/shop".into(),
            number,
            title: String::new(),
            url: String::new(),
            draft: false,
            author: String::new(),
            base_ref: String::new(),
            head_ref: String::new(),
            head_sha: head.into(),
            updated_at: String::new(),
            requested,
            authored,
            my_review: None,
            body_html: String::new(),
            auto_merge: false,
            stats: None,
        }
    }

    fn progress(review: bool, moved: bool) -> PrProgress {
        PrProgress { review: review.then(|| "APPROVED".into()), changed_since_review: review && moved, marked: false, changed_since_marked: false }
    }

    fn entry(prs: Vec<(InboxPr, PrProgress)>) -> InboxEntry {
        let (prs, progress): (Vec<_>, Vec<_>) = prs.into_iter().unzip();
        InboxEntry { group: InboxGroup { repo: "acme/shop".into(), prs, updated_at: String::new(), parents: vec![] }, ready: false, drafts: 0, progress, fetched_at: None }
    }

    #[test]
    fn a_group_goes_in_one_tab_by_the_prs_of_others() {
        let none = HashSet::new();
        let requested = entry(vec![(pr(1, "a", true, false), progress(false, false))]);
        assert_eq!(tab(&requested, &none), Tab::Open);
        let reviewed = entry(vec![(pr(1, "a", false, false), progress(true, false))]);
        assert_eq!(tab(&reviewed, &none), Tab::Reviewed);
        let moved = entry(vec![(pr(1, "a", false, false), progress(true, true)), (pr(2, "b", true, false), progress(false, false))]);
        assert_eq!(tab(&moved, &none), Tab::NewChanges, "a PR changed since the review wins over one still to review");
        let asked_again = entry(vec![(pr(1, "a", true, false), progress(true, false))]);
        assert_eq!(tab(&asked_again, &none), Tab::Open, "the author asked for another review");
        // My PR at the bottom of a stack of others' doesn't hold it in Open.
        let mixed = entry(vec![(pr(1, "a", false, true), progress(false, false)), (pr(2, "b", false, false), progress(true, false))]);
        assert_eq!(tab(&mixed, &none), Tab::Reviewed);
        assert_eq!(section(&mixed), Section::Requested);
        let mine = entry(vec![(pr(1, "a", false, true), progress(false, false))]);
        assert_eq!((tab(&mine, &none), section(&mine)), (Tab::Open, Section::Yours));
        // My own PR: commenting on it isn't a review, marking it is; my push brings it back.
        let commented = entry(vec![(pr(1, "a", false, true), progress(true, false))]);
        assert_eq!(tab(&commented, &none), Tab::Open);
        let marked = PrProgress { review: None, changed_since_review: false, marked: true, changed_since_marked: false };
        let mine_marked = entry(vec![(pr(1, "a", false, true), marked.clone())]);
        assert_eq!(tab(&mine_marked, &none), Tab::Reviewed);
        let mine_pushed = entry(vec![(pr(1, "a", false, true), PrProgress { changed_since_marked: true, ..marked })]);
        assert_eq!(tab(&mine_pushed, &none), Tab::Open);
    }

    #[test]
    fn waiting_lasts_until_a_pr_by_others_moves() {
        let theirs = entry(vec![(pr(1, "a", false, true), progress(false, false)), (pr(2, "b", true, false), progress(false, false))]);
        let entries = vec![theirs.clone()];
        let marks = toggle_waiting(&entries, 0, &HashSet::new());
        assert_eq!(tab(&theirs, &marks), Tab::Waiting);
        // Pushing to my own PR keeps it waiting; a push to theirs brings it back.
        let mut pushed_mine = theirs.clone();
        pushed_mine.group.prs[0].head_sha = "a2".into();
        assert_eq!(tab(&pushed_mine, &marks), Tab::Waiting);
        let mut pushed_theirs = theirs.clone();
        pushed_theirs.group.prs[1].head_sha = "b2".into();
        assert_eq!(tab(&pushed_theirs, &marks), Tab::Open);
        // `w` again: not waiting, its marks gone.
        assert!(toggle_waiting(&entries, 0, &marks).is_empty());
        // `w` on a group that left Waiting marks it at its new heads.
        let again = toggle_waiting(&[pushed_theirs.clone()], 0, &marks);
        assert_eq!(tab(&pushed_theirs, &again), Tab::Waiting);
    }

    #[test]
    fn marks_of_prs_that_left_the_inbox_are_dropped() {
        let one = entry(vec![(pr(1, "a", true, false), progress(false, false))]);
        let marks: HashSet<String> = ["acme/shop#9@x".to_string()].into();
        assert_eq!(toggle_waiting(&[one], 0, &marks), ["acme/shop#1@a".to_string()].into());
    }

    #[test]
    fn tabs_step_round() {
        assert_eq!(Tab::Waiting.step(true), Tab::Open);
        assert_eq!(Tab::Open.step(false), Tab::Waiting);
        assert_eq!(Tab::from_id("changes"), Tab::NewChanges);
        assert_eq!(Tab::from_id("nonsense"), Tab::Open);
    }
}
