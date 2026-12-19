mod ui_c_support;
use gpui_kit::TestAppContext;
use ui_c_support::*;
use wispy_core::drafts::DraftStatus;

#[gpui_kit::test]
async fn overview_search_and_filters_keep_plan_indexes(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "first block prepared with a suggestion", |cx| {
        panel.read(cx).threads.len() == 2 && ui.session.read(cx).drafts.iter().any(|d| d.draft.status == DraftStatus::Suggested)
    }).await;
    let (ids, path) = panel.read_with(cx, |p, _| {
        let planner = p.threads.iter().find(|t| t.plan.is_some()).unwrap();
        (planner.block_ids.clone(), planner.plan.as_ref().unwrap().blocks[1].files[0].path().to_uppercase())
    });
    let click = |cx: &mut TestAppContext, id: &'static str| {
        ui.frame(cx);
        let button = ui.shown(cx, id).unwrap_or_else(|| panic!("missing {id}"));
        ui.click(cx, button.bounds().center());
        ui.frame(cx);
    };
    click(cx, "walkthrough-attention");
    assert!(ui.shown(cx, "walkthrough-block-0").is_some());
    assert!(ui.shown(cx, "walkthrough-block-1").is_none());
    click(cx, "walkthrough-search");
    ui.input(cx, "SeCoNd");
    ui.keys(cx, "enter");
    assert!(ui.shown(cx, "walkthrough-empty").is_some());
    click(cx, "walkthrough-all");
    assert!(ui.shown(cx, "walkthrough-block-0").is_none());
    assert!(ui.shown(cx, "walkthrough-block-1").is_some());
    click(cx, "walkthrough-search");
    ui.keys(cx, &secondary("a"));
    ui.input(cx, &path);
    assert!(ui.shown(cx, "walkthrough-block-0").is_none());
    assert!(ui.shown(cx, "walkthrough-block-1").is_some());
    ui.keys(cx, "up enter");
    ui.wait(cx, "opened second block", |cx| panel.read(cx).active.as_ref() == Some(&ids[1])).await;
    click(cx, "walkthrough-stay");
    ui.keys(cx, "escape");
    click(cx, "walkthrough-remaining");
    assert!(ui.shown(cx, "walkthrough-empty").is_some());
    click(cx, "walkthrough-search");
    ui.keys(cx, &format!("{} backspace", secondary("a")));
    assert!(ui.shown(cx, "walkthrough-block-0").is_some());
    assert!(ui.shown(cx, "walkthrough-block-1").is_none());
    click(cx, "walkthrough-remaining");
    ui.keys(cx, "j enter");
    assert!(panel.read_with(cx, |p, _| p.active.as_ref() == Some(&ids[0])));
    click(cx, "walkthrough-skip");
    assert!(ui.shown(cx, "walkthrough-empty").is_some());
    click(cx, "walkthrough-all");
    click(cx, "walkthrough-search");
    ui.input(cx, "part");
    ui.keys(cx, "down enter");
    assert!(panel.read_with(cx, |p, _| p.active.as_ref() == Some(&ids[1])));
    ui.close(cx).await;
}
