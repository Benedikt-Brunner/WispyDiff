mod ui_c_support;
use gpui_kit::{MouseButton, TestAppContext};
use ui_c_support::*;

#[gpui_kit::test]
async fn file_menu_opens_only_a_covering_block_in_the_current_range(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    let right_click = |cx: &mut TestAppContext, index: usize| {
        ui.frame(cx);
        let row = ui.shown(cx, ("file", index)).unwrap();
        ui.click_button(cx, row.bounds().center(), MouseButton::Right);
        ui.shown(cx, "file-blocks")
    };
    assert!(right_click(cx, 0).is_none());
    assert!(ui.session.read_with(cx, |s, _| s.walkthrough.current().is_none()));

    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "first block prepared", |cx| panel.read(cx).threads.len() == 2).await;
    let (path, id) = panel.read_with(cx, |p, _| {
        let planner = p.threads.iter().find(|t| t.plan.is_some()).unwrap();
        (planner.plan.as_ref().unwrap().blocks[1].files[0].path().to_owned(), planner.block_ids[1].clone())
    });
    let diff = ui.diff(cx);
    let file = diff.read_with(cx, |d, _| d.view.summary.files.iter().position(|f| f.path == path).unwrap());
    ui.frame(cx);
    let close = ui.shown(cx, "walkthrough-close").unwrap();
    ui.click(cx, close.bounds().center());
    let menu = right_click(cx, file).expect("jump to the second block");
    ui.click(cx, menu.bounds().center());
    ui.wait(cx, "second block opened", |cx| panel.read(cx).active.as_ref() == Some(&id)).await;
    assert!(diff.read_with(cx, |d, _| d.filtered()[0] && !d.filtered()[file]));

    ui.frame(cx);
    let close = ui.shown(cx, "walkthrough-close").unwrap();
    ui.click(cx, close.bounds().center());
    ui.focus_diff(cx);
    ui.keys(cx, "shift-[");
    ui.wait(cx, "extended range", |cx| diff.read(cx).lo < diff.read(cx).hi).await;
    assert!(right_click(cx, 0).is_none());
    assert_eq!(f.log().iter().filter(|e| e["prompt"].as_str().is_some_and(|p| p.contains("Question: Plan this walkthrough."))).count(), 1);
    ui.close(cx).await;
}
