//! Blame mode (⇧B): each line's last commit, a click opening its PR (or the commit) on GitHub.
mod ui_c_support;
use gpui_kit::{point, px, TestAppContext};
use ui_c_support::*;
use wispy_core::model::row_kind;
use wispydiff::diff::UnifiedRow;

/// The first unified row of `file` of kind `kind`: its offset and head (or, deleted, old) line.
fn first_row(ui: &Ui, cx: &mut TestAppContext, file: usize, kind: u8) -> Option<(u32, u32)> {
    ui.diff(cx).read_with(cx, |d, _| {
        (0..d.segment(file).rows).find_map(|o| match d.unified_at(file, o) {
            UnifiedRow::Row(r) if r.k == kind => Some((o, if kind == row_kind::DELETED { r.o } else { r.n }.unwrap())),
            _ => None,
        })
    })
}

async fn click_blame(ui: &Ui, cx: &mut TestAppContext, fixture: &Fixture, file: usize, offset: u32, url: &str) {
    ui.reveal_row(cx, file, offset);
    let bounds = ui.row_bounds(cx, file, offset).expect("row painted");
    ui.click(cx, point(bounds.left() + px(40.), bounds.center().y));
    ui.wait(cx, url, |_| fixture.log().iter().any(|l| l["opened"] == url)).await;
}

#[gpui_kit::test]
async fn blame_names_each_lines_commit_and_opens_the_pr_it_closed(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let ui = Ui::mount(cx, &fixture);
    ui.open(cx, 1).await;
    ui.focus_diff(cx);
    // A modified file shown unified, with unchanged and added lines.
    let files = ui.paths(cx).len();
    let file = (0..files)
        .find(|&f| first_row(&ui, cx, f, row_kind::CONTEXT).is_some() && first_row(&ui, cx, f, row_kind::ADDED).is_some())
        .expect("a modified file");
    let (context, context_line) = first_row(&ui, cx, file, row_kind::CONTEXT).unwrap();
    let (added, added_line) = first_row(&ui, cx, file, row_kind::ADDED).unwrap();
    let initial = fixture.git(&["rev-list", "--max-parents=0", "main"]);
    let pr_head = fixture.git(&["rev-parse", "stack/1"]);

    ui.keys(cx, "shift-b");
    assert!(ui.diff(cx).read_with(cx, |d, _| d.blame_on));
    // A file's blame loads once its rows are drawn.
    ui.reveal_row(cx, file, context);
    ui.wait(cx, "blame loaded", |cx| ui.diff(cx).read(cx).blamed_commit(file, true, context_line).is_some()).await;
    let blamed = |cx: &mut TestAppContext, line| ui.diff(cx).read_with(cx, |d, _| d.blamed_commit(file, true, line));
    assert_eq!(blamed(cx, context_line), Some(initial.clone()));
    assert_eq!(blamed(cx, added_line), Some(pr_head.clone()));

    // The initial import closed a PR (squash-merged): its blame opens that PR, not the commit.
    fixture.get(&format!("/__merged/{initial}/77"));
    click_blame(&ui, cx, &fixture, file, context, "https://github.com/wispy/fixture/pull/77").await;
    // A commit only in the open PR under review opens the commit itself.
    click_blame(&ui, cx, &fixture, file, added, &format!("https://github.com/wispy/fixture/commit/{pr_head}")).await;

    // Side by side, the left half blames the base version.
    ui.keys(cx, "s");
    ui.wait(cx, "base blame loaded", |cx| ui.diff(cx).read(cx).blamed_commit(file, false, 1).is_some()).await;
    assert_eq!(ui.diff(cx).read_with(cx, |d, _| d.blamed_commit(file, false, 1)), Some(initial));

    ui.keys(cx, "shift-b");
    assert!(!ui.diff(cx).read_with(cx, |d, _| d.blame_on));
    ui.close(cx).await;
}
