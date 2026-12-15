//! Blame mode (⇧B): each line's last commit, a click opening its PR (or the commit) on GitHub.
mod ui_c_support;
use gpui_kit::{point, px, Modifiers, ModifiersChangedEvent, TestAppContext, VisualTestContext};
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

// The read-only file view blames its lines too: ⇧B toggles it there, a click opens the commit's PR.
#[gpui_kit::test]
async fn the_read_only_file_view_blames_its_lines(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let ui = Ui::mount(cx, &fixture);
    ui.open(cx, 1).await;
    ui.focus_diff(cx);
    let (stack, hi) = ui.diff(cx).read_with(cx, |d, _| (d.stack_id.clone(), d.hi));
    let diff = ui.paths(cx);
    let head = fixture.backend.head_files(stack, hi).await.unwrap();
    let outside = head.iter().find(|p| !diff.contains(p)).expect("a file outside the diff").clone();
    let blamed_first = fixture.git(&["blame", "--porcelain", "-L1,1", "stack/1", "--", &outside]);
    let blamed_first = blamed_first.split_whitespace().next().unwrap().to_string();

    // Shift Shift, the file's path, Enter: it opens read-only, without blame until ⇧B.
    let mut visual = VisualTestContext::from_window(ui.window, cx);
    for _ in 0..2 {
        visual.simulate_event(ModifiersChangedEvent { modifiers: Modifiers { shift: true, ..Default::default() }, ..Default::default() });
        visual.simulate_event(ModifiersChangedEvent::default());
    }
    ui.frame(cx);
    ui.input(cx, &outside);
    ui.wait(cx, "outside file listed", |cx| ui.diff(cx).read(cx).file_search().is_some_and(|s| s.read(cx).listed().iter().any(|(p, _)| *p == outside))).await;
    let at = ui.diff(cx).read_with(cx, |d, cx| d.file_search().unwrap().read(cx).listed().iter().position(|(p, _)| *p == outside).unwrap());
    for _ in 0..at {
        ui.keys(cx, "down");
    }
    ui.keys(cx, "enter");
    ui.wait(cx, "file view loaded", |cx| ui.diff(cx).read(cx).file_view.as_ref().is_some_and(|v| v.path == outside && v.lines.is_some())).await;
    assert!(ui.shown(cx, ("file-view-blame", 0usize)).is_none());

    ui.keys(cx, "shift-b");
    ui.wait(cx, "file view blame loaded", |cx| ui.diff(cx).read(cx).file_view_blamed_commit(1).is_some()).await;
    assert_eq!(ui.diff(cx).read_with(cx, |d, _| d.file_view_blamed_commit(1)), Some(blamed_first.clone()));

    // A click on the column opens the PR the commit came through; the view stays open.
    fixture.get(&format!("/__merged/{blamed_first}/78"));
    let cell = ui.shown(cx, ("file-view-blame", 0usize)).expect("blame column painted");
    ui.click(cx, cell.bounds().center());
    ui.wait(cx, "PR opened", |_| fixture.log().iter().any(|l| l["opened"] == "https://github.com/wispy/fixture/pull/78")).await;
    assert!(ui.diff(cx).read_with(cx, |d, _| d.file_view.is_some()));

    ui.keys(cx, "shift-b");
    assert!(ui.shown(cx, ("file-view-blame", 0usize)).is_none());
    ui.close(cx).await;
}
