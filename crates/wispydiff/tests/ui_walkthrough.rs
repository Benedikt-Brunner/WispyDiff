mod ui_c_support;
use gpui_kit::{AppContext, ElementId, Focusable, TestAppContext};
use std::time::{Duration, Instant};
use ui_c_support::*;
use wispy_core::drafts::DraftStatus;

async fn click_element(ui: &Ui, cx: &mut TestAppContext, id: &'static str) {
    let start = Instant::now();
    let name = ElementId::Name(id.into());
    loop {
        ui.frame(cx);
        if let Some(element) = ui
            .snapshots(cx)
            .iter()
            .find(|s| s.visible() && s.path().last() == Some(&name))
        {
            ui.click(cx, element.bounds().center());
            return;
        }
        assert!(start.elapsed() < TIMEOUT, "timed out waiting for {id}");
        cx.executor().timer(Duration::from_millis(10)).await;
    }
}

#[gpui_kit::test]
async fn step_through_ranges_and_resume_at_the_last_location(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    ui.wait(cx, "plan", |cx| {
        ui.session.read(cx).walkthrough.current().is_some_and(|p| p.read(cx).threads.iter().any(|t| t.plan.is_some()))
    }).await;
    ui.frame(cx);
    ui.keys(cx, "enter");
    let diff = ui.diff(cx);
    let first = diff.read_with(cx, |d, _| d.flash.unwrap());
    assert_eq!(first.file, 0);
    assert_eq!(first.to, first.from + 1);
    ui.keys(cx, "alt-down");
    let next = diff.read_with(cx, |d, _| d.flash.unwrap());
    assert_eq!((next.file, next.from, next.to), (0, first.to, first.to));
    click_element(&ui, cx, "location-previous").await;
    assert_eq!(diff.read_with(cx, |d, _| d.flash.unwrap().from), first.from);
    click_element(&ui, cx, "location-next").await;
    click_element(&ui, cx, "walkthrough-overview").await;
    click_element(&ui, cx, "walkthrough-block-0").await;
    assert_eq!(diff.read_with(cx, |d, _| d.flash.unwrap().from), next.from);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn walkthrough_advances_to_remaining_block_and_reuses_plan(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    ui.wait(cx, "first block prepared on the overview", |cx| {
        ui.session.read(cx).walkthrough.current().is_some_and(|panel| {
            let p = panel.read(cx);
            p.threads.len() == 2 && p.threads.iter().any(|t| t.plan.is_some() && Some(&t.id) == p.active.as_ref())
        })
    }).await;
    assert!(ui.diff(cx).read_with(cx, |d, _| d.filtered().iter().all(|hidden| !hidden)));
    ui.wait(cx, "block suggestion in the diff", |cx| {
        ui.session.read(cx).drafts.iter().any(|d| {
            d.draft.status == DraftStatus::Suggested && d.draft.body == "Check this edge case."
        })
    })
    .await;

    let reviews = || {
        f.log()
            .iter()
            .filter_map(|entry| entry["prompt"].as_str())
            .filter(|prompt| prompt.contains("Question: Review this block."))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let first = reviews();
    assert_eq!(first.len(), 1);
    assert!(first[0].contains("block 1: First part"));
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    let ids = panel.read_with(cx, |p, _| p.threads.iter().find(|t| t.plan.is_some()).unwrap().block_ids.clone());
    ui.frame(cx);
    ui.keys(cx, "j enter");
    ui.wait(cx, "second block ready", |cx| panel.read(cx).active.as_ref() == Some(&ids[1])).await;
    let files = ui.diff(cx).read_with(cx, |d, _| d.filtered());
    assert!(files[0] && !files.last().unwrap());
    click_element(&ui, cx, "walkthrough-clear-scope").await;
    assert!(ui.diff(cx).read_with(cx, |d, _| d.filtered().iter().all(|hidden| !hidden)));
    click_element(&ui, cx, "walkthrough-reviewed").await;
    ui.wait(cx, "review wraps to the first block", |cx| {
        panel.read(cx).active.as_ref() == Some(&ids[0])
    })
    .await;
    let both = reviews();
    assert!(both[1].contains("block 2: Second part"));
    assert_ne!(both[0], both[1]);

    click_element(&ui, cx, "walkthrough-overview").await;
    assert!(ui.diff(cx).read_with(cx, |d, _| d.filtered().iter().all(|hidden| !hidden)));
    click_element(&ui, cx, "walkthrough-close").await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    click_element(&ui, cx, "walkthrough-overview").await;
    let plans = f
        .log()
        .iter()
        .filter_map(|entry| entry["prompt"].as_str())
        .filter(|prompt| prompt.contains("Question: Plan this walkthrough."))
        .count();
    assert_eq!(plans, 1, "reopening the same range reused its plan");
    assert_eq!(reviews().len(), 2, "existing block kept its conversation");
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn leaving_a_streaming_block_keeps_its_turn_and_does_not_steal_focus(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "opening the first block prepares the second", |cx| panel.read(cx).threads.len() == 3).await;
    let first = panel.read_with(cx, |p, _| p.active.clone().unwrap());
    assert_eq!(first, panel.read_with(cx, |p, _| p.threads.iter().find(|t| t.plan.is_some()).unwrap().block_ids[0].clone()));
    cx.update_window(ui.window, |_, window, cx| {
        panel.update(cx, |p, cx| p.focus_question(window, cx));
    }).unwrap();
    ui.input(cx, "say:Checking {wait} finished");
    ui.keys(cx, "enter");
    ui.wait(cx, "stream paused", |cx| panel.read(cx).testing_pending_text().is_some_and(|s| s.contains("Checking"))).await;
    click_element(&ui, cx, "walkthrough-overview").await;
    click_element(&ui, cx, "walkthrough-block-0").await;
    assert!(panel.read_with(cx, |p, _| p.testing_pending_text().is_some_and(|s| s.contains("Checking"))));
    cx.update_window(ui.window, |_, window, cx| window.focus(&panel.read(cx).focus_handle(cx), cx)).unwrap();
    ui.frame(cx);
    ui.keys(cx, &secondary("down"));
    let second = panel.read_with(cx, |p, _| p.active.clone().unwrap());
    assert_ne!(first, second);
    ui.keys(cx, &secondary("up"));
    assert!(panel.read_with(cx, |p, _| p.testing_pending_text().is_some_and(|s| s.contains("Checking"))));
    ui.keys(cx, &secondary("down"));
    cx.update_window(ui.window, |_, window, cx| {
        panel.update(cx, |p, cx| p.focus_question(window, cx));
    }).unwrap();
    ui.input(cx, &format!(r#"tools:[["send_message",{{"agent_id":"{first}","text":"One","intent":"information"}}],["send_message",{{"agent_id":"{first}","text":"Two","intent":"information"}}]]"#));
    ui.keys(cx, "enter");
    ui.wait(cx, "two updates queued behind the running turn", |cx| {
        panel.read(cx).threads.iter().any(|t| t.id == first && t.pending_mail > 0 && t.agent_messages.len() == 2)
    }).await;
    f.go();
    ui.wait(cx, "one follow-up after the background answer", |cx| {
        panel.read(cx).threads.iter().any(|t| t.id == first && t.messages.len() == 6 && t.messages[3].text == "Checking finished"
            && t.messages[4].role == "system" && t.messages[5].text == "Assessed 2 updates.")
    }).await;
    assert_eq!(panel.read_with(cx, |p, _| p.active.clone()), Some(second));
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn background_repository_request_opens_the_waiting_block(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "both blocks ready", |cx| panel.read(cx).threads.len() == 3).await;
    let first = panel.read_with(cx, |p, _| p.active.clone().unwrap());
    cx.update_window(ui.window, |_, window, cx| {
        panel.update(cx, |p, cx| p.focus_question(window, cx));
    }).unwrap();
    ui.input(cx, r#"tools:[["request_repository", {"repo":"acme/framework", "reason":"Check the API"}]]"#);
    ui.keys(cx, "enter");
    click_element(&ui, cx, "walkthrough-overview").await;
    click_element(&ui, cx, "walkthrough-block-1").await;
    click_element(&ui, cx, "walkthrough-access").await;
    assert_eq!(panel.read_with(cx, |p, _| p.active.clone()), Some(first));
    assert_eq!(panel.read_with(cx, |p, _| p.testing_repo_requests()[0].entry.label()), "acme/framework");
    click_element(&ui, cx, "assistant-request-deny-0").await;
    ui.wait(cx, "request resolved", |cx| panel.read(cx).testing_pending_text().is_none()).await;
    click_element(&ui, cx, "walkthrough-overview").await;
    assert!(ui.shown(cx, "walkthrough-access").is_none());
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn prepare_all_keeps_overview_and_leaves_the_regular_assistant_free(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    assert!(ui.shown(cx, "walkthrough-button").is_none());
    ui.focus_diff(cx);
    ui.keys(cx, "a");
    click_element(&ui, cx, "walkthrough-button").await;
    click_element(&ui, cx, "walkthrough-prepare").await;
    ui.wait(cx, "two prepared chats and the planner", |cx| {
        let panel = ui.session.read(cx).walkthrough.current().unwrap();
        let p = panel.read(cx);
        p.threads.len() == 3 && p.threads.iter().any(|t| t.plan.is_some() && Some(&t.id) == p.active.as_ref())
    }).await;
    click_element(&ui, cx, "assistant-detach").await;
    ui.wait(cx, "walkthrough popped out", |cx| ui.session.read(cx).walkthrough.window.is_some()).await;
    ui.focus_diff(cx);
    ui.keys(cx, "a");
    ui.wait(cx, "normal assistant open", |cx| ui.diff(cx).read(cx).assistant.is_some()).await;
    let normal = ui.diff(cx).read_with(cx, |d, _| d.assistant.clone().unwrap());
    assert!(normal.read_with(cx, |p, _| p.threads.is_empty()));
    assert_ne!(Some(normal), ui.session.read_with(cx, |s, _| s.walkthrough.current()));
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn new_commits_reach_planner_and_block_without_reloading_the_diff(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 5).await;
    let before = ui.paths(cx);
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    click_element(&ui, cx, "walkthrough-overview").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "both agents ready", |cx| panel.read(cx).threads.len() == 2).await;
    let active = panel.read_with(cx, |p, _| p.active.clone());
    click_element(&ui, cx, "walkthrough-pause").await;
    f.push("docs/NOTES.md", "New review scope\n");
    ui.refresh(cx).await;
    ui.wait(cx, "revision queued for both agents", |cx| {
        let threads = &panel.read(cx).threads;
        threads.iter().all(|t| t.pending_mail > 0 && t.agent_messages.len() == 1 && t.agent_messages[0].text.contains("docs/NOTES.md"))
    }).await;
    assert!(panel.read_with(cx, |p, _| p.threads.iter().all(|t| t.messages.len() == 2)));
    click_element(&ui, cx, "walkthrough-pause").await;
    ui.wait(cx, "both agents answered automatically", |cx| {
        panel.read(cx).threads.iter().all(|t| t.pending_mail == 0 && t.messages.len() == 4
            && t.messages[2].role == "system" && !t.messages[3].error)
    }).await;
    ui.refresh(cx).await;
    assert!(panel.read_with(cx, |p, _| p.threads.iter().all(|t| t.messages.len() == 4 && t.agent_messages.len() == 1)));
    assert_eq!(panel.read_with(cx, |p, _| p.active.clone()), active);
    assert_eq!(ui.paths(cx), before);
    ui.close(cx).await;
}
