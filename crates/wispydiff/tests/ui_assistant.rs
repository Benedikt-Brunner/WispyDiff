//! Real-root ports of assistant.e2e.ts. Fake CLIs still use the production MCP server.
mod ui_c_support;
use std::fs;
use gpui_kit::{point, px, AppContext, Entity, TestAppContext};
use ui_c_support::*;
use wispy_core::assistant::{CommentAction, Thread};
use wispy_core::drafts::DraftStatus;
use wispydiff::diff::assistant::{self, AssistantPanel};
use wispydiff::diff::PendingMark;

fn panel(ui: &Ui, cx: &impl AppContext) -> Entity<AssistantPanel> {
    ui.diff(cx)
        .read_with(cx, |d, _| d.assistant.clone().unwrap())
}
fn active(ui: &Ui, cx: &impl AppContext) -> Option<Thread> {
    panel(ui, cx).read_with(cx, |p, _| {
        p.active
            .as_ref()
            .and_then(|id| p.threads.iter().find(|t| t.id == *id))
            .cloned()
    })
}
async fn ask(ui: &Ui, cx: &mut TestAppContext, question: &str) -> Thread {
    let before = active(ui, cx).map(|t| t.messages.len()).unwrap_or(0);
    ui.input(cx, question);
    ui.keys(cx, "enter");
    ui.wait(cx, "assistant completed turn", |cx| {
        active(ui, cx).is_some_and(|t| t.messages.len() >= before + 2)
    })
    .await;
    active(ui, cx).unwrap()
}
async fn open(ui: &Ui, cx: &mut TestAppContext) {
    ui.focus_diff(cx);
    ui.keys(cx, "a");
    ui.wait(cx, "assistant open", |cx| {
        ui.diff(cx).read(cx).assistant.is_some()
    })
    .await;
}
fn latest_call(f: &Fixture) -> serde_json::Value {
    f.log()
        .into_iter()
        .rev()
        .find(|l| l.get("prompt").is_some())
        .unwrap()
}
fn args(call: &serde_json::Value) -> Vec<&str> {
    call["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

fn click_element(ui: &Ui, cx: &mut TestAppContext, id: &str) {
    let shown = ui.snapshots(cx);
    let element = shown.iter()
        .find(|s| s.visible() && s.path().last() == Some(&gpui_kit::ElementId::Name(id.to_string().into())))
        .unwrap_or_else(|| panic!("element {id} is visible"));
    ui.click(cx, element.bounds().center());
}

#[gpui_kit::test]
async fn codex_picker_discovers_models_and_retunes_conversation(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.backend.prefs().set_str("assistant.provider", "codex");
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    click_element(&ui, cx, "assistant-agent");
    let start = std::time::Instant::now();
    loop {
        ui.frame(cx);
        if ui.snapshots(cx).iter().any(|s| s.visible() && s.path().last() == Some(&gpui_kit::ElementId::Name("model-fake-deep".into()))) { break; }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "Codex model catalog loaded");
        cx.executor().timer(std::time::Duration::from_millis(10)).await;
    }
    click_element(&ui, cx, "model-fake-deep");
    click_element(&ui, cx, "effort-xhigh");
    // Close the picker without moving focus away from the question.
    click_element(&ui, cx, "assistant-agent");
    let first = ask(&ui, cx, "Explain the change").await;
    assert_eq!(first.model.as_deref(), Some("fake-deep"));
    assert_eq!(first.effort.as_deref(), Some("xhigh"));
    assert!(args(&latest_call(&f)).windows(2).any(|w| w == ["-m", "fake-deep"]));

    click_element(&ui, cx, "assistant-agent");
    click_element(&ui, cx, "model-fake-fast");
    click_element(&ui, cx, "assistant-agent");
    let next = ask(&ui, cx, "And the caller?").await;
    assert_eq!(next.id, first.id);
    assert_eq!(next.model.as_deref(), Some("fake-fast"));
    assert_eq!(next.effort, None, "unsupported xhigh resets to the model default");
    assert!(args(&latest_call(&f)).contains(&"resume"));

    click_element(&ui, cx, "assistant-agent");
    click_element(&ui, cx, "model-");
    click_element(&ui, cx, "assistant-agent");
    let defaults = ask(&ui, cx, "Summarize").await;
    assert_eq!(defaults.model, None);
    assert!(!args(&latest_call(&f)).contains(&"-m"));
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn claude_picker_names_versions_and_offers_mythos_the_account_has(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    click_element(&ui, cx, "assistant-agent");
    let start = std::time::Instant::now();
    loop {
        ui.frame(cx);
        if ui.snapshots(cx).iter().any(|s| s.visible() && s.path().last() == Some(&gpui_kit::ElementId::Name("model-claude-mythos-5-2".into()))) { break; }
        assert!(start.elapsed() < std::time::Duration::from_secs(10), "Claude Code offered Mythos");
        cx.executor().timer(std::time::Duration::from_millis(10)).await;
    }
    assert!(f.log().iter().any(|l| l["discovery"] == true), "asked the CLI which models the account has");
    let shown = ui.snapshots(cx);
    assert!(!shown.iter().any(|s| s.path().last() == Some(&gpui_kit::ElementId::Name("model-claude-mythos-5-1".into()))), "only the newest Mythos");
    let labels = panel(&ui, cx).read_with(cx, |p, _| ["", "opus", "haiku"].map(|m| p.testing_claude_label(m)));
    assert_eq!(labels, ["Default (Opus 5.5)", "Opus 5.5", "Haiku"], "the CLI didn't list Haiku");
    click_element(&ui, cx, "model-claude-mythos-5-2");
    click_element(&ui, cx, "assistant-agent");
    let thread = ask(&ui, cx, "Explain the change").await;
    assert_eq!(thread.model.as_deref(), Some("claude-mythos-5-2"));
    assert!(args(&latest_call(&f)).windows(2).any(|w| w == ["--model", "claude-mythos-5-2"]));
    ui.close(cx).await;
}

// e2e: asks about selected lines ...; follows up in the same session;
// marks the asked-about lines in the gutter
#[gpui_kit::test]
async fn selection_context_followup_and_gutter_markers(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    let offsets = ui.changed_offsets(cx, 0);
    assert!(offsets.len() >= 2);
    ui.reveal_row(cx, 0, offsets[0]);
    let from = ui.code_position(cx, 0, offsets[0], 0.);
    let to = ui.code_position(cx, 0, offsets[1], 8.);
    cx.update_window(ui.window, |_, w, cx| {
        gpui_kit::test::TestWindowExt::drag(w, from, to, cx)
    })
    .unwrap();
    assert!(ui.diff(cx).read_with(cx, |d, _| d
        .text_selection
        .as_ref()
        .is_some_and(|s| !s.is_empty())));
    open(&ui, cx).await;
    // The selected lines are attached to the question, above its box.
    let attached = panel(&ui, cx).read_with(cx, |p, _| p.attached.clone());
    assert_eq!(attached.len(), 1);
    assert_eq!(attached[0].0.path, "src/Module0/Service0.php");
    // `a` again with the same lines doesn't attach them twice.
    ui.focus_diff(cx);
    ui.keys(cx, "a");
    assert_eq!(panel(&ui, cx).read_with(cx, |p, _| p.attached.len()), 1);
    let thread = ask(&ui, cx, "Why does this threshold change?").await;
    assert!(panel(&ui, cx).read_with(cx, |p, _| p.attached.is_empty()), "sent with the question");
    assert_eq!(thread.messages[0].lines, [attached[0].0.clone()]);
    let selection = thread.anchors.first().expect("selected code is sent as context");
    assert_eq!(selection.path, "src/Module0/Service0.php");
    assert_eq!(selection.pr_index, 1);
    assert!(selection.end_line >= selection.start_line);
    assert!(thread
        .messages
        .last()
        .unwrap()
        .text
        .contains("About “Why does this threshold change?”"));
    assert!(thread
        .messages
        .last()
        .unwrap()
        .text
        .contains("**checkout**"));
    let call = latest_call(&f);
    assert_eq!(call["provider"], "claude");
    assert!(args(&call)
        .join(" ")
        .contains("--tools Read,Grep,Glob,ToolSearch --permission-mode bypassPermissions"));
    assert!(call["prompt"]
        .as_str()
        .unwrap()
        .contains("The question is about these lines of src/Module0/Service0.php (in #2"));
    assert!(call["cwd"]
        .as_str()
        .unwrap()
        .contains("/worktrees/wispy/fixture/"));
    let follow = ask(&ui, cx, "And what breaks if it's lower?").await;
    assert_eq!(follow.id, thread.id);
    assert!(follow
        .messages
        .last()
        .unwrap()
        .text
        .starts_with("(follow-up)"));
    let call = latest_call(&f);
    assert!(args(&call).contains(&"--resume"));
    assert_eq!(call["prompt"], "And what breaks if it's lower?");
    ui.diff(cx).read_with(cx, |d, cx| {
        assert_eq!(
            assistant::marker_at(d, &selection.path, selection.head_start.unwrap(), cx),
            Some(thread.id.clone())
        );
    });
    ui.close(cx).await;
}

// e2e: offers to sign in again ... then asks again
#[gpui_kit::test]
async fn expired_signin_opens_browser_and_retries_with_full_context(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let thread = ask(&ui, cx, "expired").await;
    let error = thread.messages.last().unwrap();
    assert!(error.error && error.sign_in);
    assert!(error.text.contains("OAuth session expired"));
    click_element(&ui, cx, "assistant-sign-in");
    ui.wait(cx, "fake auth login", |_| {
        f.log()
            .iter()
            .any(|l| l["args"] == serde_json::json!(["auth", "login"]) && l["browser"] == "true")
    })
    .await;
    ui.wait(cx, "browser opened", |_| {
        f.log()
            .iter()
            .any(|l| l["opened"] == "https://claude.example.test/oauth/authorize?state=fake")
    })
    .await;
    let start = std::time::Instant::now();
    loop {
        ui.frame(cx);
        if let Some(button) = ui.shown(cx, "assistant-ask-again") {
            ui.click(cx, button.bounds().center());
            break;
        }
        assert!(start.elapsed() < TIMEOUT, "Ask again did not retry");
        cx.executor()
            .timer(std::time::Duration::from_millis(10))
            .await;
    }
    ui.wait(cx, "retry completed", |cx| {
        active(&ui, cx).is_some_and(|t| t.messages.iter().filter(|m| m.error).count() == 2)
    })
    .await;
    let call = latest_call(&f);
    assert!(call["prompt"]
        .as_str()
        .unwrap()
        .contains("Question: expired"));
    assert!(call["prompt"]
        .as_str()
        .unwrap()
        .contains("In view: wispy/fixture #2"));
    assert!(!args(&call).contains(&"--resume"));
    ui.close(cx).await;
}

fn hide_extension(ui: &Ui, cx: &mut TestAppContext, ext: &str) {
    // Use the real filter keyboard: move through its sorted extension rows, toggle selected one.
    ui.keys(cx, "f");
    let exts = ui.diff(cx).read_with(cx, |d, _| {
        let mut e: Vec<_> = d
            .view
            .summary
            .files
            .iter()
            .map(|f| wispydiff::diff::extension_of(&f.path))
            .collect();
        e.sort();
        e.dedup();
        e
    });
    for _ in 0..exts.iter().position(|e| e == ext).unwrap() {
        ui.keys(cx, "down");
    }
    ui.keys(cx, "space escape");
}

// e2e: asks Codex about the whole range, and shows failures in the thread
#[gpui_kit::test]
async fn codex_whole_range_hidden_files_and_failure_thread(cx: &mut TestAppContext) {
    let f = Fixture::new();
    f.backend.prefs().set_str("assistant.provider", "codex");
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    let files = ui.paths(cx);
    let ext = files
        .iter()
        .map(|f| wispydiff::diff::extension_of(f))
        .find(|e| e != ".php")
        .unwrap();
    hide_extension(&ui, cx, &ext);
    let hidden: Vec<_> = files
        .iter()
        .filter(|p| p.ends_with(&ext))
        .cloned()
        .collect();
    assert_eq!(
        ui.diff(cx)
            .read_with(cx, |d, _| d.filtered().iter().filter(|v| **v).count()),
        hidden.len()
    );
    open(&ui, cx).await;
    let thread = ask(&ui, cx, "Summarize this PR").await;
    assert!(thread.selection.is_none());
    assert!(thread
        .messages
        .last()
        .unwrap()
        .text
        .contains("About “Summarize this PR”"));
    let call = latest_call(&f);
    assert_eq!(call["provider"], "codex");
    assert!(args(&call).contains(&"sandbox_mode=\"read-only\""));
    let prompt = call["prompt"].as_str().unwrap();
    assert!(prompt.contains("In view: wispy/fixture #2"));
    assert!(!prompt.contains("diff --git"));
    for path in hidden {
        assert!(prompt.contains(&format!("\n- {path}\n")));
        assert!(!prompt.contains(&format!("\n- {path} (")));
    }
    assert!(prompt.contains("\n- src/Module0/Service0.php ("));
    let failed = ask(&ui, cx, "fail").await;
    assert_eq!(panel(&ui, cx).read_with(cx, |p, _| p.threads.len()), 1);
    assert_eq!(failed.id, thread.id);
    assert!(failed.messages.last().unwrap().error);
    assert!(failed
        .messages
        .last()
        .unwrap()
        .text
        .contains("model not available (fake)"));
    ui.keys(cx, "escape");
    assert!(ui.diff(cx).read_with(cx, |d, _| d.assistant.is_none()));
    ui.close(cx).await;
}

// e2e: adds the review comments ... drafts ... then edits and deletes them
#[gpui_kit::test]
async fn assistant_mcp_comments_stream_then_edit_and_delete_drafts(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    ui.input(cx, "comments:wait");
    ui.keys(cx, "enter");
    ui.wait(cx, "first draft while CLI is blocked", |cx| {
        ui.session.read(cx).drafts.len() == 1
    })
    .await;
    assert!(active(&ui, cx).is_none());
    let call = latest_call(&f);
    assert!(call["prompt"]
        .as_str()
        .unwrap()
        .contains("add each one with `add_draft_comment`"));
    f.go();
    ui.wait(cx, "comment turn complete", |cx| {
        active(&ui, cx).is_some_and(|t| t.messages.last().unwrap().comments.len() == 3)
    })
    .await;
    ui.wait(cx, "two drafts", |cx| ui.session.read(cx).drafts.len() == 2)
        .await;
    let thread = active(&ui, cx).unwrap();
    let comments = &thread.messages.last().unwrap().comments;
    assert_eq!(comments.iter().filter(|c| c.error.is_none()).count(), 2);
    assert_eq!(
        comments[2].error.as_deref(),
        Some("nowhere/Missing.php isn't changed in this range")
    );
    assert!(comments[0].body.as_ref().unwrap().contains("**simpler**"));
    assert!(comments[0]
        .body
        .as_ref()
        .unwrap()
        .contains("```suggestion\nsimpler();\n```"));
    assert!(ui
        .session
        .read_with(cx, |s, _| s.drafts.iter().all(|d| d.draft.assistant)));
    let revised = ask(&ui, cx, "revise").await;
    let outcomes = &revised.messages.last().unwrap().comments;
    assert_eq!(outcomes.len(), 3);
    assert_eq!(outcomes[0].action, CommentAction::Edit);
    assert_eq!(outcomes[1].action, CommentAction::Delete);
    assert_eq!(outcomes[2].error.as_deref(), Some("there's no draft d99"));
    let tools: Vec<_> = f
        .log()
        .into_iter()
        .filter_map(|v| v["tool"].as_str().map(str::to_string))
        .collect();
    assert_eq!(
        &tools[tools.len() - 4..],
        ["list_drafts", "edit_draft", "delete_draft", "edit_draft"]
    );
    ui.wait(cx, "one revised draft", |cx| {
        ui.session.read(cx).drafts.len() == 1
            && ui.session.read(cx).drafts[0]
                .draft
                .body
                .starts_with("Revised: This could be")
    })
    .await;
    // The draft card is a real virtual-list insert. Reveal it, then click its Delete button.
    ui.focus_diff(cx);
    ui.keys(cx, "escape");
    let diff = ui.diff(cx);
    let item = diff.read_with(cx, |d, _| {
        d.built
            .items
            .iter()
            .position(|item| {
                matches!(item, wispydiff::diff::layout::Item::Insert(n)
                if d.built.inserts[*n as usize].key.starts_with("draft:"))
            })
            .unwrap()
    });
    diff.update(cx, |d, cx| {
        d.list.scroll_to(gpui_kit::ListOffset {
            item_ix: item,
            offset_in_item: px(0.),
        });
        cx.notify();
    });
    ui.frame(cx);
    let bounds = diff.read_with(cx, |d, _| d.list.bounds_for_item(item).unwrap());
    ui.click(
        cx,
        point(bounds.left() + px(205.), bounds.bottom() - px(30.)),
    );
    ui.wait(cx, "draft deleted by reader", |cx| {
        ui.session.read(cx).drafts.is_empty()
    })
    .await;
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn draft_card_shows_the_commented_lines_above_the_draft(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let diff = ui.diff(cx);
    let path = "src/Module6/Service78.php";
    let file = ui.paths(cx).iter().position(|p| p == path).unwrap();
    let calls = serde_json::json!([
        ["add_draft_comment", {"path":path, "start_line":48, "end_line":52, "body":"Check the whole range."}],
        ["add_draft_comment", {"path":path, "start_line":1, "end_line":94, "body":"Long range."}]
    ]);
    let thread = ask(&ui, cx, &format!("tools:{calls}")).await;
    let comments = &thread.messages.last().unwrap().comments;
    assert!(comments.iter().all(|c| c.error.is_none()), "{comments:?}");
    ui.wait(cx, "range drafts", |cx| ui.session.read(cx).drafts.len() == 2).await;
    // The short range spans a deletion. The long one starts outside the hunks and can't fit.
    for (index, lines) in [(0, 48..=52), (1, 85..=94)] {
        click_element(&ui, cx, &format!("comment-ref-{}-1-{index}", thread.id));
        if index == 1 {
            ui.wait(cx, "full file", |cx| diff.read(cx).reading_split(file).is_some()).await;
        }
        ui.frames(cx);
        diff.read_with(cx, |d, _| {
            let viewport = d.list.viewport_bounds();
            let (item, _) = d.built.items.iter().enumerate().filter(|(_, item)| matches!(item, wispydiff::diff::layout::Item::Insert(n)
                if d.built.inserts[*n as usize].key.starts_with("draft:"))).nth(index).unwrap();
            let card = d.list.bounds_for_item(item).expect("draft visible");
            assert!(card.bottom() <= viewport.bottom(), "{card:?}, {viewport:?}");
            for line in lines {
                let top = d.reading_line_top(file, line).unwrap_or_else(|| panic!("line {line} not rendered above {card:?}"));
                assert!(top >= viewport.top() + px(26.) && top < card.top(), "line {line} at {top:?}, viewport {viewport:?}, draft {card:?}");
            }
        });
    }
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn suggested_comment_opens_its_diff_card_and_only_acceptance_creates_a_draft(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    hide_extension(&ui, cx, ".php");
    let hidden_count = |cx: &TestAppContext| ui.diff(cx).read_with(cx, |d, _| d.filtered().into_iter().filter(|v| *v).count());
    let hidden = hidden_count(cx);
    assert!(hidden > 1);
    open(&ui, cx).await;
    let thread = ask(&ui, cx, r#"tools:[["suggest_draft_comment",{"path":"src/Module0/Service0.php","start_line":24,"body":"Check this case."}]]"#).await;
    let comment = &thread.messages.last().unwrap().comments[0];
    assert_eq!(comment.error, None);
    let id = comment.draft.as_ref().unwrap();
    ui.wait(cx, "suggestion in diff", |cx| ui.session.read(cx).drafts.iter().any(|d| d.draft.id == *id && !d.draft.is_pending())).await;
    click_element(&ui, cx, &format!("comment-ref-{}-1-0", thread.id));
    ui.frame(cx);
    assert_eq!(hidden_count(cx), hidden - 1);
    let marks = |cx: &TestAppContext| ui.diff(cx).read_with(cx, |d, _| d.pending_marks.values().copied().collect::<Vec<_>>());
    assert_eq!(marks(cx), [PendingMark::Suggested]);
    assert!(ui.shown(cx, "file-suggested-src/Module0/Service0.php").is_some());
    click_element(&ui, cx, &format!("accept-{id}"));
    ui.wait(cx, "accepted once", |cx| {
        let drafts = &ui.session.read(cx).drafts;
        drafts.len() == 1 && drafts[0].draft.id == *id && drafts[0].draft.is_pending()
    }).await;
    ui.frame(cx);
    assert_eq!(marks(cx), [PendingMark::Draft]);
    assert!(ui.shown(cx, "file-drafts-src/Module0/Service0.php").is_some());
    assert!(ui.shown(cx, "file-suggested-src/Module0/Service0.php").is_none());
    let assistant = panel(&ui, cx);
    cx.update_window(ui.window, |_, window, cx| assistant.update(cx, |p, cx| p.focus_question(window, cx))).unwrap();
    let proposal = ask(&ui, cx, r#"tools:[["list_drafts",{}],["propose_draft_change",{"ref":"d1","action":"edit","reason":"Clarify the edge case","body":"Check zero capacity."}]]"#).await;
    assert_eq!(proposal.messages.last().unwrap().comments[0].error, None);
    ui.wait(cx, "proposed edit leaves draft unchanged", |cx| {
        ui.session.read(cx).drafts.iter().any(|d| d.draft.id == *id && d.draft.change.is_some() && d.draft.body == "Check this case.")
    }).await;
    ui.frame(cx);
    click_element(&ui, cx, &format!("draft-change-true-{id}"));
    ui.wait(cx, "reviewer applied edit", |cx| {
        ui.session.read(cx).drafts.iter().any(|d| d.draft.id == *id && d.draft.change.is_none() && d.draft.body == "Check zero capacity.")
    }).await;
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn resolution_suggestion_opens_the_thread_and_folds_only_after_acceptance(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    let diff = ui.diff(cx);
    ui.wait(cx, "GitHub discussion", |cx| ui.session.read(cx).threads.iter().any(|p| !p.threads.is_empty())).await;
    let id = ui.session.read_with(cx, |s, _| s.threads.iter().flat_map(|p| &p.threads).next().unwrap().id.clone());
    open(&ui, cx).await;
    let calls = serde_json::json!([["list_review_threads", {}], ["suggest_resolution", {"thread_id":id, "reason":"The new threshold lacks a boundary test."}]]);
    let chat = ask(&ui, cx, &format!("tools:{calls}")).await;
    let comment = &chat.messages.last().unwrap().comments[0];
    assert_eq!(comment.error, None);
    let draft = comment.draft.as_ref().unwrap();
    ui.wait(cx, "suggestion only", |cx| ui.session.read(cx).drafts.iter().any(|d| d.draft.id == *draft && !d.draft.is_pending())).await;
    let link = format!("comment-ref-{}-1-0", chat.id);
    click_element(&ui, cx, &link);
    ui.frame(cx);
    click_element(&ui, cx, &format!("accept-{draft}"));
    ui.wait(cx, "folded behind a settled marker", |cx| {
        diff.read(cx).marks.values().any(|m| m.settled && m.threads.iter().any(|t| t.id == id))
    }).await;
    assert!(ui.session.read_with(cx, |s, _| s.drafts.iter().any(|d| d.draft.id == *draft && d.draft.is_pending())));
    click_element(&ui, cx, &link);
    ui.frame(cx);
    click_element(&ui, cx, &format!("unresolve-{id}"));
    ui.wait(cx, "resolution undone", |cx| ui.session.read(cx).drafts.is_empty()).await;
    let assistant = panel(&ui, cx);
    cx.update_window(ui.window, |_, w, cx| assistant.update(cx, |p, cx| p.focus_question(w, cx))).unwrap();
    let calls = serde_json::json!([["list_review_threads", {}], ["resolve_thread", {"thread_id":id}]]);
    let chat = ask(&ui, cx, &format!("tools:{calls}")).await;
    assert_eq!(chat.messages.last().unwrap().comments[0].error, None);
    ui.wait(cx, "direct resolution folds immediately", |cx| {
        diff.read(cx).marks.values().any(|m| m.settled && m.threads.iter().any(|t| t.id == id))
    }).await;
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn submit_keeps_suggestion_and_links_back_to_its_pr(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let thread = ask(&ui, cx, r#"tools:[["suggest_draft_comment",{"path":"src/Module0/Service0.php","start_line":24,"body":"Check this case."}]]"#).await;
    let id = thread.messages.last().unwrap().comments[0].draft.as_ref().unwrap();
    ui.wait(cx, "suggestion", |cx| {
        ui.session.read(cx).drafts.iter().any(|d| d.draft.id == *id && d.draft.status == DraftStatus::Suggested)
    }).await;
    let (stack, pr) = ui.session.read_with(cx, |s, _| (s.stack.as_ref().unwrap().stack_id.clone(), s.drafts[0].pr_index as usize));

    ui.focus_diff(cx);
    ui.keys(cx, "escape r");
    ui.wait(cx, "summary focused", |cx| {
        ui.app.read(cx).sheet.as_ref().is_some_and(|s| s.read(cx).focused() == Some(2))
    }).await;
    ui.input(cx, "Review summary only");
    ui.keys(cx, &secondary("enter"));
    ui.wait(cx, "summary submitted", |cx| ui.app.read(cx).sheet.is_none()).await;
    let drafts = f.backend.list_drafts(stack).await.unwrap();
    assert!(drafts.iter().any(|d| d.draft.id == *id && d.draft.status == DraftStatus::Suggested));

    let diff = ui.diff(cx);
    ui.focus_diff(cx);
    ui.keys(cx, "[");
    ui.wait(cx, "another PR", |cx| diff.read(cx).hi < pr).await;
    ui.keys(cx, "r");
    ui.wait(cx, "sheet ready", |cx| {
        ui.app.read(cx).sheet.as_ref().is_some_and(|s| !s.read(cx).listed().is_empty())
    }).await;
    click_element(&ui, cx, &format!("sheet-suggestion-{id}"));
    ui.wait(cx, "jump to the proposal", |cx| {
        ui.app.read(cx).sheet.is_none() && diff.read(cx).lo == pr && diff.read(cx).flash.is_some()
    }).await;
    click_element(&ui, cx, &format!("dismiss-{id}"));
    ui.wait(cx, "dismissed without creating a draft", |cx| ui.session.read(cx).drafts.is_empty()).await;
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn opening_a_message_peer_waits_for_the_reviewers_next_question(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let recipient = ask(&ui, cx, "Check the caller").await;
    click_element(&ui, cx, "assistant-new");
    let calls = serde_json::json!([["send_message", {"agent_id":recipient.id, "intent":"information", "text":"Check the capacity limit."}]]);
    let sender = ask(&ui, cx, &format!("tools:{calls}")).await;
    ui.wait(cx, "message visible in both conversations", |cx| {
        let threads = &panel(&ui, cx).read(cx).threads;
        threads.len() == 2 && threads.iter().all(|t| t.agent_messages.len() == 1)
    }).await;
    click_element(&ui, cx, "agent-mail");
    click_element(&ui, cx, "agent-mail-peer");
    let peer = active(&ui, cx).unwrap();
    assert_eq!(peer.id, recipient.id);
    assert_eq!(peer.agent_messages[0].sender, sender.id);
    assert_eq!(peer.messages, recipient.messages);
    assert!(peer.pending_mail > 0);
    let reply = ask(&ui, cx, "Anything else?").await;
    assert_eq!(reply.pending_mail, 0);
    assert!(latest_call(&f)["prompt"].as_str().unwrap().contains("Check the capacity limit."));
    assert_eq!(f.log().iter().filter(|e| e.get("prompt").is_some()).count(), 3);
    ui.close(cx).await;
}

// e2e: shows a new conversation from its start after scrolling down a long one
#[gpui_kit::test]
async fn new_conversation_starts_at_top_after_long_answer(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    ask(
        &ui,
        cx,
        &format!("say:{}", "A long answer.\\n\\n".repeat(150)),
    )
    .await;
    click_element(&ui, cx, "assistant-threads");
    ui.keys(cx, "up enter");
    ui.wait(cx, "new conversation selected", |cx| {
        panel(&ui, cx).read(cx).active.is_none()
    })
    .await;
    let short = ask(&ui, cx, "Short question").await;
    assert_eq!(short.messages.len(), 2);
    assert_eq!(short.messages[0].text, "Short question");
    let shown = ui.snapshots(cx);
    let key = format!("msg-{}-1", short.id);
    let answer = shown
        .iter()
        .filter(|s| format!("{:?}", s.path()).contains(&key))
        .find(|s| s.visible())
        .expect("short answer painted in conversation viewport");
    let input = shown
        .iter()
        // The conversation has started: the question box asks for a follow-up.
        .find(|s| s.label() == Some("Follow up… (↵ to send, ⇧↵ for a new line)"))
        .unwrap();
    let header_bottom = ui.shown(cx, "assistant-threads").unwrap().bounds().bottom();
    // One 21px question line + its 20px padding, 8px message gap, 10px answer padding.
    assert!(
        answer.bounds().top() - px(59.) >= header_bottom + px(8.),
        "the first question is fully below the conversation header"
    );
    assert!(answer.bounds().bottom() < input.bounds().top());
    assert_eq!(panel(&ui, cx).read_with(cx, |p, _| p.threads.len()), 2);
    click_element(&ui, cx, "assistant-delete");
    ui.wait(cx, "active conversation deleted", |cx| {
        panel(&ui, cx).read(cx).active.is_none() && panel(&ui, cx).read(cx).threads.len() == 1
    })
    .await;

    ui.close(cx).await;
}

#[gpui_kit::test]
async fn sending_scrolls_conversation_to_the_new_question(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    ask(&ui, cx, &format!("say:{}", "A long answer.\\n\\n".repeat(150))).await;
    // Read back up the long answer.
    cx.update_window(ui.window, |_, w, cx| {
        use gpui_kit::InputEvent;
        w.dispatch_event(
            gpui_kit::ScrollWheelEvent {
                position: point(px(1250.), px(400.)),
                delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(3000.))),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
    ui.frame(cx);
    let pending_visible = |ui: &Ui, cx: &mut TestAppContext| {
        ui.snapshots(cx).iter().any(|s| {
            s.visible() && format!("{:?}", s.path()).contains("pending-question")
        })
    };
    // The CLI waits, so the question stays pending without any answer text streaming in.
    ui.click(cx, point(px(1200.), px(792.)));
    ui.input(cx, "tools:[[\"wait\"]]");
    ui.keys(cx, "enter");
    ui.wait(cx, "CLI blocked", |_| {
        f.log().iter().any(|l| {
            l["prompt"].as_str().is_some_and(|p| p.contains("tools:[[\"wait\"]]"))
        })
    })
    .await;
    ui.frames(cx);
    assert!(pending_visible(&ui, cx), "the sent question is scrolled into view");
    f.go();
    ui.wait(cx, "answer arrives", |cx| {
        active(&ui, cx).is_some_and(|t| t.messages.len() == 4)
    })
    .await;
    ui.close(cx).await;
}

/// The painted extent (top, bottom) of the element named `key` and everything in it.
fn extent(ui: &Ui, cx: &mut TestAppContext, key: &str) -> Option<(gpui_kit::Pixels, gpui_kit::Pixels)> {
    let shown = ui.snapshots(cx);
    let matching: Vec<_> = shown.iter().filter(|s| format!("{:?}", s.path()).contains(key)).collect();
    let top = matching.iter().map(|s| s.bounds().top()).reduce(|a, b| a.min(b))?;
    let bottom = matching.iter().map(|s| s.bounds().bottom()).reduce(|a, b| a.max(b))?;
    Some((top, bottom))
}

fn wheel(ui: &Ui, cx: &mut TestAppContext, dy: f32) {
    cx.update_window(ui.window, |_, w, cx| {
        use gpui_kit::InputEvent;
        w.dispatch_event(
            gpui_kit::ScrollWheelEvent {
                position: point(px(1250.), px(400.)),
                delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(dy))),
                ..Default::default()
            }
            .to_platform_input(),
            cx,
        );
    })
    .unwrap();
}

async fn send_held(ui: &Ui, cx: &mut TestAppContext, question: &str, streamed: &str) {
    ui.input(cx, question);
    ui.keys(cx, "enter");
    ui.wait(cx, "answer streams up to the hold", |cx| {
        panel(ui, cx).read(cx).testing_pending_text().is_some_and(|t| t.trim_end().ends_with(streamed))
    })
    .await;
}

// A streaming answer glides in below its question and never pushes it out of view, and nothing
// jumps when it's done; scrolling meanwhile leaves the reader where they scrolled to.
#[gpui_kit::test]
async fn streaming_answer_keeps_its_question_in_view(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let lines = |n: usize| "x\\n\\n".repeat(n);
    ask(&ui, cx, &format!("say:{}", lines(60))).await;
    ui.frames(cx);

    // While the answer is short, it shows up to its end, below the question.
    send_held(&ui, cx, &format!("say:{} {{wait}} {}y", lines(3), lines(60)), "x").await;
    ui.frames(cx);
    let body = panel(&ui, cx).read_with(cx, |p, _| p.testing_conversation_bounds());
    let body = (body.top(), body.bottom());
    let question = extent(&ui, cx, "pending-question").expect("question painted");
    let answer = extent(&ui, cx, "streaming").expect("answer painted");
    assert!(question.0 >= body.0, "the question is in view");
    assert!(answer.1 <= body.1 + px(1.), "the answer so far is in view");

    // The rest is much longer than the panel: the question stops at the top, and stays there once
    // the answer is in.
    f.go();
    ui.wait(cx, "answer arrives", |cx| active(&ui, cx).is_some_and(|t| t.messages.len() == 4)).await;
    ui.frames(cx);
    let id = active(&ui, cx).unwrap().id;
    let question = extent(&ui, cx, &format!("msg-{id}-2")).expect("question painted");
    let answer = extent(&ui, cx, &format!("msg-{id}-3")).expect("answer painted");
    // Its text: below the conversation's and the question's own 10px padding.
    assert!((question.0 - (body.0 + px(20.))).abs() < px(1.), "the question sits at the top: {question:?} in {body:?}");
    assert!(answer.1 > body.1, "the answer goes on below the panel");

    // Scrolling while it streams ends the glide.
    send_held(&ui, cx, &format!("say:z {{wait}} {}", lines(60)), "z").await;
    ui.frames(cx);
    wheel(&ui, cx, 200.);
    ui.frame(cx);
    let left = extent(&ui, cx, "pending-question").expect("question painted");
    f.go();
    ui.wait(cx, "answer arrives", |cx| active(&ui, cx).is_some_and(|t| t.messages.len() == 6)).await;
    ui.frames(cx);
    let question = extent(&ui, cx, &format!("msg-{id}-4")).expect("question painted");
    assert_eq!(question.0, left.0, "the conversation stays where the reader scrolled to");
    ui.close(cx).await;
}

// e2e: keeps the panel and a question being answered when the diff reloads
#[gpui_kit::test]
async fn reload_keeps_streaming_question_and_unsent_input(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    ui.input(cx, "tools:[[\"wait\"]]");
    ui.keys(cx, "enter");
    ui.wait(cx, "CLI blocked", |_| {
        f.log().iter().any(|l| {
            l["prompt"]
                .as_str()
                .is_some_and(|p| p.contains("tools:[[\"wait\"]]"))
        })
    })
    .await;
    ui.input(cx, "unsent");
    let old = panel(&ui, cx);
    ui.keys(cx, &secondary("i"));
    ui.open(cx, 2).await;
    ui.wait(cx, "panel reopened", |cx| {
        ui.diff(cx).read(cx).assistant.is_some()
    })
    .await;
    assert_eq!(panel(&ui, cx), old);
    f.go();
    ui.wait(cx, "answer arrives in retained panel", |cx| {
        active(&ui, cx).is_some()
    })
    .await;
    assert_eq!(
        active(&ui, cx).unwrap().messages[0].text,
        "tools:[[\"wait\"]]"
    );
    // The retained textarea must still submit exactly its unsent text after returning.
    ui.click(cx, point(px(1200.), px(792.)));
    ui.keys(cx, "enter");
    ui.wait(cx, "unsent question retained", |cx| {
        active(&ui, cx).is_some_and(|t| {
            t.messages
                .iter()
                .any(|m| m.role == "user" && m.text == "unsent")
        })
    })
    .await;
    ui.close(cx).await;
}

// e2e: links file references in answers ... diff, or file view outside it.
// The rich-text links expose their navigation through AssistantPanelEvent::OpenRef. We send
// that public event after a real fake-CLI answer; link target parsing/resolution is checked
// separately below because individual inline links do not expose headless bounds.
#[gpui_kit::test]
async fn answer_references_ranges_bare_absolute_outside_hidden_and_wrapped_jump(
    cx: &mut TestAppContext,
) {
    use wispydiff::{
        diff::{assistant::AssistantPanelEvent, layout::Mode},
        logic::file_refs::{parse_line_list, parse_ref, resolve_line_list, CodeRef, RefPart},
    };
    let f = Fixture::new();
    f.backend.prefs().set_str("assistant.provider", "codex");
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    let files = ui.paths(cx);
    let hidden_ext = files
        .iter()
        .map(|p| wispydiff::diff::extension_of(p))
        .find(|e| e != ".php")
        .unwrap();
    ui.keys(cx, "f");
    let exts = ui.diff(cx).read_with(cx, |d, _| {
        let mut v: Vec<_> = d
            .view
            .summary
            .files
            .iter()
            .map(|f| wispydiff::diff::extension_of(&f.path))
            .collect();
        v.sort();
        v.dedup();
        v
    });
    for _ in 0..exts.iter().position(|e| e == &hidden_ext).unwrap() {
        ui.keys(cx, "down");
    }
    ui.keys(cx, "space escape");
    open(&ui, cx).await;
    let thread = ask(&ui, cx, "refs").await;
    let text = &thread.messages.last().unwrap().text;
    let codes: Vec<_> = text
        .split('`')
        .enumerate()
        .filter(|(i, _)| i % 2 == 1)
        .map(|(_, s)| s)
        .collect();
    let mut references = Vec::new();
    let mut plain = Vec::new();
    let mut unresolved = Vec::new();
    // Use the same parser/resolver as rendered code references and actual head-file existence.
    let known = |path: &str| {
        files
            .iter()
            .any(|p| p == path || p.ends_with(&format!("/{path}")))
    };
    for code in &codes {
        if let Some(parts) = parse_line_list(code) {
            for p in parts {
                if let RefPart::Reference { reference, .. } = p {
                    unresolved.push(reference.path);
                }
            }
        } else if let Some(r) = parse_ref(code) {
            if !known(&r.path) {
                unresolved.push(r.path);
            }
        }
    }
    let (stack, hi) = ui.diff(cx).read_with(cx, |d, _| (d.stack_id.clone(), d.hi));
    let exists = f
        .backend
        .existing_files(stack, hi, unresolved)
        .await
        .unwrap();
    for code in codes {
        if let Some(parts) = parse_line_list(code).and_then(|parts| {
            resolve_line_list(&parts, |r| {
                wispydiff::logic::file_refs::resolve_ref(r, &files, |p| {
                    exists.iter().any(|e| e == p)
                })
            })
        }) {
            for part in parts {
                if let RefPart::Reference { reference, .. } = part {
                    references.push(reference);
                }
            }
        } else if let Some(r) = parse_ref(code).and_then(|r| {
            wispydiff::logic::file_refs::resolve_ref(&r, &files, |p| exists.iter().any(|e| e == p))
        }) {
            references.push(r);
        } else {
            plain.push(code.to_string());
        }
    }
    assert_eq!(references.len(), 8);
    let (range, bare, absolute, outside, hidden) = (
        &references[0],
        &references[1],
        &references[2],
        &references[3],
        &references[4],
    );
    assert!(range.path.starts_with("src/"));
    assert_eq!(range.end, range.line.map(|l| l + 1));
    assert_eq!(
        bare,
        &CodeRef {
            path: range.path.clone(),
            line: None,
            end: None
        }
    );
    assert_eq!(
        absolute,
        &CodeRef {
            path: range.path.clone(),
            line: range.line,
            end: None
        }
    );
    assert!(!files.contains(&outside.path));
    assert!(hidden.path.ends_with(&hidden_ext));
    assert_eq!(references[5].line, range.line);
    assert_eq!(references[6].line, range.line.map(|l| l + 1));
    assert_eq!(references[6].end, range.line.map(|l| l + 2));
    assert_eq!(references[7].path, range.path);
    assert_eq!(
        plain,
        [
            "this.state".to_string(),
            format!("{}/*.php", range.path.rsplit_once('/').unwrap().0),
            "order/germany-gross-order-import/order-create".to_string()
        ]
    );
    let navigate = |ui: &Ui, cx: &mut TestAppContext, r: &CodeRef| {
        panel(ui, cx).update(cx, |_, cx| cx.emit(AssistantPanelEvent::OpenRef(r.clone())))
    };
    navigate(&ui, cx, range);
    ui.wait(cx, "range reference flashes two lines", |cx| {
        ui.diff(cx).read(cx).flash.is_some_and(|r| r.to > r.from)
    })
    .await;
    assert!(ui.diff(cx).read_with(cx, |d, _| d.assistant.is_some()));
    ui.focus_diff(cx);
    ui.keys(cx, "z");
    ui.diff(cx).update(cx, |d, cx| {
        d.list.scroll_to(gpui_kit::ListOffset {
            item_ix: d.built.items.len() - 1,
            offset_in_item: px(0.),
        });
        cx.notify();
    });
    let unchanged = &references[7];
    navigate(&ui, cx, unchanged);
    ui.wait(cx, "wrapped unchanged reference visible in split", |cx| {
        let d = ui.diff(cx);
        let d = d.read(cx);
        d.flash.is_some_and(|r| {
            r.mode == Mode::Split
                && d.list
                    .bounds_for_item(d.built.item_of_row(d.segment(r.file).start + r.from))
                    .is_some_and(|b| {
                        b.top() >= d.list.viewport_bounds().top()
                            && b.bottom() <= d.list.viewport_bounds().bottom()
                    })
        })
    })
    .await;
    for (reference, filtered) in [(outside, false), (hidden, true)] {
        navigate(&ui, cx, reference);
        ui.wait(cx, "read-only reference loaded", |cx| {
            ui.diff(cx)
                .read(cx)
                .file_view
                .as_ref()
                .is_some_and(|v| v.path == reference.path && v.lines.is_some())
        })
        .await;
        ui.diff(cx).read_with(cx, |d, _| {
            let v = d.file_view.as_ref().unwrap();
            assert_eq!(v.filtered, filtered);
            assert_eq!(
                (v.line, v.end),
                (reference.line.unwrap(), reference.line.unwrap())
            );
        });
        ui.keys(cx, "escape");
        assert!(ui.diff(cx).read_with(cx, |d, _| d.file_view.is_none()));
    }
    ui.close(cx).await;
}

/// The repo's panel, wherever it's shown (sidebar or its own window).
fn repo_panel(ui: &Ui, cx: &impl AppContext) -> Entity<AssistantPanel> {
    ui.session.read_with(cx, |s, _| s.assistant.current().unwrap())
}
fn shown_thread(ui: &Ui, cx: &impl AppContext) -> Option<String> {
    repo_panel(ui, cx).read_with(cx, |p, _| p.active.clone())
}
fn assistant_window(ui: &Ui, cx: &impl AppContext) -> Option<gpui_kit::AnyWindowHandle> {
    ui.session.read_with(cx, |s, _| s.assistant.window)
}
/// Draws a frame of every window (the main one and the assistant's).
fn frame_all(cx: &mut TestAppContext) {
    for window in cx.update(|cx| cx.windows()) {
        let _ = cx.update_window(window, |_, w, cx| gpui_kit::test::TestWindowExt::render_frame(w, cx));
    }
}
async fn wait_all(cx: &mut TestAppContext, label: &str, mut predicate: impl FnMut(&gpui_kit::App) -> bool) {
    let start = std::time::Instant::now();
    loop {
        frame_all(cx);
        if cx.update(|cx| predicate(cx)) {
            return;
        }
        assert!(start.elapsed() < TIMEOUT, "timed out: {label}");
        cx.executor().timer(std::time::Duration::from_millis(10)).await;
    }
}
fn click_in(cx: &mut TestAppContext, window: gpui_kit::AnyWindowHandle, id: &str) {
    frame_all(cx);
    let shown = cx.update_window(window, |_, w, _| gpui_kit::base::test_support::snapshots(w)).unwrap();
    let element = shown
        .iter()
        .find(|s| s.visible() && s.path().last() == Some(&gpui_kit::ElementId::Name(id.to_string().into())))
        .unwrap_or_else(|| panic!("element {id} is visible"));
    let mut v = gpui_kit::VisualTestContext::from_window(window, cx);
    v.simulate_click(element.bounds().center(), Default::default());
    frame_all(cx);
}
/// Moves the view to the next / previous PR of the stack and waits for the panel to follow.
async fn step_pr(ui: &Ui, cx: &mut TestAppContext, keys: &str, number: u64) {
    ui.focus_diff(cx);
    ui.keys(cx, keys);
    wait_all(cx, "view on the next PR", |cx| repo_panel(ui, cx).read(cx).view_prs() == [number]).await;
}

// Opening the assistant again shows the last conversation about the PR in view (not a new one),
// and moving to another PR shows that PR's last conversation.
#[gpui_kit::test]
async fn reopening_shows_the_last_conversation_of_the_pr_in_view(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let first = ask(&ui, cx, "First question").await;
    ui.keys(cx, "escape");
    assert!(ui.diff(cx).read_with(cx, |d, _| d.assistant.is_none()));
    open(&ui, cx).await;
    assert_eq!(shown_thread(&ui, cx), Some(first.id.clone()));
    // Another PR: no conversation about it yet.
    step_pr(&ui, cx, "tab", 3).await;
    assert_eq!(shown_thread(&ui, cx), None);
    ui.click(cx, point(px(1200.), px(792.)));
    let third = ask(&ui, cx, "About the third").await;
    assert_ne!(third.id, first.id);
    assert_eq!(third.prs, vec![3]);
    // Back: its own last conversation again.
    step_pr(&ui, cx, "shift-tab", 2).await;
    assert_eq!(shown_thread(&ui, cx), Some(first.id.clone()));
    // "new" starts a new conversation.
    click_element(&ui, cx, "assistant-new");
    assert_eq!(shown_thread(&ui, cx), None);
    // Reopened, it shows the last conversation again.
    ui.keys(cx, "escape");
    open(&ui, cx).await;
    assert_eq!(shown_thread(&ui, cx), Some(first.id.clone()));
    ui.close(cx).await;
}

// "pop out" moves the assistant into a window of its own that follows the PR in view, keeps it
// there for `a`, and "dock" puts it back into the sidebar. It closes with the main window.
#[gpui_kit::test]
async fn detached_window_follows_the_view_and_docks_back(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let first = ask(&ui, cx, "First question").await;
    click_element(&ui, cx, "assistant-detach");
    wait_all(cx, "assistant window", |cx| assistant_window(&ui, cx).is_some() && cx.windows().len() == 2).await;
    assert!(ui.diff(cx).read_with(cx, |d, _| d.assistant.is_none()));
    assert!(repo_panel(&ui, cx).read_with(cx, |p, _| p.detached));
    assert_eq!(f.backend.prefs().get_str("assistant.placement", &["sidebar", "window"], "sidebar"), "window");
    let window = assistant_window(&ui, cx).unwrap();
    // Asking in its window goes on with the conversation shown.
    cx.simulate_input(window, "Asked from the window");
    cx.simulate_keystrokes(window, "enter");
    wait_all(cx, "answer in the assistant window", |cx| {
        shown_thread(&ui, cx) == Some(first.id.clone())
            && repo_panel(&ui, cx).read(cx).threads.iter().any(|t| t.id == first.id && t.messages.len() == 4)
    })
    .await;
    // It follows the main window's view.
    step_pr(&ui, cx, "tab", 3).await;
    assert_eq!(shown_thread(&ui, cx), None);
    step_pr(&ui, cx, "shift-tab", 2).await;
    assert_eq!(shown_thread(&ui, cx), Some(first.id.clone()));
    // `a` shows it in its window, not the sidebar.
    ui.keys(cx, "a");
    frame_all(cx);
    assert!(ui.diff(cx).read_with(cx, |d, _| d.assistant.is_none()));
    assert_eq!(cx.update(|cx| cx.windows().len()), 2);
    // Docked again: back in the sidebar, the window gone.
    click_in(cx, window, "assistant-dock");
    wait_all(cx, "docked", |cx| cx.windows().len() == 1 && ui.diff(cx).read(cx).assistant.is_some()).await;
    assert!(assistant_window(&ui, cx).is_none());
    assert!(!repo_panel(&ui, cx).read_with(cx, |p, _| p.detached));
    assert_eq!(shown_thread(&ui, cx), Some(first.id.clone()));
    // Closing the main window closes the assistant's too.
    click_element(&ui, cx, "assistant-detach");
    wait_all(cx, "assistant window again", |cx| cx.windows().len() == 2).await;
    ui.close(cx).await;
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

// Dragging the assistant's window by its title bar moves the window; it doesn't start selecting
// the conversation's text. The window manager takes the drag (`start_window_move`), so the
// window never sees the button go up; the pointer then just moves over the conversation. (The
// test platform can't move windows: the press is followed straight by the pointer elsewhere.)
#[gpui_kit::test]
async fn dragging_the_title_bar_selects_no_text(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    ask(&ui, cx, "First question").await;
    click_element(&ui, cx, "assistant-detach");
    wait_all(cx, "assistant window", |cx| assistant_window(&ui, cx).is_some() && cx.windows().len() == 2).await;
    let window = assistant_window(&ui, cx).unwrap();
    let mut v = gpui_kit::VisualTestContext::from_window(window, cx);
    v.simulate_mouse_down(point(px(300.), px(12.)), gpui_kit::MouseButton::Left, Default::default());
    for y in (40..800).step_by(8) {
        v.simulate_mouse_move(point(px(60.), px(y as f32)), None, Default::default());
    }
    frame_all(cx);
    let selected = cx.update_window(window, |_, w, cx| gpui_kit::base::TextSelection::selected_text(w, cx)).unwrap();
    assert_eq!(selected, "", "no text is selected after moving the window");
    ui.close(cx).await;
}

/// Selects two changed rows of the first file with the mouse.
fn select_lines(ui: &Ui, cx: &mut TestAppContext, first: usize) {
    let offsets = ui.changed_offsets(cx, 0);
    ui.reveal_row(cx, 0, offsets[first]);
    let from = ui.code_position(cx, 0, offsets[first], 0.);
    let to = ui.code_position(cx, 0, offsets[first + 1], 8.);
    cx.update_window(ui.window, |_, w, cx| gpui_kit::test::TestWindowExt::drag(w, from, to, cx)).unwrap();
}

// Selected code is attached to the next question, above its box: `a` keeps the last conversation
// and adds the lines, they stay when another conversation is shown, and go with a follow-up.
#[gpui_kit::test]
async fn selected_lines_attach_to_the_next_question_in_any_conversation(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    let first = ask(&ui, cx, "First question").await;
    select_lines(&ui, cx, 0);
    open(&ui, cx).await;
    assert_eq!(shown_thread(&ui, cx), Some(first.id.clone()), "the conversation stays");
    let attached = panel(&ui, cx).read_with(cx, |p, _| p.attached.clone());
    assert_eq!(attached.len(), 1);
    // Other lines are added to them.
    ui.focus_diff(cx);
    select_lines(&ui, cx, 1);
    ui.keys(cx, "a");
    assert_eq!(panel(&ui, cx).read_with(cx, |p, _| p.attached.len()), 2);
    // They stay with a new conversation and back in the first; × takes one off.
    click_element(&ui, cx, "assistant-new");
    assert_eq!(shown_thread(&ui, cx), None);
    assert_eq!(panel(&ui, cx).read_with(cx, |p, _| p.attached.len()), 2);
    click_element(&ui, cx, "assistant-threads");
    ui.keys(cx, "down enter");
    ui.wait(cx, "first conversation picked", |cx| shown_thread(&ui, cx) == Some(first.id.clone())).await;
    assert_eq!(panel(&ui, cx).read_with(cx, |p, _| p.attached.len()), 2);
    click_element(&ui, cx, "assistant-unattach-1");
    assert_eq!(panel(&ui, cx).read_with(cx, |p, _| p.attached.clone()), attached);
    // A follow-up takes them along.
    ui.click(cx, point(px(1200.), px(792.)));
    let followed = ask(&ui, cx, "And these lines?").await;
    assert_eq!(followed.id, first.id);
    assert_eq!(followed.messages[2].lines, [attached[0].0.clone()]);
    let call = latest_call(&f);
    assert!(args(&call).contains(&"--resume"));
    let prompt = call["prompt"].as_str().unwrap();
    assert!(prompt.starts_with("The question is about these lines of src/Module0/Service0.php (in #2"), "{prompt}");
    assert!(prompt.ends_with("\nQuestion: And these lines?\n"), "{prompt}");
    assert!(panel(&ui, cx).read_with(cx, |p, _| p.attached.is_empty()));
    ui.diff(cx).read_with(cx, |d, cx| {
        let a = &followed.anchors[0];
        assert_eq!(assistant::marker_at(d, &a.path, a.head_start.unwrap(), cx), Some(first.id.clone()));
    });
    ui.close(cx).await;
}

// The assistant's window opens again where it was when it closed.
#[gpui_kit::test]
async fn detached_window_reopens_at_its_last_size(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let ui = Ui::mount(cx, &f);
    ui.open(cx, 2).await;
    open(&ui, cx).await;
    click_element(&ui, cx, "assistant-detach");
    wait_all(cx, "assistant window", |cx| cx.windows().len() == 2).await;
    let window = assistant_window(&ui, cx).unwrap();
    gpui_kit::VisualTestContext::from_window(window, cx).simulate_resize(gpui_kit::size(px(700.), px(500.)));
    frame_all(cx);
    // Closed (here by docking it), then opened again.
    click_in(cx, window, "assistant-dock");
    wait_all(cx, "docked", |cx| cx.windows().len() == 1).await;
    let saved = f.backend.prefs().get::<wispydiff::assistant_window::Placement>("assistant.windowPlacement").expect("placement remembered");
    assert_eq!((saved.state.as_str(), saved.width, saved.height), ("windowed", 700., 500.));
    click_element(&ui, cx, "assistant-detach");
    wait_all(cx, "assistant window again", |cx| cx.windows().len() == 2).await;
    let reopened = assistant_window(&ui, cx).unwrap();
    let size = cx.update_window(reopened, |_, w, _| w.window_bounds().get_bounds().size).unwrap();
    assert_eq!(size, gpui_kit::size(px(700.), px(500.)));
    ui.close(cx).await;
}

// The assistant asks to read another repository: a card asks the reviewer, Allow checks it out
// for the assistant, and it's listed above the question (with × to forget it) from then on.
#[gpui_kit::test]
async fn asks_before_the_assistant_reads_another_repository(cx: &mut TestAppContext) {
    let f = Fixture::new();
    let github = tempfile::tempdir().unwrap();
    let framework = github.path().join("acme/framework.git");
    fs::create_dir_all(framework.join("src")).unwrap();
    fs::write(framework.join("src/Kernel.php"), "<?php\nclass Kernel {}\n").unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git").current_dir(&framework).env("GIT_CONFIG_GLOBAL", "/dev/null").args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "--quiet", "-b", "main"]);
    git(&["add", "-A"]);
    git(&["-c", "user.name=T", "-c", "user.email=t@t", "commit", "--quiet", "-m", "framework"]);
    std::env::set_var("WISPY_GITHUB_GIT_BASE", format!("file://{}", github.path().display()));

    let ui = Ui::mount(cx, &f);
    ui.open(cx, 5).await;
    open(&ui, cx).await;
    ui.input(cx, r#"tools:[["request_repository", {"repo": "acme/framework", "reason": "How does the Kernel boot?"}]]"#);
    ui.keys(cx, "enter");
    ui.wait(cx, "the assistant asks", |cx| !panel(&ui, cx).read(cx).testing_repo_requests().is_empty()).await;
    let request = panel(&ui, cx).read_with(cx, |p, _| p.testing_repo_requests()[0].clone());
    assert_eq!(request.entry.label(), "acme/framework");
    assert_eq!(request.reason, "How does the Kernel boot?");
    ui.frame(cx);
    click_element(&ui, cx, "assistant-request-allow-0");
    ui.wait(cx, "assistant completed turn", |cx| active(&ui, cx).is_some_and(|t| t.messages.len() >= 2)).await;
    let answer = active(&ui, cx).unwrap().messages[1].text.clone();
    assert!(answer.contains("request_repository: `framework` (acme/framework at commit"), "{answer}");
    assert!(panel(&ui, cx).read_with(cx, |p, _| p.testing_repo_requests().is_empty()));

    ui.wait(cx, "the allowed repository listed", |cx| {
        panel(&ui, cx).read(cx).testing_context().is_some_and(|o| o.contexts.len() == 1 && o.contexts[0].entry.name == "framework" && o.contexts[0].ready().is_some())
    })
    .await;
    ui.frame(cx);
    let shown = ui.snapshots(cx);
    assert!(shown.iter().any(|s| s.visible() && s.path().last() == Some(&gpui_kit::ElementId::Name("assistant-context-0".into()))), "listed");
    // The next question reads it directly (`a` focuses the question again after the click).
    open(&ui, cx).await;
    let thread = ask(&ui, cx, "And now?").await;
    assert!(!thread.messages.last().unwrap().error);
    let (_, path) = panel(&ui, cx).read_with(cx, |p, _| p.testing_context().unwrap().contexts[0].ready().map(|(c, p)| (c.to_string(), p.to_path_buf())).unwrap());
    assert!(args(&latest_call(&f)).windows(2).any(|w| w == ["--add-dir", path.to_str().unwrap()]), "{:?}", args(&latest_call(&f)));
    ui.frame(cx);
    click_element(&ui, cx, "assistant-context-forget-0");
    ui.wait(cx, "the repository forgotten", |cx| panel(&ui, cx).read(cx).testing_context().is_some_and(|o| o.contexts.is_empty())).await;
    std::env::remove_var("WISPY_GITHUB_GIT_BASE");
    ui.close(cx).await;
}
