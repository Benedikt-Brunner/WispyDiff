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

#[gpui_kit::test]
async fn planner_writes_a_summary_the_reviewer_can_take_into_the_submit_sheet(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "plan", |cx| panel.read(cx).threads.iter().any(|t| t.plan.is_some())).await;
    let titles = panel.read_with(cx, |p, _| {
        p.threads.iter().find_map(|t| t.plan.as_ref()).unwrap().blocks.iter().map(|b| b.title.clone()).collect::<Vec<_>>()
    });
    assert_eq!(titles.len(), 2);
    click(&ui, cx, "walkthrough-block-0").await;
    click(&ui, cx, "walkthrough-reviewed").await;
    // Only a decision on every block completes the review.
    assert!(ui.shown(cx, "write-summary").is_none());
    click(&ui, cx, "walkthrough-skip").await;
    click(&ui, cx, "write-summary").await;
    ui.wait(cx, "summary", |cx| panel.read(cx).threads.iter().any(|t| !t.summaries.is_empty())).await;
    let question = panel.read_with(cx, |p, _| {
        let planner = p.threads.iter().find(|t| t.plan.is_some()).unwrap();
        planner.messages[planner.messages.len() - 2].text.clone()
    });
    assert_eq!(question, format!("Write the review summary with set_summaries. I reviewed “{}”. I skipped “{}”.", titles[0], titles[1]));
    ui.frame(cx);
    assert!(ui.shown(cx, "review-summaries").is_some());

    ui.focus_diff(cx);
    ui.keys(cx, "r");
    ui.wait(cx, "sheet ready", |cx| ui.app.read(cx).sheet.as_ref().is_some_and(|s| !s.read(cx).listed().is_empty())).await;
    let sheet = ui.app.read_with(cx, |app, _| app.sheet.clone().unwrap());
    // Other PRs of the stack have no summary to offer.
    let index = sheet.read_with(cx, |s, _| s.listed().iter().position(|n| *n == 2).unwrap());
    let offers = (0..sheet.read_with(cx, |s, _| s.listed().len())).filter(|i| ui.shown(cx, ("walkthrough-summary", *i)).is_some()).collect::<Vec<_>>();
    assert_eq!(offers, [index]);
    assert_eq!(sheet.read_with(cx, |s, cx| s.summary_text(2, cx)), "", "the reviewer decides whether to use it");
    let link = ui.shown(cx, ("walkthrough-summary", index)).unwrap();
    ui.click(cx, link.bounds().center());
    assert!(sheet.read_with(cx, |s, cx| s.summary_text(2, cx)).starts_with("The **capacity checks** in #2 hold up."));
    assert!(ui.shown(cx, ("walkthrough-summary", index)).is_none());
    ui.close(cx).await;
}

async fn click(ui: &Ui, cx: &mut TestAppContext, id: &'static str) {
    let start = std::time::Instant::now();
    loop {
        ui.frame(cx);
        if let Some(element) = ui.shown(cx, id) {
            return ui.click(cx, element.bounds().center());
        }
        assert!(start.elapsed() < TIMEOUT, "timed out waiting for {id}");
        cx.executor().timer(std::time::Duration::from_millis(10)).await;
    }
}
