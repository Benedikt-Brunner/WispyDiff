//! Which PRs of the open stack a newer version changes: their heads moved, they joined it or
//! they left it (merged, closed or rebased elsewhere). The stack bar marks those PRs' chips and
//! the title bar's "load latest" button names them.

/// What changed between the open stack and its newer version, each in stack order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct StackUpdate {
    /// In both, at another head.
    pub moved: Vec<u64>,
    /// Only in the newer version.
    pub joined: Vec<u64>,
    /// Only in the open one.
    pub left: Vec<u64>,
}

/// Up to this many PRs are named in the button; more are counted.
const NAMED: usize = 3;

impl StackUpdate {
    /// `old` / `new`: each PR's number and head, bottom to top.
    pub fn between<'a>(old: impl IntoIterator<Item = (u64, &'a str)>, new: impl IntoIterator<Item = (u64, &'a str)>) -> Self {
        let (old, new): (Vec<_>, Vec<_>) = (old.into_iter().collect(), new.into_iter().collect());
        let head_in = |list: &[(u64, &'a str)], n: u64| list.iter().find(|(m, _)| *m == n).map(|(_, h)| *h);
        let mut update = StackUpdate::default();
        for &(n, head) in &old {
            match head_in(&new, n) {
                Some(h) if h != head => update.moved.push(n),
                Some(_) => {}
                None => update.left.push(n),
            }
        }
        update.joined = new.iter().map(|(n, _)| *n).filter(|&n| head_in(&old, n).is_none()).collect();
        update
    }

    /// Whether the newer version changes PR `number` of the open stack (it moved or left).
    pub fn touches(&self, number: u64) -> bool {
        self.moved.contains(&number) || self.left.contains(&number)
    }

    /// The tooltip of the marker on PR `number`'s chip.
    pub fn chip_tooltip(&self, number: u64) -> String {
        let what = if self.left.contains(&number) {
            "Left the stack (merged, closed or rebased elsewhere)"
        } else {
            "New commits pushed"
        };
        format!("{what}\nClick to load the latest version")
    }

    /// The button's text: "#12, #14 · load latest", "4 PRs · load latest".
    pub fn label(&self) -> String {
        let all: Vec<u64> = self.moved.iter().chain(&self.joined).chain(&self.left).copied().collect();
        match all.len() {
            0 => "New commits · load latest".into(),
            n if n > NAMED => format!("{n} PRs · load latest"),
            _ => format!("{} · load latest", numbers(&all)),
        }
    }

    /// The button's tooltip: what happened to each PR.
    pub fn tooltip(&self) -> String {
        let mut lines = Vec::new();
        if !self.moved.is_empty() {
            lines.push(format!("New commits on {}", numbers(&self.moved)));
        }
        if !self.joined.is_empty() {
            lines.push(format!("{} joined the stack", numbers(&self.joined)));
        }
        if !self.left.is_empty() {
            lines.push(format!("{} left the stack (merged, closed or rebased elsewhere)", numbers(&self.left)));
        }
        if lines.is_empty() {
            lines.push("A newer version of the stack is on GitHub".into());
        }
        lines.push("Click to load the latest version".into());
        lines.join("\n")
    }
}

fn numbers(list: &[u64]) -> String {
    list.iter().map(|n| format!("#{n}")).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use super::StackUpdate;

    #[test]
    fn names_the_prs_whose_heads_moved() {
        let update = StackUpdate::between([(1, "a"), (2, "b"), (3, "c")], [(1, "a"), (2, "b2"), (3, "c2")]);
        assert_eq!(update.moved, [2, 3]);
        assert!(update.touches(2) && !update.touches(1));
        assert_eq!(update.label(), "#2, #3 · load latest");
        assert_eq!(update.tooltip(), "New commits on #2, #3\nClick to load the latest version");
    }

    #[test]
    fn prs_joining_and_leaving_count_too() {
        let update = StackUpdate::between([(1, "a"), (2, "b")], [(2, "b"), (3, "c")]);
        assert_eq!(update, StackUpdate { moved: vec![], joined: vec![3], left: vec![1] });
        assert!(update.touches(1) && !update.touches(3));
        assert!(update.chip_tooltip(1).starts_with("Left the stack"));
        assert_eq!(update.label(), "#3, #1 · load latest");
        assert!(update.tooltip().starts_with("#3 joined the stack\n#1 left the stack"));
    }

    #[test]
    fn many_prs_are_counted() {
        let old = [(1, "a"), (2, "b"), (3, "c"), (4, "d")];
        let new = [(1, "a2"), (2, "b2"), (3, "c2"), (4, "d2")];
        assert_eq!(StackUpdate::between(old, new).label(), "4 PRs · load latest");
    }

    #[test]
    fn nothing_named_still_offers_loading() {
        assert_eq!(StackUpdate::between([(1, "a")], [(1, "a")]).label(), "New commits · load latest");
    }
}
