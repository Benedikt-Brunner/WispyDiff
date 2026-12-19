mod ui_c_support;
use gpui_kit::{SharedString, TestAppContext};
use ui_c_support::*;
use wispy_core::drafts::DraftStatus;

#[gpui_kit::test]
async fn submit_keeps_suggestion_and_links_back_to_its_pr(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    ui.wait(cx, "block suggestion", |cx| {
        ui.session.read(cx).drafts.iter().any(|d| d.draft.status == DraftStatus::Suggested)
    }).await;
    let (stack, id, pr) = ui.session.read_with(cx, |s, _| {
        let d = s.drafts.iter().find(|d| d.draft.status == DraftStatus::Suggested).unwrap();
        (s.stack.as_ref().unwrap().stack_id.clone(), d.draft.id.clone(), d.pr_index as usize)
    });

    ui.focus_diff(cx);
    ui.keys(cx, "r");
    ui.wait(cx, "summary focused", |cx| {
        ui.app.read(cx).sheet.as_ref().is_some_and(|s| s.read(cx).focused() == Some(2))
    }).await;
    ui.input(cx, "Review summary only");
    ui.keys(cx, &secondary("enter"));
    ui.wait(cx, "summary submitted", |cx| ui.app.read(cx).sheet.is_none()).await;
    let drafts = f.backend.list_drafts(stack).await.unwrap();
    assert!(drafts.iter().any(|d| d.draft.id == id && d.draft.status == DraftStatus::Suggested));

    let diff = ui.diff(cx);
    ui.focus_diff(cx);
    ui.keys(cx, "[");
    ui.wait(cx, "another PR", |cx| diff.read(cx).hi < pr).await;
    ui.keys(cx, "r");
    ui.wait(cx, "sheet ready", |cx| {
        ui.app.read(cx).sheet.as_ref().is_some_and(|s| !s.read(cx).listed().is_empty())
    }).await;
    let link = ui.shown(cx, SharedString::from(format!("sheet-suggestion-{id}"))).unwrap();
    ui.click(cx, link.bounds().center());
    ui.wait(cx, "jump to the proposal", |cx| {
        ui.app.read(cx).sheet.is_none() && diff.read(cx).lo == pr && diff.read(cx).flash.is_some()
    }).await;
    assert!(ui.shown(cx, SharedString::from(format!("accept-{id}"))).is_some());
    ui.close(cx).await;
}
