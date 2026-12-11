//! Ports inbox.e2e.ts. Each test owns its GitHub state (including submitted reviews).
mod comments_support;
use comments_support::*;
use gpui_kit::{point, px, size, App, TestAppContext, VisualTestContext};
use wispy_core::model::row_kind;
use wispydiff::{backend::Backend, diff::UnifiedRow, logic::layout::Mode};

#[gpui_kit::test]
async fn lists_requested_and_authored_prs_in_stacks(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    ui.session.read_with(cx, |s, _| {
        let mut groups: Vec<Vec<u64>> = s
            .inbox
            .iter()
            .map(|e| e.group.prs.iter().map(|p| p.number).collect())
            .collect();
        groups.sort();
        assert_eq!(groups, vec![vec![1, 2, 3, 4], vec![5]]);
        let first = s
            .inbox
            .iter()
            .flat_map(|e| &e.group.prs)
            .find(|p| p.number == 1)
            .unwrap();
        assert!(first.authored);
        assert!(!first.requested);
        let third = s
            .inbox
            .iter()
            .flat_map(|e| &e.group.prs)
            .find(|p| p.number == 3)
            .unwrap();
        assert!(third.requested);
    });
    assert_eq!(
        ui.app
            .read_with(cx, |a, cx| a.inbox_view().read(cx).entries.len()),
        2
    );
    drop(backend);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn prefetches_every_group_and_opens_each_without_github(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    ui.wait(cx, |cx| ui.session.read(cx).inbox.iter().all(|e| e.ready))
        .await;
    fixture.get("/__offline");
    // Open by the inbox's actual keyboard path, not Backend::open_pr.
    inbox_select(&ui, cx, 1);
    ui.press(cx, "enter");
    ui.wait(cx, |cx| {
        !ui.session.read(cx).home && ui.app.read(cx).diff.is_some()
    })
    .await;
    ui.home(cx).await;
    inbox_select(&ui, cx, 5);
    ui.press(cx, "enter");
    ui.wait(cx, |cx| {
        !ui.session.read(cx).home
            && ui
                .session
                .read(cx)
                .stack
                .as_ref()
                .is_some_and(|s| s.prs.len() == 1 && s.prs[0].number == 5)
    })
    .await;
    assert_eq!(
        ui.session
            .read_with(cx, |s, _| s.stack.as_ref().unwrap().prs[0].title.clone()),
        "Fix carrier label typo"
    );
    fixture.get("/__online");
    drop(backend);
    ui.close(cx).await;
}

/// #1 ← {#2 ← #3 ← #4, #6}: one inbox group; the stack bar switches between the branches.
#[gpui_kit::test]
async fn a_tree_of_prs_is_one_group_and_the_stack_bar_switches_its_branches(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    fixture.get("/__branch");
    let backend = Backend::with_github(fixture.data.path().into(), fixture.api(), "fixture-token".into());
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    // Prefetching a tree fetches and diffs every branch: more work than one stack, so a slow
    // CI runner gets more time.
    ui.wait_within(cx, TIMEOUT * 3, |cx| {
        let inbox = &ui.session.read(cx).inbox;
        inbox.iter().any(|e| e.group.prs.len() == 5 && e.ready)
    })
    .await;
    ui.session.read_with(cx, |s, _| {
        let tree = s.inbox.iter().find(|e| e.group.prs[0].number == 1).unwrap();
        assert_eq!(tree.group.prs.iter().map(|p| p.number).collect::<Vec<_>>(), vec![1, 2, 3, 4, 6]);
        assert_eq!(tree.group.parents, vec![None, Some(0), Some(1), Some(2), Some(0)]);
        assert_eq!(tree.group.branches(), 2);
    });

    // Every branch was prefetched: switching works offline.
    fixture.get("/__offline");
    let numbers = |cx: &App| -> Vec<u64> {
        ui.session.read(cx).stack.as_ref().map(|s| s.prs.iter().map(|p| p.number).collect()).unwrap_or_default()
    };
    let settled = |cx: &App, prs: &[u64], at: usize| {
        let s = ui.session.read(cx);
        assert!(s.error.is_none(), "open: {:?}", s.error);
        numbers(cx) == prs && s.busy.is_none() && s.shown.as_ref().is_some_and(|v| (v.range.lo, v.range.hi) == (at, at))
    };
    inbox_select(&ui, cx, 6);
    ui.press(cx, "enter");
    ui.wait(cx, |cx| settled(cx, &[1, 6], 1)).await;
    ui.session.read_with(cx, |s, _| {
        let branches = s.stack.as_ref().unwrap().snapshot.stack.branches(0).to_vec();
        assert_eq!(branches.iter().map(|b| (b.number, b.size)).collect::<Vec<_>>(), vec![(2, 3), (6, 1)]);
    });

    ui.press(cx, "b");
    ui.wait(cx, |cx| ui.app.read(cx).open_menu().as_deref() == Some("stack-branches-0")).await;
    ui.press(cx, "up");
    ui.press(cx, "enter");
    ui.wait(cx, |cx| settled(cx, &[1, 2, 3, 4], 1)).await;
    assert_eq!(ui.app.read_with(cx, |a, _| a.open_menu()), None);

    fixture.get("/__online");
    drop(backend);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn shows_review_submitted_from_this_app_at_current_head(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.open(cx, 2).await;
    ui.sheet(cx).await;
    ui.press(cx, secondary("2"));
    ui.submitted(cx).await;
    assert_eq!(
        fixture
            .get("/repos/wispy/fixture/pulls/2/reviews")
            .as_array()
            .unwrap()
            .len(),
        1
    );
    ui.home(cx).await;
    ui.wait(cx, |cx| {
        ui.session
            .read(cx)
            .inbox
            .iter()
            .flat_map(|e| e.group.prs.iter().zip(&e.progress))
            .any(|(p, s)| p.number == 2 && s.review.as_deref() == Some("APPROVED"))
    })
    .await;
    ui.app.read_with(cx, |a, cx| {
        let inbox = a.inbox_view().read(cx);
        let prs: Vec<_> = inbox
            .entries
            .iter()
            .flat_map(|e| e.group.prs.iter().zip(&e.progress))
            .collect();
        let (_, second) = prs.iter().find(|(p, _)| p.number == 2).unwrap();
        assert_eq!(second.review.as_deref(), Some("APPROVED"));
        assert!(!second.changed_since_review);
        assert!(prs
            .iter()
            .find(|(p, _)| p.number == 1)
            .unwrap()
            .1
            .review
            .is_none());
    });
    drop(backend);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn retains_all_titles_in_crowded_narrow_inbox(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    let titles = ui.app.read_with(cx, |a, cx| {
        a.inbox_view()
            .read(cx)
            .entries
            .iter()
            .flat_map(|e| e.group.prs.iter().map(|p| p.title.clone()))
            .collect::<Vec<_>>()
    });
    VisualTestContext::from_window(ui.window, cx).simulate_resize(size(px(420.), px(900.)));
    ui.frame(cx);
    let narrow = ui.app.read_with(cx, |a, cx| {
        a.inbox_view()
            .read(cx)
            .entries
            .iter()
            .flat_map(|e| e.group.prs.iter().map(|p| p.title.clone()))
            .collect::<Vec<_>>()
    });
    assert_eq!(narrow, titles);
    assert_eq!(narrow.len(), 5);
    assert!(narrow.iter().all(|t| !t.is_empty()));
    // Inbox titles have no observation IDs/debug selectors. This checks reachable
    // application state; actual title allocation needs a read-only layout hook.
    drop(backend);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn collapses_with_space_e_and_expands_with_enter_remembering_stack(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    inbox_select(&ui, cx, 1);
    ui.press(cx, "space");
    assert_eq!(
        backend.prefs().get_list("inboxCollapsed"),
        vec!["wispy/fixture#1"]
    );
    let header = inbox_selection_bounds(&ui, cx);
    click(&ui, cx, point(header.left() + px(20.), header.center().y));
    assert!(backend.prefs().get_list("inboxCollapsed").is_empty());
    ui.press(cx, "space space");
    assert!(backend.prefs().get_list("inboxCollapsed").is_empty());
    ui.press(cx, "e");
    assert_eq!(
        backend.prefs().get_list("inboxCollapsed"),
        vec!["wispy/fixture#1"]
    );
    ui.press(cx, "enter");
    assert!(backend.prefs().get_list("inboxCollapsed").is_empty());
    assert!(ui.session.read_with(cx, |s, _| s.home));
    ui.press(cx, "enter");
    ui.wait(cx, |cx| {
        !ui.session.read(cx).home && ui.session.read(cx).stack.is_some()
    })
    .await;
    assert_eq!(
        ui.session
            .read_with(cx, |s, _| s.stack.as_ref().unwrap().focus),
        0
    );
    drop(backend);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn opens_third_pr_from_inbox_with_complete_stack(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    inbox_select(&ui, cx, 3);
    let bounds = inbox_selection_bounds(&ui, cx);
    assert!(bounds.size.width > px(300.));
    click(&ui, cx, bounds.center());
    ui.wait(cx, |cx| {
        !ui.session.read(cx).home && ui.app.read(cx).diff.is_some()
    })
    .await;
    let diff = ui.diff(cx);
    diff.read_with(cx, |d, _| {
        assert_eq!(d.prs.len(), 4);
        assert_eq!((d.lo, d.hi), (2, 2));
        assert_eq!(d.prs[2].title, "Show capacity in admin");
    });
    drop(diff);
    drop(backend);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn j_k_clamp_selection_and_enter_opens_selected_pr(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    let second = ui.session.read_with(cx, |s, _| {
        s.inbox
            .iter()
            .flat_map(|e| &e.group.prs)
            .nth(1)
            .unwrap()
            .number
    });
    ui.press(cx, "k k k k k j enter");
    ui.wait(cx, |cx| {
        !ui.session.read(cx).home && ui.app.read(cx).diff.is_some()
    })
    .await;
    let diff = ui.diff(cx);
    diff.read_with(cx, |d, _| {
        assert_eq!(d.lo, d.hi);
        assert_eq!(d.prs[d.lo].number, second);
    });
    drop(diff);
    drop(backend);
    ui.close(cx).await;
}

/// `f` opens the find box: typing narrows the inbox to PRs matching by title, branch or number
/// (best match selected), Esc shows everything again, Enter opens the selected match.
#[gpui_kit::test]
async fn f_finds_prs_by_title_branch_and_number(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(fixture.data.path().into(), fixture.api(), "fixture-token".into());
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    let inbox = ui.app.read_with(cx, |a, _| a.inbox_view().clone());
    let listed = |cx: &mut TestAppContext| inbox.read_with(cx, |i, _| (i.listed(), i.selected_item()));
    let all = listed(cx).0;
    assert_eq!(all.len(), 5);
    // Letters are shortcuts until `f` opens the find box; then they're typed into it.
    ui.press(cx, "f");
    assert!(inbox.read_with(cx, |i, _| i.searching()));
    ui.input(cx, "capacity");
    let (matches, best) = listed(cx);
    assert_eq!(matches, ["wispy/fixture#2", "wispy/fixture#3", "wispy/fixture#4"]);
    // "Capacity docs and tests" has the word first.
    assert_eq!(best.as_deref(), Some("wispy/fixture#4"), "the best match is selected");
    ui.press(cx, "up");
    assert_eq!(listed(cx).1.as_deref(), Some("wispy/fixture#3"), "↑/↓ move through the matches");
    // A branch name (Esc closes the box, `f` opens it empty).
    ui.press(cx, "escape f");
    ui.input(cx, "solo");
    assert_eq!(listed(cx), (vec!["wispy/fixture#5".to_string()], Some("wispy/fixture#5".to_string())));
    ui.press(cx, "escape");
    assert!(!inbox.read_with(cx, |i, _| i.searching()));
    assert_eq!(listed(cx).0, all);
    // A number, with `#`: that PR first, and Enter opens it.
    ui.press(cx, "f");
    ui.input(cx, "#3");
    assert_eq!(listed(cx).1.as_deref(), Some("wispy/fixture#3"));
    ui.press(cx, "enter");
    ui.wait(cx, |cx| !ui.session.read(cx).home && ui.session.read(cx).shown.as_ref().is_some_and(|r| (r.range.lo, r.range.hi) == (2, 2))).await;
    assert!(!inbox.read_with(cx, |i, _| i.searching()), "opening a PR closes the find box");
    drop(backend);
    ui.close(cx).await;
}

/// The inbox shows each PR's size as GitHub counts it.
#[gpui_kit::test]
async fn inbox_prs_carry_their_diff_size(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(fixture.data.path().into(), fixture.api(), "fixture-token".into());
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    let stats = ui.session.read_with(cx, |s, _| s.inbox.iter().flat_map(|e| &e.group.prs).find(|p| p.number == 5).and_then(|p| p.stats));
    assert_eq!(stats, Some(wispy_core::inbox::DiffStats { files: 15, additions: 607, deletions: 152 }));
    drop(backend);
    ui.close(cx).await;
}

/// ⌘K takes a bare number, with or without `#`: the PR with that number in a known repo.
#[gpui_kit::test]
async fn palette_opens_a_pr_by_its_bare_number(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(fixture.data.path().into(), fixture.api(), "fixture-token".into());
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    for (typed, lo) in [("#3", 2), ("5", 0)] {
        ui.press(cx, secondary("k"));
        ui.wait(cx, |cx| ui.app.read(cx).palette_view().is_some()).await;
        ui.input(cx, typed);
        ui.press(cx, "enter");
        ui.wait(cx, |cx| {
            let s = ui.session.read(cx);
            assert!(s.error.is_none(), "open {typed}: {:?}", s.error);
            !s.home && s.busy.is_none() && s.shown.as_ref().is_some_and(|r| r.range.lo == lo)
        })
        .await;
        let number = ui.session.read_with(cx, |s, _| {
            let shown = s.shown.as_ref().unwrap();
            s.stack.as_ref().unwrap().prs[shown.range.lo].number
        });
        assert_eq!(format!("#{number}").trim_start_matches('#'), typed.trim_start_matches('#'));
        ui.home(cx).await;
    }
    drop(backend);
    ui.close(cx).await;
}

#[gpui_kit::test]
async fn offline_prefetched_pr_accepts_draft_and_failed_preparation_keeps_it(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new();
    let backend = Backend::with_github(
        fixture.data.path().into(),
        fixture.api(),
        "fixture-token".into(),
    );
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    ui.wait(cx, |cx| ui.session.read(cx).inbox.iter().all(|e| e.ready))
        .await;
    fixture.get("/__offline");
    inbox_select(&ui, cx, 5);
    ui.press(cx, "enter");
    ui.wait(cx, |cx| {
        !ui.session.read(cx).home && ui.app.read(cx).diff.is_some()
    })
    .await;
    let diff = ui.diff(cx);
    let (file, offset) = diff.read_with(cx, |d, _| {
        d.built
            .segments
            .iter()
            .filter(|s| s.mode == Mode::Unified)
            .find_map(|s| {
                (0..s.rows).find_map(|o| match d.unified_at(s.file, o) {
                    UnifiedRow::Row(r) if r.k == row_kind::ADDED => Some((s.file, o)),
                    _ => None,
                })
            })
            .unwrap()
    });
    diff.update(cx, |d, cx| {
        let row = d.segment(file).start + offset;
        d.scroll_to_row(row, 0, None, cx);
    });
    ui.frame(cx);
    let position = diff.read_with(cx, |d, _| {
        let b = d
            .list
            .bounds_for_item(d.built.item_of_row(d.segment(file).start + offset))
            .unwrap();
        point(b.left() + px(25.), b.center().y)
    });
    click(&ui, cx, position);
    ui.input(cx, "Written on a plane");
    ui.press(cx, "enter");
    ui.drafts(cx, 1).await;
    ui.press(cx, "r");
    ui.wait(cx, |cx| ui.app.read(cx).sheet.is_some()).await;
    // The failed preparation's text is private on SubmitSheet; independently
    // wait for the same real backend operation to fail, then assert no draft loss.
    let stack = diff.read_with(cx, |d, _| d.stack_id.clone());
    assert!(backend.prepare_submit(stack).await.is_err());
    ui.press(cx, "escape");
    assert_eq!(
        ui.session
            .read_with(cx, |s, _| s.drafts[0].draft.body.clone()),
        "Written on a plane"
    );
    let id = ui
        .session
        .read_with(cx, |s, _| s.drafts[0].draft.id.clone());
    diff.update(cx, |d, cx| d.delete_draft(id, cx));
    ui.drafts(cx, 0).await;
    fixture.get("/__online");
    drop(diff);
    drop(backend);
    ui.close(cx).await;
}

/// Each group sits in one tab: a review at the head moves it to Reviewed, a push since the
/// review to New changes, and `w` sets it aside in Waiting until `w` brings it back.
#[gpui_kit::test]
async fn tabs_sort_groups_by_where_you_stand_and_w_sets_one_aside(cx: &mut TestAppContext) {
    use wispydiff::logic::inbox_tabs::Tab;
    let fixture = Fixture::new();
    let backend = Backend::with_github(fixture.data.path().into(), fixture.api(), "fixture-token".into());
    let ui = Ui::new(backend.clone(), cx);
    ui.home(cx).await;
    let inbox = ui.app.read_with(cx, |a, _| a.inbox_view().clone());
    let listed = |cx: &mut TestAppContext| inbox.read_with(cx, |i, _| i.listed());
    let numbers = |prs: &[u64]| prs.iter().map(|n| format!("wispy/fixture#{n}")).collect::<Vec<_>>();
    assert_eq!(inbox.read_with(cx, |i, _| i.tab()), Tab::Open);
    // Most recent activity first.
    assert_eq!(listed(cx), numbers(&[5, 1, 2, 3, 4]));

    // Reviewed on GitHub: #5 at its head, #2 before its last push.
    fixture.get("/__reviewed/5/head");
    fixture.get("/__reviewed/2/0000000000000000000000000000000000000000");
    ui.press(cx, "r");
    let expected = vec![("wispy/fixture#1".to_string(), Tab::NewChanges), ("wispy/fixture#5".to_string(), Tab::Reviewed)];
    ui.wait(cx, |cx| {
        let mut tabs = inbox.read(cx).tabs();
        tabs.sort_by(|a, b| a.0.cmp(&b.0));
        tabs == expected
    })
    .await;
    assert!(listed(cx).is_empty(), "nothing left to review");
    let reviewed = ui.session.read_with(cx, |s, _| s.inbox.iter().flat_map(|e| &e.group.prs).find(|p| p.number == 5).cloned().unwrap());
    assert!(!reviewed.requested && !reviewed.authored, "kept in the inbox once the request is settled");
    ui.press(cx, "2");
    assert_eq!(listed(cx), numbers(&[5]));
    ui.press(cx, "3");
    assert_eq!(listed(cx), numbers(&[1, 2, 3, 4]));

    // `w` sets the selected stack aside; the selection stays in the (now empty) tab.
    ui.press(cx, "j w");
    assert!(listed(cx).is_empty());
    assert_eq!(backend.prefs().get_list("inboxWaiting").len(), 4);
    ui.press(cx, "tab");
    assert_eq!(inbox.read_with(cx, |i, _| i.tab()), Tab::Waiting);
    assert_eq!(listed(cx), numbers(&[1, 2, 3, 4]));
    assert_eq!(backend.prefs().get_str("inboxTab", &["waiting"], "none"), "waiting", "the tab is remembered");
    // Finding looks in every tab.
    ui.press(cx, "f");
    ui.input(cx, "solo");
    assert_eq!(listed(cx), numbers(&[5]));
    ui.press(cx, "escape");
    // `w` again: back where it was.
    ui.press(cx, "w");
    assert!(listed(cx).is_empty());
    assert!(backend.prefs().get_list("inboxWaiting").is_empty());
    ui.press(cx, "shift-tab");
    assert_eq!(listed(cx), numbers(&[1, 2, 3, 4]));
    drop(backend);
    ui.close(cx).await;
}
