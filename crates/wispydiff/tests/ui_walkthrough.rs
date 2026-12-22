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
async fn regenerate_archives_discussions_and_unaccepted_suggestions(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 5).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "proposal ready", |cx| panel.read(cx).threads.len() == 2 && ui.session.read(cx).drafts.iter().any(|d| d.draft.status == DraftStatus::Suggested)).await;
    let old = panel.read_with(cx, |p, _| p.active.clone());
    let proposal = ui.session.read_with(cx, |s, _| s.drafts.iter().find(|d| d.draft.status == DraftStatus::Suggested).unwrap().draft.id.clone());
    click_element(&ui, cx, "walkthrough-regenerate").await;
    click_element(&ui, cx, "regenerate-cancel").await;
    assert_eq!(panel.read_with(cx, |p, _| p.active.clone()), old);
    click_element(&ui, cx, "walkthrough-regenerate").await;
    click_element(&ui, cx, "regenerate-confirm").await;
    ui.wait(cx, "new plan with a new proposal", |cx| {
        let p = panel.read(cx);
        p.active != old && p.threads.len() == 2 && ui.session.read(cx).drafts.iter().any(|d| d.draft.status == DraftStatus::Suggested && d.draft.id != proposal)
    }).await;
    assert!(ui.session.read_with(cx, |s, _| s.drafts.iter().all(|d| d.draft.id != proposal)));
    click_element(&ui, cx, "walkthrough-history").await;
    click_element(&ui, cx, "history-prev").await;
    click_element(&ui, cx, "history-back").await;
    assert_ne!(panel.read_with(cx, |p, _| p.active.clone()), old);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn reviewed_block_keeps_its_mark_when_new_evidence_arrives(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    click_element(&ui, cx, "walkthrough-stay").await;
    assert!(ui.session.read_with(cx, |s, _| s.viewed.is_empty()));
    click_element(&ui, cx, "mark-covered").await;
    click_element(&ui, cx, "walkthrough-stay").await;
    ui.wait(cx, "only covered files viewed", |cx| {
        let s = ui.session.read(cx);
        let files = &s.shown.as_ref().unwrap().view.summary.files;
        s.is_viewed(&files[0].content_key) && !s.is_viewed(&files.last().unwrap().content_key)
    }).await;
    cx.update_window(ui.window, |_, window, cx| panel.update(cx, |p, cx| p.focus_question(window, cx))).unwrap();
    let path = ui.session.read_with(cx, |s, _| s.shown.as_ref().unwrap().view.summary.files[0].path.clone());
    let calls = serde_json::json!([["add_draft_comment", {"path":path,"body":"Check empty input"}],
        ["update_finding", {"title":"Guard","evidence":"empty input","status":"open","draft":"d1"}]]);
    ui.input(cx, &format!("tools:{calls}"));
    ui.keys(cx, "enter");
    click_element(&ui, cx, "ack-finding").await;
    click_element(&ui, cx, "walkthrough-overview").await;
    click_element(&ui, cx, "findings").await;
    click_element(&ui, cx, "finding-block").await;
    let pr = ui.session.read_with(cx, |s, _| s.drafts.iter().find(|d| d.draft.body == "Check empty input").unwrap().draft.pr);
    ui.focus_diff(cx);
    ui.keys(cx, "r");
    ui.wait(cx, "sheet ready", |cx| ui.app.read(cx).sheet.as_ref().is_some_and(|s| !s.read(cx).listed().is_empty())).await;
    let index = ui.app.read_with(cx, |app, cx| app.sheet.as_ref().unwrap().read(cx).listed().iter().position(|n| *n == pr).unwrap());
    let summary = ui.shown(cx, ("walkthrough-summary", index)).unwrap();
    ui.click(cx, summary.bounds().center());
    ui.frame(cx);
    assert!(ui.shown(cx, ("walkthrough-summary", index)).is_none(), "never overwrite a nonempty summary");
    assert!(ui.app.read_with(cx, |app, cx| app.sheet.as_ref().unwrap().read(cx).focused() == Some(pr)));
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn read_notes_in_any_order_and_resume_at_the_last_location(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    ui.wait(cx, "first block prepared", |cx| {
        ui.session.read(cx).walkthrough.current().is_some_and(|p| p.read(cx).threads.iter().any(|t| t.reading_notes.is_some()))
    }).await;
    ui.frame(cx);
    ui.keys(cx, "enter");
    let diff = ui.diff(cx);
    let first = diff.read_with(cx, |d, _| d.flash.unwrap());
    assert_eq!(first.file, 0);
    assert_eq!(first.to, first.from + 1);
    assert!(ui.shown(cx, ("reading-note", 0usize)).is_some());
    ui.keys(cx, "alt-down");
    let next = diff.read_with(cx, |d, _| d.flash.unwrap());
    assert_eq!((next.file, next.from, next.to), (0, first.to, first.to));
    assert!(ui.shown(cx, ("reading-note", 1usize)).is_some());
    click_element(&ui, cx, "location-previous").await;
    assert_eq!(diff.read_with(cx, |d, _| d.flash.unwrap().from), first.from);
    let at = ui.code_position(cx, 0, next.from, 1.);
    ui.click(cx, at);
    assert!(ui.shown(cx, ("reading-note", 1usize)).is_some(), "click picks the more specific range");
    assert_eq!(diff.read_with(cx, |d, _| d.flash.unwrap().from), first.from, "reading never jumps");
    click_element(&ui, cx, "walkthrough-overview").await;
    click_element(&ui, cx, "walkthrough-block-0").await;
    assert_eq!(diff.read_with(cx, |d, _| d.flash.unwrap().from), next.from);

    // The next two files belong to notes 0 and 1. The rest have no context.
    let mut seen = vec![];
    for _ in 0..35 {
        let position = diff.read_with(cx, |d, _| d.list.viewport_bounds().center());
        gpui_kit::VisualTestContext::from_window(ui.window, cx).simulate_event(gpui_kit::ScrollWheelEvent {
            position,
            delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(gpui_kit::px(0.), gpui_kit::px(-150.))),
            ..Default::default()
        });
        ui.frame(cx);
        ui.frame(cx);
        let visible = (0usize..2).find(|i| ui.shown(cx, ("reading-note", *i)).is_some());
        if let Some(i) = visible {
            if seen.last() != Some(&i) { seen.push(i); }
        } else if seen.ends_with(&[0, 1]) { break; }
    }
    assert!(seen.ends_with(&[0, 1]), "context follows the visible files: {seen:?}");
    assert!(ui.shown(cx, ("reading-note", 1usize)).is_none(), "unrelated code clears the note");
    let top = diff.read_with(cx, |d, _| d.list.logical_scroll_top().item_ix);
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    assert_eq!(diff.read_with(cx, |d, _| d.list.logical_scroll_top().item_ix), top, "focusing the block preserves the reading position");
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn block_context_grows_to_fit_and_the_divider_resizes_and_resets(cx: &mut TestAppContext) {
    use gpui_kit::{point, px, test::TestWindowExt};
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "blocks prepared", |cx| panel.read(cx).threads.len() == 3).await;
    ui.frame(cx);
    let divider = |cx: &mut TestAppContext| ui.shown(cx, "block-divider").unwrap().bounds().center();
    let short = divider(cx);
    let location = panel.read_with(cx, |p, _| p.threads.iter().find_map(|t| t.plan.as_ref()).unwrap().blocks[0].files[0].clone());
    let note = serde_json::json!({"title":"Capacity", "locations":[location], "context":"The importer relies on the exact quantity reported by the warehouse. ".repeat(7)});
    cx.update_window(ui.window, |_, window, cx| panel.update(cx, |p, cx| p.focus_question(window, cx))).unwrap();
    ui.input(cx, &format!(r#"tools:[["set_locations", {{"notes":[{note}]}}]]"#));
    ui.keys(cx, "enter");
    ui.wait(cx, "long context", |cx| panel.read(cx).threads.iter().any(|t| t.messages.len() == 4)).await;
    ui.frames(cx);
    let auto = divider(cx);
    assert!(auto.y > short.y);
    let body = ui.shown(cx, ("reading-note", 0usize)).unwrap().bounds();
    assert!(body.size.height > px(144.));
    assert!(ui.shown(cx, ("note-source", 0usize)).unwrap().bounds().bottom() <= body.bottom());
    assert!(ui.shown(cx, "mark-covered").unwrap().bounds().bottom() < auto.y);

    let target = auto - point(px(0.), px(120.));
    cx.update_window(ui.window, |_, w, cx| w.drag(auto, target, cx)).unwrap();
    ui.frame(cx);
    assert!((divider(cx).y - target.y).abs() <= px(1.));
    cx.update_window(ui.window, |_, w, cx| w.double_click("block-divider", cx)).unwrap();
    ui.frame(cx);
    assert_eq!(divider(cx), auto);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn block_groups_related_locations_without_moving_the_reader(cx: &mut TestAppContext) {
    use serde_json::json;
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "both blocks prepared", |cx| panel.read(cx).threads.len() == 3).await;
    let plan = panel.read_with(cx, |p, _| p.threads.iter().find_map(|t| t.plan.clone()).unwrap());
    let files = &plan.blocks[0].files;
    let mut narrower = json!(files[0]);
    narrower["end_line"] = narrower["start_line"].clone();
    let note = |locations: serde_json::Value| json!({"title":"Batch size", "context":"The importer relies on exact capacity.", "locations":locations});
    let notes = json!([note(json!([files[1], narrower]))]);
    let calls = json!([
        ["set_locations", {"notes": notes}],
        ["set_locations", {"notes": [note(json!([files[0].path()]))]}],
        ["set_locations", {"notes": [note(json!([files[0], plan.blocks[1].files[0]]))]}],
        ["set_locations", {"notes": [note(json!([files[0]])), note(json!([files[0]]))]}],
        ["set_locations", {"notes": [note(json!([]))]}],
        ["set_locations", {"notes": vec![note(json!([files[0]])); 6]}]
    ]);
    click_element(&ui, cx, "note-list").await;
    let jump = ui.shown(cx, ("note-jump", 0usize)).unwrap();
    ui.click(cx, jump.bounds().center());
    let diff = ui.diff(cx);
    let before = diff.read_with(cx, |d, _| d.flash.unwrap());
    cx.update_window(ui.window, |_, window, cx| {
        panel.update(cx, |p, cx| p.focus_question(window, cx));
    }).unwrap();
    ui.input(cx, &format!("tools:{calls}"));
    ui.keys(cx, "enter");
    ui.wait(cx, "notes published", |cx| panel.read(cx).threads.iter().any(|t| t.messages.len() == 4)).await;
    panel.read_with(cx, |p, _| {
        let block = p.threads.iter().find(|t| Some(&t.id) == p.active.as_ref()).unwrap();
        assert_eq!(json!(block.reading_notes), notes);
        assert_eq!(block.messages[3].text.matches("set_locations: error:").count(), 5);
        assert!(block.messages[3].text.contains("five most useful"));
    });
    assert!(diff.read_with(cx, |d, _| d.flash.is_none_or(|r| r == before)));
    ui.frame(cx);
    assert!(ui.shown(cx, ("reading-note", 0usize)).is_some());
    assert!(ui.shown(cx, "location-next").is_none());
    let source = ui.shown(cx, ("note-source", 0usize)).unwrap();
    ui.click(cx, source.bounds().center());
    assert_eq!(diff.read_with(cx, |d, _| d.flash.unwrap().from), before.to);
    let source = ui.shown(cx, ("note-source", 1usize)).unwrap();
    ui.click(cx, source.bounds().center());
    assert_eq!(diff.read_with(cx, |d, _| d.flash.unwrap().to), before.from);

    cx.update_window(ui.window, |_, window, cx| {
        panel.update(cx, |p, cx| p.focus_question(window, cx));
    }).unwrap();
    ui.input(cx, r#"tools:[["set_locations", {"notes":[]}]]"#);
    ui.keys(cx, "enter");
    ui.wait(cx, "no extra context needed", |cx| panel.read(cx).threads.iter().any(|t| t.reading_notes.as_ref().is_some_and(Vec::is_empty))).await;
    ui.frame(cx);
    assert!(ui.shown(cx, "note-list").is_none());
    assert!(ui.shown(cx, "get-notes").is_none());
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
    click_element(&ui, cx, "walkthrough-overview").await;
    click_element(&ui, cx, "walkthrough-activity").await;
    click_element(&ui, cx, "Earlier").await;
    click_element(&ui, cx, "activity-to").await;
    assert_eq!(panel.read_with(cx, |p, _| p.active.clone()), Some(first));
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
async fn block_can_wake_the_idle_assistant_without_changing_panel(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    ui.focus_diff(cx);
    ui.keys(cx, "a");
    let normal = ui.session.read_with(cx, |s, _| s.assistant.current().unwrap());
    ui.input(cx, "say:Ready");
    ui.keys(cx, "enter");
    ui.wait(cx, "ordinary chat", |cx| normal.read(cx).active.is_some()).await;
    let id = normal.read_with(cx, |p, _| p.active.clone().unwrap());
    click_element(&ui, cx, "walkthrough-button").await;
    click_element(&ui, cx, "walkthrough-block-0").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "prepared", |cx| panel.read(cx).threads.len() == 3).await;
    cx.update_window(ui.window, |_, window, cx| panel.update(cx, |p, cx| p.focus_question(window, cx))).unwrap();
    ui.input(cx, &format!(r#"tools:[["send_message",{{"agent_id":"{id}","text":"Check the guard","intent":"information"}}]]"#));
    ui.keys(cx, "enter");
    ui.wait(cx, "assistant received message", |cx| normal.read(cx).threads.iter().any(|t| t.id == id && t.messages.last().unwrap().text == "Assessed 1 updates.")).await;
    assert_eq!(ui.diff(cx).read_with(cx, |d, _| d.assistant.clone()), Some(panel));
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
    ui.frame(cx);
    let tab = ui.shown(cx, "assistant-tab").unwrap().bounds().center().y;
    for id in ["walkthrough-button", "assistant-detach", "assistant-close"] {
        assert!((ui.shown(cx, id).unwrap().bounds().center().y - tab).abs() < gpui_kit::px(1.), "{id} belongs on the tab row");
    }
    click_element(&ui, cx, "walkthrough-button").await;
    click_element(&ui, cx, "walkthrough-prepare").await;
    ui.wait(cx, "two prepared chats and the planner", |cx| {
        let panel = ui.session.read(cx).walkthrough.current().unwrap();
        let p = panel.read(cx);
        p.threads.len() == 3 && p.threads.iter().any(|t| t.plan.is_some() && Some(&t.id) == p.active.as_ref())
    }).await;
    ui.frame(cx);
    assert!(ui.shown(cx, "walkthrough-prepare").is_none());
    let pause = ui.shown(cx, "walkthrough-pause").unwrap().bounds().center().y;
    assert!(pause > ui.shown(cx, "walkthrough-close").unwrap().bounds().center().y);
    assert_eq!(pause, ui.shown(cx, "walkthrough-regenerate").unwrap().bounds().center().y);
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
async fn only_significant_changes_reopen_reviewed_blocks_after_reload(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 5).await;
    let before = ui.paths(cx);
    ui.focus_diff(cx);
    ui.keys(cx, "shift-w");
    click_element(&ui, cx, "walkthrough-block-0").await;
    click_element(&ui, cx, "walkthrough-stay").await;
    click_element(&ui, cx, "walkthrough-overview").await;
    let panel = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    ui.wait(cx, "both agents ready", |cx| panel.read(cx).threads.len() == 2).await;
    let active = panel.read_with(cx, |p, _| p.active.clone());
    f.push("docs/NOTES.md", "New review scope\n");
    ui.refresh(cx).await;
    assert!(panel.read_with(cx, |p, _| p.threads.iter().all(|t| t.messages.len() == 2 && t.pending_mail == 0)));
    assert_eq!(panel.read_with(cx, |p, _| p.active.clone()), active);
    assert_eq!(ui.paths(cx), before);
    click_element(&ui, cx, "walkthrough-load").await;
    ui.wait(cx, "reviewer loaded the new revision", |cx| ui.session.read(cx).newer.is_none()).await;
    ui.wait(cx, "planner and indirectly affected block reassessed", |cx| {
        ui.session.read(cx).walkthrough.current().is_some_and(|p| {
            let threads = &p.read(cx).threads;
            threads.len() == 2 && threads.iter().all(|t| t.messages.len() == 4 && !t.messages[3].error && t.pending_mail == 0)
        })
    }).await;
    let updated = ui.session.read_with(cx, |s, _| s.walkthrough.current().unwrap());
    assert_eq!(updated.read_with(cx, |p, _| p.active.clone()), active);
    assert!(updated.read_with(cx, |p, _| p.threads.iter().any(|t| Some(&t.id) == active.as_ref() && t.changed_blocks == [t.block_ids[0].clone()]
        && t.plan.as_ref().is_some_and(|plan| plan.blocks[1].files[0].path() == "docs/NOTES.md"))));
    assert_eq!(f.log().iter().filter(|e| e["tool"] == "replan_after_reload").count(), 1);
    assert!(f.log().iter().any(|e| e["tool"] == "list_findings"));
    assert!(f.log().iter().any(|e| e["tool"] == "inspect_delta" && e["result"].as_str().unwrap().contains("+New review scope")));
    use wispy_core::assistant::Impact;
    let key = format!("walkthrough.{}.reviewed", active.unwrap());
    let reviewed = |cx: &mut TestAppContext| cx.update(|cx| wispydiff::settings::get::<Vec<String>>(cx, &key).unwrap());
    assert_eq!(reviewed(cx).len(), 1);
    for (change, impact, count) in [
        ("Requested fix", Impact::FeedbackApplied, 1),
        ("Renamed variable", Impact::Mechanical, 1),
        ("New behavior", Impact::NeedsReview, 0),
        ("Renamed variable again", Impact::Mechanical, 0),
    ] {
        f.push(&before[0], &format!("{change}\n"));
        ui.refresh(cx).await;
        click_element(&ui, cx, "walkthrough-load").await;
        ui.wait(cx, "block assessment", |cx| {
            let s = ui.session.read(cx);
            s.newer.is_none() && s.walkthrough.current().is_some_and(|p| p.read(cx).threads.iter().any(|t| {
                t.assessment.as_ref().is_some_and(|a| a.impact == impact)
            }))
        }).await;
        assert_eq!(reviewed(cx).len(), count, "{change}");
    }
    click_element(&ui, cx, "walkthrough-block-1").await;
    ui.close(cx).await;
}
